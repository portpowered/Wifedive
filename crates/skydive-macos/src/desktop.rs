//! One display as a Skydive surface (the `skydive` feature). Built on every OS, so the adapter is
//! checked and tested everywhere; it only captures on macOS.

use std::sync::mpsc::{self, SyncSender};
use std::time::Duration;

use skydive::{Frame, Frames, Size, Surface};

use crate::frame::{self, BgraFrame};
use crate::{Capture, CaptureError, Display, displays};

/// How long the first picture may take after the stream starts.
const FIRST_PICTURE_WITHIN: Duration = Duration::from_secs(5);

/// A display, ready for a call: give `surface` to the config and keep `capture` until the call
/// ends. There is no input sink yet (see the crate docs).
pub struct Desktop {
    pub surface: Surface,
    pub capture: Capture,
}

/// Starts capturing the main display into a surface of at most `max`.
///
/// # Errors
/// [`CaptureError::NotGranted`] without Screen Recording (nothing is asked: see
/// [`crate::request_screen_recording`]), [`CaptureError::Unsupported`] off macOS, no display, or
/// no first picture within 5 s.
pub fn desktop(max: Size) -> Result<Desktop, CaptureError> {
    let main = displays()?.into_iter().find(|d| d.main).ok_or(CaptureError::NoDisplay { id: None })?;
    desktop_on(&main, max)
}

/// Starts capturing `display` (one of [`displays`]) into a surface of at most `max`. Returns once
/// the first picture is on the surface.
///
/// # Errors
/// As [`desktop`], and [`CaptureError::NoDisplay`] when `display` is no longer connected.
pub fn desktop_on(display: &Display, max: Size) -> Result<Desktop, CaptureError> {
    let (w, h) = frame::surface_size(display.width, display.height, (max.width, max.height));
    let (surface, frames) = skydive::surface(Size::new(w, h));
    // ScreenCaptureKit scales on the GPU, straight to the size the model is sent.
    let picture = surface.picture_size();
    let (first, got_first) = mpsc::sync_channel(1);
    let mut feed = Feed { frames, first: Some(first) };
    let capture = Capture::start(display, picture.width, picture.height, move |f| {
        feed.take(f);
    })?;
    match got_first.recv_timeout(FIRST_PICTURE_WITHIN) {
        Ok(()) => Ok(Desktop { surface, capture }),
        Err(_) => Err(capture.stopped().unwrap_or_else(|| {
            CaptureError::Failed(format!("no picture of display {} within {} s", display.id, FIRST_PICTURE_WITHIN.as_secs()))
        })),
    }
}

/// Hands captured pictures to the surface: the first one always (the surface starts with a
/// picture), later ones only while a call takes pictures.
struct Feed {
    frames: Frames,
    first: Option<SyncSender<()>>,
}

impl Feed {
    /// Pushes `f` if it is wanted; true if it was pushed.
    fn take(&mut self, f: BgraFrame<'_>) -> bool {
        if self.first.is_none() && !self.frames.wanted() {
            return false;
        }
        let frame = Frame::Bgra { width: f.width, height: f.height, stride: f.stride, pixels: f.pixels };
        self.frames.push_at(frame, f.captured);
        if let Some(first) = self.first.take() {
            let _ = first.try_send(());
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn the_first_picture_is_pushed_and_later_ones_only_while_wanted() {
        let (surface, frames) = skydive::surface(Size::new(64, 64));
        let (first, got_first) = mpsc::sync_channel(1);
        let mut feed = Feed { frames: frames.clone(), first: Some(first) };
        // 64 BGRA pixels a row, padded to 320 bytes as ScreenCaptureKit pads rows.
        let rows = vec![200u8; 320 * 63 + 256];
        let f = BgraFrame { width: 64, height: 64, stride: 320, pixels: &rows, captured: Instant::now() };
        assert!(feed.take(f), "the first picture always goes");
        assert!(got_first.try_recv().is_ok(), "and is reported once");
        assert_eq!(frames.counts(), (1, 0), "a padded stride is read, not refused");
        let later = BgraFrame { captured: Instant::now(), ..f };
        assert!(!feed.take(later), "no call takes pictures yet");
        assert_eq!(frames.counts(), (1, 0));
        drop(surface);
    }

    #[test]
    fn off_macos_the_desktop_is_unsupported() {
        if cfg!(target_os = "macos") {
            return;
        }
        assert_eq!(desktop(Size::new(1920, 1080)).err(), Some(CaptureError::Unsupported));
        assert!(!crate::screen_recording_granted());
    }
}
