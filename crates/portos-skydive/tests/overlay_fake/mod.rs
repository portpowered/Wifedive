use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use portos_skydive_input::coords::{DisplayRect, Mapper};
use portos_skydive_input::executor::EpochMaps;
use portos_skydive_overlay::Rgba;
use portos_skydive_overlay::window::{Rect, WindowSurface, WindowTeardown};

pub const RECT: Rect = Rect { left: 0, top: 0, width: 640, height: 480 };

pub fn maps() -> Arc<EpochMaps> {
    let maps = Arc::new(EpochMaps::new());
    maps.set(Mapper::new(DisplayRect::new(RECT.left, RECT.top, RECT.width, RECT.height, 96)).unwrap());
    maps
}

pub struct Window {
    fail_draw: bool,
    dropped: Arc<AtomicBool>,
}

impl Window {
    pub fn new(fail_draw: bool) -> (Self, Arc<AtomicBool>) {
        let dropped = Arc::new(AtomicBool::new(false));
        (Self { fail_draw, dropped: dropped.clone() }, dropped)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Release);
    }
}

impl WindowSurface for Window {
    fn hwnd(&self) -> usize {
        1
    }

    fn update(&mut self, _: Rect, pixels: &Rgba, valid: &dyn Fn() -> bool) -> io::Result<()> {
        if !valid() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if self.fail_draw && pixels.data().iter().any(|&b| b != 0) {
            self.fail_draw = false;
            return Err(io::ErrorKind::Other.into());
        }
        Ok(())
    }

    fn set_visible(&mut self, _: bool) -> io::Result<()> {
        Ok(())
    }

    fn teardown(&self) -> WindowTeardown {
        let destroyed = self.dropped.clone();
        Arc::new(move |_| {
            destroyed.store(true, Ordering::Release);
            true
        })
    }

    fn cursor_position(&self) -> Option<(i32, i32)> {
        None
    }
}
