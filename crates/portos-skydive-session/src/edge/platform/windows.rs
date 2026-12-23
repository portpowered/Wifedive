//! The engine's Win32 calls, each `unsafe` block saying why it is sound: the loop's high-resolution
//! wait ([`LoopWaker`]), a deadline thread's scheduling ([`TimeCritical`]) and the store's atomic
//! replace ([`replace_file`]).

use std::ffi::c_void;
use std::io;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW};
use windows_sys::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW,
    CreateWaitableTimerExW, GetCurrentThread, INFINITE, SetEvent, SetThreadInformation, SetThreadPriority, SetWaitableTimer,
    THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE,
    THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL, TIMER_ALL_ACCESS, ThreadPowerThrottling,
    WaitForMultipleObjects, WaitForSingleObject,
};

/// The unit of a waitable timer's due time (`SetWaitableTimer`): 100 ns.
const TIMER_UNIT_NS: u64 = 100;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Replaces `to` with `from` in one step, and returns only once the rename is on the disk
/// (`MoveFileExW` with `MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH`): a crash leaves the old
/// file or the new one.
///
/// # Errors
/// The system's: nothing was replaced.
pub fn replace_file(from: &std::path::Path, to: &std::path::Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let wide = |p: &std::path::Path| p.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let (from, to) = (wide(from), wide(to));
    // SAFETY: both are NUL-terminated wide strings that outlive the call; a failure returns 0.
    let done = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) };
    if done == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// The loop's wait between ticks, which another thread can end early: a high-resolution waitable
/// timer for the boundary and an auto-reset event for [`Self::wake`] (core spec 3.3: an extra tick
/// as soon as a data-channel input arrives). A condition variable or `park_timeout` would not do:
/// their timeouts are whole milliseconds on Windows, so the boundary would slip.
pub struct LoopWaker {
    timer: HANDLE,
    event: HANDLE,
    /// Waits where the timer could not be armed and the wait fell back to whole milliseconds.
    fallbacks: AtomicU64,
}

// SAFETY: both are kernel object handles, usable from any thread; `wake` only signals the event and
// `wait` only arms the timer the one loop thread waits on.
unsafe impl Send for LoopWaker {}
// SAFETY: as above; `SetEvent` and the waits are thread-safe.
unsafe impl Sync for LoopWaker {}

impl LoopWaker {
    /// # Errors
    /// The system could not make the timer or the event.
    pub fn new() -> io::Result<Self> {
        // SAFETY: null attributes and name are allowed; a failure returns a null handle.
        let timer = unsafe { CreateWaitableTimerExW(ptr::null(), ptr::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS) };
        if timer.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: an unnamed auto-reset event, not signalled; a failure returns a null handle.
        let event = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
        if event.is_null() {
            let e = io::Error::last_os_error();
            // SAFETY: `timer` is the handle made above, closed once.
            unsafe { CloseHandle(timer) };
            return Err(e);
        }
        Ok(Self { timer, event, fallbacks: AtomicU64::new(0) })
    }

    /// How many waits fell back to a millisecond wait because the timer could not be armed.
    pub fn fallbacks(&self) -> u64 {
        self.fallbacks.load(Ordering::Relaxed)
    }

    /// Ends the current wait, or the next one at once if none is under way.
    pub fn wake(&self) {
        // SAFETY: `event` is open until drop.
        unsafe { SetEvent(self.event) };
    }

    /// Waits `ns` at most; true when [`Self::wake`] ended it.
    pub fn wait(&self, ns: u64) -> bool {
        // Negative: relative, in 100 ns units.
        let due = -i64::try_from(ns.div_ceil(TIMER_UNIT_NS).max(1)).unwrap_or(i64::MAX);
        // SAFETY: `timer` is open until drop, `due` outlives the call, no completion routine.
        let armed = unsafe { SetWaitableTimer(self.timer, &raw const due, 0, None, ptr::null(), 0) } != 0;
        if !armed {
            self.fallbacks.fetch_add(1, Ordering::Relaxed);
            let ms = u32::try_from(ns.div_ceil(portos_skydive_core::time::NS_PER_MS)).unwrap_or(u32::MAX);
            // SAFETY: `event` is open until drop.
            return unsafe { WaitForSingleObject(self.event, ms) } == WAIT_OBJECT_0;
        }
        let handles = [self.event, self.timer];
        // SAFETY: both handles are open until drop; the array outlives the call.
        let woke = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
        woke == WAIT_OBJECT_0
    }
}

/// The calling thread raised for a deadline, until dropped (on the same thread): it joins an MMCSS
/// task (`AvSetMmThreadCharacteristicsW`), which schedules it above normal work while it is
/// runnable, or, when that fails, runs at `THREAD_PRIORITY_HIGHEST`; and it opts out of power
/// throttling (`EcoQoS`: `ThreadPowerThrottling` with an empty state mask), so Windows does not move
/// it to an efficiency core or lower its clock as a background thread. A thread that sleeps most
/// of each period, as the loop does, cannot starve others this way. Each failure is logged once
/// per process and otherwise ignored: the thread then runs as before.
pub struct TimeCritical {
    /// The MMCSS registration, reverted on drop; null when the thread did not join a task.
    mmcss: HANDLE,
    /// The thread's priority was raised instead, and is put back on drop.
    raised: bool,
    /// The thread opted out of power throttling.
    unthrottled: bool,
}

static MMCSS_FAILED: AtomicBool = AtomicBool::new(false);
static PRIORITY_FAILED: AtomicBool = AtomicBool::new(false);
static THROTTLING_FAILED: AtomicBool = AtomicBool::new(false);

/// Logs `what` failed with the last OS error, the first time only.
fn failed_once(flag: &AtomicBool, what: &str) {
    let e = io::Error::last_os_error();
    if !flag.swap(true, Ordering::Relaxed) {
        tracing::warn!("{what} failed ({e}); the thread keeps its normal scheduling");
    }
}

impl TimeCritical {
    /// Raises the calling thread to `THREAD_PRIORITY_ABOVE_NORMAL`, without MMCSS, and opts it out
    /// of power throttling: for a thread that waits on others' work (the media lane's, on the
    /// encoder) and should wake promptly, but may run long enough at a time (a software encode)
    /// that it must not compete with the loop's MMCSS thread.
    #[must_use]
    pub fn above_normal() -> Self {
        // SAFETY: the pseudo handle of the calling thread, always valid; a failure returns 0.
        let raised = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) } != 0;
        if !raised {
            failed_once(&PRIORITY_FAILED, "raising the thread's priority");
        }
        Self { mmcss: ptr::null_mut(), raised, unthrottled: unthrottle() }
    }

    /// Raises the calling thread as `task`.
    #[must_use]
    pub fn enter(task: super::Task) -> Self {
        let name = wide(task.mmcss_name());
        let mut index = 0u32;
        // SAFETY: `name` is a NUL-terminated wide string and `index` a u32, both outliving the call;
        // a failure returns null.
        let mmcss = unsafe { AvSetMmThreadCharacteristicsW(name.as_ptr(), &raw mut index) };
        let mut raised = false;
        if mmcss.is_null() {
            failed_once(&MMCSS_FAILED, "joining the MMCSS task");
            // SAFETY: the pseudo handle of the calling thread, always valid; a failure returns 0.
            raised = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) } != 0;
            if !raised {
                failed_once(&PRIORITY_FAILED, "raising the thread's priority");
            }
        }
        Self { mmcss, raised, unthrottled: unthrottle() }
    }

    /// Whether the thread joined the MMCSS task.
    #[must_use]
    pub fn in_mmcss(&self) -> bool {
        !self.mmcss.is_null()
    }

    /// Whether the thread's priority was raised instead.
    #[must_use]
    pub const fn raised(&self) -> bool {
        self.raised
    }

    /// Whether the thread opted out of power throttling.
    #[must_use]
    pub const fn unthrottled(&self) -> bool {
        self.unthrottled
    }
}

/// Opts the calling thread out of power throttling (`EcoQoS`); whether Windows took it.
fn unthrottle() -> bool {
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    let size = u32::try_from(size_of::<THREAD_POWER_THROTTLING_STATE>()).unwrap_or(u32::MAX);
    // SAFETY: the calling thread's pseudo handle; `state` is the structure this class takes, of
    // `size` bytes, and outlives the call; a failure returns 0.
    let unthrottled =
        unsafe { SetThreadInformation(GetCurrentThread(), ThreadPowerThrottling, (&raw const state).cast::<c_void>(), size) } != 0;
    if !unthrottled {
        failed_once(&THROTTLING_FAILED, "opting the thread out of power throttling");
    }
    unthrottled
}

impl Drop for TimeCritical {
    fn drop(&mut self) {
        if !self.mmcss.is_null() {
            // SAFETY: the registration made in `enter` on this thread, reverted once.
            unsafe { AvRevertMmThreadCharacteristics(self.mmcss) };
        }
        if self.raised {
            // SAFETY: the calling thread's pseudo handle, always valid.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL) };
        }
    }
}

impl Drop for LoopWaker {
    fn drop(&mut self) {
        // SAFETY: both handles were made in `new` and are closed once, here.
        unsafe {
            CloseHandle(self.timer);
            CloseHandle(self.event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edge::platform::Task;

    #[test]
    fn a_thread_is_raised_while_it_holds_the_guard() {
        std::thread::spawn(|| {
            let critical = TimeCritical::enter(Task::Games);
            // MMCSS can be off on a server or in a container; the fallback priority always works.
            assert!(critical.in_mmcss() || critical.raised(), "joined MMCSS or raised the priority");
            drop(critical);
            // A second guard on the same thread works after the first was reverted.
            let again = TimeCritical::enter(Task::ProAudio);
            assert!(again.in_mmcss() || again.raised());
            drop(again);
            let above = TimeCritical::above_normal();
            assert!(above.raised() && !above.in_mmcss(), "above normal, not MMCSS");
        })
        .join()
        .unwrap();
    }
}
