//! Native input records and the timed `SendInput` call.

use std::io;

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
};
use windows_sys::Win32::UI::WindowsAndMessaging::WHEEL_DELTA;

use super::{Button, virtual_screen};

/// A mouse `INPUT` record: `dx`/`dy` are relative or absolute (0..=65535) per `flags`; `data` is the wheel delta.
#[must_use]
pub fn mouse(dx: i32, dy: i32, flags: MOUSE_EVENT_FLAGS, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

/// A keyboard `INPUT` record for virtual key `vk` and scan code `scan` with `KEYEVENTF_*` `flags`.
#[must_use]
pub fn keyboard(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

/// Sends `inputs` in one `SendInput` batch, so no other input interleaves. An error means Windows took
/// fewer events than were given (none: input is blocked).
pub fn send(inputs: &[INPUT]) -> io::Result<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    let count = u32::try_from(inputs.len()).map_err(io::Error::other)?;
    let size = i32::try_from(size_of::<INPUT>()).map_err(io::Error::other)?;
    let timing = crate::input_timing::start();
    // SAFETY: `inputs` holds `count` initialised INPUTs of `size` bytes.
    let sent = unsafe { SendInput(count, inputs.as_ptr(), size) };
    crate::input_timing::sent(timing, count, sent);
    if sent == count {
        Ok(())
    } else if sent == 0 {
        // Nothing went in: input is blocked (a secure desktop, or another
        // program holding it).
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "Windows blocked the input"))
    } else {
        Err(io::Error::other(format!("Windows accepted only {sent} of {count} input events")))
    }
}

/// A move to screen point (x, y), in `SendInput`'s absolute coordinates
/// (0..=65535 across the virtual screen).
#[must_use]
pub fn move_input(x: i32, y: i32) -> INPUT {
    let area = virtual_screen();
    let scale = |v: i32, origin: i32, extent: u32| -> i32 {
        let span = i64::from(extent.max(2) - 1);
        let n = (i64::from(v) - i64::from(origin)).clamp(0, span) * 65_535 / span;
        i32::try_from(n).unwrap_or(65_535)
    };
    mouse(
        scale(x, area.left, area.width),
        scale(y, area.top, area.height),
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        0,
    )
}

/// The down and up `MOUSEEVENTF_*` flags of `button`.
#[must_use]
pub fn button_flags(button: Button) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
    match button {
        Button::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        Button::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        Button::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    }
}

/// Moves the pointer to a screen point.
pub fn move_to(x: i32, y: i32) -> io::Result<()> {
    send(&[move_input(x, y)])
}

/// Clicks `count` times at a screen point, or where the pointer is, as one
/// batch so no other input interleaves.
pub fn click(at: Option<(i32, i32)>, button: Button, count: u32) -> io::Result<()> {
    let (down, up) = button_flags(button);
    let mut inputs: Vec<INPUT> = at.map(|(x, y)| move_input(x, y)).into_iter().collect();
    for _ in 0..count {
        inputs.push(mouse(0, 0, down, 0));
        inputs.push(mouse(0, 0, up, 0));
    }
    send(&inputs)
}

/// Moves to a screen point and presses or releases a button there.
pub fn button(x: i32, y: i32, button: Button, down: bool) -> io::Result<()> {
    let (press, release) = button_flags(button);
    send(&[move_input(x, y), mouse(0, 0, if down { press } else { release }, 0)])
}

/// Presses a button where the pointer is.
pub fn press(button: Button) -> io::Result<()> {
    send(&[mouse(0, 0, button_flags(button).0, 0)])
}

/// Releases a button where the pointer is.
pub fn release(button: Button) -> io::Result<()> {
    send(&[mouse(0, 0, button_flags(button).1, 0)])
}

/// Scrolls by lines at a screen point, or where the pointer is: `dy`
/// positive scrolls down, `dx` positive scrolls right.
pub fn wheel(at: Option<(i32, i32)>, dx: i32, dy: i32) -> io::Result<()> {
    let notches = |lines: i32| lines.saturating_mul(WHEEL_DELTA.cast_signed()).cast_unsigned();
    let mut inputs: Vec<INPUT> = at.map(|(x, y)| move_input(x, y)).into_iter().collect();
    if dy != 0 {
        // A positive wheel value scrolls up, away from the user.
        inputs.push(mouse(0, 0, MOUSEEVENTF_WHEEL, notches(dy.saturating_neg())));
    }
    if dx != 0 {
        inputs.push(mouse(0, 0, MOUSEEVENTF_HWHEEL, notches(dx)));
    }
    send(&inputs)
}
