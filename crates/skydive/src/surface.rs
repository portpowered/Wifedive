//! A surface the host draws into, and the [`Frames`] handle it pushes pictures through.
//!
//! The newest picture wins: the video lane takes whatever is newest at each 30 fps slot and a
//! host that pushes faster only replaces the waiting picture. A picture that shows a newer input
//! (a higher `seen`, see [`Frames::push_seen`]) does not wait for the slot: it goes out at once. A picture of another size is scaled
//! into the surface's (nearest pixel), so a host never has to match the size exactly.
//!
//! The model sees the surface fitted to the picture budget the engine uses for a screen
//! ([`fitted`]): a large surface goes out smaller, and the model's clicks come back in surface
//! pixels either way. A host that draws small text should pick a size that [`fitted`] keeps.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Width and height in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

impl Size {
    #[must_use]
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    pub(crate) fn pixels(self) -> usize {
        self.width as usize * self.height as usize
    }
}

/// One picture from the host: rows of 4-byte pixels, `stride` bytes apart.
#[derive(Debug, Clone, Copy)]
pub enum Frame<'a> {
    Rgba { width: u32, height: u32, stride: usize, pixels: &'a [u8] },
    Bgra { width: u32, height: u32, stride: usize, pixels: &'a [u8] },
}

impl Frame<'_> {
    fn parts(&self) -> (u32, u32, usize, &[u8], bool) {
        match *self {
            Frame::Rgba { width, height, stride, pixels } => (width, height, stride, pixels, false),
            Frame::Bgra { width, height, stride, pixels } => (width, height, stride, pixels, true),
        }
    }
}

/// The newest picture, at the surface's size, RGBA.
pub(crate) struct Picture {
    pub rgba: Vec<u8>,
    pub seen: u64,
}

pub(crate) struct Shared {
    /// The picture the model is sent: [`fitted`] of `size`.
    pub picture: Size,
    /// The surface's own size: where input lands.
    pub size: Size,
    latest: Mutex<Option<Picture>>,
    /// Told when a picture showing a newer input than the lane has sent is waiting.
    fresh: Condvar,
    /// The `captured` of the newest picture pushed, to drop an older one that arrives late.
    newest: Mutex<Option<Instant>>,
    seen: AtomicU64,
    /// The `seen` of the newest picture the video lane has taken.
    pub sent_seen: AtomicU64,
    pub wanted: AtomicBool,
    pub pushed: AtomicU64,
    pub dropped: AtomicU64,
}

impl Shared {
    /// Takes the waiting picture, if a new one came since the last take.
    pub fn take(&self) -> Option<Picture> {
        let picture = self.latest.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(p) = &picture {
            self.sent_seen.fetch_max(p.seen, Ordering::AcqRel);
        }
        picture
    }

    /// Waits up to `timeout` for a waiting picture that shows a newer input than the lane has
    /// sent. True when there is one.
    pub fn wait_fresh(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if latest.as_ref().is_some_and(|p| p.seen > self.sent_seen.load(Ordering::Acquire)) {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            latest = self.fresh.wait_timeout(latest, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

/// The surface given to [`crate::ConfigBuilder::surface`]: what the model sees.
pub struct Surface {
    pub(crate) shared: Arc<Shared>,
}

impl Surface {
    #[must_use]
    pub fn size(&self) -> Size {
        self.shared.size
    }

    /// The size of the picture the model is sent ([`fitted`] of [`Surface::size`]).
    #[must_use]
    pub fn picture_size(&self) -> Size {
        self.shared.picture
    }
}

/// Takes a surface's pictures for a model that isn't Skydive. While it exists the host is told that
/// they are wanted ([`Frames::wanted`]).
pub struct Pictures {
    surface: Surface,
}

impl Surface {
    /// Reads the pictures here in place of a Skydive call.
    #[must_use]
    pub fn pictures(self) -> Pictures {
        self.shared.wanted.store(true, Ordering::Release);
        Pictures { surface: self }
    }
}

impl Pictures {
    /// The newest picture, if one came since the last take: RGBA, row by row, no padding, of the
    /// size of [`Pictures::size`].
    #[must_use]
    pub fn take(&self) -> Option<Vec<u8>> {
        self.surface.shared.take().map(|p| p.rgba)
    }

    /// [`Surface::picture_size`].
    #[must_use]
    pub fn size(&self) -> Size {
        self.surface.picture_size()
    }
}

impl Drop for Pictures {
    fn drop(&mut self) {
        self.surface.shared.wanted.store(false, Ordering::Release);
    }
}

/// The picture the model is sent for a surface of `size`: the engine's screen budget (about 768
/// blocks of 32×32 pixels, aspect kept, even sides). A surface it keeps is sent unscaled.
#[must_use]
pub fn fitted(size: Size) -> Size {
    let s = portos_skydive_media::geom::picture_size(
        portos_skydive_media::Size::new(size.width, size.height),
        portos_skydive_media::FrameKind::Context,
        1.0,
    );
    Size::new(s.width, s.height)
}

/// The host's side of a surface: push pictures as they are drawn.
#[derive(Clone)]
pub struct Frames {
    shared: Arc<Shared>,
}

/// A surface of `size` and the handle that feeds it.
#[must_use]
pub fn surface(size: Size) -> (Surface, Frames) {
    let shared = Arc::new(Shared {
        picture: fitted(size),
        size,
        latest: Mutex::new(None),
        fresh: Condvar::new(),
        newest: Mutex::new(None),
        seen: AtomicU64::new(0),
        sent_seen: AtomicU64::new(0),
        wanted: AtomicBool::new(false),
        pushed: AtomicU64::new(0),
        dropped: AtomicU64::new(0),
    });
    (Surface { shared: shared.clone() }, Frames { shared })
}

impl Frames {
    /// Another surface over the same pictures, for the call after the one that had the first. One
    /// call at a time: two would each get some of the pictures.
    #[must_use]
    pub fn surface(&self) -> Surface {
        Surface { shared: Arc::clone(&self.shared) }
    }

    /// Whether a call is taking pictures now: a host may skip drawing while it is not.
    #[must_use]
    pub fn wanted(&self) -> bool {
        self.shared.wanted.load(Ordering::Acquire)
    }

    /// Pushes a picture drawn now.
    pub fn push(&self, frame: Frame<'_>) {
        self.push_seen(frame, Instant::now(), self.latest_seen());
    }

    /// Pushes a picture drawn at `captured`.
    pub fn push_at(&self, frame: Frame<'_>, captured: Instant) {
        self.push_seen(frame, captured, self.latest_seen());
    }

    /// Pushes a picture drawn at `captured` that shows the effect of every input up to `seen` (the
    /// host's own input sequence number, see [`crate::InputSink::acknowledged`]).
    pub fn push_seen(&self, frame: Frame<'_>, captured: Instant, seen: u64) {
        {
            let mut newest = self.shared.newest.lock().unwrap_or_else(PoisonError::into_inner);
            if newest.is_some_and(|n| captured < n) {
                self.shared.dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
            *newest = Some(captured);
        }
        let mut latest = self.shared.latest.lock().unwrap_or_else(PoisonError::into_inner);
        let mut rgba = latest.take().map_or_else(Vec::new, |p| p.rgba);
        if !convert(&frame, self.shared.picture, &mut rgba) {
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        *latest = Some(Picture { rgba, seen });
        self.shared.seen.fetch_max(seen, Ordering::AcqRel);
        self.shared.pushed.fetch_add(1, Ordering::Relaxed);
        if seen > self.shared.sent_seen.load(Ordering::Acquire) {
            self.shared.fresh.notify_all();
        }
    }

    /// The highest `seen` pushed so far.
    #[must_use]
    pub fn latest_seen(&self) -> u64 {
        self.shared.seen.load(Ordering::Acquire)
    }

    /// The highest `seen` of a picture the model has been sent: inputs up to it are on screen
    /// for the model.
    #[must_use]
    pub fn sent_seen(&self) -> u64 {
        self.shared.sent_seen.load(Ordering::Acquire)
    }

    /// Pictures pushed, and pictures dropped (older than one already pushed, or malformed).
    #[must_use]
    pub fn counts(&self) -> (u64, u64) {
        (self.shared.pushed.load(Ordering::Relaxed), self.shared.dropped.load(Ordering::Relaxed))
    }
}

/// Writes `frame` into `out` as RGBA at `size`, scaling by nearest pixel. False when the frame's
/// buffer is too small for its own width, height and stride.
fn convert(frame: &Frame<'_>, size: Size, out: &mut Vec<u8>) -> bool {
    let (width, height, stride, pixels, bgra) = frame.parts();
    if width == 0 || height == 0 || stride < width as usize * 4 {
        return false;
    }
    let needed = stride * (height as usize - 1) + width as usize * 4;
    if pixels.len() < needed {
        return false;
    }
    out.clear();
    out.resize(size.pixels() * 4, 0);
    for y in 0..size.height as usize {
        let sy = y * height as usize / size.height as usize;
        let row = &pixels[sy * stride..];
        let dst = &mut out[y * size.width as usize * 4..(y + 1) * size.width as usize * 4];
        for x in 0..size.width as usize {
            let sx = x * width as usize / size.width as usize;
            let p = &row[sx * 4..sx * 4 + 4];
            let d = &mut dst[x * 4..x * 4 + 4];
            if bgra {
                d.copy_from_slice(&[p[2], p[1], p[0], 255]);
            } else {
                d.copy_from_slice(&[p[0], p[1], p[2], 255]);
            }
        }
    }
    true
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn solid(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        rgba.iter().copied().cycle().take((w * h * 4) as usize).collect()
    }

    #[test]
    fn a_large_surface_is_sent_fitted_and_a_kept_one_unscaled() {
        let (big, _) = surface(Size::new(1280, 720));
        assert_eq!((big.size(), big.picture_size()), (Size::new(1280, 720), Size::new(1024, 576)));
        for kept in [Size::new(1024, 576), Size::new(640, 360), Size::new(320, 240)] {
            assert_eq!(fitted(kept), kept);
        }
    }

    #[test]
    fn only_a_picture_showing_a_newer_input_is_fresh() {
        let (surface, frames) = surface(Size::new(4, 4));
        let px = solid(4, 4, [1, 2, 3, 255]);
        let push = |seen| frames.push_seen(Frame::Rgba { width: 4, height: 4, stride: 16, pixels: &px }, Instant::now(), seen);
        let none = Duration::ZERO;
        assert!(!surface.shared.wait_fresh(none), "nothing pushed");
        push(0);
        assert!(!surface.shared.wait_fresh(none), "a redraw of the start shows no input");
        push(1);
        assert!(surface.shared.wait_fresh(none), "input 1 is on screen and not sent");
        drop(surface.shared.take());
        push(1);
        assert!(!surface.shared.wait_fresh(none), "a redraw of a sent input is not fresh");
    }

    #[test]
    fn a_fresh_picture_wakes_a_waiting_lane() {
        let (surface, frames) = surface(Size::new(4, 4));
        let shared = Arc::clone(&surface.shared);
        let waiter = std::thread::spawn(move || shared.wait_fresh(Duration::from_secs(10)));
        let px = solid(4, 4, [1, 2, 3, 255]);
        frames.push_seen(Frame::Rgba { width: 4, height: 4, stride: 16, pixels: &px }, Instant::now(), 1);
        assert!(waiter.join().unwrap(), "woken by the push, long before the timeout");
    }

    #[test]
    fn newest_frame_wins() {
        let (surface, frames) = surface(Size::new(4, 4));
        let red = solid(4, 4, [255, 0, 0, 255]);
        let blue = solid(4, 4, [0, 0, 255, 255]);
        frames.push(Frame::Rgba { width: 4, height: 4, stride: 16, pixels: &red });
        frames.push(Frame::Rgba { width: 4, height: 4, stride: 16, pixels: &blue });
        let p = surface.shared.take().unwrap();
        assert_eq!(&p.rgba[..4], &[0, 0, 255, 255]);
        assert!(surface.shared.take().is_none(), "one picture waits at a time");
        assert_eq!(frames.counts(), (2, 0));
    }

    #[test]
    fn pictures_are_wanted_while_somebody_takes_them() {
        let (surface, frames) = surface(Size::new(1280, 720));
        assert!(!frames.wanted());
        let pictures = surface.pictures();
        assert!(frames.wanted() && pictures.take().is_none());
        frames.push(Frame::Rgba { width: 1, height: 1, stride: 4, pixels: &[1, 2, 3, 0] });
        let (rgba, size) = (pictures.take().unwrap(), pictures.size());
        assert_eq!((rgba.len(), &rgba[..4]), (size.pixels() * 4, &[1, 2, 3, 255][..]));
        drop(pictures);
        assert!(!frames.wanted());
    }

    #[test]
    fn a_frame_of_another_size_is_scaled_into_the_surface() {
        let (surface, frames) = surface(Size::new(8, 6));
        let mut px = solid(2, 2, [10, 20, 30, 255]);
        px[4..8].copy_from_slice(&[200, 100, 50, 255]); // top right is different
        frames.push(Frame::Rgba { width: 2, height: 2, stride: 8, pixels: &px });
        let p = surface.shared.take().unwrap();
        assert_eq!(p.rgba.len(), 8 * 6 * 4);
        assert_eq!(&p.rgba[..4], &[10, 20, 30, 255], "top left");
        assert_eq!(&p.rgba[7 * 4..8 * 4], &[200, 100, 50, 255], "top right");
    }

    #[test]
    fn bgra_is_swapped_to_rgba() {
        let (surface, frames) = surface(Size::new(2, 2));
        let px = solid(2, 2, [1, 2, 3, 0]);
        frames.push(Frame::Bgra { width: 2, height: 2, stride: 8, pixels: &px });
        assert_eq!(&surface.shared.take().unwrap().rgba[..4], &[3, 2, 1, 255]);
    }

    #[test]
    fn an_older_capture_time_is_dropped() {
        let (surface, frames) = surface(Size::new(2, 2));
        let now = Instant::now();
        let a = solid(2, 2, [1, 1, 1, 255]);
        let b = solid(2, 2, [9, 9, 9, 255]);
        frames.push_at(Frame::Rgba { width: 2, height: 2, stride: 8, pixels: &a }, now + Duration::from_millis(10));
        frames.push_at(Frame::Rgba { width: 2, height: 2, stride: 8, pixels: &b }, now);
        assert_eq!(surface.shared.take().unwrap().rgba[0], 1);
        assert_eq!(frames.counts(), (1, 1));
    }

    #[test]
    fn a_short_buffer_is_dropped_not_read_past() {
        let (surface, frames) = surface(Size::new(2, 2));
        frames.push(Frame::Rgba { width: 4, height: 4, stride: 16, pixels: &[0; 10] });
        assert!(surface.shared.take().is_none());
        assert_eq!(frames.counts(), (0, 1));
    }

    #[test]
    fn seen_is_the_highest_pushed() {
        let (surface, frames) = surface(Size::new(2, 2));
        let px = solid(2, 2, [0, 0, 0, 255]);
        let now = Instant::now();
        frames.push_seen(Frame::Rgba { width: 2, height: 2, stride: 8, pixels: &px }, now, 7);
        frames.push_seen(Frame::Rgba { width: 2, height: 2, stride: 8, pixels: &px }, now, 3);
        assert_eq!(frames.latest_seen(), 7);
        assert_eq!(frames.sent_seen(), 0, "nothing taken yet");
        let _ = surface.shared.take();
        assert_eq!(frames.sent_seen(), 3, "the newest picture taken said 3");
    }
}
