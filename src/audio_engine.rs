//! Pluggable MIDI output backends.
//!
//! Adding an engine: put a built-in synth in `audio_engine/synths/<name>.rs`,
//! implement [`AudioEngine`] in `audio_engine/<name>.rs`, then
//! list it in [`ENGINES`] with [`register`]. Opening off the UI thread,
//! queueing, discarding output for a previous file, ordering and serializing
//! calls are handled here; the engine never sees two calls at once.

mod csynth;
mod kdmapi;
mod pending;
mod piano;
pub mod prerender;
pub mod stream_stats;
pub mod synths;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};

/// How an engine produces audio.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RenderMode {
    /// Plays each message as it is sent.
    #[default]
    Realtime,
    /// Renders the file ahead of playback into a buffer ([`prerender`]).
    /// Such engines implement [`AudioEngine::render`] and, for sample-accurate
    /// timing, [`AudioEngine::send_midi_event_at`].
    Prerender,
}

/// A value of a setting an engine publishes (see [`EngineSettingDef`]).
// `Bool` is part of the vocabulary from the start: the settings UI and
// the plumbing already handle it, though no engine publishes one yet.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineSettingValue {
    U32(u32),
    Bool(bool),
}

/// How the settings UI presents one published setting.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub enum EngineSettingKind {
    /// A numeric slider over `min..=max`.
    U32Range { min: u32, max: u32 },
    /// An on/off toggle.
    Bool,
}

/// One setting an engine publishes for itself. The settings panel draws
/// every definition of the selected engine generically, and the engine
/// receives changes through [`AudioEngine::set_setting`], so an engine's
/// own controls need no hardcoded support in the app.
#[derive(Clone, Copy, Debug)]
pub struct EngineSettingDef {
    /// Stable identifier passed to `set_setting`.
    pub key: &'static str,
    /// Label shown next to the control.
    pub label: &'static str,
    /// Tooltip text.
    pub help: &'static str,
    pub kind: EngineSettingKind,
    pub default: EngineSettingValue,
}

/// What an engine is opened with. Unlike an [`EngineSettingDef`], changing
/// one of these takes opening the engine again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenOptions {
    /// SoundFonts (SF2 or SFZ) to play instead of the engine's own sound,
    /// which it plays when there are none. An instrument comes from the first
    /// that has it. Only engines with [`AudioEngine::PLAYS_SOUNDFONTS`] look
    /// at them.
    pub soundfonts: Vec<PathBuf>,
}

/// One MIDI output backend.
pub trait AudioEngine: Send + 'static {
    /// Name shown in the settings combo box.
    const LABEL: &'static str;

    /// How this engine renders. Defaults to [`RenderMode::Realtime`].
    const RENDER_MODE: RenderMode = RenderMode::Realtime;

    /// Settings this engine publishes to the settings UI (see
    /// [`EngineSettingDef`]). Defaults to none.
    const SETTINGS: &'static [EngineSettingDef] = &[];

    /// Whether the engine plays [`OpenOptions::soundfonts`]. The settings
    /// UI offers to choose them only then.
    const PLAYS_SOUNDFONTS: bool = false;

    /// Whether a realtime engine honors S16 Clipping, i.e. implements
    /// [`set_limiter_bypassed`](Self::set_limiter_bypassed) and wraps what
    /// overflows. Prerender engines always do, through the session.
    const S16_CLIPPING: bool = false;

    /// Open the engine. Runs on a background thread, so it may block
    /// (e.g. while samples download).
    fn open(options: &OpenOptions) -> Result<Self, String>
    where
        Self: Sized;

    /// Play one packed MIDI short message (`status | p1 << 8 | p2 << 16`).
    /// Usually called on the engine's worker thread; in legacy (blocking)
    /// mode on the player thread, after all earlier messages.
    fn send_midi_event(&mut self, data: u32) -> u32;

    /// Release the engine. Called once on the worker thread after the last
    /// message, once the output is no longer selected.
    fn close(&mut self);

    /// Schedule a message `frame` frames into the next `render` call.
    /// Prerender engines only; the default applies it at the start of it.
    fn send_midi_event_at(&mut self, frame: u32, data: u32) {
        let _ = frame;
        self.send_midi_event(data);
    }

    /// Output rate of [`render`](AudioEngine::render). Prerender engines only.
    fn sample_rate(&self) -> u32 {
        48_000
    }

    /// Render the next `left.len()` frames (always a multiple of
    /// [`prerender::CHUNK_FRAMES]). Prerender engines only.
    fn render(&mut self, left: &mut [f32], right: &mut [f32]) {
        left.fill(0.0);
        right.fill(0.0);
    }

    /// Voices sounding at the end of the last render (or, for a realtime
    /// engine, the last rendered block), shown as the polyphony counter.
    /// `None` when the engine cannot report it; the stats display then
    /// shows N/A.
    fn polyphony(&self) -> Option<u32> {
        None
    }

    /// Smoothed share of one block's playback time spent rendering it
    /// (1.0 = the whole block, i.e. 100%). `None` when the engine does
    /// not measure it; the stats display then shows N/A.
    fn render_load(&self) -> Option<f32> {
        None
    }

    /// Bypass the engine's own output limiter, for S16 Clipping. Some
    /// prerender engines run a second limiter inside the synth, and some
    /// realtime ones limit their output; engines without one ignore this.
    fn set_limiter_bypassed(&mut self, bypassed: bool) {
        let _ = bypassed;
    }

    /// Apply one of this engine's published settings (see
    /// [`EngineSettingDef`]). Engines apply the keys they publish and
    /// ignore the rest.
    fn set_setting(&mut self, key: &str, value: EngineSettingValue) {
        let _ = (key, value);
    }
}

/// Type-erased registration record; build with [`register`].
pub struct EngineDef {
    label: &'static str,
    render_mode: RenderMode,
    settings: &'static [EngineSettingDef],
    plays_soundfonts: bool,
    s16_clipping: bool,
    open: OpenFn,
}

type SharedEngine = Arc<Mutex<dyn ErasedEngine>>;
type OpenFn = fn(&OpenOptions) -> Result<SharedEngine, String>;

pub const fn register<E: AudioEngine>() -> EngineDef {
    EngineDef {
        label: E::LABEL,
        render_mode: E::RENDER_MODE,
        settings: E::SETTINGS,
        plays_soundfonts: E::PLAYS_SOUNDFONTS,
        s16_clipping: E::S16_CLIPPING || matches!(E::RENDER_MODE, RenderMode::Prerender),
        open: |options| E::open(options).map(|e| Arc::new(Mutex::new(e)) as SharedEngine),
    }
}

/// Object-safe view of an [`AudioEngine`].
trait ErasedEngine: Send {
    fn send_midi_event(&mut self, data: u32) -> u32;
    fn close(&mut self);
    fn sample_rate(&self) -> u32;
    fn send_midi_event_at(&mut self, frame: u32, data: u32);
    fn render(&mut self, left: &mut [f32], right: &mut [f32]);
    fn polyphony(&self) -> Option<u32>;
    fn render_load(&self) -> Option<f32>;
    fn set_limiter_bypassed(&mut self, bypassed: bool);
    fn set_setting(&mut self, key: &str, value: EngineSettingValue);
}

impl<E: AudioEngine> ErasedEngine for E {
    fn send_midi_event(&mut self, data: u32) -> u32 {
        AudioEngine::send_midi_event(self, data)
    }

    fn close(&mut self) {
        AudioEngine::close(self)
    }

    fn sample_rate(&self) -> u32 {
        AudioEngine::sample_rate(self)
    }

    fn send_midi_event_at(&mut self, frame: u32, data: u32) {
        AudioEngine::send_midi_event_at(self, frame, data)
    }

    fn render(&mut self, left: &mut [f32], right: &mut [f32]) {
        AudioEngine::render(self, left, right)
    }

    fn polyphony(&self) -> Option<u32> {
        AudioEngine::polyphony(self)
    }

    fn render_load(&self) -> Option<f32> {
        AudioEngine::render_load(self)
    }

    fn set_limiter_bypassed(&mut self, bypassed: bool) {
        AudioEngine::set_limiter_bypassed(self, bypassed)
    }

    fn set_setting(&mut self, key: &str, value: EngineSettingValue) {
        AudioEngine::set_setting(self, key, value)
    }
}

/// Every selectable built-in engine, in combo box order. Index 0 is the default.
/// Append new engines: the saved setting is an index into this list.
pub const ENGINES: &[EngineDef] = &[
    register::<crate::kdmapi::KDMAPIStream>(),
    register::<synths::csynth::CSynthStream>(),
    register::<synths::csynth::CSynthPrerender>(),
    register::<synths::piano::PianoPrerender>(),
    register::<synths::piano::PianoStream>(),
];

const ENGINE_COUNT: usize = ENGINES.len();

/// Selected engine, as an index into [`ENGINES`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EngineSelection(usize);

impl EngineSelection {
    /// Display names matching `ENGINES`.
    pub const LABELS: [&'static str; ENGINE_COUNT] = {
        let mut labels = [""; ENGINE_COUNT];
        let mut i = 0;
        while i < ENGINE_COUNT {
            labels[i] = ENGINES[i].label;
            i += 1;
        }
        labels
    };

    pub fn from_index(index: usize) -> Self {
        if index < ENGINE_COUNT {
            Self(index)
        } else {
            Self::default()
        }
    }

    pub fn label(self) -> &'static str {
        ENGINES[self.0].label
    }

    pub fn render_mode(self) -> RenderMode {
        ENGINES[self.0].render_mode
    }

    /// Settings the selected engine publishes for itself.
    pub fn settings(self) -> &'static [EngineSettingDef] {
        ENGINES[self.0].settings
    }

    /// Whether the selected engine plays chosen SoundFonts.
    pub fn plays_soundfonts(self) -> bool {
        ENGINES[self.0].plays_soundfonts
    }

    /// Whether S16 Clipping does anything with the selected engine.
    pub fn s16_clipping(self) -> bool {
        ENGINES[self.0].s16_clipping
    }

    pub fn start(self, options: OpenOptions) -> Receiver<Result<OutputStream, String>> {
        OutputStream::open(ENGINES[self.0].open, ENGINES[self.0].render_mode, options)
    }
}

fn lock<'a>(
    engine: &'a Mutex<dyn ErasedEngine + 'static>,
) -> std::sync::MutexGuard<'a, dyn ErasedEngine + 'static> {
    engine.lock().unwrap_or_else(|e| e.into_inner())
}

/// An open engine the player sends packed MIDI short messages to.
/// Dropping it never waits, even if the engine is stuck in a call.
pub struct OutputStream {
    queue: pending::MidiSender,
    engine: SharedEngine,
    queued_since_flush: AtomicBool,
    /// Present for [`RenderMode::Prerender`] engines. MIDI sent through the
    /// `send_*` methods is then ignored: the session renders the file itself.
    prerender: Option<prerender::Session>,
}

impl OutputStream {
    fn open(
        open: OpenFn,
        mode: RenderMode,
        options: OpenOptions,
    ) -> Receiver<Result<OutputStream, String>> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let engine = match open(&options) {
                Ok(engine) => engine,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let prerender = match mode {
                RenderMode::Realtime => None,
                RenderMode::Prerender => {
                    let rate = lock(&engine).sample_rate();
                    let render_engine = engine.clone();
                    let render: prerender::RenderFn = Box::new(move |msgs, left, right| {
                        let mut engine = lock(&render_engine);
                        for &(frame, msg) in msgs {
                            engine.send_midi_event_at(frame, msg);
                        }
                        engine.render(left, right);
                        engine.polyphony().unwrap_or(0)
                    });
                    match prerender::Session::start(rate, render) {
                        Ok(session) => Some(session),
                        Err(e) => {
                            lock(&engine).close();
                            let _ = tx.send(Err(e));
                            return;
                        }
                    }
                }
            };
            let (queue, input) = pending::channel();
            let stream = OutputStream {
                queue,
                engine: engine.clone(),
                queued_since_flush: AtomicBool::new(false),
                prerender,
            };
            if tx.send(Ok(stream)).is_err() {
                lock(&engine).close();
                return;
            }
            // This thread becomes the worker. It holds the lock across a burst
            // of queued messages instead of taking it per message, and lets go
            // when the queue runs dry or a blocking send is waiting.
            let mut guard = None;
            loop {
                match input.next(guard.is_none()) {
                    pending::Next::Data(data) => {
                        guard
                            .get_or_insert_with(|| lock(&engine))
                            .send_midi_event(data);
                    }
                    pending::Next::Flush(done) => {
                        guard = None;
                        let _ = done.send(());
                    }
                    pending::Next::Empty => guard = None,
                    pending::Next::Closed => break,
                }
            }
            drop(guard);
            lock(&engine).close();
        });
        rx
    }

    #[cfg(test)]
    pub(crate) fn open_engine<E: AudioEngine>() -> Receiver<Result<OutputStream, String>> {
        Self::open(register::<E>().open, E::RENDER_MODE, OpenOptions::default())
    }

    /// Queue a message without blocking the caller.
    pub fn send_direct_data(&self, data: u32) -> u32 {
        if self.prerender.is_some() {
            return 0;
        }
        self.queued_since_flush.store(true, Ordering::Relaxed);
        self.queue.send(data);
        0
    }

    /// Send on the caller's thread, in order with earlier queued messages.
    pub fn send_direct_data_blocking(&mut self, data: u32) -> u32 {
        if self.prerender.is_some() {
            return 0;
        }
        if *self.queued_since_flush.get_mut() {
            if !self.queue.flush() {
                return 0;
            }
            *self.queued_since_flush.get_mut() = false;
        }
        lock(&self.engine).send_midi_event(data)
    }

    /// The prerender session, for [`RenderMode::Prerender`] engines.
    pub fn prerender(&self) -> Option<&prerender::Session> {
        self.prerender.as_ref()
    }

    /// Voices sounding, for engines that report it (see
    /// [`AudioEngine::polyphony`]).
    pub fn polyphony(&self) -> Option<u32> {
        lock(&self.engine).polyphony()
    }

    /// Smoothed render load (1.0 = 100% of the realtime budget), for
    /// engines that measure it (see [`AudioEngine::render_load`]).
    pub fn render_load(&self) -> Option<f32> {
        lock(&self.engine).render_load()
    }

    /// S16 Clipping: bypass the engine's own output limiter.
    /// Engines without one ignore it.
    pub fn set_limiter_bypassed(&self, bypassed: bool) {
        lock(&self.engine).set_limiter_bypassed(bypassed);
    }

    /// Apply one of the engine's published settings. For a prerender engine
    /// the buffered audio is re-rendered, so the change is heard right away.
    pub fn set_setting(&self, key: &str, value: EngineSettingValue) {
        lock(&self.engine).set_setting(key, value);
        if let Some(p) = &self.prerender {
            p.rerender();
        }
    }

    /// Make output already queued for the previous file obsolete.
    pub fn invalidate_pending(&self) {
        self.queue.invalidate();
    }
}
