//! Collects window events into the state one frame of UI code works with.

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::time::Instant;

use winit::event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
pub use winit::keyboard::KeyCode;
use winit::keyboard::PhysicalKey;

use crate::gfx::Vec2;

/// Wheel notches per logical pixel of touchpad scrolling.
const NOTCHES_PER_PIXEL: f64 = 0.1;

/// Input as of the current frame. Feed it every window event, call
/// [`Input::begin_frame`] before a frame and [`Input::end_frame`] after it.
pub struct Input {
    down: HashSet<KeyCode>,
    pressed: HashSet<KeyCode>,
    repeated: HashSet<KeyCode>,
    typed: Vec<char>,

    mouse: Vec2,
    left_down: bool,
    left_pressed: bool,
    left_released: bool,
    /// Presses (`true`) and releases the UI has not seen yet. One is applied
    /// per frame, so a click shorter than a frame is still seen as both.
    left_queue: VecDeque<bool>,
    wheel: Vec2,
    dropped_files: Vec<PathBuf>,

    started: Instant,
    frame_started: Instant,
    frame_time: f32,
}

impl Input {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            down: HashSet::new(),
            pressed: HashSet::new(),
            repeated: HashSet::new(),
            typed: Vec::new(),
            mouse: Vec2::ZERO,
            left_down: false,
            left_pressed: false,
            left_released: false,
            left_queue: VecDeque::new(),
            wheel: Vec2::ZERO,
            dropped_files: Vec::new(),
            started: now,
            frame_started: now,
            frame_time: 0.0,
        }
    }

    /// Record an event. `ui_scale` is the number of physical pixels per UI pixel.
    pub fn handle_event(&mut self, event: &WindowEvent, ui_scale: f64) {
        match event {
            WindowEvent::KeyboardInput { event, .. } => self.handle_key(event),
            WindowEvent::Ime(Ime::Commit(text)) => self.typed.extend(text.chars()),
            WindowEvent::CursorMoved { position, .. } => {
                self.mouse = Vec2::new(
                    (position.x / ui_scale) as f32,
                    (position.y / ui_scale) as f32,
                );
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => self.queue_left(*state == ElementState::Pressed),
            WindowEvent::MouseWheel { delta, .. } => {
                self.wheel += match delta {
                    MouseScrollDelta::LineDelta(x, y) => Vec2::new(*x, *y),
                    MouseScrollDelta::PixelDelta(delta) => Vec2::new(
                        (delta.x / ui_scale * NOTCHES_PER_PIXEL) as f32,
                        (delta.y / ui_scale * NOTCHES_PER_PIXEL) as f32,
                    ),
                };
            }
            WindowEvent::DroppedFile(path) => self.dropped_files.push(path.clone()),
            WindowEvent::Focused(false) => {
                // Releases go to another window from here on.
                self.down.clear();
                self.queue_left(false);
            }
            _ => {}
        }
    }

    fn handle_key(&mut self, event: &KeyEvent) {
        if let PhysicalKey::Code(key) = event.physical_key {
            match event.state {
                ElementState::Pressed if event.repeat => {
                    self.repeated.insert(key);
                }
                ElementState::Pressed => {
                    self.down.insert(key);
                    self.pressed.insert(key);
                }
                ElementState::Released => {
                    self.down.remove(&key);
                }
            }
        }
        // Ctrl combinations are commands, except that AltGr is Ctrl+Alt on Windows.
        let types_text = !self.ctrl() || self.alt();
        if event.state == ElementState::Pressed
            && types_text
            && let Some(text) = &event.text
        {
            self.typed.extend(text.chars().filter(|c| !c.is_control()));
        }
    }

    fn queue_left(&mut self, pressed: bool) {
        // Skip events that change nothing, like a release from losing focus.
        if *self.left_queue.back().unwrap_or(&self.left_down) != pressed {
            self.left_queue.push_back(pressed);
        }
    }

    pub fn begin_frame(&mut self) {
        let now = Instant::now();
        self.frame_time = now.duration_since(self.frame_started).as_secs_f32();
        self.frame_started = now;

        let change = self.left_queue.pop_front();
        self.left_pressed = change == Some(true);
        self.left_released = change == Some(false);
        self.left_down = change.unwrap_or(self.left_down);
    }

    pub fn end_frame(&mut self) {
        self.pressed.clear();
        self.repeated.clear();
        self.typed.clear();
        self.wheel = Vec2::ZERO;
        self.dropped_files.clear();
    }

    /// Seconds between the start of the last frame and this one.
    pub fn frame_time(&self) -> f32 {
        self.frame_time
    }

    /// Seconds from program start to the start of this frame.
    pub fn time(&self) -> f64 {
        self.frame_started.duration_since(self.started).as_secs_f64()
    }

    pub fn key_down(&self, key: KeyCode) -> bool {
        self.down.contains(&key)
    }

    pub fn key_pressed(&self, key: KeyCode) -> bool {
        self.pressed.contains(&key)
    }

    /// Pressed this frame, or repeating while held.
    pub fn key_typed(&self, key: KeyCode) -> bool {
        self.key_pressed(key) || self.repeated.contains(&key)
    }

    /// Enter on the main keyboard or the number pad was pressed.
    pub fn enter_pressed(&self) -> bool {
        self.key_pressed(KeyCode::Enter) || self.key_pressed(KeyCode::NumpadEnter)
    }

    pub fn ctrl(&self) -> bool {
        self.key_down(KeyCode::ControlLeft) || self.key_down(KeyCode::ControlRight)
    }

    pub fn shift(&self) -> bool {
        self.key_down(KeyCode::ShiftLeft) || self.key_down(KeyCode::ShiftRight)
    }

    fn alt(&self) -> bool {
        self.key_down(KeyCode::AltLeft) || self.key_down(KeyCode::AltRight)
    }

    /// Characters typed this frame.
    pub fn typed(&self) -> &[char] {
        &self.typed
    }

    pub fn mouse(&self) -> Vec2 {
        self.mouse
    }

    pub fn left_down(&self) -> bool {
        self.left_down
    }

    pub fn left_pressed(&self) -> bool {
        self.left_pressed
    }

    pub fn left_released(&self) -> bool {
        self.left_released
    }

    /// Wheel notches since the last frame, positive away from the user. A
    /// sideways scroll counts too, since Shift turns the wheel on some systems.
    pub fn wheel(&self) -> f32 {
        if self.wheel.x.abs() > self.wheel.y.abs() {
            self.wheel.x
        } else {
            self.wheel.y
        }
    }

    pub fn dropped_files(&self) -> &[PathBuf] {
        &self.dropped_files
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_within_one_frame_spans_two() {
        let mut input = Input::new();
        input.queue_left(true);
        input.queue_left(false);
        input.begin_frame();
        assert!(input.left_pressed() && input.left_down() && !input.left_released());
        input.end_frame();
        input.begin_frame();
        assert!(input.left_released() && !input.left_down() && !input.left_pressed());
        input.end_frame();
        input.begin_frame();
        assert!(!input.left_released() && !input.left_down());
    }

    #[test]
    fn losing_focus_releases_everything_once() {
        let mut input = Input::new();
        input.down.insert(KeyCode::ControlLeft);
        input.queue_left(true);
        input.begin_frame();
        input.handle_event(&WindowEvent::Focused(false), 1.0);
        assert!(!input.ctrl());
        input.begin_frame();
        assert!(input.left_released());
        // Nothing is held now, so losing focus again is not another release.
        input.handle_event(&WindowEvent::Focused(false), 1.0);
        input.begin_frame();
        assert!(!input.left_released());
    }

    #[test]
    fn wheel_follows_the_stronger_axis() {
        let mut input = Input::new();
        input.wheel = Vec2::new(-2.0, 1.0);
        assert_eq!(input.wheel(), -2.0);
        input.wheel = Vec2::new(0.5, 1.0);
        assert_eq!(input.wheel(), 1.0);
        input.end_frame();
        assert_eq!(input.wheel(), 0.0);
    }
}
