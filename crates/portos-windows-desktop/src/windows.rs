//! The Win32 calls behind the crate's API. Each `unsafe` block makes one
//! call or one pointer access and says why it is sound.
//!
//! Window handles are plain numbers here ([`WindowHandle`]). That is sound:
//! user32 validates every `HWND` it is given, so a handle whose window has
//! closed (or a number that never was one) makes a call fail, not misbehave.
//! GDI objects and process handles, which are not validated that way, are
//! owned by guards that release them exactly once.

use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDC, GetDIBits, GetMonitorInfoW, HBITMAP, HDC, HGDIOBJ, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO,
    MonitorFromPoint, MonitorFromWindow, ReleaseDC, SRCCOPY, SelectObject,
};
use windows_sys::Win32::Storage::FileSystem::SearchPathW;
use windows_sys::Win32::Storage::Xps::PrintWindow;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::System::StationsAndDesktops::{CloseDesktop, DESKTOP_READOBJECTS, OpenInputDesktop};
use windows_sys::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardLayout, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, MapVirtualKeyW, SendInput, VkKeyScanExW,
};
use windows_sys::Win32::UI::Shell::{
    ASSOCF, ASSOCF_IS_PROTOCOL, ASSOCF_OPEN_BYEXENAME, ASSOCSTR, ASSOCSTR_EXECUTABLE, ASSOCSTR_FRIENDLYAPPNAME, AssocQueryStringW,
    ShellExecuteW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumChildWindows, EnumWindows, GA_ROOT, GWL_EXSTYLE, GetAncestor, GetForegroundWindow, GetSystemMetrics,
    GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
    PW_RENDERFULLCONTENT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SMTO_ABORTIFHUNG, SW_RESTORE,
    SW_SHOWNORMAL, SendMessageTimeoutW, SetForegroundWindow, ShowWindow, WHEEL_DELTA, WM_NULL, WS_EX_TOOLWINDOW, WindowFromPoint,
};

use crate::keys::Key;

/// A top-level window, by its `HWND`'s value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowHandle(pub isize);

impl WindowHandle {
    fn hwnd(self) -> HWND {
        self.0 as HWND
    }
}

/// A rectangle in physical screen pixels (virtual-desktop coordinates).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
}

impl ScreenRect {
    fn from_rect(r: RECT) -> Option<Self> {
        let width = u32::try_from(r.right.checked_sub(r.left)?).ok().filter(|w| *w > 0)?;
        let height = u32::try_from(r.bottom.checked_sub(r.top)?).ok().filter(|h| *h > 0)?;
        Some(Self { left: r.left, top: r.top, width, height })
    }
}

/// A visible top-level window and the process behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopWindow {
    pub handle: WindowHandle,
    pub pid: u32,
    pub title: String,
    /// The process's executable, when this user may query it (an elevated
    /// process's is still readable; a protected one's may not be). For a
    /// store app's frame, hosted by `ApplicationFrameHost.exe`, it is the
    /// app's own executable when its content window is attached.
    pub exe: Option<PathBuf>,
    /// The visible frame, without the invisible resize borders.
    pub rect: ScreenRect,
    pub minimized: bool,
}

/// An image, row-major, three bytes (R, G, B) per pixel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

/// A mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

fn last_error() -> io::Error {
    io::Error::last_os_error()
}

/// Makes this process per-monitor DPI aware, so window rectangles, captures
/// and input coordinates are all in physical pixels. Call it once, before
/// anything else here; it is false if the awareness was already set.
pub fn make_dpi_aware() -> bool {
    // SAFETY: takes a predefined context value; no pointers.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) != 0 }
}

/// Every visible, titled top-level window that is not cloaked (on another
/// virtual desktop, or a suspended store app) and not a tool window, in
/// z-order from the front.
pub fn top_level_windows() -> io::Result<Vec<TopWindow>> {
    let mut handles: Vec<isize> = Vec::new();
    // SAFETY: `collect` only pushes onto the Vec that `lparam` points at,
    // which outlives the call and is not otherwise touched meanwhile;
    // EnumWindows calls it synchronously on this thread.
    if unsafe { EnumWindows(Some(collect), (&raw mut handles) as LPARAM) } == 0 {
        return Err(last_error());
    }
    Ok(handles.into_iter().filter_map(|h| window_info(WindowHandle(h))).collect())
}

/// `EnumWindows`' callback: adds each handle to the `Vec<isize>` at `lparam`.
unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> windows_sys::core::BOOL {
    let handles = lparam as *mut Vec<isize>;
    // SAFETY: `top_level_windows` passes a pointer to a live Vec that only
    // this callback uses while EnumWindows runs.
    unsafe { (*handles).push(hwnd as isize) };
    1
}

/// The window behind `handle`, if it still exists and is one that
/// [`top_level_windows`] would list.
#[must_use]
pub fn window_info(handle: WindowHandle) -> Option<TopWindow> {
    let hwnd = handle.hwnd();
    // SAFETY: user32 validates the handle (module docs).
    if unsafe { IsWindow(hwnd) } == 0 {
        return None;
    }
    // SAFETY: as above.
    if unsafe { IsWindowVisible(hwnd) } == 0 || is_cloaked(hwnd) {
        return None;
    }
    // SAFETY: as above; GWL_EXSTYLE is a valid index for every window.
    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    if ex_style.cast_unsigned() & WS_EX_TOOLWINDOW as usize != 0 {
        return None;
    }
    let title = window_title(hwnd);
    if title.trim().is_empty() {
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: as above; `pid` is a valid place.
    unsafe { GetWindowThreadProcessId(hwnd, &raw mut pid) };
    let rect = frame_rect(hwnd)?;
    // SAFETY: as above.
    let minimized = unsafe { IsIconic(hwnd) } != 0;
    let exe = process_exe(pid).map(|exe| if is_frame_host(&exe) { hosted_app(hwnd, pid).unwrap_or(exe) } else { exe });
    Some(TopWindow { handle, pid, title, exe, rect, minimized })
}

fn is_frame_host(exe: &std::path::Path) -> bool {
    exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case("ApplicationFrameHost.exe"))
}

/// The executable of the store app a frame-host window shows: the process of
/// its first child window that belongs to another process.
fn hosted_app(hwnd: HWND, host: u32) -> Option<PathBuf> {
    let mut children: Vec<isize> = Vec::new();
    // SAFETY: as in `top_level_windows`: `collect` only pushes onto the Vec,
    // which outlives the synchronous call.
    unsafe { EnumChildWindows(hwnd, Some(collect), (&raw mut children) as LPARAM) };
    children.into_iter().find_map(|child| {
        let mut pid = 0u32;
        // SAFETY: user32 validates the handle; `pid` is a valid place.
        unsafe { GetWindowThreadProcessId(child as HWND, &raw mut pid) };
        (pid != 0 && pid != host).then(|| process_exe(pid)).flatten()
    })
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: `cloaked` is writable for the 4 bytes DWMWA_CLOAKED writes.
    let hr = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as u32, (&raw mut cloaked).cast::<c_void>(), 4) };
    hr == 0 && cloaked != 0
}

fn window_title(hwnd: HWND) -> String {
    // SAFETY: user32 validates the handle.
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    let Ok(len) = usize::try_from(len) else { return String::new() };
    if len == 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len + 1];
    let cap = i32::try_from(buf.len()).unwrap_or(i32::MAX);
    // SAFETY: `buf` is writable for `cap` units, which the call respects
    // (it writes at most cap - 1 characters and a NUL).
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), cap) };
    let n = usize::try_from(n).unwrap_or(0).min(len);
    String::from_utf16_lossy(&buf[..n])
}

/// The window's visible frame: DWM's extended frame bounds, which leave out
/// the invisible resize borders, or the window rectangle without DWM.
fn frame_rect(hwnd: HWND) -> Option<ScreenRect> {
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let size = u32::try_from(size_of::<RECT>()).ok()?;
    // SAFETY: `r` is writable for `size` bytes, which the call respects.
    let hr = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS as u32, (&raw mut r).cast::<c_void>(), size) };
    if hr == 0
        && let Some(rect) = ScreenRect::from_rect(r)
    {
        return Some(rect);
    }
    window_rect(hwnd)
}

fn window_rect(hwnd: HWND) -> Option<ScreenRect> {
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: user32 validates the handle; `r` is a valid place.
    if unsafe { GetWindowRect(hwnd, &raw mut r) } == 0 {
        return None;
    }
    ScreenRect::from_rect(r)
}

/// The executable of process `pid`, if this user may query it.
#[must_use]
pub fn process_exe(pid: u32) -> Option<PathBuf> {
    // SAFETY: no pointers; a failure returns null, checked below.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: OpenProcess succeeded, so `raw` is an open handle nothing else
    // owns or closes.
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut buf = vec![0u16; 32_768];
    let mut len = u32::try_from(buf.len()).ok()?;
    // SAFETY: `buf` is writable for `len` units; `len` is a valid place and
    // receives the length written (without the NUL).
    if unsafe { QueryFullProcessImageNameW(process.as_raw_handle(), PROCESS_NAME_WIN32, buf.as_mut_ptr(), &raw mut len) } == 0 {
        return None;
    }
    buf.truncate(usize::try_from(len).ok()?);
    Some(PathBuf::from(String::from_utf16_lossy(&buf)))
}

/// The processes started by `root`, by its children, and so on: their
/// ids, from one snapshot of the system's processes. A process whose parent
/// ended before it may be missed; one whose id was reused may be included,
/// which a caller that only reads memory can live with.
#[must_use]
pub fn descendants(root: u32) -> Vec<u32> {
    // SAFETY: no pointers; a failure returns INVALID_HANDLE_VALUE, checked below.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw.is_null() || raw as isize == -1 {
        return Vec::new();
    }
    // SAFETY: the snapshot succeeded, so `raw` is an open handle nothing
    // else owns or closes.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut parents = Vec::new();
    let mut entry = PROCESSENTRY32W { dwSize: u32::try_from(size_of::<PROCESSENTRY32W>()).unwrap_or(0), ..Default::default() };
    // SAFETY: `entry` is a writable PROCESSENTRY32W whose dwSize says so.
    let mut more = unsafe { Process32FirstW(snapshot.as_raw_handle(), &raw mut entry) } != 0;
    while more {
        parents.push((entry.th32ProcessID, entry.th32ParentProcessID));
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot.as_raw_handle(), &raw mut entry) } != 0;
    }
    let mut found = vec![root];
    let mut i = 0;
    while i < found.len() {
        let parent = found[i];
        for &(pid, ppid) in &parents {
            if ppid == parent && pid != parent && !found.contains(&pid) {
                found.push(pid);
            }
        }
        i += 1;
    }
    found.remove(0);
    found
}

/// The memory process `pid` has committed for itself (its private bytes:
/// what Task Manager calls the commit size), if this user may query it.
#[must_use]
pub fn private_bytes(pid: u32) -> Option<u64> {
    // SAFETY: no pointers; a failure returns null, checked below.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: OpenProcess succeeded, so `raw` is an open handle nothing else
    // owns or closes.
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    let size = u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS_EX>()).ok()?;
    let mut counters = PROCESS_MEMORY_COUNTERS_EX { cb: size, ..Default::default() };
    // SAFETY: `counters` is a writable PROCESS_MEMORY_COUNTERS_EX of `size`
    // bytes, which starts with a PROCESS_MEMORY_COUNTERS, as the call allows.
    let ok = unsafe { GetProcessMemoryInfo(process.as_raw_handle(), (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(), size) };
    (ok != 0).then_some(counters.PrivateUsage as u64)
}

/// The foreground window's top-level ancestor, if there is one.
#[must_use]
pub fn foreground() -> Option<WindowHandle> {
    // SAFETY: no arguments.
    let hwnd = unsafe { GetForegroundWindow() };
    root(hwnd)
}

/// The top-level window at a screen point, if any.
#[must_use]
pub fn root_at(x: i32, y: i32) -> Option<WindowHandle> {
    // SAFETY: takes a point by value.
    let hwnd = unsafe { WindowFromPoint(POINT { x, y }) };
    root(hwnd)
}

fn root(hwnd: HWND) -> Option<WindowHandle> {
    if hwnd.is_null() {
        return None;
    }
    // SAFETY: user32 validates the handle.
    let top = unsafe { GetAncestor(hwnd, GA_ROOT) };
    (!top.is_null()).then_some(WindowHandle(top as isize))
}

/// Restores `handle` if it is minimized and asks Windows to bring it to the
/// front. True when it is the foreground window afterwards; Windows may
/// refuse (focus-stealing prevention), which the caller must check.
pub fn focus(handle: WindowHandle) -> io::Result<bool> {
    let hwnd = handle.hwnd();
    // SAFETY: user32 validates the handle.
    if unsafe { IsWindow(hwnd) } == 0 {
        return Err(io::Error::new(io::ErrorKind::NotFound, "the window has closed"));
    }
    if foreground() == Some(handle) {
        return Ok(true);
    }
    // SAFETY: as above.
    if unsafe { IsIconic(hwnd) } != 0 {
        // SAFETY: as above. The return value is the previous visibility, not
        // an error.
        unsafe { ShowWindow(hwnd, SW_RESTORE) };
    }
    // Windows lets the process that sent the last input event set the
    // foreground window. A one-pixel move and back is such an event (a
    // zero-length move is dropped) and leaves the pointer where it was.
    send(&[mouse(1, 0, MOUSEEVENTF_MOVE, 0), mouse(-1, 0, MOUSEEVENTF_MOVE, 0)])?;
    // SAFETY: as above. Failure is reported through the check below.
    unsafe { SetForegroundWindow(hwnd) };
    if foreground() == Some(handle) {
        return Ok(true);
    }
    // Otherwise share the foreground window's input state for a moment:
    // Windows then treats this thread as the one the user is using.
    attached_to_foreground(|| {
        // SAFETY: user32 validates the handle; failures show in the check.
        unsafe { BringWindowToTop(hwnd) };
        // SAFETY: as above.
        unsafe { SetForegroundWindow(hwnd) };
    });
    Ok(foreground() == Some(handle))
}

/// Runs `f` with this thread's input attached to the foreground window's
/// thread, and detaches afterwards.
fn attached_to_foreground(f: impl FnOnce()) {
    // SAFETY: no arguments.
    let front = unsafe { GetForegroundWindow() };
    let mut pid = 0u32;
    // SAFETY: user32 validates the handle (null yields 0); `pid` is a valid place.
    let theirs = unsafe { GetWindowThreadProcessId(front, &raw mut pid) };
    // SAFETY: no arguments.
    let ours = unsafe { GetCurrentThreadId() };
    // SAFETY: takes thread IDs; fails harmlessly for a gone or same thread.
    let attached = theirs != 0 && theirs != ours && unsafe { AttachThreadInput(ours, theirs, 1) } != 0;
    f();
    if attached {
        // SAFETY: undoes the attachment made above.
        unsafe { AttachThreadInput(ours, theirs, 0) };
    }
}

/// The bounds of the virtual screen (every monitor).
#[must_use]
pub fn virtual_screen() -> ScreenRect {
    // SAFETY: each takes a metric index; no pointers.
    let left = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    // SAFETY: as above.
    let top = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    // SAFETY: as above.
    let width = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) };
    // SAFETY: as above.
    let height = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) };
    ScreenRect { left, top, width: u32::try_from(width).unwrap_or(0), height: u32::try_from(height).unwrap_or(0) }
}

/// The work area of the monitor that shows `(x, y)`: the monitor without
/// the taskbar and other bars docked to its edges, in physical screen
/// pixels. `None` when no monitor shows that point.
#[must_use]
pub fn work_area_at(x: i32, y: i32) -> Option<ScreenRect> {
    // SAFETY: takes a point by value; no pointers.
    let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
    if monitor.is_null() {
        return None;
    }
    let empty = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let mut info =
        MONITORINFO { cbSize: u32::try_from(std::mem::size_of::<MONITORINFO>()).ok()?, rcMonitor: empty, rcWork: empty, dwFlags: 0 };
    // SAFETY: `monitor` came from `MonitorFromPoint` just now; `info` is a
    // live MONITORINFO with its size set, written only for this call.
    if unsafe { GetMonitorInfoW(monitor, &raw mut info) } == 0 {
        return None;
    }
    ScreenRect::from_rect(info.rcWork)
}

/// Whether the input desktop is the user's (false while the session is
/// locked, at the sign-in screen or a UAC prompt, or disconnected).
#[must_use]
pub fn input_desktop_available() -> bool {
    // SAFETY: no pointers; a failure returns null.
    let desk = unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS) };
    if desk.is_null() {
        return false;
    }
    // SAFETY: `desk` was just opened and is closed once, here.
    unsafe { CloseDesktop(desk) };
    true
}

/// Opens `program` the way the Run dialog would (`notepad.exe`, or a name
/// registered under App Paths). The caller decides what may be launched.
pub fn launch(program: &str) -> io::Result<()> {
    let file: Vec<u16> = program.encode_utf16().chain([0]).collect();
    let verb: Vec<u16> = "open".encode_utf16().chain([0]).collect();
    // SAFETY: both strings are NUL-terminated and outlive the call; the
    // optional parameters are null.
    let result = unsafe { ShellExecuteW(ptr::null_mut(), verb.as_ptr(), file.as_ptr(), ptr::null(), ptr::null(), SW_SHOWNORMAL) };
    // ShellExecute reports success as a value above 32.
    if result as isize > 32 { Ok(()) } else { Err(io::Error::new(io::ErrorKind::NotFound, format!("Windows could not open {program}"))) }
}

/// `text` as a NUL-terminated UTF-16 string.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// One `AssocQueryStringW` answer, or `None` when Windows has none.
fn assoc_query(flags: ASSOCF, what: ASSOCSTR, assoc: &str, extra: Option<&str>) -> Option<String> {
    let assoc = wide(assoc);
    let extra = extra.map(wide);
    let extra_ptr = extra.as_ref().map_or(ptr::null(), Vec::as_ptr);
    let mut buf = vec![0u16; 1024];
    let mut len = u32::try_from(buf.len()).ok()?;
    // SAFETY: the strings are NUL-terminated and outlive the call; `buf` is
    // writable for `len` units, and `len` receives the length written
    // (with the NUL). The HRESULT is checked before `buf` is read.
    let hr = unsafe { AssocQueryStringW(flags, what, assoc.as_ptr(), extra_ptr, buf.as_mut_ptr(), &raw mut len) };
    if hr != 0 {
        return None;
    }
    buf.truncate(usize::try_from(len).ok()?.saturating_sub(1));
    let text = String::from_utf16_lossy(&buf);
    (!text.trim().is_empty()).then_some(text)
}

/// The program's App Paths entry (per user, then per machine), which is
/// how the Run dialog and `ShellExecute` find `chrome.exe`.
fn app_path(program: &str) -> Option<PathBuf> {
    let key = wide(&format!(r"Software\Microsoft\Windows\CurrentVersion\App Paths\{program}"));
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let mut buf = vec![0u16; 1024];
        let mut bytes = u32::try_from(buf.len() * 2).ok()?;
        // SAFETY: `key` is NUL-terminated; a null value name reads the
        // key's default value; `buf` is writable for `bytes` bytes, and
        // `bytes` receives the size written. The type is not wanted.
        let status = unsafe {
            RegGetValueW(
                root,
                key.as_ptr(),
                ptr::null(),
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
                ptr::null_mut(),
                buf.as_mut_ptr().cast::<c_void>(),
                &raw mut bytes,
            )
        };
        if status != 0 {
            continue;
        }
        buf.truncate((usize::try_from(bytes).ok()? / 2).saturating_sub(1));
        let text = String::from_utf16_lossy(&buf);
        let path = PathBuf::from(text.trim().trim_matches('"'));
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

/// Where Windows finds `program` (a bare name such as `chrome.exe`) when
/// it is opened the way the Run dialog opens it: its App Paths entry, its
/// `HKCR\Applications` registration, else the search path. `None` when it
/// is not installed. It starts nothing.
#[must_use]
pub fn find_program(program: &str) -> Option<PathBuf> {
    if let Some(path) = app_path(program) {
        return Some(path);
    }
    if let Some(path) = assoc_query(ASSOCF_OPEN_BYEXENAME, ASSOCSTR_EXECUTABLE, program, Some("open")) {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let name = wide(program);
    let mut buf = vec![0u16; 1024];
    let len = u32::try_from(buf.len()).ok()?;
    // SAFETY: `name` is NUL-terminated; `buf` is writable for `len` units;
    // the path and extension are null (the default search path, no
    // extension added) and the file-part pointer is not wanted.
    let n = unsafe { SearchPathW(ptr::null(), name.as_ptr(), ptr::null(), len, buf.as_mut_ptr(), ptr::null_mut()) };
    let n = usize::try_from(n).ok()?;
    if n == 0 || n >= buf.len() {
        return None;
    }
    buf.truncate(n);
    Some(PathBuf::from(String::from_utf16_lossy(&buf)))
}

/// The name Windows shows for the program at `path` (`Google Chrome` for
/// `chrome.exe`), from its registration or version resource.
#[must_use]
pub fn program_name(path: &Path) -> Option<String> {
    let path = path.to_str()?;
    assoc_query(ASSOCF_OPEN_BYEXENAME, ASSOCSTR_FRIENDLYAPPNAME, path, Some("open"))
}

/// The program that opens `https` links for this user.
#[must_use]
pub fn default_browser() -> Option<PathBuf> {
    assoc_query(ASSOCF_IS_PROTOCOL, ASSOCSTR_EXECUTABLE, "https", Some("open")).map(PathBuf::from)
}

/// Opens `url` with `program` (a bare name such as `chrome.exe`), or with
/// the default browser when `program` is `None`. The caller has checked
/// that `url` is an `http`/`https` address with no spaces or quotes; it is
/// passed quoted, as the program's only argument.
pub fn open_url(program: Option<&str>, url: &str) -> io::Result<()> {
    let verb = wide("open");
    let (file, params) = match program {
        Some(p) => (wide(p), Some(wide(&format!("\"{url}\"")))),
        None => (wide(url), None),
    };
    let params_ptr = params.as_ref().map_or(ptr::null(), Vec::as_ptr);
    // SAFETY: every string is NUL-terminated and outlives the call; the
    // window and directory are null.
    let result = unsafe { ShellExecuteW(ptr::null_mut(), verb.as_ptr(), file.as_ptr(), params_ptr, ptr::null(), SW_SHOWNORMAL) };
    // ShellExecute reports success as a value above 32.
    if result as isize > 32 {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Windows could not open {url} with {}", program.unwrap_or("the default browser")),
        ))
    }
}

// --- Capture ---------------------------------------------------------------

/// A device context from `GetDC(NULL)`, released on drop.
struct ScreenDc(HDC);

impl ScreenDc {
    fn get() -> io::Result<Self> {
        // SAFETY: a null window asks for the whole screen's DC.
        let dc = unsafe { GetDC(ptr::null_mut()) };
        if dc.is_null() { Err(io::Error::other("no screen device context")) } else { Ok(Self(dc)) }
    }
}

impl Drop for ScreenDc {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from GetDC(NULL) and is released once.
        unsafe { ReleaseDC(ptr::null_mut(), self.0) };
    }
}

/// A memory DC with a bitmap selected into it; both are released on drop.
struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    width: i32,
    height: i32,
}

impl Canvas {
    fn new(screen: &ScreenDc, width: u32, height: u32) -> io::Result<Self> {
        let w = i32::try_from(width).map_err(io::Error::other)?;
        let h = i32::try_from(height).map_err(io::Error::other)?;
        // SAFETY: `screen.0` is a live DC.
        let dc = unsafe { CreateCompatibleDC(screen.0) };
        if dc.is_null() {
            return Err(io::Error::other("could not create a memory device context"));
        }
        // SAFETY: as above.
        let bitmap = unsafe { CreateCompatibleBitmap(screen.0, w, h) };
        if bitmap.is_null() {
            // SAFETY: `dc` was just created and is deleted once, here.
            unsafe { DeleteDC(dc) };
            return Err(io::Error::other("could not create a bitmap (out of memory?)"));
        }
        // SAFETY: both are live; the previous object is restored on drop.
        let previous = unsafe { SelectObject(dc, bitmap) };
        Ok(Self { dc, bitmap, previous, width: w, height: h })
    }

    /// The bitmap's pixels as RGB. Deselects the bitmap first, as `GetDIBits`
    /// requires.
    fn pixels(mut self) -> io::Result<Pixels> {
        self.deselect();
        let width = u32::try_from(self.width).map_err(io::Error::other)?;
        let height = u32::try_from(self.height).map_err(io::Error::other)?;
        let mut bgra = vec![0u8; width as usize * height as usize * 4];
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).map_err(io::Error::other)?,
                biWidth: self.width,
                // Negative: rows top-down.
                biHeight: -self.height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: `bgra` holds width × height 32-bit pixels, exactly what
        // the header asks for; the bitmap is not selected into any DC.
        let rows = unsafe { GetDIBits(self.dc, self.bitmap, 0, height, bgra.as_mut_ptr().cast::<c_void>(), &raw mut info, DIB_RGB_COLORS) };
        if rows != self.height {
            return Err(io::Error::other("could not read the captured pixels"));
        }
        let rgb = bgra.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0]]).collect();
        Ok(Pixels { width, height, rgb })
    }

    fn deselect(&mut self) {
        if !self.previous.is_null() {
            // SAFETY: restores the object the DC had before `new` selected
            // the bitmap; both are live.
            unsafe { SelectObject(self.dc, self.previous) };
            self.previous = ptr::null_mut();
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        self.deselect();
        // SAFETY: created in `new`, no longer selected, deleted once.
        unsafe { DeleteObject(self.bitmap) };
        // SAFETY: created in `new`, deleted once.
        unsafe { DeleteDC(self.dc) };
    }
}

/// Captures a window as it would look in front, even if it is covered,
/// cropped to its visible frame. Returns the frame, in screen pixels, and
/// its image.
///
/// A window that is in full view is copied from the screen, which is
/// exactly what the user sees. Only a covered or off-screen one is rendered
/// with `PrintWindow`, which some programs (`WinUI` ones, such as the Windows 11
/// Notepad) answer with an out-of-date picture.
///
/// A window that is not aware of its monitor's DPI (Windows scales it up on
/// screen) renders at its own, smaller scale: its image is then smaller
/// than the frame, and each image pixel stands for a block of screen
/// pixels. Callers map image coordinates to the frame proportionally.
pub fn capture_window(handle: WindowHandle) -> io::Result<(ScreenRect, Pixels)> {
    let hwnd = handle.hwnd();
    let whole = window_rect(hwnd).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "the window has closed or has no size"))?;
    let frame = frame_rect(hwnd).unwrap_or(whole);
    if in_full_view(handle, frame) {
        return Ok((frame, capture_area(frame)?));
    }
    let screen = ScreenDc::get()?;
    let canvas = Canvas::new(&screen, whole.width, whole.height)?;
    // SAFETY: user32 validates the handle; `canvas.dc` is a live memory DC
    // with a bitmap of the window's size selected.
    if unsafe { PrintWindow(hwnd, canvas.dc, PW_RENDERFULLCONTENT) } == 0 {
        return Err(io::Error::other("Windows could not render the window"));
    }
    let pixels = canvas.pixels()?;
    let part = rendered(whole, frame, window_dpi(hwnd), monitor_dpi(hwnd));
    Ok((frame, crop(&pixels, whole, part)))
}

/// Whether `frame` lies on the screen and every point of a grid across it
/// shows `handle`: then the screen shows the window and nothing else there.
/// A grid can miss a small window on top that falls between its points;
/// 17 × 17 points leave gaps of about 6% of each side.
fn in_full_view(handle: WindowHandle, frame: ScreenRect) -> bool {
    const STEPS: i64 = 16;
    let screen = virtual_screen();
    let inside = frame.left >= screen.left
        && frame.top >= screen.top
        && i64::from(frame.left) + i64::from(frame.width) <= i64::from(screen.left) + i64::from(screen.width)
        && i64::from(frame.top) + i64::from(frame.height) <= i64::from(screen.top) + i64::from(screen.height);
    // SAFETY: user32 validates the handle.
    if !inside || unsafe { IsIconic(handle.hwnd()) } != 0 {
        return false;
    }
    let at = |origin: i32, extent: u32, i: i64| {
        let span = i64::from(extent.saturating_sub(1));
        i32::try_from(i64::from(origin) + span * i / STEPS).unwrap_or(origin)
    };
    (0..=STEPS).all(|i| (0..=STEPS).all(|j| root_at(at(frame.left, frame.width, i), at(frame.top, frame.height, j)) == Some(handle)))
}

/// Where `frame` is in the image `PrintWindow` rendered of `whole`: the
/// same place, unless the window's DPI differs from its monitor's, in which
/// case the window rendered at its own scale into the image's top-left.
fn rendered(whole: ScreenRect, frame: ScreenRect, window_dpi: u32, monitor_dpi: u32) -> ScreenRect {
    if window_dpi == 0 || monitor_dpi == 0 || window_dpi == monitor_dpi {
        return frame;
    }
    let scale = |v: i64| v * i64::from(window_dpi) / i64::from(monitor_dpi);
    let size = |v: u32| u32::try_from(scale(i64::from(v))).unwrap_or(0).max(1);
    let offset = |v: i32, origin: i32| origin.saturating_add(i32::try_from(scale(i64::from(v) - i64::from(origin))).unwrap_or(0));
    ScreenRect {
        left: offset(frame.left, whole.left),
        top: offset(frame.top, whole.top),
        width: size(frame.width),
        height: size(frame.height),
    }
}

/// The DPI the window renders at (96 for a DPI-unaware window).
fn window_dpi(hwnd: HWND) -> u32 {
    // SAFETY: user32 validates the handle; 0 on failure.
    unsafe { GetDpiForWindow(hwnd) }
}

/// The effective DPI of the monitor the window is mostly on.
fn monitor_dpi(hwnd: HWND) -> u32 {
    // SAFETY: user32 validates the handle; NEAREST always yields a monitor.
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let (mut x, mut y) = (0u32, 0u32);
    // SAFETY: `x` and `y` are valid places; the monitor handle is from the
    // call above.
    let hr = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut x, &raw mut y) };
    if hr == 0 { x } else { 0 }
}

/// Captures the whole virtual screen as it is shown.
pub fn capture_screen() -> io::Result<(ScreenRect, Pixels)> {
    let area = virtual_screen();
    Ok((area, capture_area(area)?))
}

/// Copies part of the screen as it is shown.
fn capture_area(area: ScreenRect) -> io::Result<Pixels> {
    let screen = ScreenDc::get()?;
    let canvas = Canvas::new(&screen, area.width, area.height)?;
    // SAFETY: both DCs are live; the destination bitmap is the area's size.
    let ok = unsafe { BitBlt(canvas.dc, 0, 0, canvas.width, canvas.height, screen.0, area.left, area.top, SRCCOPY | CAPTUREBLT) };
    if ok == 0 {
        return Err(last_error());
    }
    canvas.pixels()
}

/// The part of `pixels` (which covers `whole`) inside `part`.
fn crop(pixels: &Pixels, whole: ScreenRect, part: ScreenRect) -> Pixels {
    let x0 = u32::try_from(part.left - whole.left).unwrap_or(0).min(pixels.width);
    let y0 = u32::try_from(part.top - whole.top).unwrap_or(0).min(pixels.height);
    let width = part.width.min(pixels.width - x0);
    let height = part.height.min(pixels.height - y0);
    if (x0, y0, width, height) == (0, 0, pixels.width, pixels.height) {
        return pixels.clone();
    }
    let stride = pixels.width as usize * 3;
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    for y in y0..y0 + height {
        let start = y as usize * stride + x0 as usize * 3;
        rgb.extend_from_slice(&pixels.rgb[start..start + width as usize * 3]);
    }
    Pixels { width, height, rgb }
}

// --- Input -----------------------------------------------------------------

fn mouse(dx: i32, dy: i32, flags: MOUSE_EVENT_FLAGS, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn keyboard(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn send(inputs: &[INPUT]) -> io::Result<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    let count = u32::try_from(inputs.len()).map_err(io::Error::other)?;
    let size = i32::try_from(size_of::<INPUT>()).map_err(io::Error::other)?;
    // SAFETY: `inputs` holds `count` initialised INPUTs of `size` bytes.
    let sent = unsafe { SendInput(count, inputs.as_ptr(), size) };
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
fn move_input(x: i32, y: i32) -> INPUT {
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

fn button_flags(button: Button) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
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

/// Moves to a screen point and clicks `count` times, as one batch so no
/// other input interleaves.
pub fn click(x: i32, y: i32, button: Button, count: u32) -> io::Result<()> {
    let (down, up) = button_flags(button);
    let mut inputs = vec![move_input(x, y)];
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

/// Releases a button where the pointer is.
pub fn release(button: Button) -> io::Result<()> {
    send(&[mouse(0, 0, button_flags(button).1, 0)])
}

/// Moves to a screen point and scrolls by lines: `dy` positive scrolls down,
/// `dx` positive scrolls right.
pub fn wheel(x: i32, y: i32, dx: i32, dy: i32) -> io::Result<()> {
    let notches = |lines: i32| lines.saturating_mul(WHEEL_DELTA.cast_signed()).cast_unsigned();
    let mut inputs = vec![move_input(x, y)];
    if dy != 0 {
        // A positive wheel value scrolls up, away from the user.
        inputs.push(mouse(0, 0, MOUSEEVENTF_WHEEL, notches(dy.saturating_neg())));
    }
    if dx != 0 {
        inputs.push(mouse(0, 0, MOUSEEVENTF_HWHEEL, notches(dx)));
    }
    send(&inputs)
}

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
        std::thread::sleep(self.pace);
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
struct Stroke {
    vk: u16,
    shift: bool,
    /// Ctrl and Alt together: `AltGr` on layouts that have it.
    alt_gr: bool,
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

/// `VkKeyScanExW`'s answer as a stroke: the low byte is the key, the high
/// byte the modifiers (1 Shift, 2 Ctrl, 4 Alt).
fn stroke_for(ch: char, scan: i16, caps_lock: bool) -> Option<Stroke> {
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
    fn modifiers(self) -> Vec<(u16, bool)> {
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

fn key_down(vk: u16, extended: bool) -> INPUT {
    keyboard(vk, scan_code(vk), if extended { KEYEVENTF_EXTENDEDKEY } else { 0 })
}

fn key_up(vk: u16, extended: bool) -> INPUT {
    keyboard(vk, scan_code(vk), KEYEVENTF_KEYUP | if extended { KEYEVENTF_EXTENDEDKEY } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_is_a_descendant_and_has_private_bytes() {
        let mut child = std::process::Command::new("cmd").args(["/c", "pause"]).stdin(std::process::Stdio::piped()).spawn().unwrap();
        let found = descendants(std::process::id());
        let bytes = private_bytes(child.id());
        let _ = child.kill();
        let _ = child.wait();
        assert!(found.contains(&child.id()), "{found:?} lacks {}", child.id());
        assert!(bytes.is_some_and(|b| b > 0), "{bytes:?}");
        assert!(private_bytes(std::process::id()).is_some_and(|b| b > 0));
    }

    #[test]
    fn layout_answers_become_strokes() {
        let key = |vk, shift, alt_gr| Some(Stroke { vk, shift, alt_gr });
        assert_eq!(stroke_for('a', 0x0041, false), key(0x41, false, false));
        assert_eq!(stroke_for('A', 0x0141, false), key(0x41, true, false));
        assert_eq!(stroke_for('A', 0x0141, true), key(0x41, false, false), "Caps Lock: no Shift for upper case");
        assert_eq!(stroke_for('a', 0x0041, true), key(0x41, true, false), "Caps Lock: Shift for lower case");
        assert_eq!(stroke_for('1', 0x0031, true), key(0x31, false, false), "Caps Lock leaves digits alone");
        assert_eq!(stroke_for('\u{20ac}', 0x0645, false), key(0x45, false, true), "AltGr");
        assert_eq!(stroke_for('\u{e9}', -1, false), None);
        assert_eq!(stroke_for('x', 0x0258, false), None, "Ctrl alone is a shortcut");
        assert_eq!(stroke_for('x', 0x0458, false), None, "Alt alone is a shortcut");
    }

    #[test]
    fn crop_takes_the_inner_rectangle() {
        // 3×2 image, pixel value = index.
        let pixels = Pixels { width: 3, height: 2, rgb: (0..18).collect() };
        let whole = ScreenRect { left: 10, top: 20, width: 3, height: 2 };
        let part = ScreenRect { left: 11, top: 21, width: 2, height: 1 };
        assert_eq!(crop(&pixels, whole, part), Pixels { width: 2, height: 1, rgb: vec![12, 13, 14, 15, 16, 17] });
        assert_eq!(crop(&pixels, whole, whole), pixels);
        // A part larger than the image is clamped to it.
        let big = ScreenRect { left: 10, top: 20, width: 9, height: 9 };
        assert_eq!(crop(&pixels, whole, big), pixels);
    }

    #[test]
    fn a_dpi_scaled_window_is_found_at_its_own_scale() {
        let whole = ScreenRect { left: 100, top: 200, width: 960, height: 630 };
        let frame = ScreenRect { left: 111, top: 200, width: 938, height: 619 };
        // The same DPI (or unknown): the frame itself.
        assert_eq!(rendered(whole, frame, 144, 144), frame);
        assert_eq!(rendered(whole, frame, 0, 144), frame);
        // A 96-DPI window on a 144-DPI (150%) monitor rendered at 2/3 scale.
        assert_eq!(rendered(whole, frame, 96, 144), ScreenRect { left: 107, top: 200, width: 625, height: 412 });
    }

    #[test]
    fn the_virtual_screen_has_a_size() {
        let area = virtual_screen();
        // A session without a display (a service) has none; skip there.
        if area.width == 0 {
            return;
        }
        assert!(area.height > 0);
    }

    #[test]
    fn windows_are_listed_with_their_processes() {
        make_dpi_aware();
        let windows = top_level_windows();
        assert!(windows.is_ok(), "{windows:?}");
        for w in windows.unwrap_or_default() {
            assert_ne!(w.title.trim(), "");
            assert!(w.rect.width > 0 && w.rect.height > 0, "{w:?}");
            assert_eq!(window_info(w.handle).map(|i| i.pid), Some(w.pid));
        }
    }

    #[test]
    fn a_visible_window_can_be_captured() {
        make_dpi_aware();
        let Some(window) = top_level_windows().unwrap_or_default().into_iter().find(|w| !w.minimized) else {
            // No interactive desktop (CI service, locked session): nothing to capture.
            return;
        };
        let captured = capture_window(window.handle);
        assert!(captured.is_ok(), "{window:?}: {captured:?}");
        if let Ok((frame, pixels)) = captured {
            assert_eq!(pixels.rgb.len(), pixels.width as usize * pixels.height as usize * 3);
            assert!(pixels.width <= frame.width && pixels.height <= frame.height);
            assert!(pixels.width > 0 && pixels.height > 0);
        }
    }

    #[test]
    fn the_screen_can_be_captured() {
        make_dpi_aware();
        if !input_desktop_available() || virtual_screen().width == 0 {
            return;
        }
        let captured = capture_screen();
        assert!(captured.is_ok(), "{captured:?}");
        if let Ok((area, pixels)) = captured {
            assert_eq!((pixels.width, pixels.height), (area.width, area.height));
        }
    }
}
