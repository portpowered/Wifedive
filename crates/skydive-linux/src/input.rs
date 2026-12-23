//! The real mouse and keyboard through the XTEST extension (feature `input`).
//!
//! Each input is checked (one round trip), so a refusal reaches the model as a failed step. A stop
//! control refuses everything once pulled; keys and buttons still held are let go then, and on drop.

use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use skydive::{Button, InputError, InputSink, Key, Size, Stop};
use skydive_windows::place::{self, Area, Held};
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _};
use x11rb::protocol::xtest::{self, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;

use crate::display;
use crate::keys::{self, Keymap, NO_SYMBOL, Place, SHIFT_L};

/// How long typed text may take, and the pause between its keys (as on Windows).
const TYPE_LIMIT: Duration = Duration::from_secs(30);
const TYPE_PACE: Duration = Duration::from_millis(5);
/// The most wheel notches one input sends.
const MOST_NOTCHES: i32 = 50;

/// The XTEST mouse and keyboard. Made by [`crate::Desktop::input`].
pub struct DesktopInput {
    conn: RustConnection,
    root: xproto::Window,
    keymap: Keymap,
    area: Arc<Mutex<Area>>,
    size: Size,
    stop: Stop,
    at: Option<(i32, i32)>,
    /// Keycodes (as `u16`) and buttons the model holds down.
    held: Held,
}

fn refused(e: impl std::fmt::Display) -> InputError {
    InputError(format!("X11: {e}"))
}

impl DesktopInput {
    pub(crate) fn open(area: Arc<Mutex<Area>>, size: Size, stop: Stop) -> io::Result<DesktopInput> {
        let name = display::x11_display()?;
        let (conn, screen_num) = x11rb::connect(Some(&name))
            .map_err(|e| io::Error::new(io::ErrorKind::ConnectionRefused, format!("cannot open the X11 display {name}: {e}")))?;
        let root =
            conn.setup().roots.get(screen_num).map(|s| s.root).ok_or_else(|| io::Error::other("the X11 display has no such screen"))?;
        let other = |e: &dyn std::fmt::Display| io::Error::other(format!("X11: {e}"));
        if conn.extension_information(xtest::X11_EXTENSION_NAME).map_err(|e| other(&e))?.is_none() {
            return Err(io::Error::new(io::ErrorKind::Unsupported, format!("the X11 display {name} has no XTEST extension")));
        }
        conn.xtest_get_version(2, 2).map_err(|e| other(&e))?.reply().map_err(|e| other(&e))?;
        let keymap = read_keymap(&conn).map_err(|e| other(&e))?;
        Ok(DesktopInput { conn, root, keymap, area, size, stop, at: None, held: Held::default() })
    }

    fn point(&self, x: u32, y: u32) -> (i32, i32) {
        place::to_screen(*self.area.lock().unwrap_or_else(PoisonError::into_inner), self.size, x, y)
    }

    /// Refuses input once the stop control is pulled, letting go of whatever is held.
    fn live(&mut self) -> Result<(), InputError> {
        if self.stop.is_stopped() {
            self.let_go();
            return Err(InputError("input is stopped".into()));
        }
        Ok(())
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) -> Result<(), InputError> {
        self.conn.xtest_fake_input(kind, detail, x11rb::CURRENT_TIME, self.root, x, y, 0).map_err(refused)?.check().map_err(refused)
    }

    fn press(&self, detail: u8, down: bool, kinds: (u8, u8)) -> Result<(), InputError> {
        self.fake(if down { kinds.0 } else { kinds.1 }, detail, 0, 0)
    }

    fn key_code(&self, keycode: u8, down: bool) -> Result<(), InputError> {
        self.press(keycode, down, (xproto::KEY_PRESS_EVENT, xproto::KEY_RELEASE_EVENT))
    }

    fn mouse_button(&self, number: u8, down: bool) -> Result<(), InputError> {
        self.press(number, down, (xproto::BUTTON_PRESS_EVENT, xproto::BUTTON_RELEASE_EVENT))
    }

    /// Types one keysym: its key (with Shift when it is in the second column), or a spare keycode
    /// mapped to it for the moment. Returns the spare keycode it borrowed, if any.
    fn type_keysym(&self, keysym: u32) -> Result<Option<u8>, InputError> {
        let (place, borrowed) = if let Some(p) = self.keymap.find(keysym) {
            (p, None)
        } else {
            let spare = self.keymap.spare().ok_or_else(|| InputError(format!("no key types keysym {keysym:#x}")))?;
            let per = self.keymap.per_keycode();
            let syms = vec![keysym; usize::from(per)];
            self.conn.change_keyboard_mapping(1, spare, per, &syms).map_err(refused)?.check().map_err(refused)?;
            (Place { keycode: spare, shift: false }, Some(spare))
        };
        let shift = if place.shift { self.keymap.find(SHIFT_L).map(|p| p.keycode) } else { None };
        if let Some(s) = shift {
            self.key_code(s, true)?;
        }
        let tapped = self.key_code(place.keycode, true).and_then(|()| self.key_code(place.keycode, false));
        if let Some(s) = shift {
            self.key_code(s, false)?;
        }
        tapped.map(|()| borrowed)
    }

    fn let_go(&mut self) {
        let (keys, buttons) = self.held.take();
        for k in keys {
            if let Ok(k) = u8::try_from(k) {
                let _ = self.key_code(k, false);
            }
        }
        for b in buttons {
            let _ = self.mouse_button(button_number(b), false);
        }
    }
}

fn read_keymap(conn: &RustConnection) -> Result<Keymap, Box<dyn std::error::Error>> {
    let setup = conn.setup();
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let reply = conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
    Ok(Keymap::new(min, reply.keysyms_per_keycode, reply.keysyms))
}

/// X11's button numbers: 1 left, 2 middle, 3 right.
fn button_number(b: Button) -> u8 {
    match b {
        Button::Left => 1,
        Button::Middle => 2,
        Button::Right => 3,
    }
}

/// The wheel as X11 buttons: 4 up, 5 down, 6 left, 7 right, a press and release a notch.
fn wheel_buttons(dx: i32, dy: i32) -> [(u8, i32); 2] {
    let n = |units: i32| place::notches(units).abs().min(MOST_NOTCHES);
    [(if dy > 0 { 4 } else { 5 }, n(dy)), (if dx > 0 { 7 } else { 6 }, n(dx))]
}

fn clamp16(v: i32) -> i16 {
    i16::try_from(v.clamp(i32::from(i16::MIN), i32::from(i16::MAX))).unwrap_or(0)
}

impl InputSink for DesktopInput {
    fn pointer(&mut self, x: u32, y: u32) -> Result<(), InputError> {
        self.live()?;
        let (sx, sy) = self.point(x, y);
        // Detail 0: an absolute move to (x, y) on the root window.
        self.fake(xproto::MOTION_NOTIFY_EVENT, 0, clamp16(sx), clamp16(sy))?;
        self.at = Some((sx, sy));
        Ok(())
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), InputError> {
        self.live()?;
        if self.at.is_none() {
            // As on Windows: the first click without a move lands in the middle.
            self.pointer(self.size.width / 2, self.size.height / 2)?;
        }
        self.mouse_button(button_number(button), down)?;
        self.held.button(button, down);
        Ok(())
    }

    fn wheel(&mut self, dx: i32, dy: i32) -> Result<(), InputError> {
        self.live()?;
        for (number, notches) in wheel_buttons(dx, dy) {
            for _ in 0..notches {
                self.mouse_button(number, true)?;
                self.mouse_button(number, false)?;
            }
        }
        Ok(())
    }

    fn key(&mut self, key: Key, down: bool) -> Result<(), InputError> {
        self.live()?;
        let keysym = keys::keysym(key.vk()).ok_or_else(|| InputError(format!("no X11 key for virtual key {:#x}", key.vk())))?;
        let place = self.keymap.find(keysym).ok_or_else(|| InputError(format!("no key on this keyboard gives keysym {keysym:#x}")))?;
        self.key_code(place.keycode, down)?;
        self.held.key(u16::from(place.keycode), down);
        Ok(())
    }

    fn text(&mut self, text: &str) -> Result<(), InputError> {
        self.live()?;
        let deadline = Instant::now() + TYPE_LIMIT;
        let mut borrowed = None;
        let mut result = Ok(());
        for c in text.chars().filter(|c| *c != '\r' && *c != '\n') {
            if self.stop.is_stopped() || Instant::now() > deadline {
                result = Err(InputError(if self.stop.is_stopped() { "input is stopped" } else { "typing took too long" }.into()));
                break;
            }
            match self.type_keysym(keys::char_keysym(c)) {
                Ok(b) => borrowed = b.or(borrowed),
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
            std::thread::sleep(TYPE_PACE); // the typing pace, not a wait for state
        }
        if let Some(spare) = borrowed {
            // Give the borrowed keycode back its empty slot.
            let per = self.keymap.per_keycode();
            let _ = self.conn.change_keyboard_mapping(1, spare, per, &vec![NO_SYMBOL; usize::from(per)]);
            let _ = self.conn.flush();
        }
        result
    }
}

impl Drop for DesktopInput {
    fn drop(&mut self) {
        self.let_go();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wheel_is_buttons_four_to_seven() {
        assert_eq!(wheel_buttons(0, 120), [(4, 1), (6, 0)]);
        assert_eq!(wheel_buttons(0, -240), [(5, 2), (6, 0)]);
        assert_eq!(wheel_buttons(120, 0), [(5, 0), (7, 1)]);
        assert_eq!(wheel_buttons(-10, 0), [(5, 0), (6, 1)]);
        assert_eq!(wheel_buttons(0, 1_000_000), [(4, MOST_NOTCHES), (6, 0)]);
    }

    #[test]
    fn buttons_and_points_fit_x11() {
        assert_eq!([Button::Left, Button::Middle, Button::Right].map(button_number), [1, 2, 3]);
        assert_eq!([clamp16(5), clamp16(-40_000), clamp16(70_000)], [5, i16::MIN, i16::MAX]);
    }
}
