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
//! - The person's own keyboard and mouse are watched with low-level hooks
//!   while a session is open.
//!
//! Not yet: the accessibility tree (UI Automation). An application is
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
    AppRef, BackendCapabilities, BackendError, BackendErrorKind, BackendResult, Button, ComputerBackend, Input, NativeObservation, Point,
    ValidatedAction, WindowRef,
};
use crate::encode::{fit_image, shrink};

/// Captures are scaled down to fit inside this.
const MAX_WIDTH: u32 = 1280;
const MAX_HEIGHT: u32 = 800;
/// Limit for reads and the time available to start an input after native lookups.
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
        // While dragging, positions are of the picture the drag began in,
        // wherever the window is by now.
        let dragging = matches!(action.input, Input::MovePointer { dragging: true, .. });
        let release = matches!(action.input, Input::ButtonUp(_) | Input::KeyUp(_));
        if dragging || release {
            return Step::plan(action.input, &self);
        }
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
    /// Buttons and keys this backend holds down.
    buttons: Vec<win::Button>,
    keys: Vec<keys::Key>,
    /// Application ID → the Start menu entry `resolve_application` found
    /// it as, which `launch` opens.
    start_menu: HashMap<String, String>,
}

/// The watch on the person's own input, and when it last saw some.
#[derive(Default)]
struct Person {
    monitor: Option<win::ActivityMonitor>,
    last: Arc<Mutex<Option<Instant>>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The native Windows backend. Cloning shares state.
#[derive(Clone, Default)]
pub struct WindowsBackend {
    state: Arc<Mutex<State>>,
    /// Kept across blocking calls, including a typing call that times out.
    typing: Arc<Mutex<win::TypingState>>,
    person: Arc<Mutex<Person>>,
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
    Click { at: Option<(i32, i32)>, button: win::Button, count: u32 },
    Move { to: (i32, i32), dragging: bool },
    Button { button: win::Button, down: bool },
    Wheel { at: Option<(i32, i32)>, dx: i32, dy: i32 },
    Type(String),
    Keys(Vec<Vec<keys::Key>>),
    Key { key: keys::Key, down: bool },
}

fn unknown_key(key: &str, name: &str) -> BackendError {
    BackendError::new(BackendErrorKind::Unsupported, format!("key {key:?} (in {name:?}) is not one this backend knows"))
}

impl Step {
    fn plan(input: Input, c: &Capture) -> BackendResult<Self> {
        let point = |p: Point| c.to_screen(p.x, p.y);
        let key = |name: &str| keys::virtual_key(name).ok_or_else(|| unknown_key(name, name));
        Ok(match input {
            Input::Click { at, button: b, count } => Self::Click { at: at.map(point), button: button(b), count: u32::from(count) },
            Input::MovePointer { to, dragging } => Self::Move { to: point(to), dragging },
            Input::ButtonDown(b) => Self::Button { button: button(b), down: true },
            Input::ButtonUp(b) => Self::Button { button: button(b), down: false },
            Input::Scroll { at, dx, dy } => Self::Wheel { at: at.map(point), dx, dy },
            Input::TypeText(text) => Self::Type(text),
            Input::PressKeys(names) => {
                Self::Keys(names.iter().map(|n| keys::chord(n).map_err(|k| unknown_key(&k, n))).collect::<BackendResult<_>>()?)
            }
            Input::KeyDown(name) => Self::Key { key: key(&name)?, down: true },
            Input::KeyUp(name) => Self::Key { key: key(&name)?, down: false },
        })
    }

    /// A release harms no window, so it is sent whatever is in front.
    fn is_release(&self) -> bool {
        matches!(self, Self::Button { down: false, .. } | Self::Key { down: false, .. })
    }

    /// Where the pointer acts, which must be on the target window: the point
    /// the step moves to, or where the pointer is.
    fn point(&self) -> Option<(i32, i32)> {
        match self {
            Self::Click { at, .. } | Self::Wheel { at, .. } => at.or_else(win::cursor_position),
            Self::Move { to, .. } => Some(*to),
            Self::Button { .. } => win::cursor_position(),
            Self::Type(_) | Self::Keys(_) | Self::Key { .. } => None,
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

/// A slow read can safely finish in the background.
async fn read<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> BackendResult<T> {
    tokio::time::timeout(CALL_TIMEOUT, blocking(what, f))
        .await
        .map_err(|_| failed(format!("{what} did not finish within {}s (is the window responding?)", CALL_TIMEOUT.as_secs())))?
}

/// A timed-out `JoinHandle` detaches the Win32 call. The engine needs to own
/// the writer until the call returns, even when the host has given up.
async fn blocking<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> BackendResult<T> {
    tokio::task::spawn_blocking(f).await.map_err(|_| failed(format!("{what} failed unexpectedly")))
}

fn before_deadline(deadline: Instant) -> BackendResult<()> {
    if Instant::now() >= deadline {
        return Err(failed("the deadline for sending input expired"));
    }
    Ok(())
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

    /// Starts an application the plugin allowed, by its ID.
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
        let deadline = Instant::now() + CALL_TIMEOUT;
        blocking("launching", move || {
            let shell_id = if remembered.is_none() && (inventory.find_program)(&program).is_none() {
                inventory.find_start_app(&program).map_err(|e| not_found(e.to_string()))?.map(|entry| entry.shell_id)
            } else {
                remembered
            };
            before_deadline(deadline)?;
            shell_id.as_deref().map_or_else(|| win::launch(&program), win::launch_start_app).map_err(|e| not_found(e.to_string()))
        })
        .await?
    }
}

impl ComputerBackend for WindowsBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            kind: "native".into(),
            operations: OPERATIONS.map(str::to_owned).to_vec(),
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
        let captured = read("capturing the window", move || {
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
        })
    }

    async fn capture_display(&self) -> BackendResult<NativeObservation> {
        let captured = read("capturing the display", || win::capture_screen().map(|(_, pixels)| encode(&pixels))).await?;
        let (width, height, image) = captured.map_err(|e| failed(format!("could not capture the display: {e}")))?;
        Ok(NativeObservation { window: None, width, height, image })
    }

    async fn act(&self, action: ValidatedAction) -> BackendResult<()> {
        let started = Instant::now();
        let id = &action.window.window_id;
        let window = self.current(id)?;
        let capture = self.with_state(|s| s.captures.get(id).copied()).ok_or_else(|| not_found("observe the window first"))?;
        let step = capture.plan(window.rect, win::virtual_screen(), action)?;
        let handle = window.handle;
        let deadline = started + step.time_limit();
        let backend = self.clone();
        blocking("sending input", move || send(&backend, handle, &step, deadline)).await?
    }

    async fn resolve_application(&self, name: &str) -> BackendResult<AppRef> {
        let said = name.to_owned();
        let inventory = self.inventory;
        // A program the Run dialog finds (App Paths, the search path), else
        // an app the Start menu lists (store apps, per-user installs).
        let found = read("finding the application", move || inventory.installed_app(&said))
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
        let path = read("finding the default browser", self.inventory.default_browser).await?;
        let path = path.ok_or_else(|| not_found("Windows has no default browser for https links"))?;
        let app_id = app_id(&path)
            .filter(|id| launchable(id))
            .ok_or_else(|| not_found("the default browser is not a program this backend opens"))?;
        let p = path.clone();
        let program_name = self.inventory.program_name;
        let friendly = read("finding the default browser", move || program_name(&p)).await?;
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
        let deadline = Instant::now() + CALL_TIMEOUT;
        let default = read("finding the default browser", self.inventory.default_browser).await?;
        let program = (default.as_deref().and_then(self::app_id).as_deref() != Some(app_id)).then(|| launcher_for(app_id).to_owned());
        let url = url.to_owned();
        blocking("opening the page", move || {
            before_deadline(deadline)?;
            win::open_url(program.as_deref(), &url).map_err(|e| not_found(e.to_string()))
        })
        .await?
    }

    async fn focus(&self, window_id: &str) -> BackendResult<()> {
        let deadline = Instant::now() + CALL_TIMEOUT;
        let handle = self.current(window_id)?.handle;
        blocking("focusing the window", move || {
            before_deadline(deadline)?;
            match win::focus(handle) {
                Ok(true) => Ok(()),
                Ok(false) => Err(BackendError::new(BackendErrorKind::Permission, "Windows did not bring the window to the front")),
                Err(e) => Err(not_found(e.to_string())),
            }
        })
        .await?
    }

    async fn watch_person(&self, watch: bool) {
        let person = Arc::clone(&self.person);
        // Starting waits for the hooks, and stopping joins their thread.
        let _ = tokio::task::spawn_blocking(move || {
            let mut p = lock(&person);
            if !watch {
                *p = Person::default();
            } else if p.monitor.is_none() {
                let last = Arc::clone(&p.last);
                match win::ActivityMonitor::start(move || *lock(&last) = Some(Instant::now())) {
                    Ok(m) => p.monitor = Some(m),
                    Err(e) => eprintln!("computer use: cannot tell when the person uses the keyboard or mouse: {e}"),
                }
            }
        })
        .await;
    }

    async fn person_idle(&self) -> Option<u64> {
        let last = Arc::clone(&lock(&self.person).last);
        let at = (*lock(&last))?;
        u64::try_from(at.elapsed().as_millis()).ok()
    }

    async fn release_input(&self) -> BackendResult<()> {
        let (mut buttons, mut held) = self.with_state(|s| (s.buttons.clone(), s.keys.clone()));
        // A partial batch may have left a key down only in the typist.
        let typing = Arc::clone(&self.typing);
        let (buttons, held, result) = blocking("releasing input", move || {
            // One failed release must not strand the other keys and buttons.
            let mut result = Ok(());
            let mut unconfirmed = |sent: io::Result<()>| match sent {
                Ok(()) => false,
                Err(error) => {
                    result = Err(error);
                    true
                }
            };
            held.reverse();
            held.retain(|k| unconfirmed(win::key(*k, false)));
            held.reverse();
            buttons.retain(|b| unconfirmed(win::release(*b)));
            let typed = lock(&typing).release();
            (buttons, held, result.and(typed))
        })
        .await?;
        self.with_state(|s| {
            s.buttons = buttons;
            s.keys = held;
        });
        result.map_err(|e| failed(e.to_string()))
    }
}

/// Brings the window to the front, checks it is where the pointer acts,
/// and sends the step. Nothing is sent unless every check passes. While
/// dragging, the focus is left alone; a release is sent as it is.
fn send(backend: &WindowsBackend, handle: WindowHandle, step: &Step, deadline: Instant) -> BackendResult<()> {
    if !step.is_release() {
        before_deadline(deadline)?;
        if !matches!(step, Step::Move { dragging: true, .. }) {
            match win::focus(handle) {
                Ok(true) => {}
                Ok(false) => {
                    return Err(BackendError::new(
                        BackendErrorKind::Permission,
                        "Windows did not bring the window to the front; nothing was sent",
                    ));
                }
                Err(e) => return Err(not_found(e.to_string())),
            }
        }
        if let Some((x, y)) = step.point().filter(|&(x, y)| win::root_at(x, y) != Some(handle)) {
            return Err(not_found(format!("another window covers ({x}, {y}) on screen; nothing was sent")));
        }
        // Focus and hit testing can block. A late check cannot start a fresh press.
        before_deadline(deadline)?;
    }
    // Track a press only after preflight. Otherwise a failed preflight
    // could cause cleanup to release a key belonging to the user.
    backend.with_state(|s| match step {
        Step::Button { button, down: true } => s.buttons.push(*button),
        Step::Key { key, down: true } => s.keys.push(*key),
        _ => {}
    });
    let sent = match step {
        Step::Click { at, button, count } => win::click(*at, *button, *count),
        Step::Move { to, .. } => win::move_to(to.0, to.1),
        Step::Button { button, down: true } => win::press(*button),
        Step::Button { button, down: false } => win::release(*button),
        Step::Wheel { at, dx, dy } => win::wheel(*at, *dx, *dy),
        Step::Type(text) => win::type_text_tracked(text, handle, KEY_PACE, deadline, &mut lock(&backend.typing)),
        Step::Keys(chords) => win::chords_tracked(chords, handle, KEY_PACE, deadline, &mut lock(&backend.typing)),
        Step::Key { key, down } => win::key(*key, *down),
    };
    let result = sent.map_err(|e| input_error(&e));
    // Released, or refused before anything was sent: not held.
    let gone = match &result {
        Ok(()) => step.is_release(),
        Err(e) => !step.is_release() && e.kind != BackendErrorKind::Failed,
    };
    backend.with_state(|s| match step {
        Step::Button { button, .. } if gone => s.buttons.retain(|b| b != button),
        Step::Key { key, .. } if gone => s.keys.retain(|k| k != key),
        // A partial SendInput batch can end with the button down.
        Step::Click { button, .. } if !gone && result.is_err() && !s.buttons.contains(button) => s.buttons.push(*button),
        _ => {}
    });
    result
}

#[cfg(test)]
mod tests;
