//! The Win32 calls of the display grant and of the session watch (wire Task 19), the only module of
//! this crate with `unsafe`; every block says why it is sound.
//!
//! - [`window_at`] and [`foreground`]: the window a pointer step or a key step would reach, as the
//!   computer-use engine's grant wants it (root owner, process, elevation, monitor).
//! - [`displays`]: the monitors by device name (`\\.\DISPLAY1`), the ids the grant binds to.
//! - [`parent_process`]: the process that started this worker (the daemon), whose windows the
//!   grant keeps off limits with the worker's own.
//! - [`client_area_animation`]: whether the desktop animates, which a label's writing-in follows.
//! - [`replace_file`]: the store's atomic replace of its file (plan W14), written through to the disk.
//! - [`LoopWaker`]: the loop's wait between ticks, which a ring sender can end early.
//! - [`TimeCritical`]: a thread that must keep a deadline (the loop) joins an MMCSS task, or runs at
//!   the highest normal priority, and opts out of power throttling (`EcoQoS`); the media lane's
//!   thread, which waits on the encoder, runs above normal priority and opts out the same way.
//! - [`NoticeThread`]: a message-only window registered for session notifications
//!   (`WTSRegisterSessionNotification`: lock, logoff, disconnect) and for sleep and resume
//!   (`RegisterSuspendResumeNotification`: a message-only window gets no broadcast, so no
//!   `WM_POWERBROADCAST` without it), and a timer that reports whether the input desktop is still the
//!   user's (a UAC prompt or the sign-in screen is not).
//!
//! Policy is not here: these only report what they see (`edge::grant` and `edge::desktop` decide).

use std::cell::RefCell;
use std::ffi::c_void;
use std::io;
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use portos_computer_use::grant::{DisplayInfo, Elevation, ScreenPoint, ScreenRect, WindowId, WindowInfo};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_OBJECT_0, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONULL, MONITORINFO, MONITORINFOEXW, MonitorFromWindow,
};
use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Power::{HPOWERNOTIFY, RegisterSuspendResumeNotification, UnregisterSuspendResumeNotification};
use windows_sys::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};
use windows_sys::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW,
    CreateWaitableTimerExW, GetCurrentProcess, GetCurrentThread, GetCurrentThreadId, INFINITE, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION, SetEvent, SetThreadInformation, SetThreadPriority, SetWaitableTimer,
    THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE,
    THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL, TIMER_ALL_ACCESS, ThreadPowerThrottling,
    WaitForMultipleObjects, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DestroyWindow, DispatchMessageW, GA_ROOTOWNER, GetAncestor,
    GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HWND_MESSAGE, KillTimer, MSG, PM_NOREMOVE, PeekMessageW,
    PostThreadMessageW, RegisterClassW, SetTimer, WM_POWERBROADCAST, WM_QUIT, WM_TIMER, WM_USER, WM_WTSSESSION_CHANGE, WNDCLASSW,
    WindowFromPoint,
};

const MONITORINFOF_PRIMARY: u32 = 1;
/// The unit of a waitable timer's due time (`SetWaitableTimer`): 100 ns.
const TIMER_UNIT_NS: u64 = 100;
/// The shortest timer Windows runs (`USER_TIMER_MINIMUM`, `WinUser.h`), in ms.
const USER_TIMER_MINIMUM: u32 = 10;

/// The top-level window under `p`, if any.
#[must_use]
pub fn window_at(p: ScreenPoint) -> Option<WindowInfo> {
    // SAFETY: no pointers; a point off every window returns null, checked in `info`.
    let hwnd = unsafe { WindowFromPoint(POINT { x: p.x, y: p.y }) };
    info(hwnd)
}

/// The foreground window, which receives keys, if any.
#[must_use]
pub fn foreground() -> Option<WindowInfo> {
    // SAFETY: no arguments; null when no window is in the foreground, checked in `info`.
    info(unsafe { GetForegroundWindow() })
}

/// What the grant reads about `hwnd`: its root owner (an owned popup, menu or dialog counts as its
/// owner's window), that window's process, the process's elevation and the monitor it is on.
fn info(hwnd: HWND) -> Option<WindowInfo> {
    if hwnd.is_null() {
        return None;
    }
    // SAFETY: no pointers; an `hwnd` that went away meanwhile returns null, handled below.
    let root = unsafe { GetAncestor(hwnd, GA_ROOTOWNER) };
    let root = if root.is_null() { hwnd } else { root };
    let mut pid = 0u32;
    // SAFETY: `pid` is a live u32 written only for this call.
    unsafe { GetWindowThreadProcessId(root, &raw mut pid) };
    let app_id = portos_windows_desktop::process_exe(pid)
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| format!("process {pid}"));
    Some(WindowInfo {
        window_id: WindowId(u64::try_from(root.addr()).unwrap_or(0)),
        process_id: pid,
        app_id,
        elevation: elevation(pid),
        monitor: monitor_of(root),
    })
}

/// A cheap foreground sample for the session watch.
pub fn foreground_id() -> Option<WindowId> {
    // SAFETY: no arguments. A null result means there is no foreground window.
    let hwnd = unsafe { GetForegroundWindow() };
    (!hwnd.is_null()).then(|| WindowId(u64::try_from(hwnd.addr()).unwrap_or_default()))
}

pub fn window_info(id: WindowId) -> Option<WindowInfo> {
    info(usize::try_from(id.0).ok()? as HWND)
}

/// The desktop crate already enumerates visible, uncloaked windows via `EnumWindows`.
pub fn windows() -> Option<Vec<crate::edge::spotlight::Candidate>> {
    let windows = portos_windows_desktop::top_level_windows().ok()?;
    Some(
        windows
            .into_iter()
            .filter_map(|window| {
                let info = info(window.handle.0 as HWND)?;
                Some(crate::edge::spotlight::Candidate { info, title: window.title })
            })
            .collect(),
    )
}

/// Windows' "Show animations in Windows" (`SPI_GETCLIENTAREAANIMATION`); on when it cannot be read.
pub fn client_area_animation() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW};
    let mut on: i32 = 1;
    // SAFETY: the action writes one BOOL through the pointer, which points at a live `i32`.
    let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut on).cast(), 0) };
    ok == 0 || on != 0
}

pub fn allow_foreground(activator: u32) -> bool {
    // SAFETY: user32 validates the PID and the caller's existing foreground rights.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(activator) != 0 }
}

pub fn minimized(window: &WindowInfo) -> bool {
    let Ok(address) = usize::try_from(window.window_id.0) else { return false };
    // SAFETY: user32 checks the handle, including if the window just closed.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(address as HWND) != 0 }
}

pub fn restore(window: &WindowInfo) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_RESTORE, ShowWindowAsync};
    let Ok(address) = usize::try_from(window.window_id.0) else { return false };
    // SAFETY: user32 validates the handle. Success only means the request was posted.
    unsafe { ShowWindowAsync(address as HWND, SW_RESTORE) != 0 }
}

/// Request foreground activation without the desktop helper's synthetic mouse nudge.
pub fn focus(window: &WindowInfo) -> bool {
    let Ok(address) = usize::try_from(window.window_id.0) else { return false };
    // SAFETY: user32 validates the handle. Windows may deny foreground activation.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(address as HWND) != 0 }
}

/// Check the actual foreground handle, not the root owner of a different popup.
pub fn in_front(window: &WindowInfo) -> bool {
    // SAFETY: no arguments. Null indicates a foreground transition.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() || usize::try_from(window.window_id.0) != Ok(hwnd.addr()) {
        return false;
    }
    let mut pid = 0;
    // SAFETY: user32 validates the handle and writes only to this live u32.
    let thread = unsafe { GetWindowThreadProcessId(hwnd, &raw mut pid) };
    thread != 0 && pid == window.process_id
}

/// Whether `process`'s token is elevated; `None` if it cannot be read.
fn elevated(process: HANDLE) -> Option<bool> {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: `process` is a process handle the caller keeps open; `token` is a live place.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) } == 0 {
        return None;
    }
    let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let size = u32::try_from(size_of::<TOKEN_ELEVATION>()).unwrap_or(0);
    let mut len = 0u32;
    // SAFETY: `token` was just opened with TOKEN_QUERY; `e` is a live TOKEN_ELEVATION of `size`
    // bytes and `len` a live u32, both written only for this call.
    let ok = unsafe { GetTokenInformation(token, TokenElevation, (&raw mut e).cast::<c_void>(), size, &raw mut len) } != 0;
    // SAFETY: `token` is open and closed once, here.
    unsafe { CloseHandle(token) };
    ok.then_some(e.TokenIsElevated != 0)
}

/// Whether input to `pid` would be dropped by UIPI: it runs elevated and this process does not.
/// A process that cannot be opened or read is `Unknown`, which the grant treats as elevated.
fn elevation(pid: u32) -> Elevation {
    static OURS: OnceLock<Option<bool>> = OnceLock::new();
    // SAFETY: the pseudo handle of this process; it needs no closing.
    let ours = *OURS.get_or_init(|| elevated(unsafe { GetCurrentProcess() }));
    // SAFETY: no pointers; a failure returns null, checked below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return Elevation::Unknown;
    }
    let theirs = elevated(process);
    // SAFETY: `process` was just opened and is closed once, here.
    unsafe { CloseHandle(process) };
    match (theirs, ours) {
        (Some(false), _) | (Some(true), Some(true)) => Elevation::No,
        (Some(true), _) => Elevation::Yes,
        (None, _) => Elevation::Unknown,
    }
}

/// The id of the process that started this one, from one snapshot of the system's processes.
#[must_use]
pub fn parent_process() -> Option<u32> {
    let me = std::process::id();
    // SAFETY: no pointers; a failure returns INVALID_HANDLE_VALUE, checked below.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot.is_null() || snapshot as isize == -1 {
        return None;
    }
    let mut entry = PROCESSENTRY32W { dwSize: u32::try_from(size_of::<PROCESSENTRY32W>()).ok()?, ..PROCESSENTRY32W::default() };
    let mut found = None;
    // SAFETY: `snapshot` is open; `entry` is a writable PROCESSENTRY32W whose dwSize says so.
    let mut more = unsafe { Process32FirstW(snapshot, &raw mut entry) } != 0;
    while more && found.is_none() {
        if entry.th32ProcessID == me {
            found = Some(entry.th32ParentProcessID);
        }
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot, &raw mut entry) } != 0;
    }
    // SAFETY: the snapshot was opened above and is closed once, here.
    unsafe { CloseHandle(snapshot) };
    found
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
    pub fn enter(task: crate::priority::Task) -> Self {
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

/// The device name, bounds and primary flag of `monitor`.
fn monitor_info(monitor: HMONITOR) -> Option<DisplayInfo> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = u32::try_from(size_of::<MONITORINFOEXW>()).ok()?;
    // SAFETY: `info` is a live MONITORINFOEXW with its size set, which tells the call it may write
    // the device name after the MONITORINFO it starts with.
    if unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast::<MONITORINFO>()) } == 0 {
        return None;
    }
    let name = info.szDevice.iter().position(|&c| c == 0).map_or(&info.szDevice[..], |n| &info.szDevice[..n]);
    let r = info.monitorInfo.rcMonitor;
    Some(DisplayInfo {
        id: String::from_utf16_lossy(name),
        primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        bounds: ScreenRect {
            x: r.left,
            y: r.top,
            width: u32::try_from(r.right - r.left).unwrap_or(0),
            height: u32::try_from(r.bottom - r.top).unwrap_or(0),
        },
    })
}

/// The device name of the monitor `hwnd` is mostly on.
fn monitor_of(hwnd: HWND) -> Option<String> {
    // SAFETY: no pointers; a window on no monitor returns null, checked below.
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) };
    if monitor.is_null() { None } else { monitor_info(monitor).map(|d| d.id) }
}

unsafe extern "system" fn collect(monitor: HMONITOR, _dc: HDC, _rect: *mut RECT, data: LPARAM) -> i32 {
    // SAFETY: `data` is the address of the `Vec` that `displays` passed and keeps alive for the
    // whole (synchronous) enumeration, and nothing else touches it meanwhile.
    let list = unsafe { &mut *(data as *mut Vec<HMONITOR>) };
    list.push(monitor);
    1
}

/// Whether the OS holds virtual key `vk` down now (`GetAsyncKeyState`): the live release test
/// reads shift with it.
#[cfg(feature = "test-util")]
pub fn key_down(vk: u8) -> bool {
    // SAFETY: takes a virtual-key code by value; the high bit is "down now".
    let state = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(i32::from(vk)) };
    state < 0
}

/// Every monitor, in physical virtual-desktop pixels (the process is per-monitor DPI aware).
#[must_use]
pub fn displays() -> Vec<DisplayInfo> {
    let mut monitors: Vec<HMONITOR> = Vec::new();
    // SAFETY: a null DC and clip enumerate every monitor; the callback only runs during this call
    // and receives the address of `monitors`, which outlives it.
    unsafe { EnumDisplayMonitors(ptr::null_mut(), ptr::null(), Some(collect), (&raw mut monitors) as LPARAM) };
    monitors.into_iter().filter_map(monitor_info).collect()
}

/// What the notice thread reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsNotice {
    /// A `WM_WTSSESSION_CHANGE` code (`WTS_SESSION_LOCK` is 7, ...).
    Session(u32),
    /// A `WM_POWERBROADCAST` code (`PBT_APMSUSPEND` is 4, ...). The machine may sleep as soon as
    /// the callback returns, or about 2 s after the notice if it does not.
    Power(u32),
    /// The timer: whether the input desktop is someone else's now (a UAC prompt, the sign-in or
    /// lock screen).
    Tick { secure: bool },
}

type Callback = Box<dyn FnMut(OsNotice) + Send>;

thread_local! {
    /// The notice thread's callback, called from its window procedure and its message loop.
    static CALLBACK: RefCell<Option<Callback>> = const { RefCell::new(None) };
}

/// Calls the callback with `n`. A panic in it is caught here: it must not unwind through the
/// window procedure (a foreign frame). The panic hook has already run (released, stopped); the
/// callback is dropped so nothing more is heard, and the session's stop ends the call.
fn notify(n: OsNotice) {
    CALLBACK.with_borrow_mut(|c| {
        let Some(f) = c else { return };
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(n))).is_err() {
            *c = None;
        }
    });
}

/// The notice a window message carries, if any.
fn notice_of(msg: u32, wparam: WPARAM) -> Option<OsNotice> {
    let code = u32::try_from(wparam).unwrap_or(0);
    match msg {
        WM_WTSSESSION_CHANGE => Some(OsNotice::Session(code)),
        WM_POWERBROADCAST => Some(OsNotice::Power(code)),
        _ => None,
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if let Some(n) = notice_of(msg, wparam) {
        notify(n);
        // TRUE: `WM_POWERBROADCAST` grants the request; `WM_WTSSESSION_CHANGE` ignores the value.
        return 1;
    }
    // SAFETY: the arguments this procedure was called with, passed on unchanged.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// The session notice thread. Dropping it ends and joins the thread.
pub struct NoticeThread {
    thread_id: u32,
    join: Option<JoinHandle<()>>,
}

impl NoticeThread {
    /// Starts the thread `name`: `on` hears each session change and, every `poll`, whether the
    /// input desktop is someone else's.
    ///
    /// # Errors
    /// The thread, its window or the registration could not be made.
    pub fn spawn(name: &str, poll: Duration, on: Callback) -> io::Result<Self> {
        let (tx, rx) = sync_channel(1);
        let join = thread::Builder::new().name(name.into()).spawn(move || run(on, poll, &tx))?;
        match rx.recv() {
            Ok(Ok(thread_id)) => Ok(Self { thread_id, join: Some(join) }),
            Ok(Err(e)) => {
                let _ = join.join();
                Err(e)
            }
            Err(_) => {
                let _ = join.join();
                Err(io::Error::other("the session notice thread ended before it was ready"))
            }
        }
    }
}

impl Drop for NoticeThread {
    fn drop(&mut self) {
        // SAFETY: no pointers; the thread made its queue before it reported its id.
        unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) };
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The thread: a message-only window registered for this session's notifications, a timer, and the
/// message loop until `WM_QUIT`.
fn run(on: Callback, poll: Duration, ready: &SyncSender<io::Result<u32>>) {
    let mut msg = MSG::default();
    // SAFETY: `msg` is a live MSG; peeking makes this thread's message queue, so a `WM_QUIT` posted
    // once the id is reported is never lost.
    unsafe { PeekMessageW(&raw mut msg, ptr::null_mut(), WM_USER, WM_USER, PM_NOREMOVE) };
    // SAFETY: no arguments.
    let thread_id = unsafe { GetCurrentThreadId() };
    let hwnd = match session_window() {
        Ok(hwnd) => hwnd,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let every = u32::try_from(poll.as_millis()).unwrap_or(u32::MAX).max(USER_TIMER_MINIMUM);
    // SAFETY: a thread timer (no window, no procedure): `WM_TIMER` arrives in this loop.
    let timer = unsafe { SetTimer(ptr::null_mut(), 0, every, None) };
    if timer == 0 {
        // Without the poll a secure desktop or a lost display would go unseen: no watch at all.
        let e = io::Error::last_os_error();
        close_window(hwnd);
        let _ = ready.send(Err(e));
        return;
    }
    let power = sleep_notices(hwnd);
    CALLBACK.set(Some(on));
    let _ = ready.send(Ok(thread_id));
    pump(&mut msg);
    CALLBACK.set(None);
    // SAFETY: the timer and the sleep registration are this thread's, each undone once.
    unsafe {
        if power != 0 {
            UnregisterSuspendResumeNotification(power);
        }
        KillTimer(ptr::null_mut(), timer);
    }
    close_window(hwnd);
}

/// This thread's message-only window, registered for the session's notifications.
fn session_window() -> io::Result<HWND> {
    let class = wide("PortOsSkydiveSessionNotices");
    // SAFETY: a null name is this executable's module, which needs no release.
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance, lpszClassName: class.as_ptr(), ..WNDCLASSW::default() };
    // SAFETY: `wc` and the class name it points to live through the call. A class already
    // registered by an earlier session fails here and is used as it is.
    unsafe { RegisterClassW(&raw const wc) };
    // SAFETY: the class is registered with this module; HWND_MESSAGE makes a message-only window
    // owned by this thread; the other pointers are null.
    let hwnd =
        unsafe { CreateWindowExW(0, class.as_ptr(), ptr::null(), 0, 0, 0, 0, 0, HWND_MESSAGE, ptr::null_mut(), instance, ptr::null()) };
    if hwnd.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `hwnd` is this thread's live window.
    if unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) } == 0 {
        let e = io::Error::last_os_error();
        // SAFETY: `hwnd` is this thread's window, destroyed once.
        unsafe { DestroyWindow(hwnd) };
        return Err(e);
    }
    Ok(hwnd)
}

/// Undoes [`session_window`]: the registration, then the window.
fn close_window(hwnd: HWND) {
    // SAFETY: the registration and the window are this thread's, each undone once.
    unsafe {
        WTSUnRegisterSessionNotification(hwnd);
        DestroyWindow(hwnd);
    }
}

/// Registers `hwnd` for sleep and resume; 0 if Windows refused, which is not fatal: the lock watch
/// still runs, and a call the sleep cuts ends on ICE liveness.
fn sleep_notices(hwnd: HWND) -> HPOWERNOTIFY {
    // SAFETY: `hwnd` is this thread's live window; a failure returns 0, checked below.
    let power: HPOWERNOTIFY = unsafe { RegisterSuspendResumeNotification(hwnd, DEVICE_NOTIFY_WINDOW_HANDLE) };
    if power == 0 {
        tracing::warn!("skydive: sleep notifications are unavailable ({}); a sleep ends the call later", io::Error::last_os_error());
    }
    power
}

/// The message loop until `WM_QUIT`: the timer's ticks, and every other message to its window.
fn pump(msg: &mut MSG) {
    loop {
        // SAFETY: `msg` is a live MSG written only for this call. 0 is WM_QUIT, -1 an error.
        let got = unsafe { GetMessageW(msg, ptr::null_mut(), 0, 0) };
        if got == 0 || got == -1 {
            break;
        }
        if msg.message == WM_TIMER && msg.hwnd.is_null() {
            notify(OsNotice::Tick { secure: !portos_windows_desktop::input_desktop_available() });
        } else {
            // SAFETY: `msg` was just filled by GetMessageW.
            unsafe { DispatchMessageW(msg) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The window procedure's seam: a sleep or resume reaches the callback as its code, a session
    /// change as its own; anything else goes to `DefWindowProcW`.
    #[test]
    fn power_and_session_messages_carry_their_codes() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND, WM_DISPLAYCHANGE};
        assert_eq!((PBT_APMSUSPEND, PBT_APMRESUMEAUTOMATIC), (4, 18));
        assert_eq!(notice_of(WM_POWERBROADCAST, 4), Some(OsNotice::Power(PBT_APMSUSPEND)));
        assert_eq!(notice_of(WM_POWERBROADCAST, 18), Some(OsNotice::Power(PBT_APMRESUMEAUTOMATIC)));
        assert_eq!(notice_of(WM_WTSSESSION_CHANGE, 7), Some(OsNotice::Session(7)));
        assert_eq!(notice_of(WM_DISPLAYCHANGE, 0), None);
    }
}
