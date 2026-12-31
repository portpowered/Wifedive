//! The Windows desktop as a Skydive surface and input sink.
//!
//! The surface is the whole virtual screen (every monitor), scaled into a surface of at most the
//! size asked for; the input is the real mouse and keyboard (`SendInput`), at the screen point
//! under the surface pixel the model names. Policy is not here: this drives whatever is on screen,
//! as the owner's `wifedive run --desktop` asks.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use portos_windows_desktop as win;
use skydive::{Button, Frame, Frames, InputError, InputSink, Key, Size, Surface};

use crate::place::{self, Area, Held};

/// How often the screen is captured while a call takes pictures: a full-screen copy costs tens of
/// milliseconds, and the model looks a few times a second.
const CAPTURE_EVERY: Duration = Duration::from_millis(100);
/// How long typed text may take, and the pause between its keys.
const TYPE_LIMIT: Duration = Duration::from_secs(30);
const TYPE_PACE: Duration = Duration::from_millis(5);

/// The desktop, ready for a call: give `surface` and `input` to the config and keep `capture`
/// until the call ends.
pub struct Desktop {
    pub surface: Surface,
    pub input: DesktopInput,
    pub capture: Capture,
}

/// Starts capturing the screen into a surface of at most `max`.
///
/// # Errors
/// The screen cannot be captured (a locked computer, a secure desktop, no session).
pub fn desktop(max: Size) -> io::Result<Desktop> {
    win::make_dpi_aware();
    let (rect, first) = win::capture_screen()?;
    let area = Arc::new(Mutex::new(area_of(rect)));
    let size = place::surface_size(rect.width, rect.height, max);
    let (surface, frames) = skydive::surface(size);
    let mut rgba = Vec::new();
    place::rgb_to_rgba(&first.rgb, &mut rgba);
    push(&frames, first.width, first.height, &rgba);
    let capture = Capture::start(frames, Arc::clone(&area), rgba);
    let input = DesktopInput { area, size, at: None, held: Held::default() };
    Ok(Desktop { surface, input, capture })
}

fn area_of(r: win::ScreenRect) -> Area {
    Area { left: r.left, top: r.top, width: r.width, height: r.height }
}

fn push(frames: &Frames, width: u32, height: u32, rgba: &[u8]) {
    frames.push(Frame::Rgba { width, height, stride: width as usize * 4, pixels: rgba });
}

/// The capture thread: stops and is joined on drop.
pub struct Capture {
    stop: Arc<AtomicBool>,
    pictures: Arc<AtomicU64>,
    failures: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl Capture {
    fn start(frames: Frames, area: Arc<Mutex<Area>>, mut rgba: Vec<u8>) -> Capture {
        let stop = Arc::new(AtomicBool::new(false));
        let pictures = Arc::new(AtomicU64::new(1));
        let failures = Arc::new(AtomicU64::new(0));
        let (s, p, f) = (Arc::clone(&stop), Arc::clone(&pictures), Arc::clone(&failures));
        let thread = std::thread::Builder::new()
            .name("skydive-desktop-capture".into())
            .spawn(move || {
                while !s.load(Ordering::Acquire) {
                    let started = Instant::now();
                    if frames.wanted() {
                        match win::capture_screen() {
                            Ok((rect, px)) => {
                                *area.lock().unwrap_or_else(PoisonError::into_inner) = area_of(rect);
                                place::rgb_to_rgba(&px.rgb, &mut rgba);
                                push(&frames, px.width, px.height, &rgba);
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
        Capture { stop, pictures, failures, thread }
    }

    /// Pictures captured so far (the first one included), and captures that failed.
    #[must_use]
    pub fn counts(&self) -> (u64, u64) {
        (self.pictures.load(Ordering::Relaxed), self.failures.load(Ordering::Relaxed))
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

/// The real mouse and keyboard. Whatever the model still holds down is let go on drop.
pub struct DesktopInput {
    area: Arc<Mutex<Area>>,
    size: Size,
    at: Option<(i32, i32)>,
    held: Held,
}

impl DesktopInput {
    fn point(&self, x: u32, y: u32) -> (i32, i32) {
        place::to_screen(*self.area.lock().unwrap_or_else(PoisonError::into_inner), self.size, x, y)
    }

    fn here(&self) -> (i32, i32) {
        self.at.unwrap_or_else(|| self.point(self.size.width / 2, self.size.height / 2))
    }
}

fn button_of(b: Button) -> win::Button {
    match b {
        Button::Left => win::Button::Left,
        Button::Right => win::Button::Right,
        Button::Middle => win::Button::Middle,
    }
}

fn refused(e: &io::Error) -> InputError {
    InputError(e.to_string())
}

impl InputSink for DesktopInput {
    fn pointer(&mut self, x: u32, y: u32) -> Result<(), InputError> {
        let (sx, sy) = self.point(x, y);
        win::move_to(sx, sy).map_err(|e| refused(&e))?;
        self.at = Some((sx, sy));
        Ok(())
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), InputError> {
        let (x, y) = self.here();
        win::button(x, y, button_of(button), down).map_err(|e| refused(&e))?;
        self.held.button(button, down);
        Ok(())
    }

    fn wheel(&mut self, dx: i32, dy: i32) -> Result<(), InputError> {
        let (x, y) = self.here();
        // The facade's `dy` positive scrolls up; Windows' lines positive scroll down.
        win::wheel(Some((x, y)), place::notches(dx), place::notches(dy).saturating_neg()).map_err(|e| refused(&e))
    }

    fn key(&mut self, key: Key, down: bool) -> Result<(), InputError> {
        let vk = key.vk();
        let ext = place::extended(vk);
        let input = if down { win::key_down(vk, ext) } else { win::key_up(vk, ext) };
        win::send(&[input]).map_err(|e| refused(&e))?;
        self.held.key(vk, down);
        Ok(())
    }

    fn text(&mut self, text: &str) -> Result<(), InputError> {
        let target = win::foreground().ok_or_else(|| InputError("no window has the keyboard".into()))?;
        win::type_text(text, target, TYPE_PACE, Instant::now() + TYPE_LIMIT).map_err(|e| refused(&e))
    }
}

impl Drop for DesktopInput {
    fn drop(&mut self) {
        let (keys, buttons) = self.held.take();
        let ups: Vec<_> = keys.into_iter().map(|vk| win::key_up(vk, place::extended(vk))).collect();
        let _ = win::send(&ups);
        for b in buttons {
            let _ = win::release(button_of(b));
        }
    }
}
