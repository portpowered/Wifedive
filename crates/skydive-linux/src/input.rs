//! The real mouse and keyboard through XTEST as a Skydive input sink (feature `input`).
//!
//! Each input is checked (one round trip), so a refusal reaches the model as a failed step. A gate
//! is asked before each input and between typed characters: by default the stop control, and for
//! [`crate::GuardedInput`] the grant and takeover too. Once the gate refuses, whatever is held is
//! let go; on drop too.

use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use portos_linux_desktop::{Injector, X11Session, keys};
use skydive::{Button, InputError, InputSink, Key, Size, Stop};
use skydive_windows::place::{self, Area};

/// How long typed text may take, and the pause between its keys (as on Windows).
const TYPE_LIMIT: Duration = Duration::from_secs(30);
const TYPE_PACE: Duration = Duration::from_millis(5);
/// The most wheel notches one input sends.
const MOST_NOTCHES: i32 = 50;

/// What may refuse an input before it is sent: `Err` carries why.
pub(crate) type Gate = Box<dyn Fn() -> Result<(), InputError> + Send>;

/// The XTEST mouse and keyboard. Made by [`crate::Desktop::input`].
pub struct DesktopInput {
    injector: Arc<Mutex<Injector>>,
    area: Arc<Mutex<Area>>,
    size: Size,
    gate: Gate,
    at: Option<(i32, i32)>,
}

fn refused(e: impl std::fmt::Display) -> InputError {
    InputError(format!("X11: {e}"))
}

pub(crate) fn lock(injector: &Mutex<Injector>) -> MutexGuard<'_, Injector> {
    injector.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The stop control as a gate.
fn stop_gate(stop: Stop) -> Gate {
    Box::new(move || if stop.is_stopped() { Err(InputError("input is stopped".into())) } else { Ok(()) })
}

impl DesktopInput {
    pub(crate) fn open(session: &X11Session, area: Arc<Mutex<Area>>, size: Size, stop: Stop) -> io::Result<DesktopInput> {
        let injector = Arc::new(Mutex::new(Injector::open(session)?));
        Ok(DesktopInput { injector, area, size, gate: stop_gate(stop), at: None })
    }

    /// Replaces the gate (the stop control) with one that asks more.
    pub(crate) fn gated(mut self, gate: Gate) -> Self {
        self.gate = gate;
        self
    }

    /// The injector, to let go of what it holds from another thread.
    pub(crate) fn injector(&self) -> Arc<Mutex<Injector>> {
        Arc::clone(&self.injector)
    }

    /// The screen point under a surface pixel.
    pub(crate) fn point(&self, x: u32, y: u32) -> (i32, i32) {
        place::to_screen(*self.area.lock().unwrap_or_else(PoisonError::into_inner), self.size, x, y)
    }

    /// Where the next button or wheel input lands: the last point moved to, or the middle.
    pub(crate) fn at(&self) -> (i32, i32) {
        self.at.unwrap_or_else(|| self.point(self.size.width / 2, self.size.height / 2))
    }

    /// Asks the gate; a refusal lets go of whatever is held.
    pub(crate) fn live(&mut self) -> Result<(), InputError> {
        (self.gate)().inspect_err(|_| self.let_go())
    }

    /// Lets go of every key and button held down.
    pub(crate) fn let_go(&self) {
        lock(&self.injector).release_all();
    }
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
fn wheel_buttons(dx: i32, dy: i32) -> [(u8, u32); 2] {
    let n = |units: i32| place::notches(units).unsigned_abs().min(MOST_NOTCHES.unsigned_abs());
    [(if dy > 0 { 4 } else { 5 }, n(dy)), (if dx > 0 { 7 } else { 6 }, n(dx))]
}

impl InputSink for DesktopInput {
    fn pointer(&mut self, x: u32, y: u32) -> Result<(), InputError> {
        self.live()?;
        let (sx, sy) = self.point(x, y);
        lock(&self.injector).move_to(sx, sy).map_err(refused)?;
        self.at = Some((sx, sy));
        Ok(())
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), InputError> {
        self.live()?;
        if self.at.is_none() {
            // As on Windows: the first click without a move lands in the middle.
            self.pointer(self.size.width / 2, self.size.height / 2)?;
        }
        lock(&self.injector).button(button_number(button), down).map_err(refused)
    }

    fn wheel(&mut self, dx: i32, dy: i32) -> Result<(), InputError> {
        self.live()?;
        let mut injector = lock(&self.injector);
        for (number, notches) in wheel_buttons(dx, dy) {
            injector.wheel(number, notches).map_err(refused)?;
        }
        Ok(())
    }

    fn key(&mut self, key: Key, down: bool) -> Result<(), InputError> {
        self.live()?;
        let keysym = keys::keysym(key.vk()).ok_or_else(|| InputError(format!("no X11 key for virtual key {:#x}", key.vk())))?;
        let mut injector = lock(&self.injector);
        let place = injector.place(keysym).ok_or_else(|| InputError(format!("no key on this keyboard gives keysym {keysym:#x}")))?;
        injector.key(place.keycode, down).map_err(refused)
    }

    fn text(&mut self, text: &str) -> Result<(), InputError> {
        self.live()?;
        let deadline = Instant::now() + TYPE_LIMIT;
        let mut borrowed = None;
        let mut result = Ok(());
        for c in text.chars().filter(|c| *c != '\r' && *c != '\n') {
            // The gate between characters: a stop or the person's own typing ends the text here.
            if let Err(e) = self.live() {
                result = Err(e);
                break;
            }
            if Instant::now() > deadline {
                result = Err(InputError("typing took too long".into()));
                break;
            }
            match lock(&self.injector).type_keysym(keys::char_keysym(c)) {
                Ok(b) => borrowed = b.or(borrowed),
                Err(e) => {
                    result = Err(refused(e));
                    break;
                }
            }
            std::thread::sleep(TYPE_PACE); // the typing pace, not a wait for state
        }
        if let Some(spare) = borrowed {
            lock(&self.injector).give_back(spare);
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
        assert_eq!(wheel_buttons(0, 1_000_000), [(4, 50), (6, 0)]);
    }

    #[test]
    fn buttons_are_x11_numbers() {
        assert_eq!([Button::Left, Button::Middle, Button::Right].map(button_number), [1, 2, 3]);
    }
}
