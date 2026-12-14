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
//! - The geometry epoch is a hash of the window's frame and the virtual
//!   screen: moving or resizing the window, or changing displays, makes
//!   earlier observations stale.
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

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portos_windows_desktop::{self as win, Pixels, ScreenRect, TopWindow, WindowHandle, keys};

use crate::OPERATIONS;
use crate::backend::{
    AppRef, BackendCapabilities, BackendError, BackendErrorKind, BackendResult, Button, ComputerBackend, Input, NativeObservation,
    ValidatedAction, WindowRef,
};
use crate::encode::png_rgb;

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

/// The stable application ID for an executable: its file name, lowercase.
fn app_id(exe: &Path) -> Option<String> {
    Some(exe.file_name()?.to_string_lossy().to_lowercase())
}

fn app_name(exe: &Path) -> String {
    exe.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned())
}

/// Only bare executable names are launched: no paths, no arguments.
fn launchable(app_id: &str) -> bool {
    app_id.len() <= 64
        && app_id.strip_suffix(".exe").is_some_and(|stem| {
            !stem.is_empty() && stem.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        })
}

/// Names people use for programs whose file name differs.
const ALIASES: [(&str, &str); 14] = [
    ("google chrome", "chrome"),
    ("microsoft edge", "msedge"),
    ("edge", "msedge"),
    ("mozilla firefox", "firefox"),
    ("file explorer", "explorer"),
    ("windows explorer", "explorer"),
    ("calculator", "calc"),
    ("paint", "mspaint"),
    ("microsoft word", "winword"),
    ("word", "winword"),
    ("microsoft excel", "excel"),
    ("microsoft powerpoint", "powerpnt"),
    ("powerpoint", "powerpnt"),
    ("visual studio code", "code"),
];

/// Programs that only start another: Windows 11's `calc.exe` starts the
/// Calculator app, whose windows belong to `calculatorapp.exe`. The app is
/// known (and allowed) by the program its windows report, and started
/// through the launcher, which is the one on the PATH.
const LAUNCHERS: [(&str, &str); 1] = [("calculatorapp.exe", "calc.exe")];

/// The program that starts `app_id`: its launcher, or itself.
fn launcher_for(app_id: &str) -> &str {
    LAUNCHERS.iter().find(|(app, _)| *app == app_id).map_or(app_id, |(_, launcher)| launcher)
}

/// The program whose windows `program` opens: the app a launcher starts,
/// or itself.
fn app_for(program: &str) -> &str {
    LAUNCHERS.iter().find(|(_, launcher)| *launcher == program).map_or(program, |(app, _)| app)
}

/// The program file a person means by `name`: `chrome`, `Chrome.exe` and
/// `Google Chrome` all mean `chrome.exe`. `None` when it cannot be a bare
/// program name.
fn program_for(name: &str) -> Option<String> {
    let lower = name.trim().to_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower).trim();
    let stem = ALIASES.iter().find(|(alias, _)| *alias == stem).map_or(stem, |(_, program)| program);
    let program = format!("{stem}.exe");
    launchable(&program).then_some(program)
}

/// How closely a name the Start menu shows matches the name a person
/// said: 0 the same, 1 the same once a leading `Microsoft ` or `Windows `
/// is left off either (`Teams` for `Microsoft Teams`). Case and spacing do
/// not count.
fn name_rank(said: &str, shown: &str) -> Option<u8> {
    let plain = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let short = |s: &str| {
        let s = s.strip_prefix("microsoft ").or_else(|| s.strip_prefix("windows ")).unwrap_or(s);
        s.to_owned()
    };
    let (said, shown) = (plain(said), plain(shown));
    if said.is_empty() {
        None
    } else if said == shown {
        Some(0)
    } else if short(&said) == short(&shown) {
        Some(1)
    } else {
        None
    }
}

/// A Start menu entry that is a program: its application ID (the program
/// file its windows have, such as `systemsettings.exe`), the name the
/// Start menu shows, and the ID the shell opens it by.
struct StartEntry {
    app_id: String,
    name: String,
    shell_id: String,
}

fn start_entry(app: &win::StartApp) -> Option<StartEntry> {
    let app_id = app.exe().as_deref().and_then(app_id).filter(|id| launchable(id))?;
    Some(StartEntry { app_id, name: app.name.clone(), shell_id: app.id.clone() })
}

/// The Start menu entry a person means by `name`: the first one whose name
/// matches best, else one whose program is the program `name` means
/// (`ms-teams`, `systemsettings.exe`). Entries that are not programs (web
/// links, documents, folders) are skipped. Reads the Start menu; starts
/// nothing.
fn find_start_app(name: &str) -> io::Result<Option<StartEntry>> {
    let apps = win::start_apps()?;
    let mut named: Vec<(u8, &win::StartApp)> = apps.iter().filter_map(|a| name_rank(name, &a.name).map(|rank| (rank, a))).collect();
    named.sort_by_key(|(rank, _)| *rank);
    if let Some(entry) = named.into_iter().find_map(|(_, a)| start_entry(a)) {
        return Ok(Some(entry));
    }
    let Some(program) = program_for(name) else { return Ok(None) };
    Ok(apps.iter().filter_map(start_entry).find(|e| e.app_id == program))
}

fn epoch(frame: ScreenRect, screen: ScreenRect) -> u64 {
    let mut h = DefaultHasher::new();
    (frame.left, frame.top, frame.width, frame.height).hash(&mut h);
    (screen.left, screen.top, screen.width, screen.height).hash(&mut h);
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
    if (tw, th) == (p.width, p.height) {
        return p.rgb.clone();
    }
    let (sw, sh) = (p.width as usize, p.height as usize);
    let (tw, th) = (tw as usize, th as usize);
    let mut out = Vec::with_capacity(tw * th * 3);
    for ty in 0..th {
        let (y0, y1) = (ty * sh / th, ((ty + 1) * sh / th).max(ty * sh / th + 1).min(sh));
        for tx in 0..tw {
            let (x0, x1) = (tx * sw / tw, ((tx + 1) * sw / tw).max(tx * sw / tw + 1).min(sw));
            let mut sum = [0u64; 3];
            for y in y0..y1 {
                let row = &p.rgb[(y * sw + x0) * 3..(y * sw + x1) * 3];
                for px in row.as_chunks::<3>().0 {
                    for c in 0..3 {
                        sum[c] += u64::from(px[c]);
                    }
                }
            }
            let n = ((y1 - y0) * (x1 - x0)).max(1) as u64;
            out.extend(sum.map(|s| u8::try_from(s / n).unwrap_or(u8::MAX)));
        }
    }
    out
}

/// The largest PNG the engine sends inline: its base64 limit, decoded.
const MAX_PNG: usize = crate::MAX_INLINE_MEDIA / 4 * 3;
/// Captures are not made narrower than this to fit `MAX_PNG`.
const MIN_WIDTH: u32 = 320;

/// A capture, scaled and encoded. A busy window (a web page full of
/// pictures) can encode past what the engine sends inline even at
/// `MAX_WIDTH`, so it is scaled down by a quarter until it fits, or down
/// to `MIN_WIDTH`.
fn encode(pixels: &Pixels) -> (u32, u32, Vec<u8>) {
    let (mut tw, mut th) = fit(pixels.width, pixels.height);
    loop {
        let png = png_rgb(tw, th, &downscale(pixels, tw, th));
        if png.len() <= MAX_PNG || tw <= MIN_WIDTH {
            return (tw, th, png);
        }
        (tw, th) = ((tw * 3 / 4).max(MIN_WIDTH), (th * 3 / 4).max(1));
    }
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
        let screen = win::virtual_screen();
        Ok(Self::listed()?
            .into_iter()
            .filter(|(_, id)| id == app_id)
            .map(|(w, id)| WindowRef { window_id: self.id_for(&w), app_id: id, title: w.title.clone(), epoch: epoch(w.rect, screen) })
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
                let (w, h, png) = encode(&pixels);
                (frame, (w, h), png)
            })
        })
        .await?;
        let (frame, scaled, png) = captured.map_err(|e| failed(format!("could not capture the window: {e}")))?;
        let epoch = epoch(frame, win::virtual_screen());
        let capture = Capture { epoch, left: frame.left, top: frame.top, span: (frame.width, frame.height), scaled };
        self.with_state(|s| s.captures.insert(window_id.to_owned(), capture));
        Ok(NativeObservation {
            window: Some(WindowRef { window_id: window_id.to_owned(), app_id: app, title: window.title, epoch }),
            width: scaled.0,
            height: scaled.1,
            png,
            elements: vec![],
        })
    }

    async fn capture_display(&self) -> BackendResult<NativeObservation> {
        let captured = blocking("capturing the display", || win::capture_screen().map(|(_, pixels)| encode(&pixels))).await?;
        let (width, height, png) = captured.map_err(|e| failed(format!("could not capture the display: {e}")))?;
        Ok(NativeObservation { window: None, width, height, png, elements: vec![] })
    }

    async fn act(&self, action: ValidatedAction) -> BackendResult<()> {
        let id = &action.window.window_id;
        let window = self.current(id)?;
        let capture = self.with_state(|s| s.captures.get(id).copied()).ok_or_else(|| not_found("observe the window first"))?;
        let now = epoch(window.rect, win::virtual_screen());
        if capture.epoch != action.window.epoch || now != action.window.epoch {
            return Err(not_found("the window moved or the displays changed since the observation"));
        }
        let step = Step::plan(action.input, &capture)?;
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
        let launched = blocking("launching", move || {
            if let Some(shell_id) = remembered {
                return win::launch_start_app(&shell_id);
            }
            if win::find_program(&program).is_none()
                && let Some(entry) = find_start_app(&program)?
            {
                return win::launch_start_app(&entry.shell_id);
            }
            win::launch(&program)
        });
        launched.await?.map_err(|e| not_found(e.to_string()))
    }

    async fn resolve_application(&self, name: &str) -> BackendResult<AppRef> {
        let program = program_for(name);
        let said = name.to_owned();
        // A program the Run dialog finds (App Paths, the search path), else
        // an app the Start menu lists (store apps, per-user installs).
        let found = blocking("finding the application", move || -> io::Result<Option<(AppRef, Option<String>)>> {
            if let Some(program) = program
                && let Some(path) = win::find_program(launcher_for(app_for(&program)))
            {
                let name = win::program_name(&path).unwrap_or_else(|| app_name(&path));
                return Ok(Some((AppRef { app_id: app_for(&program).to_owned(), name }, None)));
            }
            Ok(find_start_app(&said)?.map(|e| (AppRef { app_id: e.app_id, name: e.name }, Some(e.shell_id))))
        })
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
        let path = blocking("finding the default browser", win::default_browser).await?;
        let path = path.ok_or_else(|| not_found("Windows has no default browser for https links"))?;
        let app_id = app_id(&path)
            .filter(|id| launchable(id))
            .ok_or_else(|| not_found("the default browser is not a program this backend opens"))?;
        let p = path.clone();
        let friendly = blocking("finding the default browser", move || win::program_name(&p)).await?;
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
        let default = blocking("finding the default browser", win::default_browser).await?;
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
mod tests {
    use super::*;
    use crate::backend::Point;

    #[test]
    fn captures_fit_the_limit_and_keep_their_shape() {
        assert_eq!(fit(800, 600), (800, 600));
        assert_eq!(fit(2560, 1600), (1280, 800));
        assert_eq!(fit(3840, 1080), (1280, 360));
        assert_eq!(fit(1000, 2000), (400, 800));
        assert_eq!(fit(100_000, 1), (1280, 1));
    }

    #[test]
    fn a_busy_capture_is_scaled_down_until_it_fits_inline() {
        // Noise barely compresses: 1280×800 of it is ~3 MB as PNG.
        let mut seed = 0x2545_f491_u32;
        let rgb = (0..1280 * 800 * 3)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed.to_le_bytes()[0]
            })
            .collect();
        let (w, h, png) = encode(&Pixels { width: 1280, height: 800, rgb });
        assert!(png.len() <= MAX_PNG, "{w}x{h} is {} bytes", png.len());
        assert!((MIN_WIDTH..1280).contains(&w) && (h * 1280).abs_diff(w * 800) <= 1280 * 2, "{w}x{h} keeps the aspect ratio");
        // A plain window is not shrunk.
        let plain = Pixels { width: 1280, height: 800, rgb: vec![200; 1280 * 800 * 3] };
        let (w, h, _) = encode(&plain);
        assert_eq!((w, h), (1280, 800));
    }

    #[test]
    fn downscaling_averages_blocks() {
        // 4×2 → 2×1: each target pixel averages a 2×2 block.
        let rgb: Vec<u8> =
            [[0, 0, 0], [100, 100, 100], [10, 20, 30], [30, 40, 50], [100, 100, 100], [200, 200, 200], [50, 60, 70], [70, 80, 90]].concat();
        let p = Pixels { width: 4, height: 2, rgb };
        assert_eq!(downscale(&p, 2, 1), vec![100, 100, 100, 40, 50, 60]);
        assert_eq!(downscale(&p, 4, 2), p.rgb);
    }

    #[test]
    fn capture_pixels_map_to_the_centre_of_their_screen_block() {
        let c = Capture { epoch: 1, left: -1920, top: 100, span: (2560, 1600), scaled: (1280, 800) };
        assert_eq!(c.to_screen(0, 0), (-1919, 101));
        assert_eq!(c.to_screen(1279, 799), (-1920 + 2559, 100 + 1599));
        let same = Capture { span: (640, 480), scaled: (640, 480), ..c };
        assert_eq!(same.to_screen(10, 20), (-1910, 120));
        // A DPI-scaled window's 2/3-size image spans its whole frame.
        let dpi = Capture { span: (938, 619), scaled: (625, 412), ..c };
        assert_eq!(dpi.to_screen(312, 370), (-1920 + 469, 100 + 556));
    }

    #[test]
    fn steps_are_planned_in_screen_coordinates_before_anything_is_sent() {
        let c = Capture { epoch: 1, left: 50, top: 60, span: (200, 100), scaled: (100, 50) };
        let click = Step::plan(Input::Click { x: 10, y: 5, button: Button::Right, count: 2 }, &c);
        assert_eq!(click, Ok(Step::Click { at: (71, 71), button: win::Button::Right, count: 2 }));
        let drag = Step::plan(Input::Drag { path: vec![Point { x: 0, y: 0 }, Point { x: 99, y: 49 }], button: Button::Left }, &c);
        assert_eq!(drag.as_ref().map(Step::points), Ok(vec![(51, 61), (249, 159)]));
        let keys = Step::plan(Input::PressKeys(vec!["ctrl+a".into(), "Backspace".into()]), &c);
        assert!(matches!(&keys, Ok(Step::Keys(k)) if k.len() == 2 && k[0].len() == 2), "{keys:?}");
        assert!(keys.is_ok_and(|k| k.points().is_empty()));
        let unknown = Step::plan(Input::PressKeys(vec!["ctrl+hyper".into()]), &c);
        assert!(matches!(unknown, Err(e) if e.kind == BackendErrorKind::Unsupported && e.message.contains("hyper")));
        let element = Step::plan(Input::ElementAction { element_id: "e".into(), action: "press".into() }, &c);
        assert!(matches!(element, Err(e) if e.kind == BackendErrorKind::Unsupported));
    }

    #[test]
    fn only_bare_program_names_are_launched() {
        for ok in ["notepad.exe", "mspaint.exe", "my-app_2.0.exe"] {
            assert!(launchable(ok), "{ok}");
        }
        for bad in ["", ".exe", "notepad", "Notepad.exe", r"c:\windows\notepad.exe", "../x.exe", "a b.exe", "cmd.exe /c x", "x.exe.lnk"] {
            assert!(!launchable(bad), "{bad}");
        }
    }

    #[test]
    fn names_people_use_become_program_files() {
        for (name, program) in [
            ("chrome", "chrome.exe"),
            ("Chrome.EXE", "chrome.exe"),
            (" Google Chrome ", "chrome.exe"),
            ("Microsoft Edge", "msedge.exe"),
            ("notepad", "notepad.exe"),
            ("calculator", "calc.exe"),
        ] {
            assert_eq!(program_for(name).as_deref(), Some(program), "{name}");
        }
        // Calculator's windows are calculatorapp.exe's; calc.exe starts it.
        assert_eq!((app_for("calc.exe"), launcher_for("calculatorapp.exe")), ("calculatorapp.exe", "calc.exe"));
        assert_eq!((app_for("notepad.exe"), launcher_for("notepad.exe")), ("notepad.exe", "notepad.exe"));
        for bad in ["", ".exe", "google chrome canary", r"c:\x\chrome", "a&b", "cmd /c x"] {
            assert_eq!(program_for(bad), None, "{bad}");
        }
    }

    /// Against this machine: finds Notepad by name and reports what it
    /// cannot find. Starts nothing.
    #[tokio::test]
    async fn resolves_installed_programs_by_name() {
        let backend = WindowsBackend::new();
        let notepad = backend.resolve_application("Notepad").await;
        assert_eq!(notepad.map(|a| a.app_id), Ok("notepad.exe".to_owned()));
        // Calculator is known by its windows' program, by either name.
        for name in ["Calculator", "calculatorapp.exe"] {
            let calc = backend.resolve_application(name).await;
            assert_eq!(calc.map(|a| a.app_id), Ok("calculatorapp.exe".to_owned()), "{name}");
        }
        let missing = backend.resolve_application("portos-no-such-program").await.unwrap_err();
        assert_eq!(missing.kind, BackendErrorKind::NotFound, "{missing:?}");
        // A machine may have no default browser (a CI runner); either way
        // the answer is a launchable program or NotFound.
        match backend.default_browser().await {
            Ok(b) => assert!(launchable(&b.app_id), "{b:?}"),
            Err(e) => assert_eq!(e.kind, BackendErrorKind::NotFound, "{e:?}"),
        }
    }

    #[test]
    fn start_menu_names_match_the_way_people_say_them() {
        assert_eq!(name_rank("Settings", "Settings"), Some(0));
        assert_eq!(name_rank(" clock ", "Clock"), Some(0));
        assert_eq!(name_rank("microsoft  teams", "Microsoft Teams"), Some(0));
        assert_eq!(name_rank("Teams", "Microsoft Teams"), Some(1));
        assert_eq!(name_rank("Windows Settings", "Settings"), Some(1));
        assert_eq!(name_rank("Teams", "Microsoft Teams (personal)"), None);
        assert_eq!(name_rank("Team", "Microsoft Teams"), None);
        assert_eq!(name_rank("", "Microsoft"), None);
        assert_eq!(name_rank("microsoft", "Microsoft Teams"), None);
    }

    /// Against this machine: finds Settings through the Start menu, as the
    /// program its windows have, and remembers the entry to open. Starts
    /// nothing. Skipped where the Start menu has no Settings (a server
    /// without the desktop experience).
    #[tokio::test]
    async fn resolves_start_menu_apps_by_name() {
        let listed = win::start_apps().unwrap_or_default();
        let Some(settings) = listed.iter().find(|a| a.name == "Settings" && a.id.starts_with("windows.immersivecontrolpanel_")) else {
            return;
        };
        let backend = WindowsBackend::new();
        for name in ["Settings", "windows settings", "SystemSettings.exe"] {
            let found = backend.resolve_application(name).await;
            assert_eq!(found.map(|a| (a.app_id, a.name)), Ok(("systemsettings.exe".to_owned(), "Settings".to_owned())), "{name}");
        }
        let remembered = backend.with_state(|s| s.start_menu.get("systemsettings.exe").cloned());
        assert_eq!(remembered.as_deref(), Some(settings.id.as_str()));
        // A program on the search path is still the program, not an entry.
        assert_eq!(backend.resolve_application("notepad").await.map(|a| a.app_id), Ok("notepad.exe".to_owned()));
        assert!(backend.with_state(|s| !s.start_menu.contains_key("notepad.exe")));
    }

    #[test]
    fn epochs_change_with_geometry_and_displays() {
        let frame = ScreenRect { left: 0, top: 0, width: 800, height: 600 };
        let screen = ScreenRect { left: 0, top: 0, width: 1920, height: 1080 };
        assert_eq!(epoch(frame, screen), epoch(frame, screen));
        assert_ne!(epoch(frame, screen), epoch(ScreenRect { left: 1, ..frame }, screen));
        assert_ne!(epoch(frame, screen), epoch(frame, ScreenRect { width: 3840, ..screen }));
    }

    #[test]
    fn app_ids_are_lowercase_file_names() {
        assert_eq!(app_id(Path::new(r"C:\Windows\System32\Notepad.EXE")).as_deref(), Some("notepad.exe"));
        assert_eq!(app_name(Path::new(r"C:\Windows\System32\Notepad.EXE")), "Notepad");
    }

    /// Against this machine's real desktop: lists applications and windows
    /// and observes one. Reads only; sends no input.
    #[tokio::test]
    async fn lists_and_observes_a_real_window() {
        let backend = WindowsBackend::new();
        if !backend.interactive_session_available() {
            return;
        }
        let apps = backend.applications().await;
        assert!(apps.is_ok(), "{apps:?}");
        for app in apps.unwrap_or_default() {
            let windows = backend.windows(&app.app_id).await.unwrap_or_default();
            let Some(w) = windows.first() else { continue };
            // The same window keeps its ID.
            let again = backend.windows(&app.app_id).await.unwrap_or_default();
            assert!(again.iter().any(|x| x.window_id == w.window_id), "{w:?} {again:?}");
            if let Ok(obs) = backend.observe(&w.window_id).await {
                assert!(obs.width > 0 && obs.width <= MAX_WIDTH && obs.height <= MAX_HEIGHT);
                assert_eq!(&obs.png[..8], b"\x89PNG\r\n\x1a\n");
                assert_eq!(obs.window.as_ref().map(|x| &x.window_id), Some(&w.window_id));
                return;
            }
        }
    }
}
