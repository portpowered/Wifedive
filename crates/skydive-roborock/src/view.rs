//! `--view`: a window on this computer showing exactly the panel the agent gets (the robot's
//! camera feed included), a read-only copy of the pictures the call encodes, with the call's status
//! in its title (design 5.3).
//!
//! [`View`] is the shared end: the panel's painter hands it each picture ([`View::show`], through
//! [`crate::app::App::on_frame`]) and the window, on the thread that calls [`View::run_window`],
//! draws the newest one. Closing the window ends only the window, never the run. With
//! `--owner-mic hold`, Space held in the window is the talk key ([`View::talk`]).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::mic::TalkKey;

/// The window's frame rate: the panel is drawn about 30 times a second.
const FPS: usize = 30;
/// How often the window looks again while it is not open yet.
const IDLE: Duration = Duration::from_millis(20);

/// One picture: RGBA rows, `width * 4` bytes each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

struct Shared {
    /// The newest picture not drawn yet.
    newest: Mutex<Option<ViewFrame>>,
    frames: AtomicU64,
    status: Mutex<String>,
    hold: bool,
    talk: TalkKey,
    closed: AtomicBool,
}

/// The viewer. Clones share one window.
#[derive(Clone)]
pub struct View(Arc<Shared>);

impl View {
    /// A viewer; `hold` says Space held in the window is the talk key.
    #[must_use]
    pub fn new(hold: bool) -> View {
        View(Arc::new(Shared {
            newest: Mutex::new(None),
            frames: AtomicU64::new(0),
            status: Mutex::new(String::new()),
            hold,
            talk: TalkKey::default(),
            closed: AtomicBool::new(false),
        }))
    }

    /// Hands the window a picture (RGBA, `width * 4` bytes a row). Cheap: it only replaces the
    /// waiting picture. A buffer too short for its size is ignored.
    pub fn show(&self, width: u32, height: u32, rgba: &[u8]) {
        let len = width as usize * height as usize * 4;
        if rgba.len() < len || self.0.closed.load(Ordering::Relaxed) {
            return;
        }
        let mut newest = self.0.newest.lock().unwrap_or_else(PoisonError::into_inner);
        let mut frame = newest.take().unwrap_or(ViewFrame { width, height, rgba: Vec::new() });
        frame.width = width;
        frame.height = height;
        frame.rgba.clear();
        frame.rgba.extend_from_slice(&rgba[..len]);
        *newest = Some(frame);
        self.0.frames.fetch_add(1, Ordering::Relaxed);
    }

    /// Pictures handed over so far.
    #[must_use]
    pub fn frames(&self) -> u64 {
        self.0.frames.load(Ordering::Relaxed)
    }

    /// The newest picture not drawn yet (taken).
    #[must_use]
    pub fn take(&self) -> Option<ViewFrame> {
        self.0.newest.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// The call's status, shown in the window's title.
    pub fn set_status(&self, status: String) {
        *self.0.status.lock().unwrap_or_else(PoisonError::into_inner) = status;
    }

    /// Held while Space is down in the window (with `hold`).
    #[must_use]
    pub fn talk(&self) -> &TalkKey {
        &self.0.talk
    }

    /// Whether Space held in the window is the talk key (`--owner-mic hold`).
    #[must_use]
    pub fn hold(&self) -> bool {
        self.0.hold
    }

    /// Whether the window was closed (or could not open).
    #[must_use]
    pub fn closed(&self) -> bool {
        self.0.closed.load(Ordering::Acquire)
    }

    /// The window's title now.
    #[must_use]
    pub fn title(&self) -> String {
        let status = self.0.status.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let mut title = String::from("skydive-roborock");
        if !status.is_empty() {
            title.push_str(" · ");
            title.push_str(&status);
        }
        if self.0.hold {
            title.push_str(if self.0.talk.held() { " · talking" } else { " · hold Space to talk" });
        }
        title
    }

    /// Opens the window with the first picture and draws until `done()` holds or the window is
    /// closed; on the calling thread (macOS draws windows only on the main thread).
    ///
    /// # Errors
    /// The window could not be opened (no display); the run goes on without it.
    pub fn run_window(&self, done: impl Fn() -> bool) -> Result<(), String> {
        use minifb::{Key, ScaleMode, Window, WindowOptions};

        let result = (|| {
            let mut window: Option<Window> = None;
            let mut pixels: Vec<u32> = Vec::new();
            let mut title = String::new();
            while !done() {
                let Some(w) = window.as_mut() else {
                    match self.take() {
                        Some(frame) => {
                            let options =
                                WindowOptions { resize: true, scale_mode: ScaleMode::AspectRatioStretch, ..WindowOptions::default() };
                            let mut w = Window::new(&self.title(), frame.width as usize, frame.height as usize, options)
                                .map_err(|e| format!("cannot open the view window: {e}"))?;
                            w.set_target_fps(FPS);
                            draw(&mut w, &frame, &mut pixels)?;
                            window = Some(w);
                        }
                        // Waiting for the first picture (pacing, not a wait for state).
                        None => std::thread::sleep(IDLE),
                    }
                    continue;
                };
                if !w.is_open() {
                    return Ok(());
                }
                match self.take() {
                    Some(frame) => draw(w, &frame, &mut pixels)?,
                    None => w.update(),
                }
                self.0.talk.set(self.0.hold && w.is_key_down(Key::Space));
                let now = self.title();
                if now != title {
                    w.set_title(&now);
                    title = now;
                }
            }
            Ok(())
        })();
        self.0.talk.set(false);
        self.0.closed.store(true, Ordering::Release);
        result
    }
}

/// Draws `frame` (RGBA) as the 0RGB pixels the window takes.
fn draw(window: &mut minifb::Window, frame: &ViewFrame, pixels: &mut Vec<u32>) -> Result<(), String> {
    pixels.clear();
    pixels.extend(frame.rgba.as_chunks::<4>().0.iter().map(|&[r, g, b, _]| (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)));
    window.update_with_buffer(pixels, frame.width as usize, frame.height as usize).map_err(|e| format!("cannot draw the view: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_picture_waits_and_a_short_one_is_ignored() {
        let view = View::new(false);
        view.show(2, 1, &[1, 2, 3, 255, 4, 5, 6, 255]);
        view.show(2, 1, &[9, 9, 9, 255, 8, 8, 8, 255, 7]);
        view.show(2, 2, &[0; 8]);
        assert_eq!(view.frames(), 2);
        assert_eq!(view.take(), Some(ViewFrame { width: 2, height: 1, rgba: vec![9, 9, 9, 255, 8, 8, 8, 255] }));
        assert_eq!(view.take(), None);
    }

    #[test]
    fn the_title_carries_the_status_and_the_talk_key() {
        let view = View::new(false);
        assert_eq!(view.title(), "skydive-roborock");
        view.set_status("idle · actions 3".into());
        assert_eq!(view.title(), "skydive-roborock · idle · actions 3");
        let hold = View::new(true);
        assert_eq!(hold.title(), "skydive-roborock · hold Space to talk");
        hold.talk().set(true);
        assert_eq!(hold.title(), "skydive-roborock · talking");
    }
}
