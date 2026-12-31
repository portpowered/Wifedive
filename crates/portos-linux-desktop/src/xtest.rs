//! The real mouse and keyboard through the XTEST extension. No policy: it sends what it is told,
//! one checked request at a time (a refusal comes back as an error), and remembers what it holds
//! down so that [`Injector::release_all`] (and drop) can let go of it.

use std::io;

use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _};
use x11rb::protocol::xtest::{self, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;

use crate::keys::{Keymap, NO_SYMBOL, Place, SHIFT_L};
use crate::session::X11Session;

/// The XTEST mouse and keyboard of one display.
pub struct Injector {
    conn: RustConnection,
    root: xproto::Window,
    keymap: Keymap,
    held_keys: Vec<u8>,
    held_buttons: Vec<u8>,
}

fn x_error(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("X11: {e}"))
}

impl Injector {
    /// Connects to the session's display and checks it has XTEST.
    ///
    /// # Errors
    /// The server refuses the connection or has no XTEST extension.
    pub fn open(session: &X11Session) -> io::Result<Injector> {
        let (conn, screen_num) = crate::conn::connect(session)?;
        let root = conn.setup().roots.get(screen_num).map(|s| s.root).ok_or_else(|| x_error("the display has no such screen"))?;
        if conn.extension_information(xtest::X11_EXTENSION_NAME).map_err(x_error)?.is_none() {
            return Err(io::Error::new(io::ErrorKind::Unsupported, format!("the X11 display {} has no XTEST extension", session.display)));
        }
        conn.xtest_get_version(2, 2).map_err(x_error)?.reply().map_err(x_error)?;
        let keymap = read_keymap(&conn)?;
        Ok(Injector { conn, root, keymap, held_keys: Vec::new(), held_buttons: Vec::new() })
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) -> io::Result<()> {
        self.conn.xtest_fake_input(kind, detail, x11rb::CURRENT_TIME, self.root, x, y, 0).map_err(x_error)?.check().map_err(x_error)
    }

    /// Moves the pointer to `(x, y)` on the root window (clamped to X's 16-bit coordinates).
    ///
    /// # Errors
    /// The server refused the request.
    pub fn move_to(&self, x: i32, y: i32) -> io::Result<()> {
        // Detail 0: an absolute move.
        self.fake(xproto::MOTION_NOTIFY_EVENT, 0, clamp16(x), clamp16(y))
    }

    /// Where the pointer is now, on the root window.
    ///
    /// # Errors
    /// The server refused the request.
    pub fn pointer(&self) -> io::Result<(i32, i32)> {
        let p = self.conn.query_pointer(self.root).map_err(x_error)?.reply().map_err(x_error)?;
        Ok((i32::from(p.root_x), i32::from(p.root_y)))
    }

    /// A mouse button (1 left, 2 middle, 3 right; 4 to 7 the wheel) down or up.
    ///
    /// # Errors
    /// The server refused the request.
    pub fn button(&mut self, number: u8, down: bool) -> io::Result<()> {
        let sent = self.fake(if down { xproto::BUTTON_PRESS_EVENT } else { xproto::BUTTON_RELEASE_EVENT }, number, 0, 0);
        // A lost reply can leave a press down. Only a confirmed release clears it.
        if down || sent.is_ok() {
            hold(&mut self.held_buttons, number, down);
        }
        sent
    }

    /// A keycode down or up.
    ///
    /// # Errors
    /// The server refused the request.
    pub fn key(&mut self, keycode: u8, down: bool) -> io::Result<()> {
        let sent = self.key_code(keycode, down);
        if down || sent.is_ok() {
            hold(&mut self.held_keys, keycode, down);
        }
        sent
    }

    fn key_code(&self, keycode: u8, down: bool) -> io::Result<()> {
        self.fake(if down { xproto::KEY_PRESS_EVENT } else { xproto::KEY_RELEASE_EVENT }, keycode, 0, 0)
    }

    /// Where a keysym is on this display's keyboard.
    #[must_use]
    pub fn place(&self, keysym: u32) -> Option<Place> {
        self.keymap.find(keysym)
    }

    /// Wheel notches with button `number` (4 up, 5 down, 6 left, 7 right): a press and release each.
    ///
    /// # Errors
    /// The server refused a request.
    pub fn wheel(&mut self, number: u8, notches: u32) -> io::Result<()> {
        for _ in 0..notches {
            self.button(number, true)?;
            self.button(number, false)?;
        }
        Ok(())
    }

    /// Types one keysym: its key (with Shift when it is in the second column), or a spare keycode
    /// mapped to it for the moment. Returns the spare keycode it borrowed, if any, which the
    /// caller gives back with [`Injector::give_back`] when the text is typed.
    ///
    /// # Errors
    /// No key types it and no keycode is spare, or the server refused a request.
    pub fn type_keysym(&mut self, keysym: u32) -> io::Result<Option<u8>> {
        let (place, borrowed) = if let Some(p) = self.keymap.find(keysym) {
            (p, None)
        } else {
            let spare = self
                .keymap
                .spare()
                .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, format!("no key types keysym {keysym:#x}")))?;
            let per = self.keymap.per_keycode();
            let syms = vec![keysym; usize::from(per)];
            self.conn.change_keyboard_mapping(1, spare, per, &syms).map_err(x_error)?.check().map_err(x_error)?;
            (Place { keycode: spare, shift: false }, Some(spare))
        };
        let shift = if place.shift { self.keymap.find(SHIFT_L).map(|p| p.keycode) } else { None };
        // Track even temporary presses so a failed key up can be released later.
        let shift = shift.filter(|s| !self.held_keys.contains(s));
        if let Some(s) = shift {
            self.key(s, true)?;
        }
        let tapped = self.key(place.keycode, true).and_then(|()| self.key(place.keycode, false));
        if let Some(s) = shift {
            self.key(s, false)?;
        }
        tapped.map(|()| borrowed)
    }

    /// Gives a borrowed keycode back its empty slot.
    pub fn give_back(&self, spare: u8) {
        let per = self.keymap.per_keycode();
        let _ = self.conn.change_keyboard_mapping(1, spare, per, &vec![NO_SYMBOL; usize::from(per)]);
        let _ = self.conn.flush();
    }

    /// Whether anything is held down.
    #[must_use]
    pub fn holds(&self) -> bool {
        !self.held_keys.is_empty() || !self.held_buttons.is_empty()
    }

    /// Best-effort cleanup for drop and callers without a response channel.
    pub fn release_all(&mut self) {
        let _ = self.try_release_all();
    }

    /// Attempts every release, keeping unconfirmed keys and buttons for another try.
    ///
    /// # Errors
    /// A release or the final flush failed.
    pub fn try_release_all(&mut self) -> io::Result<()> {
        let keys = self.held_keys.clone();
        let buttons = self.held_buttons.clone();
        let keys_up = release_codes(&keys, |k| self.key(k, false));
        let buttons_up = release_codes(&buttons, |b| self.button(b, false));
        keys_up.and(buttons_up).and(self.conn.flush().map_err(x_error))
    }
}

fn release_codes(held: &[u8], mut release: impl FnMut(u8) -> io::Result<()>) -> io::Result<()> {
    let mut result = Ok(());
    for &code in held.iter().rev() {
        result = result.and(release(code));
    }
    result
}

impl Drop for Injector {
    fn drop(&mut self) {
        self.release_all();
    }
}

fn hold(held: &mut Vec<u8>, code: u8, down: bool) {
    held.retain(|c| *c != code);
    if down {
        held.push(code);
    }
}

fn read_keymap(conn: &RustConnection) -> io::Result<Keymap> {
    let setup = conn.setup();
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let reply = conn.get_keyboard_mapping(min, max - min + 1).map_err(x_error)?.reply().map_err(x_error)?;
    Ok(Keymap::new(min, reply.keysyms_per_keycode, reply.keysyms))
}

fn clamp16(v: i32) -> i16 {
    i16::try_from(v.clamp(i32::from(i16::MIN), i32::from(i16::MAX))).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_failed_release_does_not_skip_the_rest() {
        let mut attempted = Vec::new();
        let mut held = vec![50, 38, 39];
        let result = release_codes(&held.clone(), |code| {
            attempted.push(code);
            if code == 38 {
                return Err(io::Error::other("release refused"));
            }
            hold(&mut held, code, false);
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(attempted, [39, 38, 50]);
        assert_eq!(held, [38]);
    }

    #[test]
    fn held_codes_are_remembered_once_and_forgotten_on_release() {
        let mut held = Vec::new();
        hold(&mut held, 38, true);
        hold(&mut held, 38, true);
        hold(&mut held, 50, true);
        assert_eq!(held, [38, 50]);
        hold(&mut held, 38, false);
        assert_eq!(held, [50]);
        assert_eq!([clamp16(5), clamp16(-40_000), clamp16(70_000)], [5, i16::MIN, i16::MAX]);
    }
}
