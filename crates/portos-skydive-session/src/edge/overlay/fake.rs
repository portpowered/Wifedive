//! A recording, offscreen surface for calls with synthetic media. No desktop APIs.
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use portos_skydive_input::coords::{DisplayRect, Mapper};
use portos_skydive_input::executor::EpochMaps;
use portos_skydive_overlay::window::{Rect, WindowSurface, WindowTeardown};
use portos_skydive_overlay::{Command, Point, Pt, Rgba, Tool};
use portos_skydive_transport::profile::Size;

use super::{OverlayStart, OverlayThread};

const HISTORY: usize = 256;

#[derive(Clone, PartialEq)]
pub enum Recorded {
    Draw { tool: String, gesture: Option<String>, points: Vec<Pt>, speed: Option<f64>, text: Option<String> },
    Angle(Point, f64),
    Clear { empty: bool },
    Review(bool),
}

/// Told of each label (`text1`) the model draws.
pub type LabelTap = Box<dyn FnMut(&str) + Send>;

#[derive(Clone, Default)]
pub struct FakeOverlay(Arc<Mutex<Surface>>, Option<Arc<Mutex<LabelTap>>>);

#[derive(Default)]
struct Surface {
    messages: VecDeque<Recorded>,
    // Only the last upload is retained, independently of the metadata history.
    upload: Option<Arc<Rgba>>,
    visible: bool,
    /// Each time the window was shown (`true`) or hidden (`false`), in order.
    shown: VecDeque<bool>,
    /// Whether a window opened through [`OverlayStart`] has been closed: its surface dropped.
    closed: bool,
}

impl FakeOverlay {
    /// A surface that tells `labels` the text of each `text1` label once it is drawn: not its
    /// previews, and not one with no text. Runs on the overlay's thread: return quickly.
    #[must_use]
    pub fn with_labels(labels: Arc<Mutex<LabelTap>>) -> FakeOverlay {
        FakeOverlay(Arc::default(), Some(labels))
    }

    #[must_use]
    pub fn messages(&self) -> Vec<Recorded> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).messages.iter().cloned().collect()
    }

    /// The last uploaded pixels while the window is visible.
    #[must_use]
    pub fn pixels(&self) -> Option<Arc<Rgba>> {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.upload.clone().filter(|_| state.visible)
    }

    /// Each change of the window's visibility, oldest first: `true` shown, `false` hidden.
    #[must_use]
    pub fn shown(&self) -> Vec<bool> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).shown.iter().copied().collect()
    }

    /// Whether the window the call opened is closed, as a real one is destroyed.
    #[must_use]
    pub fn closed(&self) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).closed
    }

    fn record(&self, msg: Recorded) {
        let events = &mut self.0.lock().unwrap_or_else(PoisonError::into_inner).messages;
        if events.len() >= HISTORY {
            events.pop_front();
        }
        events.push_back(msg);
    }
}

impl OverlayStart for FakeOverlay {
    fn start(self: Box<Self>, screen: Size) -> io::Result<OverlayThread> {
        let rect = Rect { left: 0, top: 0, width: screen.width, height: screen.height };
        let display = DisplayRect::new(0, 0, rect.width, rect.height, portos_skydive_media::BASE_DPI);
        let maps = Arc::new(EpochMaps::new());
        maps.set(Mapper::new(display).ok_or(io::ErrorKind::InvalidInput)?);
        OverlayThread::start_fake(rect, maps, Opened(*self))
    }
}

/// The window a call opened: closed when the overlay thread drops it.
struct Opened(FakeOverlay);

impl Drop for Opened {
    fn drop(&mut self) {
        (self.0).0.lock().unwrap_or_else(PoisonError::into_inner).closed = true;
    }
}

impl WindowSurface for Opened {
    fn hwnd(&self) -> usize {
        self.0.hwnd()
    }
    fn update(&mut self, rect: Rect, pixels: &Rgba, valid: &dyn Fn() -> bool) -> io::Result<()> {
        self.0.update(rect, pixels, valid)
    }
    fn set_visible(&mut self, visible: bool) -> io::Result<()> {
        self.0.set_visible(visible)
    }
    fn teardown(&self) -> WindowTeardown {
        self.0.teardown()
    }
    fn cursor_position(&self) -> Option<(i32, i32)> {
        self.0.cursor_position()
    }
    fn presented(&mut self, cmd: &Command<'_>, empty: bool) {
        self.0.presented(cmd, empty);
    }
    fn review_changed(&mut self, showing: bool) {
        self.0.review_changed(showing);
    }
}

impl WindowSurface for FakeOverlay {
    fn hwnd(&self) -> usize {
        0
    }

    fn update(&mut self, _: Rect, pixels: &Rgba, valid: &dyn Fn() -> bool) -> io::Result<()> {
        if !valid() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        self.0.lock().unwrap_or_else(PoisonError::into_inner).upload = Some(Arc::new(pixels.clone()));
        Ok(())
    }

    fn set_visible(&mut self, visible: bool) -> io::Result<()> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if state.visible != visible {
            if state.shown.len() >= HISTORY {
                state.shown.pop_front();
            }
            state.shown.push_back(visible);
        }
        state.visible = visible;
        Ok(())
    }
    fn teardown(&self) -> WindowTeardown {
        Arc::new(|_| true)
    }
    fn cursor_position(&self) -> Option<(i32, i32)> {
        Some((0, 0))
    }

    fn presented(&mut self, cmd: &Command<'_>, empty: bool) {
        if let Command::Ink(ink) = cmd
            && Tool::parse(ink.tool) == Some(Tool::Text1)
            && let Some(text) = ink.text.filter(|t| !t.is_empty())
            && let Some(labels) = &self.1
        {
            (labels.lock().unwrap_or_else(PoisonError::into_inner))(text);
        }
        self.record(match cmd {
            Command::Ink(ink) => Recorded::Draw {
                tool: ink.tool.into(),
                gesture: ink.gesture.map(str::to_owned),
                points: ink.points.to_vec(),
                speed: ink.speed,
                text: ink.text.map(str::to_owned),
            },
            Command::Clear => Recorded::Clear { empty },
            Command::Angle { at, degrees } => Recorded::Angle(*at, *degrees),
        });
    }

    fn review_changed(&mut self, showing: bool) {
        self.record(Recorded::Review(showing));
    }
}
