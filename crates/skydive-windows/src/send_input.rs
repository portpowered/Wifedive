//! The executor's real [`InputSink`]: `SendInput`, through `portos-windows-desktop`'s helpers (one definition of the
//! input records, the absolute-coordinate scaling and the typing pace). A character goes through the
//! foreground window's keyboard layout first, as a Unicode packet only when the layout has no key for
//! it, and text is paced to the speed the window reads it (some `WinUI` programs repeat the last
//! character of a burst). Every event it sends carries the `INJECTED` flags, which is how the
//! physical input monitor tells it from the user.

use std::io;
use std::time::{Duration, Instant};

use portos_desktop_contract::keys::Key;
use portos_windows_desktop::{
    Button as WinButton, button_flags, foreground, foreground_stroke, key_down, key_up, keyboard, mouse, send, type_text, virtual_screen,
};
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL,
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

use portos_skydive_input::command::Button;
use portos_skydive_input::coords::{DisplayRect, ScreenPx, to_absolute};
use portos_skydive_input::sink::{Axis, InputSink, KeyPhase, SinkError, StepTimer};

const VK_CAPITAL: i32 = 0x14;
/// The wait after each key of typed text, the same as computer use's.
const KEY_PACE: Duration = Duration::from_millis(20);
/// The longest one text chunk may take before it gives up.
const TEXT_LIMIT: Duration = Duration::from_secs(10);

/// Sends input to the machine with `SendInput`.
#[derive(Debug, Default)]
pub struct SendInputSink;

impl SendInputSink {
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

fn sent(r: io::Result<()>) -> Result<(), SinkError> {
    r.map_err(|e| SinkError(e.to_string()))
}

fn win_button(button: Button) -> WinButton {
    match button {
        Button::Left => WinButton::Left,
        Button::Right => WinButton::Right,
        Button::Middle => WinButton::Middle,
    }
}

fn caps_lock() -> bool {
    // SAFETY: takes a key code; no pointers.
    let state = unsafe { GetKeyState(VK_CAPITAL) };
    state & 1 != 0
}

impl InputSink for SendInputSink {
    fn step_timer(&self) -> Option<StepTimer> {
        Some(|step| portos_windows_desktop::input_timing::measure(step).1)
    }

    fn cursor(&mut self) -> Option<ScreenPx> {
        let mut p = POINT { x: 0, y: 0 };
        // SAFETY: `p` is a live POINT written only for this call.
        (unsafe { GetCursorPos(&raw mut p) } != 0).then_some(ScreenPx { x: p.x, y: p.y })
    }

    fn move_to(&mut self, p: ScreenPx) -> Result<(), SinkError> {
        // Not `move_input`: its scaling (`off * 65535 / (extent - 1)`) lands one pixel short of the
        // request on some pixels (the live test `absolute_moves_land_on_the_requested_pixel` caught
        // 4 of 17). `to_absolute` picks the value Windows converts back to exactly the requested pixel.
        let v = virtual_screen();
        let (x, y) = to_absolute(p, &DisplayRect::new(v.left, v.top, v.width, v.height, portos_skydive_media::BASE_DPI));
        sent(send(&[mouse(x, y, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, 0)]))
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), SinkError> {
        let (press, release) = button_flags(win_button(button));
        sent(send(&[mouse(0, 0, if down { press } else { release }, 0)]))
    }

    fn wheel(&mut self, axis: Axis, delta: i32) -> Result<(), SinkError> {
        let flags = match axis {
            Axis::Vertical => MOUSEEVENTF_WHEEL,
            Axis::Horizontal => MOUSEEVENTF_HWHEEL,
        };
        sent(send(&[mouse(0, 0, flags, delta.cast_unsigned())]))
    }

    fn key(&mut self, key: Key, down: bool) -> Result<(), SinkError> {
        sent(send(&[if down { key_down(key.vk, key.extended) } else { key_up(key.vk, key.extended) }]))
    }

    fn char_key(&mut self, ch: char, phase: KeyPhase) -> Result<(), SinkError> {
        let mut inputs = Vec::new();
        if let Some(stroke) = foreground_stroke(ch, caps_lock()) {
            let mods = stroke.modifiers();
            if matches!(phase, KeyPhase::Tap | KeyPhase::Down) {
                inputs.extend(mods.iter().map(|&(vk, ext)| key_down(vk, ext)));
                inputs.push(key_down(stroke.vk, false));
            }
            if matches!(phase, KeyPhase::Tap | KeyPhase::Up) {
                inputs.push(key_up(stroke.vk, false));
                inputs.extend(mods.iter().rev().map(|&(vk, ext)| key_up(vk, ext)));
            }
        } else {
            let mut units = [0u16; 2];
            for &unit in ch.encode_utf16(&mut units).iter() {
                if matches!(phase, KeyPhase::Tap | KeyPhase::Down) {
                    inputs.push(keyboard(0, unit, KEYEVENTF_UNICODE));
                }
                if matches!(phase, KeyPhase::Tap | KeyPhase::Up) {
                    inputs.push(keyboard(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
                }
            }
        }
        sent(send(&inputs))
    }

    fn text(&mut self, text: &str) -> Result<(), SinkError> {
        let Some(target) = foreground() else {
            return Err(SinkError("there is no foreground window to type into".to_owned()));
        };
        sent(type_text(text, target, KEY_PACE, Instant::now() + TEXT_LIMIT))
    }

    fn pause(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}
