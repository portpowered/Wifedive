//! The host's input sink: what the model's clicks, keys and text turn into.
//!
//! Positions are pixels of the surface the model sees. Keys are a portable [`Key`] whose values
//! are the common virtual-key codes, so a host can map them to its own engine's keys.

use std::time::Duration;

use portos_skydive_input::command::Button as EngineButton;
use portos_skydive_input::coords::ScreenPx;
use portos_skydive_input::sink::{Axis, InputSink as EngineSink, KeyPhase, SinkError};
use portos_windows_desktop::keys::Key as EngineKey;

/// A mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Button {
    Left,
    Right,
    Middle,
}

/// A key, by its virtual-key code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key(u16);

impl Key {
    pub const BACKSPACE: Key = Key(0x08);
    pub const TAB: Key = Key(0x09);
    pub const ENTER: Key = Key(0x0D);
    pub const SHIFT: Key = Key(0x10);
    pub const CONTROL: Key = Key(0x11);
    pub const ALT: Key = Key(0x12);
    pub const ESCAPE: Key = Key(0x1B);
    pub const SPACE: Key = Key(0x20);
    pub const ARROW_LEFT: Key = Key(0x25);
    pub const ARROW_UP: Key = Key(0x26);
    pub const ARROW_RIGHT: Key = Key(0x27);
    pub const ARROW_DOWN: Key = Key(0x28);
    pub const DELETE: Key = Key(0x2E);

    /// A key by its virtual-key code.
    #[must_use]
    pub const fn from_vk(vk: u16) -> Key {
        Key(vk)
    }

    /// A digit key, `0`..=`9`; `None` for anything else.
    #[must_use]
    pub const fn digit(d: u8) -> Option<Key> {
        if d <= 9 { Some(Key(0x30 + d as u16)) } else { None }
    }

    /// A letter key (either case); `None` for anything else.
    #[must_use]
    pub const fn letter(c: char) -> Option<Key> {
        let upper = c.to_ascii_uppercase();
        if upper.is_ascii_uppercase() { Some(Key(upper as u16)) } else { None }
    }

    /// The virtual-key code.
    #[must_use]
    pub const fn vk(self) -> u16 {
        self.0
    }
}

/// The host refused an input.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InputError(pub String);

/// Where the model's input goes. Each call is one action; return an error to refuse it (the model
/// is told the step failed).
pub trait InputSink: Send + 'static {
    /// Moves the pointer to a pixel of the surface.
    fn pointer(&mut self, x: u32, y: u32) -> Result<(), InputError>;
    fn button(&mut self, button: Button, down: bool) -> Result<(), InputError>;
    /// Wheel units (120 a notch): `dy` positive scrolls up, `dx` positive scrolls right.
    fn wheel(&mut self, dx: i32, dy: i32) -> Result<(), InputError>;
    fn key(&mut self, key: Key, down: bool) -> Result<(), InputError>;
    /// Text with no line breaks.
    fn text(&mut self, text: &str) -> Result<(), InputError>;
    /// The host's own sequence number of the last input whose effect it has drawn (see
    /// [`crate::Frames::push_seen`]). Zero when the host does not count.
    fn acknowledged(&self) -> u64 {
        0
    }
}

/// The host's sink as the engine's executor sees it.
pub(crate) struct SinkAdapter<S> {
    sink: S,
    at: ScreenPx,
    width: u32,
    height: u32,
}

impl<S: InputSink> SinkAdapter<S> {
    pub(crate) fn new(sink: S, width: u32, height: u32) -> Self {
        Self { sink, at: ScreenPx { x: i32::try_from(width / 2).unwrap_or(0), y: i32::try_from(height / 2).unwrap_or(0) }, width, height }
    }
}

fn refuse(e: InputError) -> SinkError {
    SinkError(e.0)
}

fn clamp(v: i32, len: u32) -> u32 {
    u32::try_from(v.max(0)).unwrap_or(0).min(len.saturating_sub(1))
}

impl<S: InputSink> EngineSink for SinkAdapter<S> {
    fn cursor(&mut self) -> Option<ScreenPx> {
        Some(self.at)
    }

    fn move_to(&mut self, p: ScreenPx) -> Result<(), SinkError> {
        self.sink.pointer(clamp(p.x, self.width), clamp(p.y, self.height)).map_err(refuse)?;
        self.at = p;
        Ok(())
    }

    fn button(&mut self, button: EngineButton, down: bool) -> Result<(), SinkError> {
        let b = match button {
            EngineButton::Left => Button::Left,
            EngineButton::Right => Button::Right,
            EngineButton::Middle => Button::Middle,
        };
        self.sink.button(b, down).map_err(refuse)
    }

    fn wheel(&mut self, axis: Axis, delta: i32) -> Result<(), SinkError> {
        match axis {
            Axis::Vertical => self.sink.wheel(0, delta),
            Axis::Horizontal => self.sink.wheel(delta, 0),
        }
        .map_err(refuse)
    }

    fn key(&mut self, key: EngineKey, down: bool) -> Result<(), SinkError> {
        self.sink.key(Key(key.vk), down).map_err(refuse)
    }

    fn char_key(&mut self, ch: char, phase: KeyPhase) -> Result<(), SinkError> {
        let key = Key::letter(ch).or_else(|| ch.to_digit(10).and_then(|d| u8::try_from(d).ok()).and_then(Key::digit));
        match (key, phase) {
            (Some(k), KeyPhase::Tap) => {
                self.sink.key(k, true).map_err(refuse)?;
                self.sink.key(k, false).map_err(refuse)
            }
            (Some(k), KeyPhase::Down) => self.sink.key(k, true).map_err(refuse),
            (Some(k), KeyPhase::Up) => self.sink.key(k, false).map_err(refuse),
            (None, KeyPhase::Tap | KeyPhase::Down) => self.sink.text(ch.encode_utf8(&mut [0; 4])).map_err(refuse),
            (None, KeyPhase::Up) => Ok(()),
        }
    }

    fn text(&mut self, text: &str) -> Result<(), SinkError> {
        self.sink.text(text).map_err(refuse)
    }

    fn pause(&mut self, d: Duration) {
        std::thread::sleep(d); // the executor's pacing between the steps of a drag or a scroll
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<String>>>);

    impl InputSink for Log {
        fn pointer(&mut self, x: u32, y: u32) -> Result<(), InputError> {
            self.0.lock().unwrap().push(format!("pointer {x},{y}"));
            Ok(())
        }
        fn button(&mut self, b: Button, down: bool) -> Result<(), InputError> {
            self.0.lock().unwrap().push(format!("button {b:?} {down}"));
            Ok(())
        }
        fn wheel(&mut self, dx: i32, dy: i32) -> Result<(), InputError> {
            self.0.lock().unwrap().push(format!("wheel {dx},{dy}"));
            Ok(())
        }
        fn key(&mut self, k: Key, down: bool) -> Result<(), InputError> {
            self.0.lock().unwrap().push(format!("key {:#x} {down}", k.vk()));
            Ok(())
        }
        fn text(&mut self, t: &str) -> Result<(), InputError> {
            self.0.lock().unwrap().push(format!("text {t}"));
            Ok(())
        }
    }

    #[test]
    fn pointer_positions_are_surface_pixels_clamped_to_it() {
        let log = Log::default();
        let mut a = SinkAdapter::new(log.clone(), 640, 360);
        a.move_to(ScreenPx { x: 10, y: 20 }).unwrap();
        a.move_to(ScreenPx { x: 9_000, y: -5 }).unwrap();
        assert_eq!(*log.0.lock().unwrap(), ["pointer 10,20", "pointer 639,0"]);
        assert_eq!(a.cursor(), Some(ScreenPx { x: 9_000, y: -5 }));
    }

    #[test]
    fn char_key_becomes_a_key_or_text() {
        let log = Log::default();
        let mut a = SinkAdapter::new(log.clone(), 10, 10);
        a.char_key('a', KeyPhase::Tap).unwrap();
        a.char_key('7', KeyPhase::Down).unwrap();
        a.char_key('é', KeyPhase::Tap).unwrap();
        a.char_key('é', KeyPhase::Up).unwrap();
        assert_eq!(*log.0.lock().unwrap(), ["key 0x41 true", "key 0x41 false", "key 0x37 true", "text é"]);
    }

    #[test]
    fn arrow_keys_round_trip_their_vk() {
        for k in [Key::ARROW_UP, Key::ARROW_DOWN, Key::ARROW_LEFT, Key::ARROW_RIGHT] {
            assert_eq!(Key::from_vk(k.vk()), k);
        }
        assert_eq!(Key::letter('z'), Some(Key(0x5A)));
        assert_eq!(Key::digit(10), None);
    }

    #[test]
    fn a_refusal_reaches_the_executor() {
        struct No;
        impl InputSink for No {
            fn pointer(&mut self, _: u32, _: u32) -> Result<(), InputError> {
                Err(InputError("not here".into()))
            }
            fn button(&mut self, _: Button, _: bool) -> Result<(), InputError> {
                Ok(())
            }
            fn wheel(&mut self, _: i32, _: i32) -> Result<(), InputError> {
                Ok(())
            }
            fn key(&mut self, _: Key, _: bool) -> Result<(), InputError> {
                Ok(())
            }
            fn text(&mut self, _: &str) -> Result<(), InputError> {
                Ok(())
            }
        }
        let mut a = SinkAdapter::new(No, 10, 10);
        assert_eq!(a.move_to(ScreenPx { x: 1, y: 1 }), Err(SinkError("not here".into())));
    }
}
