//! CSynth v2 output: MIDI short messages from the player are queued to the audio
//! callback, which schedules them on CSynth's stream clock and renders through
//! cpal. CSynth itself opens no device, so this module owns the cpal stream.

use crate::audio_engine::stream_stats::StreamStats;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};
use csynth::limiter::Limiter;
use csynth::{Font, PianoProcessor, QUANTUM};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;

/// Where the MPP piano samples come from when there is no local or cached copy.
const SAMPLE_SERVER: &str = "wss://mpp.c30.life";
const CACHE_APP_NAME: &str = "kazumidiplayer";

/// The voice limit both CSynth engines publish to the settings UI. The key
/// must differ from the Piano engine's `voice_limit`: setting values are
/// shared between engines by key, and 0 means unlimited only there.
pub const VOICE_LIMIT_SETTING: crate::audio_engine::EngineSettingDef =
    crate::audio_engine::EngineSettingDef {
        key: "csynth_voice_limit",
        label: "Voice Limit",
        help: "Most voices CSynth plays at once, fading releases included. Over the limit, released notes are cut first, then held notes no louder than the new one. Lower uses less CPU on dense MIDIs.",
        kind: crate::audio_engine::EngineSettingKind::U32Range {
            min: 1,
            max: csynth::MAX_VOICES as u32,
        },
        default: crate::audio_engine::EngineSettingValue::U32(csynth::DEFAULT_VOICES as u32),
    };

/// The synth at `rate`, playing `soundfonts` (SF2 or SFZ, the first that has
/// an instrument plays it) or, without any, the MPP piano samples, which are
/// downloaded when there is no copy yet.
fn load_piano(rate: u32, soundfonts: &[PathBuf]) -> Result<PianoProcessor, String> {
    if !soundfonts.is_empty() {
        let fonts = soundfonts
            .iter()
            .map(|path| load_font(path))
            .collect::<Result<Vec<_>, _>>()?;
        return Ok(PianoProcessor::with_fonts(fonts, rate));
    }
    let bundle = csynth::find_bundle(
        SAMPLE_SERVER,
        csynth::cache_path(CACHE_APP_NAME).as_deref(),
        &|status| eprintln!("[CSynth] {status}"),
    )?;
    let samples = csynth::decode_bundle(&bundle, rate, &|_, _| {})?;
    Ok(PianoProcessor::new(samples, rate))
}

fn load_font(path: &Path) -> Result<Font, String> {
    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
    // The parser may panic on a damaged file. Unwinding would end the thread
    // that opens the engine without a word to the user.
    std::panic::catch_unwind(|| Font::load(path))
        .unwrap_or_else(|_| Err("damaged file".to_string()))
        .map_err(|e| format!("Failed to load {name}: {e}"))
}

/// A message from the stream handle to the audio callback.
enum StreamMsg {
    Midi(u32),
    VoiceLimit(u32),
    LimiterBypassed(bool),
}

/// S16 Clipping: a sample past full scale wraps around to the other end,
/// like the old s16 output.
fn wrap(sample: f32) -> f32 {
    (sample + 1.0).rem_euclid(2.0) - 1.0
}

/// A MIDI short message decoded into what CSynth needs.
#[derive(Clone, Copy, Debug, PartialEq)]
enum SynthEvent {
    Press {
        channel: u8,
        note: u8,
        velocity: u8,
    },
    Release {
        channel: u8,
        note: u8,
    },
    Control {
        channel: u8,
        controller: u8,
        value: u8,
    },
    Bend {
        channel: u8,
        value: u16,
    },
    Program {
        channel: u8,
        program: u8,
    },
    /// 0xFF: the player's reset before loading another file.
    Reset,
}

/// Decode a packed short message (`status | p1 << 8 | p2 << 16`), as sent to KDMAPI.
fn decode(msg: u32) -> Option<SynthEvent> {
    let status = (msg & 0xFF) as u8;
    let p1 = ((msg >> 8) & 0x7F) as u8;
    let p2 = ((msg >> 16) & 0x7F) as u8;
    let channel = status & 0x0F;
    match status & 0xF0 {
        0x90 if p2 > 0 => Some(SynthEvent::Press {
            channel,
            note: p1,
            velocity: p2,
        }),
        0x80 | 0x90 => Some(SynthEvent::Release { channel, note: p1 }),
        0xB0 => Some(SynthEvent::Control {
            channel,
            controller: p1,
            value: p2,
        }),
        0xC0 => Some(SynthEvent::Program {
            channel,
            program: p1,
        }),
        0xE0 => Some(SynthEvent::Bend {
            channel,
            value: (p1 as u16) | ((p2 as u16) << 7),
        }),
        0xF0 if status == 0xFF => Some(SynthEvent::Reset),
        _ => None,
    }
}

/// CSynth's MPP piano shares a key across channels. Keep every outstanding
/// press until its matching note-off, including releases held by the pedal.
struct MidiState {
    pressed: [[u32; 128]; 16],
    sustained: [[u32; 128]; 16],
    key_down: [u32; 128],
    sustain: [bool; 16],
}

impl Default for MidiState {
    fn default() -> Self {
        Self {
            pressed: [[0; 128]; 16],
            sustained: [[0; 128]; 16],
            key_down: [0; 128],
            sustain: [false; 16],
        }
    }
}

impl MidiState {
    fn key_up(&mut self, piano: &mut PianoProcessor, time: f64, channel: u8, note: u8, count: u32) {
        if count == 0 {
            return;
        }
        let ch = channel as usize;
        let key = note as usize;
        self.key_down[key] -= count;
        let released = if piano.plays_fonts() {
            self.pressed[ch][key] == 0 && self.sustained[ch][key] == 0
        } else {
            self.key_down[key] == 0
        };
        if released {
            piano.release_on_channel(time, note, 0, channel);
        }
    }

    fn lift_pedal(&mut self, piano: &mut PianoProcessor, time: f64, channel: u8) {
        let ch = channel as usize;
        self.sustain[ch] = false;
        for note in 0..128u8 {
            let count = std::mem::take(&mut self.sustained[ch][note as usize]);
            self.key_up(piano, time, channel, note, count);
        }
    }

    fn apply(&mut self, piano: &mut PianoProcessor, time: f64, event: SynthEvent) {
        match event {
            SynthEvent::Press {
                channel,
                note,
                velocity,
            } => {
                self.pressed[channel as usize][note as usize] += 1;
                self.key_down[note as usize] += 1;
                let gain = csynth::velocity_gain(velocity as f32 / 127.0);
                piano.press_on_channel(time, note, gain, 0, channel);
            }
            SynthEvent::Release { channel, note } => {
                let ch = channel as usize;
                let key = note as usize;
                if self.pressed[ch][key] == 0 {
                    return;
                }
                self.pressed[ch][key] -= 1;
                if self.sustain[ch] {
                    self.sustained[ch][key] += 1;
                } else {
                    self.key_up(piano, time, channel, note, 1);
                }
            }
            SynthEvent::Control {
                channel,
                controller,
                value,
            } => {
                let ch = channel as usize;
                match controller {
                    64 => {
                        if value >= 64 {
                            self.sustain[ch] = true;
                        } else {
                            self.lift_pedal(piano, time, channel);
                        }
                    }
                    120 | 123 => {
                        for note in 0..128u8 {
                            let key = note as usize;
                            let mut count = std::mem::take(&mut self.pressed[ch][key]);
                            if controller == 123 && self.sustain[ch] {
                                self.sustained[ch][key] += count;
                            } else {
                                if controller == 120 {
                                    count += std::mem::take(&mut self.sustained[ch][key]);
                                }
                                self.key_up(piano, time, channel, note, count);
                            }
                        }
                        if controller == 120 {
                            piano.control(time, channel, controller, value);
                        }
                    }
                    121 => {
                        self.lift_pedal(piano, time, channel);
                        piano.control(time, channel, controller, value);
                    }
                    _ => piano.control(time, channel, controller, value),
                }
            }
            SynthEvent::Bend { channel, value } => piano.bend(time, channel, value),
            SynthEvent::Program { channel, program } => piano.program(time, channel, program),
            SynthEvent::Reset => {
                *self = Self::default();
                for channel in 0..16 {
                    piano.control(time, channel, 120, 0);
                }
                piano.reset_channels();
            }
        }
    }
}

/// Lives in the audio callback: drains the queue at each quantum and renders.
struct Renderer {
    piano: PianoProcessor,
    midi: MidiState,
    limiter: Limiter,
    limiter_bypassed: bool,
    rx: Receiver<StreamMsg>,
    stats: Arc<StreamStats>,
    /// Smoothed render load, published into `stats` after every quantum.
    load: f32,
    /// Playback time of one quantum, in seconds (the load's denominator).
    block_secs: f32,
    left: [f32; QUANTUM],
    right: [f32; QUANTUM],
    interleaved: Vec<f32>,
    pos: usize,
}

impl Renderer {
    fn render_quantum(&mut self) {
        let now = self.piano.frame as f64;
        for msg in self.rx.try_iter() {
            match msg {
                StreamMsg::Midi(data) => {
                    if let Some(event) = decode(data) {
                        self.midi.apply(&mut self.piano, now, event);
                    }
                }
                StreamMsg::VoiceLimit(limit) => self.piano.set_voice_limit(limit as usize),
                StreamMsg::LimiterBypassed(bypassed) => self.limiter_bypassed = bypassed,
            }
        }
        let started = std::time::Instant::now();
        self.piano.process(&mut self.left, &mut self.right);
        let took = started.elapsed().as_secs_f32();
        self.load += (took / self.block_secs - self.load) * 0.05;
        self.stats.publish(self.piano.stats.active, self.load);
        self.interleaved.clear();
        for i in 0..QUANTUM {
            self.interleaved.push(self.left[i]);
            self.interleaved.push(self.right[i]);
        }
        if self.limiter_bypassed {
            self.interleaved.iter_mut().for_each(|s| *s = wrap(*s));
        } else {
            self.limiter.process(&mut self.interleaved);
        }
        self.pos = 0;
    }

    fn fill<T: SizedSample + FromSample<f32>>(&mut self, out: &mut [T], channels: usize) {
        for frame in out.chunks_mut(channels) {
            if self.pos == QUANTUM {
                self.render_quantum();
            }
            let l = self.interleaved[self.pos * 2];
            let r = self.interleaved[self.pos * 2 + 1];
            self.pos += 1;
            if channels == 1 {
                frame[0] = T::from_sample((l + r) * 0.5);
                continue;
            }
            for (i, sample) in frame.iter_mut().enumerate() {
                let v = match i {
                    0 => l,
                    1 => r,
                    _ => 0.0,
                };
                *sample = T::from_sample(v);
            }
        }
    }
}

fn build_stream<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: StreamConfig,
    mut renderer: Renderer,
) -> Result<cpal::Stream, String> {
    let channels = config.channels as usize;
    device
        .build_output_stream::<T, _, _>(
            config,
            move |out: &mut [T], _| renderer.fill(out, channels),
            |err| eprintln!("[WARN] CSynth output error: {err}"),
            None,
        )
        .map_err(|e| format!("Failed to open audio output: {e}"))
}

pub struct CSynthStream {
    /// Messages for the audio callback, applied at the next quantum.
    tx: Sender<StreamMsg>,
    /// Stats the audio callback publishes (see [`StreamStats`]).
    stats: Arc<StreamStats>,
    /// Dropping this ends the thread that owns the (non-Send) cpal stream.
    _shutdown: Sender<()>,
}

impl CSynthStream {
    /// Load `soundfonts` (or the piano samples) and open the default output on
    /// a background thread. The result arrives on the returned receiver.
    pub fn spawn(soundfonts: Vec<PathBuf>) -> Receiver<Result<CSynthStream, String>> {
        let (tx_result, rx_result) = mpsc::channel();
        thread::spawn(move || {
            let (tx_shutdown, rx_shutdown) = mpsc::channel::<()>();
            let stream = match open(tx_shutdown, &soundfonts) {
                Ok((stream, handle)) => {
                    if tx_result.send(Ok(handle)).is_err() {
                        return;
                    }
                    stream
                }
                Err(e) => {
                    let _ = tx_result.send(Err(e));
                    return;
                }
            };
            // Returns once the handle (and its shutdown sender) is dropped.
            let _ = rx_shutdown.recv();
            drop(stream);
        });
        rx_result
    }

    pub fn send(&self, data: u32) {
        let _ = self.tx.send(StreamMsg::Midi(data));
    }

    /// Most voices sounding at once, applied at the next quantum.
    pub fn set_voice_limit(&self, limit: u32) {
        let _ = self.tx.send(StreamMsg::VoiceLimit(limit));
    }

    /// S16 Clipping: bypass the output limiter, from the next quantum on.
    pub fn set_limiter_bypassed(&self, bypassed: bool) {
        let _ = self.tx.send(StreamMsg::LimiterBypassed(bypassed));
    }

    /// Voices sounding after the last rendered quantum.
    pub fn polyphony(&self) -> u32 {
        self.stats.polyphony()
    }

    /// Smoothed share of one quantum's playback time spent rendering it
    /// (1.0 = the whole quantum, i.e. 100%).
    pub fn render_load(&self) -> f32 {
        self.stats.load()
    }
}

fn open(
    shutdown: Sender<()>,
    soundfonts: &[PathBuf],
) -> Result<(cpal::Stream, CSynthStream), String> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or("No audio output device found")?;
    let supported = device
        .default_output_config()
        .map_err(|e| format!("No usable output format: {e}"))?;
    let rate = supported.sample_rate();
    let format = supported.sample_format();
    let config = supported.config();

    let piano = load_piano(rate, soundfonts)?;
    let (tx, rx) = mpsc::channel();
    let stats = Arc::new(StreamStats::default());
    let renderer = Renderer {
        piano,
        midi: MidiState::default(),
        limiter: csynth::output_limiter(rate),
        limiter_bypassed: false,
        rx,
        stats: stats.clone(),
        load: 0.0,
        block_secs: QUANTUM as f32 / rate as f32,
        left: [0.0; QUANTUM],
        right: [0.0; QUANTUM],
        interleaved: Vec::with_capacity(QUANTUM * 2),
        pos: QUANTUM,
    };
    let stream = match format {
        SampleFormat::F32 => build_stream::<f32>(&device, config, renderer)?,
        SampleFormat::I16 => build_stream::<i16>(&device, config, renderer)?,
        SampleFormat::U16 => build_stream::<u16>(&device, config, renderer)?,
        SampleFormat::I32 => build_stream::<i32>(&device, config, renderer)?,
        other => return Err(format!("Unsupported output sample format: {other}")),
    };
    stream
        .play()
        .map_err(|e| format!("Failed to start audio output: {e}"))?;
    Ok((
        stream,
        CSynthStream {
            tx,
            stats,
            _shutdown: shutdown,
        },
    ))
}

/// CSynth without a device, for prerendered playback.
pub struct CSynthPrerender {
    piano: PianoProcessor,
    midi: MidiState,
    limiter: Limiter,
    limiter_bypassed: bool,
    rate: u32,
    interleaved: Vec<f32>,
}

impl CSynthPrerender {
    /// Load `soundfonts` (or the piano samples) at the default output's rate.
    pub fn load(soundfonts: &[PathBuf]) -> Result<Self, String> {
        let rate = cpal::default_host()
            .default_output_device()
            .ok_or("No audio output device found")?
            .default_output_config()
            .map_err(|e| format!("No usable output format: {e}"))?
            .sample_rate();
        Ok(Self {
            piano: load_piano(rate, soundfonts)?,
            midi: MidiState::default(),
            limiter: csynth::output_limiter(rate),
            limiter_bypassed: false,
            rate,
            interleaved: Vec::with_capacity(QUANTUM * 2),
        })
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// S16 Clipping: bypass this engine's own output limiter.
    pub fn set_limiter_bypassed(&mut self, bypassed: bool) {
        self.limiter_bypassed = bypassed;
    }

    /// Most voices sounding at once.
    pub fn set_voice_limit(&mut self, limit: u32) {
        self.piano.set_voice_limit(limit as usize);
    }

    /// Apply a message at the current render position.
    pub fn send(&mut self, msg: u32) {
        if let Some(event) = decode(msg) {
            let now = self.piano.frame as f64;
            self.midi.apply(&mut self.piano, now, event);
        }
    }

    /// Apply a message `frame` frames after the current render position.
    pub fn send_at(&mut self, frame: u32, msg: u32) {
        if let Some(event) = decode(msg) {
            let time = (self.piano.frame + frame as u64) as f64;
            self.midi.apply(&mut self.piano, time, event);
        }
    }

    /// Voices sounding (releasing included) after the last render.
    pub fn polyphony(&self) -> u32 {
        self.piano.stats.active
    }

    /// `left.len()` must be a multiple of `QUANTUM`.
    pub fn render(&mut self, left: &mut [f32], right: &mut [f32]) {
        for (l, r) in left.chunks_mut(QUANTUM).zip(right.chunks_mut(QUANTUM)) {
            self.piano.process(l, r);
            if self.limiter_bypassed {
                l.iter_mut().chain(r).for_each(|s| *s = wrap(*s));
            } else {
                self.interleaved.clear();
                for i in 0..QUANTUM {
                    self.interleaved.push(l[i]);
                    self.interleaved.push(r[i]);
                }
                self.limiter.process(&mut self.interleaved);
                for i in 0..QUANTUM {
                    l[i] = self.interleaved[i * 2];
                    r[i] = self.interleaved[i * 2 + 1];
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_engine() -> CSynthPrerender {
        let sample = std::sync::Arc::new(csynth::Sample::new(vec![vec![0.25; 96_000]; 2]));
        CSynthPrerender {
            piano: PianoProcessor::new(vec![Some(sample); 128], 48_000),
            midi: MidiState::default(),
            limiter: csynth::output_limiter(48_000),
            limiter_bypassed: false,
            rate: 48_000,
            interleaved: Vec::with_capacity(QUANTUM * 2),
        }
    }

    fn render_quanta(engine: &mut CSynthPrerender, count: usize) -> f32 {
        let mut left = [0.0; QUANTUM];
        let mut right = [0.0; QUANTUM];
        for _ in 0..count {
            engine.render(&mut left, &mut right);
        }
        left.iter()
            .chain(&right)
            .map(|v| v.abs())
            .fold(0.0, f32::max)
    }

    fn on(channel: u32) -> u32 {
        0x90 | channel | 60 << 8 | 100 << 16
    }

    fn off(channel: u32) -> u32 {
        0x80 | channel | 60 << 8
    }

    fn cc(channel: u32, controller: u32, value: u32) -> u32 {
        0xB0 | channel | controller << 8 | value << 16
    }

    #[test]
    fn overlapping_notes_end_only_after_the_last_note_off() {
        // The same-channel case is common in yurikago_hzchop.mid. MPP keys
        // also stay down across channels, as in midi-blocks-rs.
        for other_channel in [0, 1] {
            let mut engine = test_engine();
            engine.send(on(0));
            render_quanta(&mut engine, 4);
            engine.send(on(other_channel));
            render_quanta(&mut engine, 4);
            engine.send(off(0));
            assert!(render_quanta(&mut engine, 120) > 0.01);
            engine.send(off(other_channel));
            assert_eq!(render_quanta(&mut engine, 120), 0.0);
        }
    }

    #[test]
    fn unmatched_note_off_does_not_end_another_channels_note() {
        let mut engine = test_engine();
        engine.send(on(1));
        render_quanta(&mut engine, 4);
        engine.send(off(0));
        assert!(render_quanta(&mut engine, 120) > 0.01);
    }

    #[test]
    fn pedal_holds_releases_including_repeated_presses() {
        let mut engine = test_engine();
        engine.send(cc(0, 64, 127));
        engine.send(on(0));
        render_quanta(&mut engine, 4);
        engine.send(off(0));
        assert!(render_quanta(&mut engine, 120) > 0.01);
        engine.send(on(0));
        render_quanta(&mut engine, 4);
        engine.send(off(0));
        assert!(render_quanta(&mut engine, 120) > 0.01);
        engine.send(cc(0, 64, 0));
        assert_eq!(render_quanta(&mut engine, 120), 0.0);
    }

    #[test]
    fn lifting_one_channels_pedal_keeps_other_channels_key() {
        let mut engine = test_engine();
        engine.send(cc(0, 64, 127));
        engine.send(on(0));
        engine.send(on(1));
        render_quanta(&mut engine, 4);
        engine.send(off(0));
        engine.send(cc(0, 64, 0));
        assert!(render_quanta(&mut engine, 120) > 0.01);
        engine.send(off(1));
        assert_eq!(render_quanta(&mut engine, 120), 0.0);
    }

    #[test]
    fn all_notes_off_respects_the_pedal_and_controller_reset_lifts_it() {
        let mut engine = test_engine();
        engine.send(cc(0, 64, 127));
        engine.send(on(0));
        render_quanta(&mut engine, 4);
        engine.send(cc(0, 123, 0));
        assert!(render_quanta(&mut engine, 120) > 0.01);
        engine.send(cc(0, 121, 0));
        assert_eq!(render_quanta(&mut engine, 120), 0.0);
    }

    #[test]
    fn sound_off_and_reset_do_not_leave_stale_presses() {
        for reset in [cc(0, 120, 0), 0xFF] {
            let mut engine = test_engine();
            engine.send(cc(0, 64, 127));
            engine.send(on(0));
            engine.send(on(0));
            engine.send(off(0));
            render_quanta(&mut engine, 4);
            engine.send(reset);
            assert_eq!(render_quanta(&mut engine, 120), 0.0);
            engine.send(cc(0, 64, 0));
            engine.send(on(0));
            render_quanta(&mut engine, 4);
            engine.send(off(0));
            assert_eq!(render_quanta(&mut engine, 120), 0.0);
        }
    }

    #[test]
    fn scheduled_pedal_release_keeps_its_render_frame() {
        let mut engine = test_engine();
        engine.send(cc(0, 64, 127));
        engine.send(on(0));
        render_quanta(&mut engine, 4);
        engine.send(off(0));
        // Schedule into the second quantum of a prerender chunk.
        engine.send_at(QUANTUM as u32, cc(0, 64, 0));
        render_quanta(&mut engine, 1);
        assert_eq!(engine.piano.stats.releasing, 0);
        render_quanta(&mut engine, 1);
        assert_eq!(engine.piano.stats.releasing, 1);
    }

    fn test_renderer() -> (Sender<StreamMsg>, Renderer) {
        let engine = test_engine();
        let (tx, rx) = mpsc::channel();
        let renderer = Renderer {
            piano: engine.piano,
            midi: MidiState::default(),
            limiter: engine.limiter,
            limiter_bypassed: false,
            rx,
            stats: Arc::new(StreamStats::default()),
            load: 0.0,
            block_secs: QUANTUM as f32 / 48_000.0,
            left: [0.0; QUANTUM],
            right: [0.0; QUANTUM],
            interleaved: Vec::with_capacity(QUANTUM * 2),
            pos: QUANTUM,
        };
        (tx, renderer)
    }

    /// Note-ons for `count` different keys.
    fn chord(count: u32) -> impl Iterator<Item = u32> {
        (0..count).map(|i| 0x90 | (30 + i) << 8 | 100 << 16)
    }

    /// A directory for one test's files, removed when dropped.
    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("kazumidiplayer_{name}_{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// An SFZ instrument `name` in `dir`: a square wave of `level`.
    fn write_sfz(dir: &TestDir, name: &str, level: i16) -> PathBuf {
        let samples: Vec<u8> = (0..96_000)
            .flat_map(|i| (if i / 50 % 2 == 0 { level } else { -level }).to_le_bytes())
            .collect();
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + samples.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        for v in [1u16, 1] {
            wav.extend(v.to_le_bytes());
        }
        for v in [48_000u32, 96_000] {
            wav.extend(v.to_le_bytes());
        }
        for v in [2u16, 16] {
            wav.extend(v.to_le_bytes());
        }
        wav.extend(b"data");
        wav.extend((samples.len() as u32).to_le_bytes());
        wav.extend(samples);
        std::fs::write(dir.0.join(format!("{name}.wav")), wav).unwrap();
        let sfz = dir.0.join(format!("{name}.sfz"));
        let region = format!("<region> sample={name}.wav lokey=0 hikey=127 pitch_keycenter=60\n");
        std::fs::write(&sfz, region).unwrap();
        sfz
    }

    #[test]
    fn the_first_soundfont_with_an_instrument_plays_it() {
        let dir = TestDir::new("sfz_order");
        let tone = write_sfz(&dir, "tone", 12_000);
        let silence = write_sfz(&dir, "silence", 0);
        let peak = |soundfonts: &[PathBuf]| {
            let mut engine = test_engine();
            engine.piano = load_piano(48_000, soundfonts).unwrap();
            engine.send(on(0));
            render_quanta(&mut engine, 8)
        };
        assert!(peak(&[tone.clone(), silence.clone()]) > 0.01);
        assert_eq!(peak(&[silence, tone]), 0.0);
    }

    #[test]
    fn plays_a_soundfont_with_keys_separate_per_channel() {
        let dir = TestDir::new("sfz");
        let sfz = write_sfz(&dir, "tone", 12_000);
        let mut engine = test_engine();
        engine.piano = load_piano(48_000, &[sfz]).unwrap();
        assert!(engine.piano.plays_fonts());
        engine.send(on(0));
        engine.send(on(1));
        assert!(render_quanta(&mut engine, 8) > 0.01);
        assert_eq!(engine.polyphony(), 2);
        engine.send(off(0));
        render_quanta(&mut engine, 120);
        assert_eq!(engine.polyphony(), 1);
    }

    #[test]
    fn an_unusable_soundfont_is_an_error_naming_the_file() {
        let dir = TestDir::new("bad_sf2");
        let bad = dir.0.join("bad.sf2");
        std::fs::write(&bad, b"not a soundfont").unwrap();
        let good = write_sfz(&dir, "good", 12_000);
        for path in [bad, dir.0.join("missing.sf2")] {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let error = load_piano(48_000, &[good.clone(), path]).err().unwrap();
            assert!(error.contains(&name), "{error}");
        }
    }

    #[test]
    fn prerender_voice_limit_caps_polyphony_and_can_be_raised() {
        let mut engine = test_engine();
        engine.set_voice_limit(8);
        chord(40).for_each(|msg| engine.send(msg));
        // Long enough for the voices that were cut to fade out.
        render_quanta(&mut engine, 120);
        assert_eq!(engine.polyphony(), 8);
        engine.set_voice_limit(64);
        chord(40).for_each(|msg| engine.send(msg));
        render_quanta(&mut engine, 120);
        assert_eq!(engine.polyphony(), 40);
    }

    #[test]
    fn realtime_voice_limit_cuts_sounding_voices() {
        let (tx, mut renderer) = test_renderer();
        let mut out = [0.0; QUANTUM * 2];
        for msg in chord(40) {
            tx.send(StreamMsg::Midi(msg)).unwrap();
        }
        for _ in 0..4 {
            renderer.fill(&mut out, 2);
        }
        assert_eq!(renderer.stats.polyphony(), 40);
        tx.send(StreamMsg::VoiceLimit(8)).unwrap();
        for _ in 0..120 {
            renderer.fill(&mut out, 2);
        }
        assert_eq!(renderer.stats.polyphony(), 8);
    }

    #[test]
    fn realtime_s16_clipping_wraps_instead_of_limiting() {
        // The first quantum of a chord far over full scale, before CSynth's
        // automatic gain has turned it down.
        let render = |bypassed| {
            let (tx, mut renderer) = test_renderer();
            tx.send(StreamMsg::LimiterBypassed(bypassed)).unwrap();
            for msg in chord(40) {
                tx.send(StreamMsg::Midi(msg)).unwrap();
            }
            let mut out = [0.0f32; QUANTUM * 2];
            renderer.fill(&mut out, 2);
            (out, renderer.left)
        };
        let (limited, _) = render(false);
        assert!(limited.iter().all(|v| (0.0..=1.0).contains(v)));
        let (wrapped, mix) = render(true);
        assert!(mix.iter().any(|&v| v > 1.0));
        for (frame, &v) in wrapped.chunks(2).zip(&mix) {
            assert_eq!(frame[0], wrap(v));
        }
        assert!(wrapped.iter().any(|&v| v < 0.0));
    }

    #[test]
    fn realtime_callback_holds_notes_until_pedal_up() {
        let (tx, mut renderer) = test_renderer();
        let mut out = [0.0; QUANTUM * 2];
        for msg in [cc(0, 64, 127), on(0), on(0), off(0), off(0)] {
            tx.send(StreamMsg::Midi(msg)).unwrap();
        }
        for _ in 0..120 {
            renderer.fill(&mut out, 2);
        }
        assert!(out.iter().any(|v: &f32| v.abs() > 0.01));
        tx.send(StreamMsg::Midi(cc(0, 64, 0))).unwrap();
        for _ in 0..120 {
            renderer.fill(&mut out, 2);
        }
        assert!(out.iter().all(|&v| v == 0.0));
    }

    #[test]
    fn decodes_note_on_and_zero_velocity_release() {
        assert_eq!(
            decode(0x90 | 3 | (60 << 8) | (100 << 16)),
            Some(SynthEvent::Press {
                channel: 3,
                note: 60,
                velocity: 100
            })
        );
        assert_eq!(
            decode(0x90 | (60 << 8)),
            Some(SynthEvent::Release {
                channel: 0,
                note: 60
            })
        );
        assert_eq!(
            decode(0x8F | (61 << 8) | (64 << 16)),
            Some(SynthEvent::Release {
                channel: 15,
                note: 61
            })
        );
    }

    #[test]
    fn decodes_controllers_bend_program_and_reset() {
        assert_eq!(
            decode(0xB1 | (7 << 8) | (90 << 16)),
            Some(SynthEvent::Control {
                channel: 1,
                controller: 7,
                value: 90
            })
        );
        assert_eq!(
            decode(0xE2 | (0 << 8) | (64 << 16)),
            Some(SynthEvent::Bend {
                channel: 2,
                value: 8192
            })
        );
        assert_eq!(
            decode(0xC4 | (5 << 8)),
            Some(SynthEvent::Program {
                channel: 4,
                program: 5
            })
        );
        assert_eq!(decode(0xFF), Some(SynthEvent::Reset));
        assert_eq!(decode(0xA0 | (60 << 8)), None);
    }
}
