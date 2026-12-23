//! The portable face of the capture: displays, the Screen Recording check and a running stream.
//! The ScreenCaptureKit calls are in `sck` (macOS); elsewhere `stub` refuses with
//! [`CaptureError::Unsupported`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::frame::BgraFrame;
use crate::{CaptureError, imp};

/// The longest gap between pictures while the screen changes: ScreenCaptureKit delivers at most
/// 10 pictures a second, and none while nothing on the display changes. The model looks a few
/// times a second; the Windows add-on captures at the same pace.
pub const CAPTURE_EVERY: Duration = Duration::from_millis(100);

/// A display that can be captured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Display {
    /// The display's `CGDirectDisplayID`.
    pub id: u32,
    /// Its size in pixels (a Retina display's backing pixels, not points).
    pub width: u32,
    pub height: u32,
    /// Whether it is the main display (the one with the menu bar).
    pub main: bool,
}

/// Whether this process may capture the screen (`CGPreflightScreenCaptureAccess`). Asks nobody
/// and shows nothing. Always false off macOS.
#[must_use]
pub fn screen_recording_granted() -> bool {
    imp::granted()
}

/// Asks the person for Screen Recording (`CGRequestScreenCaptureAccess`): macOS shows its prompt
/// the first time and lists this app in System Settings > Privacy & Security > Screen Recording.
/// True if access is already granted; a fresh grant takes effect only after the app restarts.
/// Call it only when the person has asked to share the screen: nothing in this crate calls it.
#[must_use]
pub fn request_screen_recording() -> bool {
    imp::request()
}

/// The displays that can be captured.
///
/// # Errors
/// [`CaptureError::NotGranted`] without Screen Recording (checked first, so no prompt is shown),
/// [`CaptureError::Unsupported`] off macOS, or ScreenCaptureKit's own failure.
pub fn displays() -> Result<Vec<Display>, CaptureError> {
    imp::displays()
}

/// The host's picture callback, as the platform code holds it.
pub(crate) type OnFrame = Box<dyn FnMut(BgraFrame<'_>) + Send>;

/// What the stream reports back, shared with the ScreenCaptureKit callbacks.
#[derive(Default)]
pub(crate) struct State {
    pub pictures: AtomicU64,
    pub failures: AtomicU64,
    pub stopped: Mutex<Option<CaptureError>>,
}

impl State {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn stop(&self, why: CaptureError) {
        *self.stopped.lock().unwrap_or_else(PoisonError::into_inner) = Some(why);
    }
}

/// One display being captured: stops on drop, and no callback runs after the drop returns.
pub struct Capture {
    state: Arc<State>,
    // Dropped after `state` is read for the last time: its drop stops the stream.
    _stream: imp::Stream,
}

impl Capture {
    /// Starts capturing `display`, scaled to `width`×`height`, calling `on_frame` with each new
    /// picture on ScreenCaptureKit's queue (one at a time, never two at once). This process's own
    /// windows are left out of the pictures.
    ///
    /// # Errors
    /// As [`displays`], and [`CaptureError::NoDisplay`] when `display` is no longer connected.
    pub fn start(
        display: &Display,
        width: u32,
        height: u32,
        on_frame: impl FnMut(BgraFrame<'_>) + Send + 'static,
    ) -> Result<Capture, CaptureError> {
        let state = Arc::new(State::default());
        let stream = imp::start(display.id, width, height, Arc::clone(&state), Box::new(on_frame))?;
        Ok(Capture { state, _stream: stream })
    }

    /// Pictures handed to the callback so far, and pictures that could not be read (or whose
    /// callback panicked).
    #[must_use]
    pub fn counts(&self) -> (u64, u64) {
        (self.state.pictures.load(Ordering::Relaxed), self.state.failures.load(Ordering::Relaxed))
    }

    /// Why the system stopped the stream, if it did: Screen Recording revoked
    /// ([`CaptureError::NotGranted`]), the display unplugged, or another failure. No pictures
    /// arrive after that; start a new capture once the cause is fixed.
    #[must_use]
    pub fn stopped(&self) -> Option<CaptureError> {
        self.state.stopped.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}
