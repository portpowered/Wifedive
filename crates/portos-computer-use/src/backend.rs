//! The native backend seam (computer-use contract §5).
//!
//! Policy (sessions, allowlists, observation binding, stale detection,
//! media limits, per-session serial input) lives in the plugin and is the
//! same for every backend. A backend only enumerates, captures and injects.

use std::future::Future;

use serde::{Deserialize, Serialize};

/// A pixel rectangle in capture coordinates (zero-based, origin top-left).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    #[must_use]
    pub fn contains(&self, x: u32, y: u32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppRef {
    /// Stable identity: bundle or package ID, or verified executable identity.
    pub app_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowRef {
    /// Opaque, ephemeral ID; never an OS handle accepted from callers.
    pub window_id: String,
    pub app_id: String,
    pub title: String,
    /// Changes whenever geometry or display configuration changes, which
    /// invalidates coordinates from earlier observations.
    pub epoch: u64,
}

/// One capture of a window (or of the display for `snapshot`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeObservation {
    pub window: Option<WindowRef>,
    pub width: u32,
    pub height: u32,
    /// The capture as PNG or JPEG bytes; [`image_mime`](crate::encode::image_mime) tells which.
    #[serde(with = "crate::remote::base64_bytes", alias = "png")]
    pub image: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Button {
    Left,
    Right,
    Middle,
}

/// One step of input, already validated against a live observation by the
/// plugin. Timing, repetition across a hold and what stays down are the
/// plugin's: it turns `perform-actions` into these, and a backend does each
/// one at once.
///
/// On the helper wire: `{"type": "scroll", "args": {"dx": 0, ...}}`, `{"type": "type-text", "args": "hi"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "args", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum Input {
    /// Clicks `count` times at `at`, or where the pointer is.
    Click {
        at: Option<Point>,
        button: Button,
        count: u8,
    },
    /// Moves the pointer. With `dragging`, a button is down and the window
    /// may be moving with the pointer, so only that no other window is at
    /// the point is checked.
    MovePointer {
        to: Point,
        dragging: bool,
    },
    /// Presses a button where the pointer is and leaves it down.
    ButtonDown(Button),
    /// Lets go of a button. Never refused: a release harms no window.
    ButtonUp(Button),
    /// Wheel scroll at `at`, or where the pointer is, in notches: positive
    /// `dy` scrolls down, positive `dx` scrolls right.
    Scroll {
        at: Option<Point>,
        dx: i32,
        dy: i32,
    },
    TypeText(String),
    /// Presses and releases chords (`"ctrl+a"`) one after another.
    PressKeys(Vec<String>),
    /// Presses a key and leaves it down.
    KeyDown(String),
    /// Lets go of a key. Never refused.
    KeyUp(String),
}

/// A point in capture pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub x: u32,
    pub y: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidatedAction {
    pub window: WindowRef,
    pub input: Input,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendErrorKind {
    NotFound,
    Unsupported,
    /// The OS has not granted capture or input permission.
    Permission,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendError {
    pub kind: BackendErrorKind,
    pub message: String,
}

impl BackendError {
    pub fn new(kind: BackendErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into() }
    }
}

pub type BackendResult<T> = Result<T, BackendError>;

/// What a backend can do on this OS. Only these operations are advertised.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackendCapabilities {
    pub kind: String,
    pub operations: Vec<String>,
    pub screen_capture_permission: bool,
    pub input_control_permission: bool,
}

pub trait ComputerBackend: Send + Sync + 'static {
    fn capabilities(&self) -> BackendCapabilities;
    /// Whether the interactive session can be reached at all (a helper that
    /// is gone, a locked screen). `false` means no capture or input is even
    /// attempted. In-process backends are always reachable.
    fn interactive_session_available(&self) -> bool {
        true
    }
    fn applications(&self) -> impl Future<Output = BackendResult<Vec<AppRef>>> + Send;
    fn windows(&self, app_id: &str) -> impl Future<Output = BackendResult<Vec<WindowRef>>> + Send;
    /// Every application's windows, the one in front first where the backend
    /// knows the order (a backend that does not lists them by application).
    fn all_windows(&self) -> impl Future<Output = BackendResult<Vec<WindowRef>>> + Send {
        async move {
            let mut all = Vec::new();
            for app in self.applications().await? {
                all.extend(self.windows(&app.app_id).await?);
            }
            Ok(all)
        }
    }
    fn observe(&self, window_id: &str) -> impl Future<Output = BackendResult<NativeObservation>> + Send;
    /// Captures the whole display (`snapshot/get-snapshot`).
    fn capture_display(&self) -> impl Future<Output = BackendResult<NativeObservation>> + Send;
    fn act(&self, action: ValidatedAction) -> impl Future<Output = BackendResult<()>> + Send;
    /// Finds an installed application by the name a person would use
    /// (`chrome`, `Google Chrome`, `notepad.exe`) and reports its stable
    /// identity, or `NotFound`. It starts nothing: the plugin decides
    /// whether the application may be opened.
    fn resolve_application(&self, name: &str) -> impl Future<Output = BackendResult<AppRef>> + Send;
    /// The application that opens web pages by default, or `NotFound`.
    fn default_browser(&self) -> impl Future<Output = BackendResult<AppRef>> + Send;
    /// Opens an application that [`resolve_application`] or
    /// [`default_browser`] reported and the plugin allowed, with an
    /// `http`/`https` URL the plugin checked when one is given. Nothing
    /// else is passed to the application.
    ///
    /// [`resolve_application`]: ComputerBackend::resolve_application
    /// [`default_browser`]: ComputerBackend::default_browser
    fn open(&self, app_id: &str, url: Option<&str>) -> impl Future<Output = BackendResult<()>> + Send;
    /// Brings a window to the front.
    fn focus(&self, window_id: &str) -> impl Future<Output = BackendResult<()>> + Send;
    /// Starts or stops watching the person's own keyboard and mouse. A
    /// backend that cannot watch does nothing.
    fn watch_person(&self, watch: bool) -> impl Future<Output = ()> + Send;
    /// How long ago the person last used the keyboard or mouse, in
    /// milliseconds, while watched. Injected input, ours or another
    /// program's, does not count. `None`: not since the watch began, or not
    /// known here.
    fn person_idle(&self) -> impl Future<Output = Option<u64>> + Send;
    /// Lets go of every key and button this backend holds down.
    fn release_input(&self) -> impl Future<Output = BackendResult<()>> + Send;
}
