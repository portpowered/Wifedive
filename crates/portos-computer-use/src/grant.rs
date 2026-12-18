//! The display grant (computer-use contract §4, "Display grant").
//!
//! A realtime computer-use client (the Wifedive worker) drives the whole of
//! one monitor instead of the windows of an app allowlist. The grant is the
//! policy for that mode, and it lives here in the engine, not in a backend
//! or in the worker: the worker asks [`DisplayGrant::check`] before every
//! pointer step and [`DisplayGrant::check_keys`] before every key step, and
//! tells [`DisplayGrant::on_session_event`] about lock, logoff, revocation
//! and display changes. A backend only reports what it sees: the displays
//! ([`DisplayInfo`]) and a window ([`WindowInfo`]: its root owner, process,
//! monitor and elevation).
//!
//! Everything here is pure: no OS calls, no clock, no IO.
//!
//! The instance setting is `display_grant`: `"off"` (the default),
//! `"primary"`, or `"monitor:<name>"` ([`DisplaySelection::parse`], the one
//! syntax; the Wifedive worker's `display` setting uses it too). It does not
//! change app-allowlist sessions in any way.

use portos_jsonrpc::{RpcError, error_codes};
use serde_json::Value;

use crate::fail;

/// A point in virtual-screen pixels (origin at the primary monitor's top
/// left; other monitors may have negative coordinates).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenPoint {
    pub x: i32,
    pub y: i32,
}

/// A rectangle in virtual-screen pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl ScreenRect {
    #[must_use]
    pub fn contains(&self, p: ScreenPoint) -> bool {
        let (dx, dy) = (i64::from(p.x) - i64::from(self.x), i64::from(p.y) - i64::from(self.y));
        (0..i64::from(self.width)).contains(&dx) && (0..i64::from(self.height)).contains(&dy)
    }
}

/// A native window, as a number (an `HWND` on Windows). Only our own
/// trusted callers supply these (the droid passes its window); they never
/// come from a model or the cloud.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WindowId(pub u64);

/// Whether a window's process runs above our integrity level, where the OS
/// would silently drop our input (Windows UIPI).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Elevation {
    No,
    Yes,
    /// The backend could not tell (the process could not be opened). Treated
    /// as elevated: the grant fails closed.
    Unknown,
}

/// What a backend reports about a window: the one under a point, or the
/// foreground window that keys go to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    /// The root owner (`GetAncestor(hwnd, GA_ROOTOWNER)` on Windows), so an
    /// owned popup, menu or dialog counts as its owner's window.
    pub window_id: WindowId,
    /// The process that owns the window.
    pub process_id: u32,
    /// The application's stable identity (`notepad.exe`), for messages and
    /// the log.
    pub app_id: String,
    pub elevation: Elevation,
    /// The [`DisplayInfo::id`] of the monitor the window is mostly on
    /// (`MonitorFromWindow`), or `None` when unknown. Only key steps use it.
    pub monitor: Option<String>,
}

/// A monitor, as a backend reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayInfo {
    /// The monitor's name (on Windows its device name, `\\.\DISPLAY2`).
    pub id: String,
    pub primary: bool,
    pub bounds: ScreenRect,
}

/// Which monitor `display_grant` names.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DisplaySelection {
    /// No display grant: display sessions are refused.
    #[default]
    Off,
    /// The primary monitor when the session starts.
    Primary,
    /// A monitor by the name the backend reports.
    Monitor(String),
}

impl DisplaySelection {
    /// Parses `"off" | "primary" | "monitor:<name>"`; anything else is
    /// `INVALID_CONFIG` with reason `DISPLAY_INVALID`.
    pub fn parse(text: &str) -> Result<Self, RpcError> {
        match text.strip_prefix("monitor:") {
            _ if text == "off" => Ok(Self::Off),
            _ if text == "primary" => Ok(Self::Primary),
            Some(name) if !name.is_empty() => Ok(Self::Monitor(name.to_owned())),
            _ => Err(fail(
                error_codes::INVALID_CONFIG,
                "DISPLAY_INVALID",
                format!("display {text:?} is not \"off\", \"primary\" or \"monitor:<name>\""),
            )),
        }
    }
}

/// Why a display session ended. Once ended, a grant never resumes: a new
/// session starts with a new grant (contract §4: no automatic resume after
/// lock, logout or revocation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    Locked,
    LoggedOff,
    Revoked,
    DisplayGone,
}

impl EndReason {
    /// The card the droid shows for this end, if any: **Choose a screen**
    /// (`DISPLAY_GRANT_REQUIRED`, CX B6) when the grant was revoked or the
    /// display is gone; none for lock and logoff (CX B7).
    #[must_use]
    pub fn card(self) -> Option<&'static str> {
        match self {
            Self::Revoked | Self::DisplayGone => Some("DISPLAY_GRANT_REQUIRED"),
            Self::Locked | Self::LoggedOff => None,
        }
    }
}

/// What the worker reports to the grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    /// The workstation locked, or another user took the console.
    Lock,
    /// The user is logging off.
    Logoff,
    /// The person turned the grant off (or changed it to another display).
    Revoked,
    /// The display configuration changed; this is the new list.
    DisplaysChanged(Vec<DisplayInfo>),
}

/// The engine's answer to a [`SessionEvent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantDecision {
    /// The display session may go on.
    Continue,
    /// End the display session now and release held input.
    End(EndReason),
}

/// A refused step. Every refusal is `DENIED` (exit code 8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantRefusal {
    /// `display_grant` is off.
    NoGrant,
    /// The granted monitor is not connected (or was never found).
    DisplayGone,
    /// The point, or the foreground window for keys, is not on the granted
    /// monitor.
    OutsideGrant,
    /// The display session ended. Never shown as a card: the end decision
    /// already ended the call (CX B7 for lock and logoff).
    Ended(EndReason),
    /// The target is one of our own windows (the droid, the tray).
    OwnWindow,
    /// The target belongs to an elevated process, or its elevation is
    /// unknown.
    ElevatedTarget { app_id: String },
}

impl GrantRefusal {
    /// The `data.reason` this refusal carries.
    #[must_use]
    pub fn reason(&self) -> &'static str {
        match self {
            Self::NoGrant | Self::DisplayGone | Self::Ended(_) => "DISPLAY_GRANT_REQUIRED",
            Self::OutsideGrant => "OUTSIDE_GRANT",
            Self::OwnWindow => "OWN_WINDOW",
            Self::ElevatedTarget { .. } => "ELEVATED_TARGET",
        }
    }

    fn message(&self) -> String {
        match self {
            Self::NoGrant => "no display is granted: set display_grant in the computer-use instance".into(),
            Self::DisplayGone => "the granted display is not connected; choose a screen".into(),
            Self::OutsideGrant => "the target is not on the granted display".into(),
            Self::Ended(why) => format!("the display session ended ({why:?}); start a new one"),
            Self::OwnWindow => "the target is a Port OS window, which is never controlled".into(),
            Self::ElevatedTarget { app_id } => {
                format!(
                    "{app_id} runs as administrator (or could not be checked), so it cannot be controlled; use it yourself or run it normally"
                )
            }
        }
    }

    /// The typed JSON-RPC error.
    #[must_use]
    pub fn to_rpc_error(&self) -> RpcError {
        let message = self.message();
        match self {
            Self::NoGrant | Self::DisplayGone | Self::Ended(_) => fail(error_codes::DENIED, "DISPLAY_GRANT_REQUIRED", message),
            Self::OutsideGrant => fail(error_codes::DENIED, "OUTSIDE_GRANT", message),
            Self::OwnWindow => fail(error_codes::DENIED, "OWN_WINDOW", message),
            Self::ElevatedTarget { .. } => fail(error_codes::DENIED, "ELEVATED_TARGET", message),
        }
    }
}

impl From<GrantRefusal> for RpcError {
    fn from(r: GrantRefusal) -> Self {
        r.to_rpc_error()
    }
}

/// The display grant of one display session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DisplayGrant {
    monitor: DisplaySelection,
    own_windows: Vec<WindowId>,
    own_processes: Vec<u32>,
    /// The granted monitor once found; its id stays fixed for the session.
    display: Option<DisplayInfo>,
    ended: Option<EndReason>,
}

impl DisplayGrant {
    /// Reads `display_grant` from the instance `[config]`. Absent means off;
    /// a value that is not a valid selection is `INVALID_CONFIG` /
    /// `DISPLAY_INVALID`.
    pub fn from_config(cfg: &Value) -> Result<Self, RpcError> {
        let monitor = match cfg.get("display_grant") {
            None | Some(Value::Null) => DisplaySelection::Off,
            Some(Value::String(s)) => DisplaySelection::parse(s)?,
            Some(other) => DisplaySelection::parse(&other.to_string())?,
        };
        Ok(Self::new(monitor))
    }

    /// A grant of `monitor`, not yet bound to a display.
    #[must_use]
    pub fn new(monitor: DisplaySelection) -> Self {
        Self { monitor, ..Self::default() }
    }

    /// Our own top-level windows (the droid, the tray's window), off limits.
    #[must_use]
    pub fn with_own_windows(mut self, own_windows: Vec<WindowId>) -> Self {
        self.own_windows = own_windows;
        self
    }

    /// Registers another window created by this call.
    pub fn add_own_window(&mut self, window: WindowId) {
        self.own_windows.push(window);
    }

    /// Our own processes (Port OS, the droid): every window they own, popups
    /// and menus included, is off limits.
    #[must_use]
    pub fn with_own_processes(mut self, own_processes: Vec<u32>) -> Self {
        self.own_processes = own_processes;
        self
    }

    /// The monitor the setting names.
    #[must_use]
    pub fn monitor(&self) -> &DisplaySelection {
        &self.monitor
    }

    #[must_use]
    pub fn own_windows(&self) -> &[WindowId] {
        &self.own_windows
    }

    #[must_use]
    pub fn own_processes(&self) -> &[u32] {
        &self.own_processes
    }

    /// Whether the setting grants a display at all.
    #[must_use]
    pub fn is_on(&self) -> bool {
        self.monitor != DisplaySelection::Off
    }

    /// The granted monitor, once [`bind`](Self::bind) found it.
    #[must_use]
    pub fn display(&self) -> Option<&DisplayInfo> {
        self.display.as_ref()
    }

    /// The granted monitor among `displays`. Once bound, it must keep its
    /// id: `primary` does not follow the primary to another screen.
    fn find(&self, displays: &[DisplayInfo]) -> Option<DisplayInfo> {
        let found = match &self.monitor {
            DisplaySelection::Off => None,
            DisplaySelection::Primary => displays.iter().find(|d| d.primary),
            DisplaySelection::Monitor(id) => displays.iter().find(|d| &d.id == id),
        };
        found.filter(|d| self.display.as_ref().is_none_or(|bound| bound.id == d.id)).cloned()
    }

    /// Finds the granted monitor among the displays the backend reports.
    /// Called when the session starts; display changes go through
    /// [`on_session_event`](Self::on_session_event). If the bound monitor is
    /// gone, the session ends ([`EndReason::DisplayGone`]).
    pub fn bind(&mut self, displays: &[DisplayInfo]) -> Result<&DisplayInfo, GrantRefusal> {
        if let Some(why) = self.ended {
            return Err(GrantRefusal::Ended(why));
        }
        if !self.is_on() {
            return Err(GrantRefusal::NoGrant);
        }
        if let Some(found) = self.find(displays) {
            return Ok(self.display.insert(found));
        }
        // A bound monitor that went away never comes back as another.
        if self.display.is_some() {
            self.ended = Some(EndReason::DisplayGone);
        }
        Err(GrantRefusal::DisplayGone)
    }

    /// The bound monitor, if the session may act at all.
    pub(super) fn granted(&self) -> Result<&DisplayInfo, GrantRefusal> {
        if let Some(why) = self.ended {
            return Err(GrantRefusal::Ended(why));
        }
        if !self.is_on() {
            return Err(GrantRefusal::NoGrant);
        }
        self.display.as_ref().ok_or(GrantRefusal::DisplayGone)
    }

    /// Our windows are off limits, and so are elevated ones and ones whose
    /// elevation is unknown.
    fn check_window(&self, w: WindowInfo) -> Result<(), GrantRefusal> {
        if self.own_windows.contains(&w.window_id) || self.own_processes.contains(&w.process_id) {
            return Err(GrantRefusal::OwnWindow);
        }
        if w.elevation != Elevation::No {
            return Err(GrantRefusal::ElevatedTarget { app_id: w.app_id });
        }
        Ok(())
    }

    /// Whether a pointer step at `at`, over the window `under`, is allowed.
    pub fn check(&self, at: ScreenPoint, under: WindowInfo) -> Result<(), GrantRefusal> {
        if !self.granted()?.bounds.contains(at) {
            return Err(GrantRefusal::OutsideGrant);
        }
        self.check_window(under)
    }

    /// A top-level window can be minimized. Its monitor is determined from its
    /// restored placement by the backend, not its off-screen minimized rectangle.
    pub fn check_focus(&self, window: WindowInfo) -> Result<(), GrantRefusal> {
        let display = self.granted()?;
        if window.monitor.as_deref() != Some(display.id.as_str()) {
            return Err(GrantRefusal::OutsideGrant);
        }
        self.check(ScreenPoint { x: display.bounds.x, y: display.bounds.y }, window)
    }

    /// Whether a key step may go to the `foreground` window, which receives
    /// it: the window must be on the granted monitor, not ours, and not
    /// elevated.
    pub fn check_keys(&self, foreground: WindowInfo) -> Result<(), GrantRefusal> {
        let display = self.granted()?;
        if foreground.monitor.as_deref() != Some(display.id.as_str()) {
            return Err(GrantRefusal::OutsideGrant);
        }
        self.check_window(foreground)
    }

    /// Lock, logoff and revocation end the display session; so does the
    /// granted monitor going away (or `primary` moving to another screen).
    /// Once ended, the grant stays ended.
    pub fn on_session_event(&mut self, event: SessionEvent) -> GrantDecision {
        if let Some(why) = self.ended {
            return GrantDecision::End(why);
        }
        let why = match event {
            SessionEvent::Lock => EndReason::Locked,
            SessionEvent::Logoff => EndReason::LoggedOff,
            SessionEvent::Revoked => EndReason::Revoked,
            SessionEvent::DisplaysChanged(displays) => match self.bind(&displays) {
                Ok(_) | Err(GrantRefusal::NoGrant) => return GrantDecision::Continue,
                Err(_) => EndReason::DisplayGone,
            },
        };
        self.ended = Some(why);
        GrantDecision::End(why)
    }
}

#[cfg(test)]
mod tests;
