//! The HWND's owner only pumps messages and destroys the window. It never renders or uploads ink.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use windows_sys::Win32::Foundation::{HWND, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
    TranslateMessage, WM_QUIT,
};

pub(super) struct Owner {
    close: Arc<Close>,
    thread: Option<JoinHandle<()>>,
}

impl Owner {
    pub(super) fn spawn(create: impl FnOnce() -> io::Result<HWND> + Send + 'static) -> io::Result<(Self, usize)> {
        let close = Arc::new(Close::new()?);
        let thread_close = close.clone();
        let (ready, started) = sync_channel(1);
        let thread = thread::Builder::new().name("skydive-overlay-window".into()).spawn(move || match create() {
            Ok(hwnd) => {
                if ready.try_send(Ok(hwnd.expose_provenance())).is_ok() {
                    pump(&thread_close.event);
                }
                thread_close.closing.store(true, Ordering::Release);
                // SAFETY: this thread created the window and still owns it.
                let destroyed = unsafe { DestroyWindow(hwnd) } != 0;
                *thread_close.destroyed.lock().unwrap_or_else(PoisonError::into_inner) = Some(destroyed);
                thread_close.changed.notify_all();
            }
            Err(error) => {
                let _ = ready.try_send(Err(error));
            }
        })?;
        let owner = Self { close, thread: Some(thread) };
        let hwnd = started.recv().map_err(|_| io::ErrorKind::BrokenPipe)??;
        Ok((owner, hwnd))
    }

    pub(super) fn teardown(&self) -> Arc<dyn Fn(Instant) -> bool + Send + Sync> {
        let close = self.close.clone();
        Arc::new(move |deadline| close.destroy(deadline))
    }

    pub(super) fn check_open(&self) -> io::Result<()> {
        if self.close.closing.load(Ordering::Acquire) { Err(io::ErrorKind::BrokenPipe.into()) } else { Ok(()) }
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.close.request();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Close {
    event: OwnedHandle,
    closing: AtomicBool,
    destroyed: Mutex<Option<bool>>,
    changed: Condvar,
}

impl Close {
    fn new() -> io::Result<Self> {
        // SAFETY: default security, a manual reset event initially clear, and no name.
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateEventW returned a fresh event handle that this instance owns.
        let event = unsafe { OwnedHandle::from_raw_handle(event) };
        Ok(Self { event, closing: AtomicBool::new(false), destroyed: Mutex::new(None), changed: Condvar::new() })
    }

    fn request(&self) {
        self.closing.store(true, Ordering::Release);
        // SAFETY: the event handle stays alive as long as the owner or a teardown handle holds it.
        unsafe { SetEvent(self.event.as_raw_handle()) };
    }

    fn destroy(&self, deadline: Instant) -> bool {
        self.request();
        let destroyed = self.destroyed.lock().unwrap_or_else(PoisonError::into_inner);
        let (destroyed, _) = self
            .changed
            .wait_timeout_while(destroyed, deadline.saturating_duration_since(Instant::now()), |result| result.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        *destroyed == Some(true)
    }
}

fn pump(event: &OwnedHandle) {
    let handle = event.as_raw_handle();
    let mut message = MSG::default();
    loop {
        // SAFETY: the array contains one live event. Its signal takes priority over queued messages.
        let ready = unsafe { MsgWaitForMultipleObjectsEx(1, &raw const handle, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        if ready != WAIT_OBJECT_0 + 1 {
            return;
        }
        // SAFETY: message is writable storage and a null HWND selects this thread's own queue.
        if unsafe { PeekMessageW(&raw mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            if message.message == WM_QUIT {
                return;
            }
            // SAFETY: PeekMessageW initialized this message.
            unsafe { TranslateMessage(&raw const message) };
            // SAFETY: PeekMessageW returned a message for this thread.
            unsafe { DispatchMessageW(&raw const message) };
        }
    }
}
