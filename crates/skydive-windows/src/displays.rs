//! The displays of the virtual desktop with their DPI, through `EnumDisplayMonitors`. The process
//! must be per-monitor DPI aware (`portos_windows_desktop::make_dpi_aware`), or the sizes are
//! virtualised.

use std::ptr;

use windows_sys::Win32::Foundation::{LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

use portos_skydive_media::BASE_DPI;

use portos_skydive_input::coords::DisplayRect;

const MONITORINFOF_PRIMARY: u32 = 1;

unsafe extern "system" fn collect(monitor: HMONITOR, _dc: HDC, _rect: *mut RECT, data: LPARAM) -> i32 {
    let empty = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let Ok(size) = u32::try_from(std::mem::size_of::<MONITORINFO>()) else { return 1 };
    let mut info = MONITORINFO { cbSize: size, rcMonitor: empty, rcWork: empty, dwFlags: 0 };
    // SAFETY: `monitor` was just handed to this callback; `info` is a live MONITORINFO with its
    // size set, written only for this call.
    if unsafe { GetMonitorInfoW(monitor, &raw mut info) } == 0 {
        return 1;
    }
    let (mut dpi_x, mut dpi_y) = (BASE_DPI, BASE_DPI);
    // SAFETY: `monitor` is valid for this callback; both outputs are live u32s.
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut dpi_x, &raw mut dpi_y) } != 0 {
        dpi_x = BASE_DPI;
    }
    let width = u32::try_from(info.rcMonitor.right - info.rcMonitor.left).unwrap_or(0);
    let height = u32::try_from(info.rcMonitor.bottom - info.rcMonitor.top).unwrap_or(0);
    // SAFETY: `data` is the address of the `Vec` that `displays` passed and keeps alive for the
    // whole (synchronous) enumeration, and nothing else touches it meanwhile.
    let list = unsafe { &mut *(data as *mut Vec<(bool, DisplayRect)>) };
    list.push((info.dwFlags & MONITORINFOF_PRIMARY != 0, DisplayRect::new(info.rcMonitor.left, info.rcMonitor.top, width, height, dpi_x)));
    1
}

/// Every display in physical virtual-desktop pixels, the primary first.
#[must_use]
pub fn displays() -> Vec<DisplayRect> {
    let mut list: Vec<(bool, DisplayRect)> = Vec::new();
    // SAFETY: a null DC and clip enumerate every monitor; the callback only runs during this call
    // and receives the address of `list`, which outlives it.
    unsafe { EnumDisplayMonitors(ptr::null_mut(), ptr::null(), Some(collect), (&raw mut list) as LPARAM) };
    list.sort_by_key(|(primary, _)| !*primary);
    list.into_iter().map(|(_, d)| d).collect()
}
