use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::Rect;
use super::hover::Hover;
use crate::review::Review;
use crate::spotlight_box::SpotlightBox;
use crate::{Command, Glyphs, GroupId, Point, Rgba, Scene, render};

/// Destroy a window from outside the presentation lane, and confirm it by the deadline.
pub type WindowTeardown = Arc<dyn Fn(Instant) -> bool + Send + Sync>;

/// The thread-owned operations needed to present an overlay.
pub trait WindowSurface {
    fn hwnd(&self) -> usize;
    /// Recheck `valid` at the upload, after any platform-specific buffer preparation.
    fn update(&mut self, rect: Rect, pixels: &Rgba, valid: &dyn Fn() -> bool) -> io::Result<()>;
    fn set_visible(&mut self, visible: bool) -> io::Result<()>;
    fn teardown(&self) -> WindowTeardown;
    fn cursor_position(&self) -> Option<(i32, i32)>;
    fn close_button(&mut self, _target: Option<(u64, Rect, &Rgba)>, _valid: &dyn Fn() -> bool) -> io::Result<()> {
        Ok(())
    }
    /// Puts the shown close button back above the ink window, which presenting may have raised.
    fn raise_close_button(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn take_close_click(&mut self) -> Option<u64> {
        None
    }
    /// Observer for an offscreen surface. Called after successful presentation only.
    fn presented(&mut self, _cmd: &Command<'_>, _empty: bool) {}
    fn review_changed(&mut self, _showing: bool) {}
    /// Whether the desktop animates (Windows' "Show animations"). Without, labels show at once.
    fn animations(&self) -> bool {
        false
    }
}

/// Scene and window, both owned by the overlay thread.
pub struct Overlay<W, G> {
    window: W,
    scene: Scene<G>,
    pixels: Rgba,
    rect: Rect,
    epoch: Option<u64>,
    hover: Hover,
    review: Option<(u64, Review)>,
    spotlight: Option<SpotlightBox>,
    painted: Arc<AtomicU64>,
}

impl<W: WindowSurface, G: Glyphs> Overlay<W, G> {
    pub fn new(mut window: W, glyphs: G, rect: Rect) -> io::Result<Self> {
        let pixels = pixels(rect)?;
        window.update(rect, &pixels, &|| true)?;
        Ok(Self {
            window,
            scene: Scene::new(glyphs),
            pixels,
            rect,
            epoch: None,
            hover: Hover::default(),
            review: None,
            spotlight: None,
            painted: Arc::default(),
        })
    }

    #[must_use]
    pub fn hwnd(&self) -> usize {
        self.window.hwnd()
    }

    #[must_use]
    pub const fn scene(&self) -> &Scene<G> {
        &self.scene
    }

    /// Labels drawn from now on write in at the default rate for a display of `dpi`
    /// ([`crate::reveal::rate`]), or show at once when the desktop does not animate.
    pub fn set_text_reveal(&mut self, dpi: u32) {
        let rate = self.window.animations().then(|| crate::reveal::rate(dpi));
        self.scene.set_text_reveal(rate);
    }

    #[must_use]
    pub fn has_display(&self, epoch: u64, rect: Rect) -> bool {
        self.epoch == Some(epoch) && self.rect == rect
    }

    /// A new epoch invalidates all ink, including on a DPI-only change with the same rectangle.
    pub fn set_display(&mut self, epoch: u64, rect: Rect) -> io::Result<()> {
        if self.has_display(epoch, rect) {
            return Ok(());
        }
        self.hide_and_clear()?;
        if (self.pixels.width(), self.pixels.height()) != (rect.width, rect.height) {
            self.pixels = pixels(rect)?;
        }
        self.window.update(rect, &self.pixels, &|| true)?;
        self.rect = rect;
        self.epoch = Some(epoch);
        Ok(())
    }

    /// Acknowledge only after the scene accepted the operation and the layered update succeeded.
    pub fn draw(&mut self, cmd: &Command<'_>, now: Duration) -> io::Result<Option<GroupId>> {
        self.draw_if(cmd, now, || true)
    }

    /// Check the display and grant after rasterizing, before updating and showing the window.
    pub fn draw_if(&mut self, cmd: &Command<'_>, now: Duration, valid: impl Fn() -> bool) -> io::Result<Option<GroupId>> {
        self.scene.advance(now);
        let group = self.scene.apply(cmd).map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
        self.present(&valid)?;
        self.window.presented(cmd, self.scene.is_empty());
        Ok(group)
    }

    #[must_use]
    pub fn teardown(&self) -> WindowTeardown {
        self.window.teardown()
    }

    #[must_use]
    pub fn cursor_position(&self) -> Option<(i32, i32)> {
        self.window.cursor_position()
    }

    /// Last successfully presented review generation, or zero while hidden.
    #[must_use]
    pub fn painted_review(&self) -> Arc<AtomicU64> {
        self.painted.clone()
    }

    pub fn spotlight(&mut self, query: Option<&str>, valid: impl Fn() -> bool) -> io::Result<()> {
        self.spotlight = query.map(|q| SpotlightBox::new(&mut self.scene.glyphs, q));
        self.present(&valid)
    }

    pub fn show_review(
        &mut self,
        generation: u64,
        action: &str,
        at: Option<Point>,
        now: Duration,
        until: Duration,
        valid: impl Fn() -> bool,
    ) -> io::Result<()> {
        self.scene.advance(now);
        self.review = (now < until).then(|| (generation, Review::new(&mut self.scene.glyphs, action, at, now, until)));
        self.present(&valid)
    }

    pub fn hide_review(&mut self, valid: impl Fn() -> bool) -> io::Result<()> {
        if self.review.take().is_some() {
            self.present(&valid)?;
        }
        Ok(())
    }

    pub fn animate(&mut self, now: Duration) -> io::Result<()> {
        self.animate_if(now, || true)
    }

    pub fn animate_if(&mut self, now: Duration, valid: impl Fn() -> bool) -> io::Result<()> {
        let closed = self.hover.clicked(&mut self.window).is_some_and(|id| self.scene.remove_group(id));
        if closed || self.review.is_some() || self.scene.next_due().is_some_and(|due| due <= now) {
            self.scene.advance(now);
            self.present(&valid)?;
        } else {
            self.hover.update(&mut self.window, self.rect, &self.scene, &valid, false)?;
        }
        Ok(())
    }

    pub fn hide_and_clear(&mut self) -> io::Result<()> {
        let button = self.window.close_button(None, &|| true);
        let hidden = self.window.set_visible(false).and(button);
        self.hover = Hover::default();
        self.spotlight = None;
        self.review = None;
        self.publish_review(0);
        self.scene.clear();
        self.window.presented(&Command::Clear, true);
        self.pixels.clear();
        self.epoch = None;
        hidden
    }

    fn present(&mut self, valid: &impl Fn() -> bool) -> io::Result<()> {
        let now = self.scene.now();
        if self.review.as_ref().is_some_and(|(_, r)| now >= r.until) {
            self.review = None;
        }
        let visible = !self.scene.is_empty() || self.review.is_some() || self.spotlight.is_some();
        if visible {
            render(&self.scene, &mut self.pixels);
            if let Some(field) = &self.spotlight {
                field.draw(&mut self.pixels);
            }
            if let Some((_, card)) = &self.review {
                card.draw(&mut self.pixels, now);
            }
        }
        let result = self.update(visible, valid);
        if result.is_err() {
            let _ = self.hide_and_clear();
        } else {
            self.publish_review(self.review.as_ref().map_or(0, |(generation, _)| *generation));
        }
        result
    }

    fn publish_review(&mut self, generation: u64) {
        if self.painted.swap(generation, Ordering::AcqRel) != generation {
            self.window.review_changed(generation != 0);
        }
    }

    fn update(&mut self, visible: bool, valid: &impl Fn() -> bool) -> io::Result<()> {
        check(valid)?;
        if visible {
            self.window.update(self.rect, &self.pixels, valid)?;
            check(valid)?;
        }
        self.window.set_visible(visible)?;
        self.hover.update(&mut self.window, self.rect, &self.scene, valid, true)?;
        check(valid)
    }
}

fn check(valid: &impl Fn() -> bool) -> io::Result<()> {
    if valid() { Ok(()) } else { Err(io::ErrorKind::Interrupted.into()) }
}

fn pixels(rect: Rect) -> io::Result<Rgba> {
    Rgba::new(rect.width, rect.height).map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))
}
