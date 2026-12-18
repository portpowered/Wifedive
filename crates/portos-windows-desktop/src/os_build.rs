//! Windows' build number, for Wifedive's usage statistics (Skydive plan §9.4).

use std::ffi::c_void;
use std::ptr;

use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};

/// Windows' build number (`26100`), from `CurrentBuildNumber` under
/// `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion`; `None` when it
/// cannot be read.
#[must_use]
pub fn os_build() -> Option<u32> {
    let wide = |text: &str| text.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let key = wide(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let name = wide("CurrentBuildNumber");
    let mut buf = [0u16; 32];
    let mut bytes = u32::try_from(buf.len() * 2).ok()?;
    // SAFETY: `key` and `name` are NUL-terminated; `buf` is writable for
    // `bytes` bytes, and `bytes` receives the size written. The type is
    // not wanted.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            buf.as_mut_ptr().cast::<c_void>(),
            &raw mut bytes,
        )
    };
    if status != 0 {
        return None;
    }
    let len = (usize::try_from(bytes).ok()? / 2).saturating_sub(1).min(buf.len());
    String::from_utf16_lossy(&buf[..len]).trim().parse().ok()
}
