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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Element {
    pub element_id: String,
    pub role: String,
    pub name: String,
    pub actions: Vec<String>,
    pub bounds: Rect,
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
    pub elements: Vec<Element>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Button {
    Left,
    Right,
    Middle,
}

/// Input already validated against a live observation by the plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// On the helper wire: `{"type": "click", "args": {"x": 1, ...}}`, `{"type": "type-text", "args": "hi"}`.
#[serde(tag = "type", content = "args", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum Input {
    Click {
        x: u32,
        y: u32,
        button: Button,
        count: u8,
    },
    /// Moves the pointer without pressing anything.
    MovePointer {
        x: u32,
        y: u32,
    },
    /// Presses `button` at the first point, moves through the rest in order
    /// and releases at the last. A backend releases the button on error.
    Drag {
        path: Vec<Point>,
        button: Button,
    },
    /// Wheel scroll at a point, in lines: positive `dy` scrolls down,
    /// positive `dx` scrolls right.
    Scroll {
        x: u32,
        y: u32,
        dx: i32,
        dy: i32,
    },
    ElementAction {
        element_id: String,
        action: String,
    },
    /// Replaces an editable element's value (its `set-value` action).
    SetElementValue {
        element_id: String,
        value: String,
    },
    TypeText(String),
    PressKeys(Vec<String>),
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
    /// Starts an application by its stable identity. The plugin has already
    /// checked it against the session's allowlist; a backend never takes a
    /// path or arguments from the caller.
    fn launch(&self, app_id: &str) -> impl Future<Output = BackendResult<()>> + Send;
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
    /// Releases held keys and buttons (session end, error, revoke).
    fn release_input(&self) -> impl Future<Output = BackendResult<()>> + Send;
}
