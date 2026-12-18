//! Layered window and its presentation buffer.

use std::cell::OnceCell;
use std::io;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, HTTRANSPARENT, HWND_TOPMOST, MA_NOACTIVATE, MA_NOACTIVATEANDEAT,
    RegisterClassW, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowDisplayAffinity, SetWindowPos,
    ULW_ALPHA, UpdateLayeredWindow, WM_CLOSE, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_NCHITTEST, WNDCLASSW, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows_sys::w;

use self::dib::{BPP, Dib};
use super::ScreenRect;

mod dib;
mod owner;

const CLASS: *const u16 = w!("PortOSSkydiveInk");
static REGISTERED: OnceLock<Result<(), i32>> = OnceLock::new();

/// A layered window with a message thread that can destroy it independently of presentation.
pub struct LayeredWindow {
    hwnd: HWND,
    owner: owner::Owner,
    dib: Option<Dib>,
}

// One owner thread per HWND. Only a button owner opts in to pointer input.
thread_local! {
    static BUTTON: OnceCell<Arc<ButtonState>> = const { OnceCell::new() };
}

#[derive(Default)]
struct ButtonState {
    target: AtomicU64,
    clicked: AtomicU64,
}

/// A separate non-activating target. The full-screen ink surface stays transparent to input.
pub struct LayeredButton {
    window: LayeredWindow,
    state: Arc<ButtonState>,
}

impl LayeredButton {
    pub fn new(rect: ScreenRect, style: u32, affinity: u32) -> io::Result<Self> {
        let state = Arc::new(ButtonState::default());
        let owner_state = state.clone();
        let (owner, hwnd) = owner::Owner::spawn(move || {
            BUTTON.with(|slot| {
                let _ = slot.set(owner_state);
            });
            create(rect, style & !WS_EX_TRANSPARENT, affinity)
        })?;
        let window = LayeredWindow { hwnd: std::ptr::with_exposed_provenance_mut(hwnd), owner, dib: None };
        Ok(Self { window, state })
    }

    pub fn show(&mut self, target: u64, rect: ScreenRect, pixels: &[u8], valid: &dyn Fn() -> bool) -> io::Result<()> {
        self.hide()?;
        self.window.update(rect, pixels, valid)?;
        if !valid() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        self.state.target.store(target, Ordering::Release);
        self.window.set_visible(true)
    }

    pub fn hide(&self) -> io::Result<()> {
        self.state.target.store(0, Ordering::Release);
        self.window.set_visible(false)
    }

    /// Puts the button, if shown, back on top of the other topmost windows (the ink window is
    /// raised each time it is presented).
    pub fn raise(&self) -> io::Result<()> {
        if self.state.target.load(Ordering::Acquire) == 0 { Ok(()) } else { self.window.set_visible(true) }
    }

    #[must_use]
    pub fn take_click(&self) -> Option<u64> {
        let id = self.state.clicked.swap(0, Ordering::AcqRel);
        (id != 0).then_some(id)
    }

    #[must_use]
    pub fn teardown(&self) -> Arc<dyn Fn(Instant) -> bool + Send + Sync> {
        self.window.teardown()
    }
}

impl LayeredWindow {
    pub fn new(rect: ScreenRect, extended_style: u32, display_affinity: u32) -> io::Result<Self> {
        let (owner, hwnd) = owner::Owner::spawn(move || create(rect, extended_style, display_affinity))?;
        Ok(Self { hwnd: std::ptr::with_exposed_provenance_mut(hwnd), owner, dib: None })
    }

    /// Request destruction on the window's native owner even if the presenter is stalled.
    #[must_use]
    pub fn teardown(&self) -> Arc<dyn Fn(Instant) -> bool + Send + Sync> {
        self.owner.teardown()
    }

    /// The HWND as a value that can be sent to the call's display grant.
    #[must_use]
    pub fn hwnd(&self) -> usize {
        self.hwnd.addr()
    }

    /// Update the position, size and per-pixel content in one operation.
    pub fn update(&mut self, rect: ScreenRect, rgba: &[u8], valid: &dyn Fn() -> bool) -> io::Result<()> {
        let (cx, cy) = dimensions(rect)?;
        if rgba.len() != Dib::byte_len(cx, cy)? {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if self.dib.as_ref().is_none_or(|d| d.size() != (cx, cy)) {
            self.dib = Some(Dib::new(cx, cy)?);
        }
        let dib = self.dib.as_mut().ok_or(io::ErrorKind::InvalidData)?;
        let (bgra, _) = dib.bytes().as_chunks_mut::<BPP>();
        let (rgba, _) = rgba.as_chunks::<BPP>();
        for (bgra, &[r, g, b, a]) in bgra.iter_mut().zip(rgba) {
            *bgra = [b, g, r, a];
        }
        let (dst, src, size) = (POINT { x: rect.left, y: rect.top }, POINT::default(), SIZE { cx, cy });
        let blend = BLENDFUNCTION {
            BlendOp: u8::try_from(AC_SRC_OVER).unwrap_or_default(),
            BlendFlags: 0,
            SourceConstantAlpha: u8::MAX,
            AlphaFormat: u8::try_from(AC_SRC_ALPHA).unwrap_or_default(),
        };
        self.owner.check_open()?;
        if !valid() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        // SAFETY: the points, dimensions and blend are live; the DC has a matching 32-bit DIB selected.
        if unsafe {
            UpdateLayeredWindow(
                self.hwnd,
                null_mut(),
                &raw const dst,
                &raw const size,
                dib.dc(),
                &raw const src,
                0,
                &raw const blend,
                ULW_ALPHA,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn set_visible(&self, visible: bool) -> io::Result<()> {
        self.owner.check_open()?;
        let visibility = if visible { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
        let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | visibility;
        // SAFETY: no pointers are passed; SWP_NOACTIVATE preserves the foreground window.
        if unsafe { SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

fn create(rect: ScreenRect, extended_style: u32, display_affinity: u32) -> io::Result<HWND> {
    let (width, height) = dimensions(rect)?;
    // SAFETY: a null name requests the current image's module.
    let module = unsafe { GetModuleHandleW(null()) };
    REGISTERED
        .get_or_init(|| {
            let wc = WNDCLASSW { lpfnWndProc: Some(window_proc), hInstance: module, lpszClassName: CLASS, ..WNDCLASSW::default() };
            // SAFETY: the class name is static; the structure is read only during this call.
            if unsafe { RegisterClassW(&raw const wc) } == 0 { Err(io::Error::last_os_error().raw_os_error().unwrap_or(0)) } else { Ok(()) }
        })
        .map_err(io::Error::from_raw_os_error)?;
    // SAFETY: the class is registered, the title is a static string and no data is passed to the procedure.
    let hwnd = unsafe {
        CreateWindowExW(extended_style, CLASS, w!(""), WS_POPUP, rect.left, rect.top, width, height, null_mut(), null_mut(), module, null())
    };
    if hwnd.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the handle belongs to this thread and names a top-level window in this process.
    if unsafe { SetWindowDisplayAffinity(hwnd, display_affinity) } == 0 {
        let error = io::Error::last_os_error();
        // SAFETY: this thread just created the window.
        unsafe { DestroyWindow(hwnd) };
        return Err(error);
    }
    Ok(hwnd)
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let button = BUTTON.with(|slot| slot.get().cloned());
    match msg {
        WM_LBUTTONDOWN if button.is_some() => {
            if let Some(state) = button {
                state.clicked.store(state.target.load(Ordering::Acquire), Ordering::Release);
            }
            0
        }
        WM_MOUSEACTIVATE if button.is_some() => LRESULT::try_from(MA_NOACTIVATE).unwrap_or_default(),
        WM_NCHITTEST if button.is_none() => HTTRANSPARENT as LRESULT,
        WM_MOUSEACTIVATE => LRESULT::try_from(MA_NOACTIVATEANDEAT).unwrap_or_default(),
        WM_CLOSE => 0, // The thread owns destruction.
        // SAFETY: forward the unmodified window procedure arguments.
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

/// Physical desktop cursor position, read for the angle pointer.
#[must_use]
pub fn cursor_position() -> Option<(i32, i32)> {
    let mut point = POINT::default();
    // SAFETY: point is writable storage for this call.
    (unsafe { GetCursorPos(&raw mut point) } != 0).then_some((point.x, point.y))
}

fn dimensions(rect: ScreenRect) -> io::Result<(i32, i32)> {
    let invalid = |_| io::ErrorKind::InvalidInput;
    Ok((i32::try_from(rect.width).map_err(invalid)?, i32::try_from(rect.height).map_err(invalid)?))
}
