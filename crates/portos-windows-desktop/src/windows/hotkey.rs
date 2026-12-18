//! The avatar's message-loop registration and its worker-scoped ownership marker.

use std::cell::RefCell;
use std::ptr;

#[path = "hotkey/press.rs"]
mod press;

use crate::keys::PRESS_KEYS;
use windows_sys::Win32::Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, GetLastError, HWND, LPARAM, LRESULT, SetLastError, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, FindWindowExW, GetWindowThreadProcessId, HWND_MESSAGE, SetWindowTextW, WM_HOTKEY,
};
use windows_sys::core::w;

const ID: i32 = 37;
type Press = ([u8; 2], Box<dyn Fn([u32; 2])>);

thread_local! {
    static PRESS: RefCell<Option<Press>> = const { RefCell::new(None) };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyError {
    pub code: u32,
    pub conflict: bool,
}

/// Windows registration and its preflight use the same binding and native errors.
pub trait HotkeyRegistrar {
    type Lease;

    fn register(&self, target: (u32, [u8; 2]), press: impl Fn([u32; 2]) + 'static) -> Result<Self::Lease, HotkeyError>;
    fn probe(&self, binding: [u8; 2]) -> Result<(), HotkeyError>;
}

#[derive(Default)]
pub struct WindowsRegistrar;

impl HotkeyRegistrar for WindowsRegistrar {
    type Lease = CallHotkey;

    fn register(&self, (worker, binding): (u32, [u8; 2]), press: impl Fn([u32; 2]) + 'static) -> Result<Self::Lease, HotkeyError> {
        CallHotkey::listen(worker, binding, press)
    }

    fn probe(&self, binding: [u8; 2]) -> Result<(), HotkeyError> {
        CallHotkey::probe(binding)
    }
}

impl HotkeyError {
    #[must_use]
    pub const fn is_conflict(self) -> bool {
        self.conflict && self.code == ERROR_HOTKEY_ALREADY_REGISTERED
    }

    fn last(registering: bool) -> Self {
        // SAFETY: retrieves this thread's last Win32 error.
        let code = unsafe { GetLastError() };
        Self { code, conflict: registering && code == ERROR_HOTKEY_ALREADY_REGISTERED }
    }
}

unsafe extern "system" fn dispatch(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    if msg == WM_HOTKEY && wp == ID as usize {
        PRESS.with(|press| {
            if let Ok(slot) = press.try_borrow()
                && let Some((binding, f)) = slot.as_ref()
            {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(press::confirm(*binding))));
            }
        });
        return 0;
    }
    if msg == press::HELD_PRESS {
        return press::mask(wp);
    }
    // SAFETY: pass the subclass callback's arguments on unchanged.
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}

fn register(hwnd: HWND, [mask, key]: [u8; 2]) -> Result<(), HotkeyError> {
    // SAFETY: clears this thread's last error before the native operation.
    unsafe { SetLastError(0) };
    // SAFETY: a window of this thread, or null for the thread itself.
    if unsafe { RegisterHotKey(hwnd, ID, u32::from(mask) | MOD_NOREPEAT, u32::from(key)) } == 0 {
        return Err(HotkeyError::last(true));
    }
    Ok(())
}

fn title(worker: u32, [mask, key]: [u8; 2]) -> Vec<u16> {
    format!("PortOS.Wifedive.Hotkey.{worker}.{mask}.{key}\0").encode_utf16().collect()
}

/// Thread-bound. Dropping this unregisters the shortcut and removes its marker.
pub struct CallHotkey {
    hwnd: HWND,
    _watch: press::Watch,
}

impl CallHotkey {
    /// Register on the current message loop and return the native result.
    pub fn listen(worker: u32, binding: [u8; 2], press: impl Fn([u32; 2]) + 'static) -> Result<Self, HotkeyError> {
        if PRESS.with(|p| p.borrow().is_some()) {
            return Err(HotkeyError { code: 0, conflict: false }); // internal registration state, no native error
        }
        let watch = press::Watch::start()?;
        // SAFETY: system class and live UTF-16 title, no creation parameters or visible surface.
        let hwnd = unsafe {
            CreateWindowExW(0, w!("STATIC"), ptr::null(), 0, 0, 0, 0, 0, HWND_MESSAGE, ptr::null_mut(), ptr::null_mut(), ptr::null())
        };
        if hwnd.is_null() {
            return Err(HotkeyError::last(false));
        }
        let result = Self::bind(hwnd, binding, worker);
        if let Err(error) = result {
            // SAFETY: owned message window; registration failed and we won't keep it.
            unsafe { DestroyWindow(hwnd) };
            return Err(error);
        }
        PRESS.with(|p| *p.borrow_mut() = Some((binding, Box::new(press))));
        Ok(Self { hwnd, _watch: watch })
    }

    fn bind(hwnd: HWND, binding: [u8; 2], worker: u32) -> Result<(), HotkeyError> {
        // SAFETY: clears this thread's last error in case subclassing does not set one.
        unsafe { SetLastError(0) };
        // SAFETY: this thread owns hwnd and the callback lives for the program.
        if unsafe { SetWindowSubclass(hwnd, Some(dispatch), 1, 0) } == 0 {
            return Err(HotkeyError::last(false));
        }
        register(hwnd, binding)?;
        // SAFETY: the window belongs to this thread and the title is a live UTF-16 string.
        if unsafe { SetWindowTextW(hwnd, title(worker, binding).as_ptr()) } == 0 {
            let error = HotkeyError::last(false);
            // SAFETY: this thread just registered this pair and will destroy the window.
            unsafe { UnregisterHotKey(hwnd, ID) };
            return Err(error);
        }
        Ok(())
    }

    /// Whether the avatar for this worker currently owns this registration.
    #[must_use]
    pub fn present(worker: u32, binding: [u8; 2]) -> bool {
        !Self::find(worker, binding).is_null()
    }

    /// The keys that belong to this press and have never come up since it.
    #[must_use]
    pub fn held_press(worker: u32, binding: [u8; 2], [avatar, id]: [u32; 2]) -> [u8; PRESS_KEYS] {
        let hwnd = Self::find(worker, binding);
        if hwnd.is_null() {
            return [0; PRESS_KEYS];
        }
        let mut owner = 0;
        // SAFETY: user32 validates the window, and the output pointer is live.
        unsafe { GetWindowThreadProcessId(hwnd, &raw mut owner) };
        if owner != avatar || owner == 0 {
            return [0; PRESS_KEYS];
        }
        press::query(hwnd, id).keys(binding)
    }

    fn find(worker: u32, binding: [u8; 2]) -> HWND {
        // SAFETY: search message-only windows by two live nul-terminated strings.
        unsafe { FindWindowExW(HWND_MESSAGE, ptr::null_mut(), w!("STATIC"), title(worker, binding).as_ptr()) }
    }

    /// Probe the requested shortcut and release a successful registration immediately.
    pub fn probe(binding: [u8; 2]) -> Result<(), HotkeyError> {
        register(ptr::null_mut(), binding)?;
        // SAFETY: release the registration just made on this thread.
        if unsafe { UnregisterHotKey(ptr::null_mut(), ID) } == 0 { Err(HotkeyError::last(false)) } else { Ok(()) }
    }
}

impl Drop for CallHotkey {
    fn drop(&mut self) {
        PRESS.with(|p| *p.borrow_mut() = None);
        // SAFETY: this thread registered this pair and unregisters it once.
        unsafe { UnregisterHotKey(self.hwnd, ID) };
        // SAFETY: owned message window, destroyed once on its creating thread.
        unsafe { DestroyWindow(self.hwnd) };
    }
}
