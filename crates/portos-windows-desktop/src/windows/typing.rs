//! Layout-aware key records and foreground typing.

use std::time::{Duration, Instant};
use std::{io, ptr};

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardLayout, HKL, INPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MapVirtualKeyW,
    VkKeyScanExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_NULL,
};

use crate::keys::Key;

use super::{WindowHandle, foreground, keyboard, send};

/// Types text into `target`, which must be the foreground window. A
/// character on the target's keyboard layout is sent as its key (with Shift
/// or `AltGr` held as needed), anything else as a Unicode character. Line
/// breaks are sent as Enter and tabs as Tab.
///
/// Keys go in at the pace the target reads them ([`Typist`]): some programs
/// (`WinUI` ones, such as the Windows 11 Notepad) read the keyboard's state
/// when they get round to a key, so a burst sent while they are busy comes
/// out with the wrong modifiers, or as the last character repeated.
pub fn type_text(text: &str, target: WindowHandle, pace: Duration, deadline: Instant) -> io::Result<()> {
    const VK_RETURN: u16 = 0x0D;
    const VK_TAB: u16 = 0x09;
    const VK_CAPITAL: i32 = 0x14;
    let layout = foreground_layout();
    // SAFETY: takes a key code; no pointers.
    let caps_lock = unsafe { GetKeyState(VK_CAPITAL) } & 1 != 0;
    let normalized = text.replace("\r\n", "\n");
    let mut typist = Typist::new(target, pace, deadline, normalized.chars().count(), "characters");
    for ch in normalized.chars() {
        match ch {
            '\n' | '\r' => typist.press(&[], VK_RETURN, false)?,
            '\t' => typist.press(&[], VK_TAB, false)?,
            _ => {
                if let Some(stroke) = layout_key(ch, layout, caps_lock) {
                    typist.press(&stroke.modifiers(), stroke.vk, false)?;
                } else {
                    let mut units = [0u16; 2];
                    let packets: Vec<INPUT> = ch
                        .encode_utf16(&mut units)
                        .iter()
                        .flat_map(|&unit| [keyboard(0, unit, KEYEVENTF_UNICODE), keyboard(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP)])
                        .collect();
                    typist.hold(&[])?;
                    typist.step(&packets)?;
                }
            }
        }
        typist.done += 1;
    }
    typist.finish()
}

/// Presses chords one after another into `target`, which must be the
/// foreground window, at the pace it reads them.
pub fn chords(chords: &[Vec<Key>], target: WindowHandle, pace: Duration, deadline: Instant) -> io::Result<()> {
    let mut typist = Typist::new(target, pace, deadline, chords.len(), "keys");
    for keys in chords {
        let Some((last, held)) = keys.split_last() else { continue };
        let held: Vec<(u16, bool)> = held.iter().map(|k| (k.vk, k.extended)).collect();
        typist.press(&held, last.vk, last.extended)?;
        typist.done += 1;
    }
    typist.finish()
}

/// Presses or lets go of one key. The caller has checked which window has
/// the keyboard.
pub fn key(key: Key, down: bool) -> io::Result<()> {
    send(&[if down { key_down(key.vk, key.extended) } else { key_up(key.vk, key.extended) }])
}

/// Sends keys to one window at the pace it reads them: after each step it
/// waits `pace`, then until the window's thread has dispatched its input,
/// before the next. It stops, saying how far it got,
/// when the window stops being the foreground window, so no key reaches
/// another one, or at `deadline`.
struct Typist {
    target: WindowHandle,
    pace: Duration,
    deadline: Instant,
    done: usize,
    total: usize,
    unit: &'static str,
    /// Modifiers down now, in the order they went down. They stay down
    /// between keys that need them: every change is a chance for a busy
    /// program to misread a key, so there are as few as possible.
    held: Vec<(u16, bool)>,
}

impl Typist {
    fn new(target: WindowHandle, pace: Duration, deadline: Instant, total: usize, unit: &'static str) -> Self {
        Self { target, pace, deadline, done: 0, total, unit, held: Vec::new() }
    }

    /// Presses and releases `vk` with exactly `modifiers` held.
    fn press(&mut self, modifiers: &[(u16, bool)], vk: u16, extended: bool) -> io::Result<()> {
        self.hold(modifiers)?;
        self.step(&[key_down(vk, extended), key_up(vk, extended)])
    }

    /// Releases the held modifiers `modifiers` lacks, then presses the ones
    /// it adds, one change per step.
    fn hold(&mut self, modifiers: &[(u16, bool)]) -> io::Result<()> {
        while let Some(&(m, ext)) = self.held.iter().rev().find(|k| !modifiers.contains(k)) {
            self.step(&[key_up(m, ext)])?;
            self.held.retain(|&k| k != (m, ext));
        }
        for &(m, ext) in modifiers {
            if !self.held.contains(&(m, ext)) {
                self.step(&[key_down(m, ext)])?;
                self.held.push((m, ext));
            }
        }
        Ok(())
    }

    /// Releases every held modifier. Done on drop too, so none stays down
    /// after an error.
    fn finish(&mut self) -> io::Result<()> {
        self.hold(&[])
    }

    fn step(&self, inputs: &[INPUT]) -> io::Result<()> {
        if inputs.is_empty() {
            return Ok(());
        }
        if foreground() != Some(self.target) {
            return Err(self.stopped("the window lost focus"));
        }
        let now = Instant::now();
        if now >= self.deadline {
            return Err(self.stopped("the time limit ran out"));
        }
        send(inputs).map_err(|e| {
            if self.done == 0 { e } else { io::Error::other(format!("{e} after {} of {} {}", self.done, self.total, self.unit)) }
        })?;
        let pacing = crate::input_timing::start();
        std::thread::sleep(self.pace);
        crate::input_timing::paced(pacing);
        // A classic window's thread handles a sent message only when it next
        // asks for a message, and hands out one input message per ask, so
        // two round trips wait out a busy thread. Programs that read input
        // elsewhere (`WinUI`) are not covered; the pace is for them.
        for _ in 0..2 {
            let wait = self.deadline.saturating_duration_since(Instant::now()).min(Duration::from_secs(2));
            let ms = u32::try_from(wait.as_millis()).unwrap_or(u32::MAX);
            let mut result = 0usize;
            // SAFETY: user32 validates the handle; `result` is a valid place.
            // WM_NULL does nothing. A timeout or failure (a hung window) only
            // means typing goes on unsynchronised.
            unsafe { SendMessageTimeoutW(self.target.hwnd(), WM_NULL, 0, 0, SMTO_ABORTIFHUNG, ms, &raw mut result) };
        }
        Ok(())
    }

    fn stopped(&self, why: &str) -> io::Error {
        if self.done == 0 {
            io::Error::new(io::ErrorKind::PermissionDenied, format!("{why} before any input"))
        } else {
            io::Error::other(format!("{why} after {} of {} {}; the rest was not sent", self.done, self.total, self.unit))
        }
    }
}

impl Drop for Typist {
    fn drop(&mut self) {
        // Best effort, whatever window is in front: a release harms none.
        let ups: Vec<INPUT> = self.held.drain(..).rev().map(|(m, ext)| key_up(m, ext)).collect();
        let _ = send(&ups);
    }
}

/// The keyboard layout of the foreground window's thread, which is the
/// layout the target reads keys with.
fn foreground_layout() -> HKL {
    // SAFETY: no arguments.
    let front = unsafe { GetForegroundWindow() };
    // SAFETY: user32 validates the handle (null yields 0); the process-ID
    // pointer may be null.
    let thread = unsafe { GetWindowThreadProcessId(front, ptr::null_mut()) };
    // SAFETY: takes a thread ID; 0 means this thread.
    unsafe { GetKeyboardLayout(thread) }
}

/// A character typed as its key on a keyboard layout, with the modifiers it
/// needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stroke {
    /// The virtual key.
    pub vk: u16,
    /// Whether Shift is held for it.
    pub shift: bool,
    /// Ctrl and Alt together: `AltGr` on layouts that have it.
    pub alt_gr: bool,
}

/// How to type `ch` with real key presses on `layout`, or `None` when it has
/// no key there (it is then sent as a Unicode packet).
///
/// Real keys come first: some programs (`WinUI` ones, such as the Windows 11
/// Notepad) misread a burst of Unicode packets that arrives while they are
/// busy, repeating the last character.
fn layout_key(ch: char, layout: HKL, caps_lock: bool) -> Option<Stroke> {
    let unit = u16::try_from(u32::from(ch)).ok()?;
    // SAFETY: takes a character and a layout handle by value; a character
    // with no key yields -1.
    let scan = unsafe { VkKeyScanExW(unit, layout) };
    stroke_for(ch, scan, caps_lock)
}

/// How to type `ch` as a real key on the foreground window's keyboard layout, or `None` when the layout has
/// no key for it (send it as a Unicode packet then). `caps_lock` is whether Caps Lock is on.
#[must_use]
pub fn foreground_stroke(ch: char, caps_lock: bool) -> Option<Stroke> {
    layout_key(ch, foreground_layout(), caps_lock)
}

/// `VkKeyScanExW`'s answer as a stroke: the low byte is the key, the high
/// byte the modifiers (1 Shift, 2 Ctrl, 4 Alt).
#[must_use]
pub fn stroke_for(ch: char, scan: i16, caps_lock: bool) -> Option<Stroke> {
    if scan == -1 {
        return None;
    }
    let [vk, mods] = scan.to_le_bytes();
    if mods & !0b111 != 0 {
        return None;
    }
    let alt_gr = match mods & 0b110 {
        0 => false,
        0b110 => true,
        // Ctrl or Alt alone would be a shortcut, not a character.
        _ => return None,
    };
    // Caps Lock inverts Shift for letters.
    let shift = (mods & 1 != 0) ^ (caps_lock && ch.is_alphabetic());
    Some(Stroke { vk: u16::from(vk), shift, alt_gr })
}

impl Stroke {
    /// The keys to hold while pressing this one.
    #[must_use]
    pub fn modifiers(self) -> Vec<(u16, bool)> {
        const VK_SHIFT: u16 = 0x10;
        const VK_CONTROL: u16 = 0x11;
        const VK_MENU: u16 = 0x12;
        let mut mods = Vec::new();
        if self.alt_gr {
            mods.extend([(VK_CONTROL, false), (VK_MENU, false)]);
        }
        if self.shift {
            mods.push((VK_SHIFT, false));
        }
        mods
    }
}

fn scan_code(vk: u16) -> u16 {
    // SAFETY: a pure table lookup; no pointers.
    let scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) };
    u16::try_from(scan).unwrap_or(0)
}

/// A key-down record for `vk` (`extended` for the extended-key flag).
#[must_use]
pub fn key_down(vk: u16, extended: bool) -> INPUT {
    keyboard(vk, scan_code(vk), if extended { KEYEVENTF_EXTENDEDKEY } else { 0 })
}

/// A key-up record for `vk` (`extended` for the extended-key flag).
#[must_use]
pub fn key_up(vk: u16, extended: bool) -> INPUT {
    keyboard(vk, scan_code(vk), KEYEVENTF_KEYUP | if extended { KEYEVENTF_EXTENDEDKEY } else { 0 })
}
