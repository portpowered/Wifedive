//! The overlay's native window on Windows: a layered, click-through ink window and its close
//! button, which the session engine's overlay thread ([`OverlayThread`]) paints on. Bound to the
//! display grant's monitor, as Windows numbers its displays now.

use std::io;
use std::sync::{Arc, PoisonError};

use portos_computer_use::grant::ScreenRect;
use portos_skydive_input::executor::EpochMaps;
use portos_skydive_overlay::window::{Overlay, Rect, WindowSpec, WindowSurface, WindowTeardown};
use portos_skydive_overlay::{Manrope, Rgba};
use portos_skydive_session::edge::grant::SharedGrant;
use portos_skydive_session::edge::overlay::OverlayThread;
use portos_windows_desktop::{LayeredButton, LayeredWindow, cursor_position};

pub type WindowsOverlay = Overlay<Window, Manrope>;

/// The overlay on a native window over `rect`, without its thread (the live window test's).
///
/// # Errors
/// Windows refused a window.
pub fn open_window(rect: Rect) -> io::Result<WindowsOverlay> {
    let spec = WindowSpec::new(rect);
    let window = Window {
        ink: LayeredWindow::new(screen_rect(rect), spec.extended_style, spec.display_affinity)?,
        button: LayeredButton::new(screen_rect(rect), spec.extended_style, spec.display_affinity)?,
    };
    Overlay::new(window, Manrope::default(), rect)
}

/// The overlay's thread on a native window over `bounds`, painting while the window is still on the
/// monitor `grant` is bound to.
///
/// # Errors
/// The window or the thread could not be made.
pub fn start(bounds: ScreenRect, maps: Arc<EpochMaps>, grant: SharedGrant) -> io::Result<OverlayThread> {
    let rect = Rect { left: bounds.x, top: bounds.y, width: bounds.width, height: bounds.height };
    let allows = move |rect: Rect| {
        // Capture can rebuild on today's primary while the grant still belongs to the
        // monitor chosen at call start.
        let mut grant = grant.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let bounds = ScreenRect { x: rect.left, y: rect.top, width: rect.width, height: rect.height };
        grant.bind(&crate::os::displays()).is_ok_and(|d| d.bounds == bounds)
    };
    OverlayThread::spawn(maps, allows, move || open_window(rect))
}

fn screen_rect(rect: Rect) -> portos_windows_desktop::ScreenRect {
    portos_windows_desktop::ScreenRect { left: rect.left, top: rect.top, width: rect.width, height: rect.height }
}

pub struct Window {
    ink: LayeredWindow,
    button: LayeredButton,
}

impl WindowSurface for Window {
    fn hwnd(&self) -> usize {
        self.ink.hwnd()
    }

    fn update(&mut self, rect: Rect, pixels: &Rgba, valid: &dyn Fn() -> bool) -> io::Result<()> {
        self.ink.update(screen_rect(rect), pixels.data(), valid)
    }

    fn set_visible(&mut self, visible: bool) -> io::Result<()> {
        self.ink.set_visible(visible)
    }

    fn teardown(&self) -> WindowTeardown {
        let ink = self.ink.teardown();
        let button = self.button.teardown();
        Arc::new(move |deadline| button(deadline) & ink(deadline))
    }

    fn close_button(&mut self, target: Option<(u64, Rect, &Rgba)>, valid: &dyn Fn() -> bool) -> io::Result<()> {
        match target {
            None => self.button.hide(),
            Some((id, rect, pixels)) => self.button.show(id, screen_rect(rect), pixels.data(), valid),
        }
    }

    fn raise_close_button(&mut self) -> io::Result<()> {
        self.button.raise()
    }

    fn take_close_click(&mut self) -> Option<u64> {
        self.button.take_click()
    }

    fn cursor_position(&self) -> Option<(i32, i32)> {
        cursor_position()
    }

    fn animations(&self) -> bool {
        crate::os::client_area_animation()
    }
}
