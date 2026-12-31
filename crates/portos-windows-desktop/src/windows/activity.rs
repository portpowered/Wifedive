//! The person's own keyboard and mouse, through low-level hooks on a thread
//! of their own, told apart from injected input (ours or any other
//! program's), which Windows marks. No policy: it reports each event.
//!
//! Pointer motion counts only once the pointer is [`DEAD_ZONE_PX`] from
//! where it last went quiet (an injected move, or the last physical event
//! that counted), so a resting hand does not count. Keys, buttons and the
//! wheel always count.

use std::cell::RefCell;
use std::io;
use std::sync::mpsc::sync_channel;
use std::thread::JoinHandle;

use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLKHF_LOWER_IL_INJECTED, LLMHF_INJECTED,
    LLMHF_LOWER_IL_INJECTED, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WM_MOUSEMOVE, WM_QUIT, WM_USER,
};

use super::{last_error, ptr};

/// How far, in pixels, the pointer must move before physical motion counts.
pub const DEAD_ZONE_PX: i32 = 8;

struct Watch {
    /// Where the pointer last went quiet.
    anchor: Option<(i32, i32)>,
    on: Box<dyn FnMut()>,
}

thread_local! {
    /// The hook thread's watch: a hook procedure takes no context.
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

/// Watches until dropped. The hooks end with their thread, which drop joins.
pub struct ActivityMonitor {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl ActivityMonitor {
    /// Starts watching; `on` hears each physical input, on the monitor's
    /// thread. Keep it short: the person's input waits for it.
    ///
    /// # Errors
    /// Windows refused the hooks.
    pub fn start(on: impl FnMut() + Send + 'static) -> io::Result<Self> {
        let (tx, rx) = sync_channel(1);
        let thread = std::thread::Builder::new().name("portos-activity".into()).spawn(move || {
            WATCH.with_borrow_mut(|w| *w = Some(Watch { anchor: None, on: Box::new(on) }));
            // Declared after `WATCH` is set and dropped before the thread ends.
            let hooks = install();
            let failed = hooks.is_err();
            // SAFETY: no arguments.
            let id = unsafe { GetCurrentThreadId() };
            let _ = tx.send(hooks.as_ref().map(|_| id).map_err(|e| io::Error::new(e.kind(), e.to_string())));
            if !failed {
                pump();
            }
        })?;
        match rx.recv().map_err(io::Error::other)? {
            Ok(thread_id) => Ok(Self { thread_id, thread: Some(thread) }),
            Err(e) => {
                let _ = thread.join();
                Err(e)
            }
        }
    }
}

impl Drop for ActivityMonitor {
    fn drop(&mut self) {
        // SAFETY: takes a thread ID and plain values; the thread has a message queue (`install`) and
        // cannot have ended, since only this message ends it.
        unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Hook(HHOOK);

impl Drop for Hook {
    fn drop(&mut self) {
        // SAFETY: the handle came from `SetWindowsHookExW` and is released once.
        unsafe { UnhookWindowsHookEx(self.0) };
    }
}

fn install() -> io::Result<[Hook; 2]> {
    let mut msg = MSG::default();
    // Gives this thread its message queue, so that drop's quit cannot come too early.
    // SAFETY: `msg` is a valid place for a message.
    unsafe { PeekMessageW(&raw mut msg, ptr::null_mut(), WM_USER, WM_USER, PM_NOREMOVE) };
    // SAFETY: a pseudo-handle, always valid.
    let this = unsafe { GetCurrentThread() };
    // The person's input waits for the hooks: they must never be late. Best effort.
    // SAFETY: `this` is this thread.
    unsafe { SetThreadPriority(this, THREAD_PRIORITY_TIME_CRITICAL) };
    // SAFETY: a null name is this program's module.
    let module = unsafe { GetModuleHandleW(ptr::null()) };
    // SAFETY: `on_mouse` has the hook procedure's signature and lives as long as the program.
    let mouse = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), module, 0) };
    if mouse.is_null() {
        return Err(last_error());
    }
    let mouse = Hook(mouse);
    // SAFETY: as above.
    let keyboard = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), module, 0) };
    if keyboard.is_null() {
        return Err(last_error());
    }
    Ok([mouse, Hook(keyboard)])
}

/// Windows calls low-level hooks while their thread waits for a message.
fn pump() {
    let mut msg = MSG::default();
    // SAFETY: `msg` is a valid place for a message; 0 is a quit, -1 an error.
    while unsafe { GetMessageW(&raw mut msg, ptr::null_mut(), 0, 0) } > 0 {}
}

fn physical(at: Option<(i32, i32)>) {
    WATCH.with_borrow_mut(|w| {
        if let Some(w) = w {
            w.anchor = at.or(w.anchor);
            (w.on)();
        }
    });
}

unsafe extern "system" fn on_mouse(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION.cast_signed() {
        // SAFETY: for HC_ACTION `data` points to this struct for the call's length.
        let e = unsafe { &*(data as *const MSLLHOOKSTRUCT) };
        let at = (e.pt.x, e.pt.y);
        if e.flags & (LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED) != 0 {
            WATCH.with_borrow_mut(|w| {
                if let Some(w) = w {
                    w.anchor = Some(at);
                }
            });
        } else if message != WM_MOUSEMOVE as usize || moved(at) {
            physical(Some(at));
        }
    }
    // SAFETY: passes on what Windows gave; the first argument is ignored.
    unsafe { CallNextHookEx(ptr::null_mut(), code, message, data) }
}

unsafe extern "system" fn on_key(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION.cast_signed() {
        // SAFETY: for HC_ACTION `data` points to this struct for the call's length.
        let e = unsafe { &*(data as *const KBDLLHOOKSTRUCT) };
        if e.flags & (LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED) == 0 {
            physical(None);
        }
    }
    // SAFETY: passes on what Windows gave; the first argument is ignored.
    unsafe { CallNextHookEx(ptr::null_mut(), code, message, data) }
}

/// Whether the pointer left the dead zone. The first motion only sets it.
fn moved(at: (i32, i32)) -> bool {
    WATCH.with_borrow_mut(|w| {
        let Some(w) = w else { return false };
        far(*w.anchor.get_or_insert(at), at)
    })
}

fn far(a: (i32, i32), b: (i32, i32)) -> bool {
    let (dx, dy) = (i64::from(a.0) - i64::from(b.0), i64::from(a.1) - i64::from(b.1));
    dx * dx + dy * dy >= i64::from(DEAD_ZONE_PX) * i64::from(DEAD_ZONE_PX)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_dead_zone_is_a_radius() {
        assert!(!far((100, 100), (105, 105)));
        assert!(far((100, 100), (108, 100)));
        assert!(far((100, 100), (94, 94)));
    }

    /// Installs and removes the hooks; it sends no input.
    #[test]
    fn a_monitor_starts_and_stops() {
        let Ok(monitor) = ActivityMonitor::start(|| {}) else { return }; // no interactive session
        drop(monitor);
    }
}
