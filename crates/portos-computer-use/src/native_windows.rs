//! The native Windows backend (computer-use contract §5; architecture plan
//! §8, Windows): visible top-level windows grouped by executable, capture
//! with `PrintWindow`, and input with `SendInput`. The Win32 calls are in
//! `portos-windows-desktop`; this module turns them into the backend seam.
//!
//! It runs in the process that serves the backend, which must be in the
//! user's interactive session: the worker of a daemon the user started, or
//! the user-session helper.
//!
//! What this backend adds to the plugin's policy, without replacing it:
//!
//! - A window is named by an opaque ID that this process assigned, never by
//!   its handle. An ID is bound to the window's process too, so a handle that
//!   Windows reuses for another program's window is a different window.
//! - The geometry epoch hashes the window frame, virtual screen and final
//!   JPEG dimensions. A change in any of them invalidates earlier mappings.
//! - Captures are scaled down to fit 1280×800. Capture pixels map back to
//!   the screen through the frame and scale of the window's last
//!   observation, which must have the same epoch as the action.
//! - Before input, the window is brought to the front and must be the
//!   foreground window. For pointer input, the window must be the one under
//!   every point (not covered by another). Otherwise nothing is sent and the
//!   error asks for a fresh observation.
//!
//! Not yet: the accessibility tree (UI Automation). Observations carry no
//! elements, and element actions are not advertised. An application is
//! identified by its executable's file name (`notepad.exe`), not yet by a
//! verified identity (package family name or signature): for an app found
//! in the Start menu, the program its shortcut or package manifest names
//! (`systemsettings.exe` for Settings). A store app's
//! frame, hosted by `ApplicationFrameHost.exe`, takes the app's own name
//! (`calculatorapp.exe`) while its content is attached; a minimized or
//! suspended one may list as `applicationframehost.exe`.

mod application_lookup;

use application_lookup::{ApplicationInventory, app_id, app_name, launchable, launcher_for};
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portos_windows_desktop::{self as win, Pixels, ScreenRect, TopWindow, WindowHandle, keys};

use crate::OPERATIONS;
use crate::backend::{
    AppRef, BackendCapabilities, BackendError, BackendErrorKind, BackendResult, Button, ComputerBackend, Input, NativeObservation,
    ValidatedAction, WindowRef,
};
use crate::encode::{fit_image, shrink};

/// Captures are scaled down to fit inside this.
const MAX_WIDTH: u32 = 1280;
const MAX_HEIGHT: u32 = 800;
/// How long one Win32 operation may take before the call gives up on it (a
/// window that does not respond can hold up capture or focus).
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// The pause after each key change (a key going down and up, or a modifier
/// going down or up). Programs that read the keyboard's state when they get
/// round to a key (`WinUI` ones, such as the Windows 11 Notepad) misread
/// faster input while they are busy: at 10 ms that Notepad still lost an
/// occasional Shift; at 20 ms, with modifiers held across the characters
/// that share them, it typed exactly. That is about 30 to 50 characters a
/// second.
const KEY_PACE: Duration = Duration::from_millis(20);
/// The most time a typing or key step may take, inside the runtime's default
/// 30 s command timeout. Text longer than a target can take in this time is
/// stopped part way (`OUTCOME_UNKNOWN`, saying how much went in).
const MAX_TYPING: Duration = Duration::from_secs(25);
/// Operations this backend cannot do yet (no UI Automation).
const NOT_YET: [&str; 2] = ["perform-element-action", "set-element-value"];

/// How the last observation of a window maps capture pixels to the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Capture {
    epoch: u64,
    /// The window's frame on screen, which the image covers.
    left: i32,
    top: i32,
    span: (u32, u32),
    /// The image's size as returned. It is smaller than the frame when the
    /// capture was scaled down or the window is DPI-scaled by Windows.
    scaled: (u32, u32),
}

impl Capture {
    fn new(frame: ScreenRect, screen: ScreenRect, scaled: (u32, u32)) -> Self {
        Self { epoch: epoch(frame, screen, scaled), left: frame.left, top: frame.top, span: (frame.width, frame.height), scaled }
    }

    /// Recheck the exact mapping copied from the cache. Another observation
    /// can replace it between the engine's live-window check and this step.
    fn plan(self, frame: ScreenRect, screen: ScreenRect, action: ValidatedAction) -> BackendResult<Step> {
        if self.epoch != action.window.epoch || epoch(frame, screen, self.scaled) != action.window.epoch {
            return Err(not_found("the window, displays or capture size changed since the observation"));
        }
        Step::plan(action.input, &self)
    }

    /// The screen point at the centre of capture pixel (x, y).
    fn to_screen(self, x: u32, y: u32) -> (i32, i32) {
        let map = |v: u32, span: u32, scaled: u32| -> i32 {
            let v = (2 * u64::from(v) + 1) * u64::from(span) / (2 * u64::from(scaled.max(1)));
            i32::try_from(v).unwrap_or(i32::MAX)
        };
        (self.left.saturating_add(map(x, self.span.0, self.scaled.0)), self.top.saturating_add(map(y, self.span.1, self.scaled.1)))
    }
}

#[derive(Default)]
struct State {
    /// (handle, process) → the ID this backend gave the window.
    ids: HashMap<(isize, u32), String>,
    windows: HashMap<String, (WindowHandle, u32)>,
    next: u64,
    captures: HashMap<String, Capture>,
    /// A button a drag pressed and has not released yet.
    held: Option<win::Button>,
    /// Application ID → the Start menu entry `resolve_application` found
    /// it as, which `launch` opens.
    start_menu: HashMap<String, String>,
}

/// The native Windows backend. Cloning shares state.
#[derive(Clone, Default)]
pub struct WindowsBackend {
    state: Arc<Mutex<State>>,
    inventory: ApplicationInventory,
}

fn not_found(message: impl Into<String>) -> BackendError {
    BackendError::new(BackendErrorKind::NotFound, message)
}

fn failed(message: impl Into<String>) -> BackendError {
    BackendError::new(BackendErrorKind::Failed, message)
}

/// Input errors: nothing accepted is a refusal; anything else may have
/// partly happened.
fn input_error(e: &io::Error) -> BackendError {
    if e.kind() == io::ErrorKind::PermissionDenied {
        BackendError::new(BackendErrorKind::Permission, format!("{e}; nothing was sent"))
    } else {
        failed(e.to_string())
    }
}

fn epoch(frame: ScreenRect, screen: ScreenRect, scaled: (u32, u32)) -> u64 {
    let mut h = DefaultHasher::new();
    (frame.left, frame.top, frame.width, frame.height).hash(&mut h);
    (screen.left, screen.top, screen.width, screen.height).hash(&mut h);
    scaled.hash(&mut h);
    h.finish()
}

/// The size an image of `width`×`height` is scaled to: unchanged if it
/// fits in `MAX_WIDTH`×`MAX_HEIGHT`, else the largest that fits with the
/// same aspect ratio.
fn fit(width: u32, height: u32) -> (u32, u32) {
    if width <= MAX_WIDTH && height <= MAX_HEIGHT {
        return (width, height);
    }
    let (w, h) = (u64::from(width), u64::from(height));
    let (mw, mh) = (u64::from(MAX_WIDTH), u64::from(MAX_HEIGHT));
    let (tw, th) = if w * mh >= h * mw { (mw, (h * mw / w).max(1)) } else { ((w * mh / h).max(1), mh) };
    (u32::try_from(tw).unwrap_or(MAX_WIDTH), u32::try_from(th).unwrap_or(MAX_HEIGHT))
}

/// Scales RGB pixels down by averaging the block of source pixels behind
/// each target pixel.
fn downscale(p: &Pixels, tw: u32, th: u32) -> Vec<u8> {
    shrink(p.width, p.height, &p.rgb, tw, th)
}

/// Scale to the display bounds, then fit the JPEG to the inline budget.
fn encode(pixels: &Pixels) -> (u32, u32, Vec<u8>) {
    let (tw, th) = fit(pixels.width, pixels.height);
    fit_image(tw, th, downscale(pixels, tw, th))
}

fn button(b: Button) -> win::Button {
    match b {
        Button::Left => win::Button::Left,
        Button::Right => win::Button::Right,
        Button::Middle => win::Button::Middle,
    }
}

/// What to send, in screen coordinates, worked out before anything is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Click { at: (i32, i32), button: win::Button, count: u32 },
    Move { at: (i32, i32) },
    Drag { path: Vec<(i32, i32)>, button: win::Button },
    Wheel { at: (i32, i32), dx: i32, dy: i32 },
    Type(String),
    Keys(Vec<Vec<keys::Key>>),
}

impl Step {
    fn plan(input: Input, c: &Capture) -> BackendResult<Self> {
        Ok(match input {
            Input::Click { x, y, button: b, count } => Self::Click { at: c.to_screen(x, y), button: button(b), count: u32::from(count) },
            Input::MovePointer { x, y } => Self::Move { at: c.to_screen(x, y) },
            Input::Drag { path, button: b } => Self::Drag { path: path.iter().map(|p| c.to_screen(p.x, p.y)).collect(), button: button(b) },
            Input::Scroll { x, y, dx, dy } => Self::Wheel { at: c.to_screen(x, y), dx, dy },
            Input::TypeText(text) => Self::Type(text),
            Input::PressKeys(names) => Self::Keys(
                names
                    .iter()
                    .map(|n| {
                        keys::chord(n).map_err(|k| {
                            BackendError::new(BackendErrorKind::Unsupported, format!("key {k:?} (in {n:?}) is not one this backend knows"))
                        })
                    })
                    .collect::<BackendResult<_>>()?,
            ),
            Input::ElementAction { .. } | Input::SetElementValue { .. } => {
                return Err(BackendError::new(BackendErrorKind::Unsupported, "element actions need UI Automation, which is not built yet"));
            }
        })
    }

    /// The screen points the pointer goes to, which must all be on the
    /// target window.
    fn points(&self) -> Vec<(i32, i32)> {
        match self {
            Self::Click { at, .. } | Self::Move { at } | Self::Wheel { at, .. } => vec![*at],
            Self::Drag { path, .. } => path.clone(),
            Self::Type(_) | Self::Keys(_) => vec![],
        }
    }

    /// How long the step may take: typing gets time in proportion to its
    /// length (up to three key changes per character), up to `MAX_TYPING`.
    fn time_limit(&self) -> Duration {
        let n = match self {
            Self::Type(text) => text.chars().count(),
            Self::Keys(chords) => chords.len(),
            _ => 0,
        };
        (CALL_TIMEOUT + KEY_PACE * 4 * u32::try_from(n).unwrap_or(u32::MAX)).min(MAX_TYPING)
    }
}

/// Runs a blocking Win32 operation off the async thread, within
/// `CALL_TIMEOUT`.
async fn blocking<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> BackendResult<T> {
    blocking_within(what, CALL_TIMEOUT, f).await
}

/// [`blocking`] with its own time limit.
async fn blocking_within<T: Send + 'static>(what: &str, limit: Duration, f: impl FnOnce() -> T + Send + 'static) -> BackendResult<T> {
    match tokio::time::timeout(limit, tokio::task::spawn_blocking(f)).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(_)) => Err(failed(format!("{what} failed unexpectedly"))),
        Err(_) => Err(failed(format!("{what} did not finish within {}s (is the window responding?)", limit.as_secs()))),
    }
}

impl WindowsBackend {
    /// A backend for this process. Makes the process per-monitor DPI aware,
    /// so every coordinate is in physical pixels.
    #[must_use]
    pub fn new() -> Self {
        win::make_dpi_aware();
        Self::default()
    }

    fn with_state<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        let mut g = match self.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        f(&mut g)
    }

    /// Visible windows of other processes whose executable is known.
    fn listed() -> BackendResult<Vec<(TopWindow, String)>> {
        let own = std::process::id();
        let all = win::top_level_windows().map_err(|e| failed(format!("could not list windows: {e}")))?;
        Ok(all.into_iter().filter(|w| w.pid != own).filter_map(|w| w.exe.as_deref().and_then(app_id).map(|id| (w, id))).collect())
    }

    fn id_for(&self, w: &TopWindow) -> String {
        self.with_state(|s| {
            let key = (w.handle.0, w.pid);
            if let Some(id) = s.ids.get(&key) {
                return id.clone();
            }
            s.next += 1;
            let id = format!("w{}", s.next);
            s.ids.insert(key, id.clone());
            s.windows.insert(id.clone(), (w.handle, w.pid));
            id
        })
    }

    /// The window an ID names, as it is now.
    fn current(&self, window_id: &str) -> BackendResult<TopWindow> {
        let (handle, pid) = self.with_state(|s| s.windows.get(window_id).copied()).ok_or_else(|| not_found("window not found"))?;
        win::window_info(handle).filter(|w| w.pid == pid).ok_or_else(|| not_found("the window has closed"))
    }
}

impl ComputerBackend for WindowsBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            kind: "native".into(),
            operations: OPERATIONS.iter().filter(|o| !NOT_YET.contains(o)).map(|o| (*o).to_owned()).collect(),
            // Windows has no per-app grant for capture or input; what the
            // user's session can reach, this process can.
            screen_capture_permission: true,
            input_control_permission: true,
        }
    }

    fn interactive_session_available(&self) -> bool {
        win::input_desktop_available()
    }

    async fn applications(&self) -> BackendResult<Vec<AppRef>> {
        let mut apps: Vec<AppRef> = Vec::new();
        for (w, id) in Self::listed()? {
            if !apps.iter().any(|a| a.app_id == id) {
                let name = w.exe.as_deref().map_or_default(app_name);
                apps.push(AppRef { app_id: id, name });
            }
        }
        apps.sort_by(|a, b| a.app_id.cmp(&b.app_id));
        Ok(apps)
    }

    async fn windows(&self, app_id: &str) -> BackendResult<Vec<WindowRef>> {
        Ok(self.all_windows().await?.into_iter().filter(|w| w.app_id == app_id).collect())
    }

    /// In `EnumWindows`' order, which is the Z order: the window in front first.
    async fn all_windows(&self) -> BackendResult<Vec<WindowRef>> {
        let screen = win::virtual_screen();
        Ok(Self::listed()?
            .into_iter()
            .map(|(w, id)| {
                let window_id = self.id_for(&w);
                let scaled = self.with_state(|s| s.captures.get(&window_id).map_or_default(|c| c.scaled));
                WindowRef { window_id, app_id: id, title: w.title, epoch: epoch(w.rect, screen, scaled) }
            })
            .collect())
    }

    async fn observe(&self, window_id: &str) -> BackendResult<NativeObservation> {
        let window = self.current(window_id)?;
        if window.minimized {
            return Err(not_found("the window is minimized; computer-use/focus-window restores it"));
        }
        let app = window.exe.as_deref().and_then(app_id).ok_or_else(|| not_found("the window's program is gone"))?;
        let handle = window.handle;
        let captured = blocking("capturing the window", move || {
            win::capture_window(handle).map(|(frame, pixels)| {
                let (w, h, image) = encode(&pixels);
                (frame, (w, h), image)
            })
        })
        .await?;
        let (frame, scaled, image) = captured.map_err(|e| failed(format!("could not capture the window: {e}")))?;
        let capture = Capture::new(frame, win::virtual_screen(), scaled);
        self.with_state(|s| s.captures.insert(window_id.to_owned(), capture));
        Ok(NativeObservation {
            window: Some(WindowRef { window_id: window_id.to_owned(), app_id: app, title: window.title, epoch: capture.epoch }),
            width: scaled.0,
            height: scaled.1,
            image,
            elements: vec![],
        })
    }

    async fn capture_display(&self) -> BackendResult<NativeObservation> {
        let captured = blocking("capturing the display", || win::capture_screen().map(|(_, pixels)| encode(&pixels))).await?;
        let (width, height, image) = captured.map_err(|e| failed(format!("could not capture the display: {e}")))?;
        Ok(NativeObservation { window: None, width, height, image, elements: vec![] })
    }

    async fn act(&self, action: ValidatedAction) -> BackendResult<()> {
        let id = &action.window.window_id;
        let window = self.current(id)?;
        let capture = self.with_state(|s| s.captures.get(id).copied()).ok_or_else(|| not_found("observe the window first"))?;
        let step = capture.plan(window.rect, win::virtual_screen(), action)?;
        let held = match &step {
            Step::Drag { button, .. } => Some(*button),
            _ => None,
        };
        self.with_state(|s| s.held = held.or(s.held));
        let handle = window.handle;
        let limit = step.time_limit();
        // The input stops itself at the deadline; the limit only catches a
        // call that hangs.
        let deadline = Instant::now() + limit;
        let result = blocking_within("sending input", limit + CALL_TIMEOUT, move || send(handle, &step, deadline)).await;
        if held.is_some() && result.as_ref().is_ok_and(Result::is_ok) {
            self.with_state(|s| s.held = None);
        }
        result?
    }

    async fn launch(&self, app_id: &str) -> BackendResult<()> {
        if !launchable(app_id) {
            return Err(BackendError::new(
                BackendErrorKind::Unsupported,
                format!("{app_id:?} is not a program name this backend launches (like notepad.exe)"),
            ));
        }
        // The Start menu entry this name was opened as; else the program
        // the Run dialog finds; else a Start menu entry with this program.
        let remembered = self.with_state(|s| s.start_menu.get(app_id).cloned());
        let program = launcher_for(app_id).to_owned();
        let inventory = self.inventory;
        let launched = blocking("launching", move || {
            if let Some(shell_id) = remembered {
                return win::launch_start_app(&shell_id);
            }
            if (inventory.find_program)(&program).is_none()
                && let Some(entry) = inventory.find_start_app(&program)?
            {
                return win::launch_start_app(&entry.shell_id);
            }
            win::launch(&program)
        });
        launched.await?.map_err(|e| not_found(e.to_string()))
    }

    async fn resolve_application(&self, name: &str) -> BackendResult<AppRef> {
        let said = name.to_owned();
        let inventory = self.inventory;
        // A program the Run dialog finds (App Paths, the search path), else
        // an app the Start menu lists (store apps, per-user installs).
        let found = blocking("finding the application", move || inventory.installed_app(&said))
            .await?
            .map_err(|e| failed(format!("could not read the Start menu: {e}")))?;
        let (app, shell_id) = found.ok_or_else(|| not_found(format!("no installed application is called {name:?}")))?;
        self.with_state(|s| match shell_id {
            Some(id) => s.start_menu.insert(app.app_id.clone(), id),
            None => s.start_menu.remove(&app.app_id),
        });
        Ok(app)
    }

    async fn default_browser(&self) -> BackendResult<AppRef> {
        let path = blocking("finding the default browser", self.inventory.default_browser).await?;
        let path = path.ok_or_else(|| not_found("Windows has no default browser for https links"))?;
        let app_id = app_id(&path)
            .filter(|id| launchable(id))
            .ok_or_else(|| not_found("the default browser is not a program this backend opens"))?;
        let p = path.clone();
        let program_name = self.inventory.program_name;
        let friendly = blocking("finding the default browser", move || program_name(&p)).await?;
        Ok(AppRef { app_id, name: friendly.unwrap_or_else(|| app_name(&path)) })
    }

    async fn open(&self, app_id: &str, url: Option<&str>) -> BackendResult<()> {
        let Some(url) = url else { return self.launch(app_id).await };
        if !launchable(app_id) {
            return Err(BackendError::new(
                BackendErrorKind::Unsupported,
                format!("{app_id:?} is not a program name this backend opens (like chrome.exe)"),
            ));
        }
        // The default browser opens the link through its registration, as
        // a click on it would; another browser gets it as its argument.
        let default = blocking("finding the default browser", self.inventory.default_browser).await?;
        let program = (default.as_deref().and_then(self::app_id).as_deref() != Some(app_id)).then(|| launcher_for(app_id).to_owned());
        let url = url.to_owned();
        blocking("opening the page", move || win::open_url(program.as_deref(), &url)).await?.map_err(|e| not_found(e.to_string()))
    }

    async fn focus(&self, window_id: &str) -> BackendResult<()> {
        let handle = self.current(window_id)?.handle;
        match blocking("focusing the window", move || win::focus(handle)).await? {
            Ok(true) => Ok(()),
            Ok(false) => Err(BackendError::new(BackendErrorKind::Permission, "Windows did not bring the window to the front")),
            Err(e) => Err(not_found(e.to_string())),
        }
    }

    async fn release_input(&self) -> BackendResult<()> {
        let Some(held) = self.with_state(|s| s.held.take()) else { return Ok(()) };
        blocking("releasing input", move || win::release(held)).await?.map_err(|e| input_error(&e))
    }
}

/// Brings the window to the front, checks it is under every pointer point,
/// and sends the step. Nothing is sent unless every check passes.
fn send(handle: WindowHandle, step: &Step, deadline: Instant) -> BackendResult<()> {
    match win::focus(handle) {
        Ok(true) => {}
        Ok(false) => {
            return Err(BackendError::new(BackendErrorKind::Permission, "Windows did not bring the window to the front; nothing was sent"));
        }
        Err(e) => return Err(not_found(e.to_string())),
    }
    if let Some((x, y)) = step.points().into_iter().find(|&(x, y)| win::root_at(x, y) != Some(handle)) {
        return Err(not_found(format!("another window covers ({x}, {y}) on screen; nothing was sent")));
    }
    let sent = match step {
        Step::Click { at, button, count } => win::click(at.0, at.1, *button, *count),
        Step::Move { at } => win::move_to(at.0, at.1),
        Step::Wheel { at, dx, dy } => win::wheel(at.0, at.1, *dx, *dy),
        Step::Type(text) => win::type_text(text, handle, KEY_PACE, deadline),
        Step::Keys(chords) => win::chords(chords, handle, KEY_PACE, deadline),
        Step::Drag { path, button } => drag(path, *button),
    };
    sent.map_err(|e| input_error(&e))
}

fn drag(path: &[(i32, i32)], button: win::Button) -> io::Result<()> {
    let (Some(first), Some(last)) = (path.first(), path.last()) else { return Ok(()) };
    win::button(first.0, first.1, button, true)?;
    let moved = path[1..].iter().try_for_each(|p| win::move_to(p.0, p.1)).and_then(|()| win::button(last.0, last.1, button, false));
    if moved.is_err() {
        let _ = win::release(button);
    }
    moved
}

#[cfg(test)]
mod tests;
