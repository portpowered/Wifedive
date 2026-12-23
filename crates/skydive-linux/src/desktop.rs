//! The X11 desktop as a Skydive surface, and (with the `input` feature) an XTEST input sink.
//!
//! The surface is the whole root window (every monitor), scaled into a surface of at most the size
//! asked for. Policy is not here: the capture shows whatever is on screen, and the input, when a
//! host opts in, drives whatever is there until its stop control is pulled.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use skydive::{Frames, Size, Surface};
use skydive_windows::place::{self, Area};

use crate::screen::Screen;

/// How often the screen is captured while a call takes pictures (10 a second): the model looks a
/// few times a second, and a full-screen copy costs a few milliseconds.
const CAPTURE_EVERY: Duration = Duration::from_millis(100);

/// The desktop, ready for a call: give `surface` to the config and keep `capture` until the call
/// ends. For input, ask [`Desktop::input`] (feature `input`) before moving the surface out.
pub struct Desktop {
    pub surface: Surface,
    pub capture: Capture,
    area: Arc<Mutex<Area>>,
    size: Size,
}

/// Starts capturing the X11 screen (`DISPLAY`) into a surface of at most `max`.
///
/// # Errors
/// - [`io::ErrorKind::Unsupported`]: a Wayland session with no `DISPLAY`, or a screen whose pixel
///   format is not 24-bit colour.
/// - [`io::ErrorKind::NotFound`]: no display at all.
/// - Otherwise the X server could not be reached or refused the first capture.
pub fn desktop(max: Size) -> io::Result<Desktop> {
    let mut screen = Screen::open()?;
    let first = screen.grab()?;
    let (width, height) = match first {
        skydive::Frame::Rgba { width, height, .. } | skydive::Frame::Bgra { width, height, .. } => (width, height),
    };
    let size = place::surface_size(width, height, max);
    let (surface, frames) = skydive::surface(size);
    frames.push(first);
    let area = Arc::new(Mutex::new(area_of(screen.size())));
    let capture = Capture::start(screen, frames, Arc::clone(&area));
    Ok(Desktop { surface, capture, area, size })
}

fn area_of(s: Size) -> Area {
    Area { left: 0, top: 0, width: s.width, height: s.height }
}

impl Desktop {
    /// The surface's size: where the model's clicks land.
    #[must_use]
    pub fn size(&self) -> Size {
        self.size
    }

    /// The real mouse and keyboard through XTEST, at the screen point under the surface pixel the
    /// model names. Live input is opt-in twice: the `input` feature at build time and this call at
    /// run time. Once `stop` is stopped every input is refused and whatever is held is let go.
    ///
    /// # Errors
    /// The X server cannot be reached or has no XTEST extension.
    #[cfg(feature = "input")]
    pub fn input(&self, stop: skydive::Stop) -> io::Result<crate::input::DesktopInput> {
        crate::input::DesktopInput::open(Arc::clone(&self.area), self.size, stop)
    }
}

/// The capture thread: stops and is joined on drop.
pub struct Capture {
    stop: Arc<AtomicBool>,
    pictures: Arc<AtomicU64>,
    failures: Arc<AtomicU64>,
    shared_memory: bool,
    thread: Option<JoinHandle<()>>,
}

impl Capture {
    fn start(mut screen: Screen, frames: Frames, area: Arc<Mutex<Area>>) -> Capture {
        let stop = Arc::new(AtomicBool::new(false));
        let pictures = Arc::new(AtomicU64::new(1));
        let failures = Arc::new(AtomicU64::new(0));
        let shared_memory = screen.shared_memory();
        let (s, p, f) = (Arc::clone(&stop), Arc::clone(&pictures), Arc::clone(&failures));
        let thread = std::thread::Builder::new()
            .name("skydive-desktop-capture".into())
            .spawn(move || {
                while !s.load(Ordering::Acquire) {
                    let started = Instant::now();
                    if frames.wanted() {
                        match screen.grab() {
                            Ok(frame) => {
                                frames.push_at(frame, started);
                                *area.lock().unwrap_or_else(PoisonError::into_inner) = area_of(screen.size());
                                p.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(e) => {
                                if f.fetch_add(1, Ordering::Relaxed) == 0 {
                                    tracing::warn!(error = %e, "the screen could not be captured");
                                }
                            }
                        }
                    }
                    // The capture's pace, not a wait for state.
                    std::thread::sleep(CAPTURE_EVERY.saturating_sub(started.elapsed()));
                }
            })
            .ok();
        Capture { stop, pictures, failures, shared_memory, thread }
    }

    /// Pictures captured so far (the first one included), and captures that failed.
    #[must_use]
    pub fn counts(&self) -> (u64, u64) {
        (self.pictures.load(Ordering::Relaxed), self.failures.load(Ordering::Relaxed))
    }

    /// Whether pictures come through MIT-SHM (one shared buffer) rather than plain `GetImage`.
    #[must_use]
    pub fn shared_memory(&self) -> bool {
        self.shared_memory
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
