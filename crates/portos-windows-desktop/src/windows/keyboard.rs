//! Who has the keyboard: the windows of a process, the foreground window as
//! it changes, and handing the keyboard to a window with as little force as
//! Windows allows. The agent's avatar window (wifedive) uses these to never
//! keep the keyboard.

#[path = "hotkey.rs"]
mod hotkey;
pub use hotkey::{CallHotkey, HotkeyError, HotkeyRegistrar, WindowsRegistrar};

use std::cell::RefCell;
use std::io;
use std::sync::mpsc;
use std::thread::JoinHandle;

use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_SYSTEM_FOREGROUND, EnumWindows, GetMessageW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
    MSG, OBJID_WINDOW, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetForegroundWindow, WINEVENT_OUTOFCONTEXT, WM_QUIT,
};

use super::{WindowHandle, foreground, last_error, nudge_forward, root};

/// The process that made `handle`'s window, if it still exists.
#[must_use]
pub fn window_pid(handle: WindowHandle) -> Option<u32> {
    let mut pid = 0u32;
    // SAFETY: user32 validates the handle (a gone one yields 0); `pid` is a valid place.
    let thread = unsafe { GetWindowThreadProcessId(handle.hwnd(), &raw mut pid) };
    (thread != 0).then_some(pid)
}

/// Whether `handle`'s window is minimized.
#[must_use]
pub fn is_minimized(handle: WindowHandle) -> bool {
    // SAFETY: user32 validates the handle.
    unsafe { IsIconic(handle.hwnd()) != 0 }
}

/// Whether a mouse button is down now (the physical buttons, whatever the
/// window).
#[must_use]
pub fn mouse_button_down() -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].into_iter().any(|vk| {
        // SAFETY: takes a virtual-key code by value.
        let state = unsafe { GetAsyncKeyState(i32::from(vk)) };
        state < 0
    })
}

/// The visible top-level windows of process `pid`, from the window list
/// alone: no process is opened.
#[must_use]
pub fn windows_of_process(pid: u32) -> Vec<WindowHandle> {
    let mut handles: Vec<isize> = Vec::new();
    // SAFETY: `collect` only pushes onto the Vec that `lparam` points at,
    // which outlives the call and is not otherwise touched meanwhile;
    // EnumWindows calls it synchronously on this thread. A failure leaves
    // what was collected.
    unsafe { EnumWindows(Some(super::collect), (&raw mut handles) as LPARAM) };
    handles
        .into_iter()
        .map(WindowHandle)
        // SAFETY: user32 validates the handle.
        .filter(|h| window_pid(*h) == Some(pid) && unsafe { IsWindowVisible(h.hwnd()) } != 0)
        .collect()
}

/// Gives `handle` the keyboard, with as little force as works: it asks
/// Windows first, and only if Windows refuses does it send a one-pixel
/// mouse move and share the foreground thread's input, as [`focus`] does.
/// A minimized window is not restored. True when it is the foreground
/// window afterwards. `NotFound` when the window has closed.
///
/// [`focus`]: super::focus
pub fn give_focus(handle: WindowHandle) -> io::Result<bool> {
    let hwnd = handle.hwnd();
    // SAFETY: user32 validates the handle.
    if unsafe { IsWindow(hwnd) } == 0 {
        return Err(io::Error::new(io::ErrorKind::NotFound, "the window has closed"));
    }
    if foreground() == Some(handle) {
        return Ok(true);
    }
    // SAFETY: as above. Failure is reported through the check below.
    unsafe { SetForegroundWindow(hwnd) };
    if foreground() == Some(handle) {
        return Ok(true);
    }
    nudge_forward(handle)
}

/// What a [`ForegroundWatch`] calls with each window that comes to the front.
type OnFront = Box<dyn FnMut(WindowHandle)>;

thread_local! {
    /// The function a [`ForegroundWatch`]'s thread calls for each window
    /// that comes to the front. Only that thread sets and reads it.
    static ON_FRONT: RefCell<Option<OnFront>> = const { RefCell::new(None) };
}

/// Calls a function with each window (its top-level one) that comes to the
/// front, from a thread of its own, until it is dropped.
pub struct ForegroundWatch {
    thread: u32,
    joined: Option<JoinHandle<()>>,
}

/// Starts calling `on_front` with each window that comes to the front
/// (Windows' `EVENT_SYSTEM_FOREGROUND`), the moment it does.
pub fn watch_foreground(on_front: impl FnMut(WindowHandle) + Send + 'static) -> io::Result<ForegroundWatch> {
    let (started, start) = mpsc::channel();
    let joined = std::thread::Builder::new().name("foreground-watch".into()).spawn(move || {
        ON_FRONT.with(|f| *f.borrow_mut() = Some(Box::new(on_front)));
        let mut msg = MSG::default();
        // SAFETY: `msg` is a valid place. The call makes this thread's
        // message queue, so the WM_QUIT that ends it can be posted.
        unsafe { PeekMessageW(&raw mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE) };
        // SAFETY: an out-of-context hook with a callback in this module; it
        // calls back on this thread, while this thread reads messages.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                std::ptr::null_mut(),
                Some(came_to_front),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        // SAFETY: no arguments.
        let thread = unsafe { GetCurrentThreadId() };
        let _ = started.send(if hook.is_null() { Err(last_error()) } else { Ok(thread) });
        if hook.is_null() {
            return;
        }
        // SAFETY: `msg` is a valid place; 0 (WM_QUIT) or -1 (an error) ends the loop.
        while unsafe { GetMessageW(&raw mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
            // SAFETY: `msg` is the message just read.
            unsafe { DispatchMessageW(&raw const msg) };
        }
        unhook(hook);
    })?;
    match start.recv() {
        Ok(Ok(thread)) => Ok(ForegroundWatch { thread, joined: Some(joined) }),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(io::Error::other("the foreground watch did not start")),
    }
}

fn unhook(hook: HWINEVENTHOOK) {
    // SAFETY: `hook` came from SetWinEventHook on this thread and is unhooked once.
    unsafe { UnhookWinEvent(hook) };
}

/// The hook's callback: the window that came to the front, to `ON_FRONT`.
unsafe extern "system" fn came_to_front(_: HWINEVENTHOOK, _: u32, hwnd: HWND, object: i32, _: i32, _: u32, _: u32) {
    if object != OBJID_WINDOW {
        return;
    }
    if let Some(front) = root(hwnd) {
        ON_FRONT.with(|f| {
            if let Some(on_front) = f.borrow_mut().as_mut() {
                on_front(front);
            }
        });
    }
}

impl Drop for ForegroundWatch {
    fn drop(&mut self) {
        // SAFETY: takes a thread ID; fails harmlessly for a thread that has ended.
        unsafe { PostThreadMessageW(self.thread, WM_QUIT, 0, 0) };
        if let Some(joined) = self.joined.take() {
            let _ = joined.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_with_no_window_has_none() {
        assert!(windows_of_process(0).is_empty(), "the idle process has no windows");
    }

    #[test]
    fn a_closed_window_is_not_found() {
        let gone = give_focus(WindowHandle(0)).map_err(|e| e.kind());
        assert_eq!(gone, Err(io::ErrorKind::NotFound));
        assert_eq!(window_pid(WindowHandle(0)), None);
    }

    #[test]
    fn a_watch_starts_and_stops() {
        let watch = watch_foreground(|_| {});
        assert!(watch.is_ok(), "{:?}", watch.err());
        drop(watch);
    }
}
