//! The native Linux backend on X11 (computer-use contract §5): the top-level windows of the
//! interactive login's X display, grouped by application, captured from the screen, with input
//! through XTEST. The X11 calls are in `portos-linux-desktop`; this module turns them into the
//! backend seam. Policy stays in the engine.
//!
//! The display is the one the session resolver binds (`DISPLAY`, else the user's active local X11
//! login; a service with neither has no session and every operation is refused with
//! `SESSION_UNAVAILABLE`). Pure Wayland is refused the same way. Xorg, Xwayland and Xvfb work.
//!
//! What this backend adds to the engine's policy, without replacing it (as on Windows):
//!
//! - A window is named by an opaque ID this process assigned, bound to the window's X ID and its
//!   process (`_NET_WM_PID`), never by the X ID itself.
//! - The geometry epoch hashes the window's area, the screen's size and the capture size; a change
//!   in any of them invalidates earlier observations.
//! - Captures are cut from the screen at the window's area (what the person sees there) and scaled
//!   down to fit 1280×800.
//! - Before input the window is brought to the front and must then have the keyboard; for pointer
//!   input it must be the window on top at every point. Otherwise nothing is sent and the error
//!   asks for a fresh observation.
//!
//! - The person's own keyboard and mouse are watched through `XInput2` while a session is open.
//!
//! Not yet: the accessibility tree (AT-SPI), and opening applications.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use portos_desktop_contract::keys as contract_keys;
use portos_linux_desktop::{
    ActivityMonitor, Image, Injector, Observer, Rect, Screen, SessionError, SessionErrorKind, TopWindow, X11Session, keys,
};

use crate::OPERATIONS;
use crate::backend::{
    AppRef, BackendCapabilities, BackendError, BackendErrorKind, BackendResult, Button, ComputerBackend, Input, NativeObservation, Point,
    ValidatedAction, WindowRef,
};
use crate::encode::{fit_image, shrink};

/// Captures are scaled down to fit inside this.
const MAX_WIDTH: u32 = 1280;
const MAX_HEIGHT: u32 = 800;
/// Limit for reads and the time available to start input after native lookups.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// The pause after each typed character or key change.
const KEY_PACE: Duration = Duration::from_millis(5);
/// The most time a typing or key step may take, inside the runtime's 30 s command timeout.
const MAX_TYPING: Duration = Duration::from_secs(25);
/// Operations this backend cannot do yet.
const NOT_YET: [&str; 1] = ["open"];

/// How the last observation of a window maps capture pixels to the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Capture {
    epoch: u64,
    area: Rect,
    scaled: (u32, u32),
}

impl Capture {
    fn to_screen(self, x: u32, y: u32) -> (i32, i32) {
        let map = |v: u32, span: u32, scaled: u32| -> i32 {
            let v = (2 * u64::from(v) + 1) * u64::from(span) / (2 * u64::from(scaled.max(1)));
            i32::try_from(v).unwrap_or(i32::MAX)
        };
        (
            self.area.x.saturating_add(map(x, self.area.width, self.scaled.0)),
            self.area.y.saturating_add(map(y, self.area.height, self.scaled.1)),
        )
    }
}

fn epoch(area: Rect, screen: (u32, u32), scaled: (u32, u32)) -> u64 {
    let mut h = DefaultHasher::new();
    area.hash(&mut h);
    screen.hash(&mut h);
    scaled.hash(&mut h);
    h.finish()
}

/// The X connections, opened on first use.
struct Display {
    observer: Observer,
    screen: Screen,
    injector: Injector,
}

enum Access {
    Read,
    Write,
}

#[derive(Default)]
struct State {
    display: Option<Display>,
    /// (X window, process) → the ID this backend gave the window.
    ids: HashMap<(u32, Option<u32>), String>,
    windows: HashMap<String, (u32, Option<u32>)>,
    next: u64,
    captures: HashMap<String, Capture>,
}

/// The native Linux backend. Cloning shares state.
#[derive(Clone)]
pub struct LinuxBackend {
    session: Result<X11Session, SessionError>,
    state: Arc<Mutex<State>>,
    person: Arc<Mutex<Person>>,
}

/// The watch on the person's own input, and when it last saw some.
#[derive(Default)]
struct Person {
    monitor: Option<ActivityMonitor>,
    last: Arc<Mutex<Option<Instant>>>,
}

fn not_found(message: impl Into<String>) -> BackendError {
    BackendError::new(BackendErrorKind::NotFound, message)
}

fn failed(message: impl Into<String>) -> BackendError {
    BackendError::new(BackendErrorKind::Failed, message)
}

fn session_error(e: &SessionError) -> BackendError {
    let kind = match e.kind {
        SessionErrorKind::Wayland | SessionErrorKind::NoDisplay => BackendErrorKind::Unsupported,
        SessionErrorKind::NoInteractiveSession => BackendErrorKind::Permission,
    };
    BackendError::new(kind, e.message.clone())
}

fn x_failed(what: &str) -> impl Fn(io::Error) -> BackendError + '_ {
    move |e| failed(format!("{what}: {e}"))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Default for LinuxBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxBackend {
    /// A backend on the display the session resolver binds this process to.
    #[must_use]
    pub fn new() -> Self {
        Self::on(portos_linux_desktop::session::resolve())
    }

    /// A backend on `session` (a test's own Xvfb), or one that refuses everything with `error`.
    #[must_use]
    pub fn on(session: Result<X11Session, SessionError>) -> Self {
        Self { session, state: Arc::default(), person: Arc::default() }
    }

    /// Only reads may time out in the background. A blocking X request can
    /// outlive a dropped `JoinHandle`, so retain the writer until it returns.
    async fn with_display<T: Send + 'static>(
        &self,
        what: &'static str,
        access: Access,
        f: impl FnOnce(&mut Display, &mut State) -> BackendResult<T> + Send + 'static,
    ) -> BackendResult<T> {
        let session = self.session.clone().map_err(|e| session_error(&e))?;
        let state = Arc::clone(&self.state);
        let task = tokio::task::spawn_blocking(move || {
            let mut s = lock(&state);
            if s.display.is_none() {
                s.display = Some(open(&session).map_err(|e| failed(format!("cannot open the X11 display {}: {e}", session.display)))?);
            }
            let mut display = s.display.take().ok_or_else(|| failed("the X11 display is not open"))?;
            let out = f(&mut display, &mut s);
            s.display = Some(display);
            out
        });
        let result = match access {
            Access::Read => tokio::time::timeout(CALL_TIMEOUT, task)
                .await
                .map_err(|_| failed(format!("{what} did not finish within {}s", CALL_TIMEOUT.as_secs())))?,
            Access::Write => task.await,
        };
        result.map_err(|_| failed(format!("{what} failed unexpectedly")))?
    }
}

fn open(session: &X11Session) -> io::Result<Display> {
    Ok(Display { observer: Observer::open(session)?, screen: Screen::open(session)?, injector: Injector::open(session)? })
}

impl State {
    fn id_for(&mut self, w: &TopWindow) -> String {
        let key = (w.id, w.pid);
        if let Some(id) = self.ids.get(&key) {
            return id.clone();
        }
        self.next += 1;
        let id = format!("w{}", self.next);
        self.ids.insert(key, id.clone());
        self.windows.insert(id.clone(), key);
        id
    }

    fn window_ref(&mut self, w: &TopWindow, screen: (u32, u32)) -> WindowRef {
        let window_id = self.id_for(w);
        let scaled = self.captures.get(&window_id).map_or((0, 0), |c| c.scaled);
        WindowRef { window_id, app_id: w.app_id.clone(), title: w.title.clone(), epoch: epoch(w.rect, screen, scaled) }
    }
}

/// The window an ID names, as it is now.
fn current(d: &Display, s: &State, window_id: &str) -> BackendResult<TopWindow> {
    let (xid, pid) = s.windows.get(window_id).copied().ok_or_else(|| not_found("window not found"))?;
    let w = d.observer.window(xid).map_err(x_failed("reading the window"))?;
    w.filter(|w| w.pid == pid && !w.app_id.is_empty()).ok_or_else(|| not_found("the window has closed"))
}

/// The size an image of `width`×`height` is scaled to, to fit `MAX_WIDTH`×`MAX_HEIGHT`.
fn fit(width: u32, height: u32) -> (u32, u32) {
    if width <= MAX_WIDTH && height <= MAX_HEIGHT {
        return (width, height);
    }
    let (w, h) = (u64::from(width), u64::from(height));
    let (mw, mh) = (u64::from(MAX_WIDTH), u64::from(MAX_HEIGHT));
    let (tw, th) = if w * mh >= h * mw { (mw, (h * mw / w).max(1)) } else { ((w * mh / h).max(1), mh) };
    (u32::try_from(tw).unwrap_or(MAX_WIDTH), u32::try_from(th).unwrap_or(MAX_HEIGHT))
}

/// BGRX rows to packed RGB.
fn rgb(image: &Image<'_>) -> Vec<u8> {
    let (w, h) = (image.width as usize, image.height as usize);
    let mut out = Vec::with_capacity(w * h * 3);
    for row in image.pixels.chunks(image.stride).take(h) {
        for [b, g, r, _] in row.as_chunks::<4>().0.iter().take(w) {
            out.extend([*r, *g, *b]);
        }
    }
    out
}

/// Scales to fit, then fits the JPEG to the inline budget.
fn encode(image: &Image<'_>) -> (u32, u32, Vec<u8>) {
    let (tw, th) = fit(image.width, image.height);
    let pixels = rgb(image);
    let pixels = if (tw, th) == (image.width, image.height) { pixels } else { shrink(image.width, image.height, &pixels, tw, th) };
    fit_image(tw, th, pixels)
}

/// X11's button numbers.
fn button(b: Button) -> u8 {
    match b {
        Button::Left => 1,
        Button::Middle => 2,
        Button::Right => 3,
    }
}

/// What to send, in screen coordinates, worked out before anything is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Click { at: Option<(i32, i32)>, button: u8, count: u8 },
    Move { to: (i32, i32), dragging: bool },
    Button { button: u8, down: bool },
    Wheel { at: Option<(i32, i32)>, dx: i32, dy: i32 },
    Type(String),
    Keys(Vec<Vec<u32>>),
    Key { keysym: u32, down: bool },
}

impl Step {
    fn plan(input: Input, c: Capture) -> BackendResult<Self> {
        let point = |p: Point| c.to_screen(p.x, p.y);
        Ok(match input {
            Input::Click { at, button: b, count } => Self::Click { at: at.map(point), button: button(b), count },
            Input::MovePointer { to, dragging } => Self::Move { to: point(to), dragging },
            Input::ButtonDown(b) => Self::Button { button: button(b), down: true },
            Input::ButtonUp(b) => Self::Button { button: button(b), down: false },
            Input::Scroll { at, dx, dy } => Self::Wheel { at: at.map(point), dx, dy },
            Input::TypeText(text) => Self::Type(text),
            Input::PressKeys(names) => Self::Keys(names.iter().map(|n| chord_keysyms(n)).collect::<BackendResult<_>>()?),
            Input::KeyDown(name) => Self::Key { keysym: key_keysym(&name)?, down: true },
            Input::KeyUp(name) => Self::Key { keysym: key_keysym(&name)?, down: false },
        })
    }

    fn time_limit(input: &Input) -> Duration {
        let n = match input {
            Input::TypeText(text) => text.chars().count(),
            Input::PressKeys(chords) => chords.len() * 4,
            _ => 0,
        };
        (CALL_TIMEOUT + KEY_PACE * 4 * u32::try_from(n).unwrap_or(u32::MAX)).min(MAX_TYPING)
    }
}

/// One key as an X keysym.
fn key_keysym(name: &str) -> BackendResult<u32> {
    match chord_keysyms(name)?.as_slice() {
        [one] => Ok(*one),
        _ => Err(BackendError::new(BackendErrorKind::Unsupported, format!("{name:?} is not one key"))),
    }
}

/// A chord's keys (`"ctrl+shift+t"`) as X keysyms, in pressing order.
fn chord_keysyms(name: &str) -> BackendResult<Vec<u32>> {
    let unknown =
        |k: &str| BackendError::new(BackendErrorKind::Unsupported, format!("key {k:?} (in {name:?}) is not one this backend knows"));
    let chord = contract_keys::chord(name).map_err(|k| unknown(&k))?;
    chord.iter().map(|k| keys::keysym(k.vk).ok_or_else(|| unknown(name))).collect()
}

impl ComputerBackend for LinuxBackend {
    fn capabilities(&self) -> BackendCapabilities {
        let bound = self.session.is_ok();
        BackendCapabilities {
            kind: "native".into(),
            operations: OPERATIONS.iter().filter(|o| !NOT_YET.contains(o)).map(|o| (*o).to_owned()).collect(),
            // X11 has no per-app grant: any client of the display can read and drive it.
            screen_capture_permission: bound,
            input_control_permission: bound,
        }
    }

    fn interactive_session_available(&self) -> bool {
        let Ok(session) = &self.session else { return false };
        let mut s = lock(&self.state);
        if s.display.as_ref().is_some_and(|d| d.observer.alive()) {
            return true;
        }
        s.display = open(session).ok();
        s.display.is_some()
    }

    async fn applications(&self) -> BackendResult<Vec<AppRef>> {
        let mut apps: Vec<AppRef> = Vec::new();
        for w in self.all_windows().await? {
            if !apps.iter().any(|a| a.app_id == w.app_id) {
                apps.push(AppRef { app_id: w.app_id.clone(), name: w.app_id });
            }
        }
        apps.sort_by(|a, b| a.app_id.cmp(&b.app_id));
        Ok(apps)
    }

    async fn windows(&self, app_id: &str) -> BackendResult<Vec<WindowRef>> {
        Ok(self.all_windows().await?.into_iter().filter(|w| w.app_id == app_id).collect())
    }

    /// In stacking order: the window in front first.
    async fn all_windows(&self) -> BackendResult<Vec<WindowRef>> {
        self.with_display("listing windows", Access::Read, |d, s| {
            let screen = d.observer.screen_size().map_err(x_failed("reading the screen"))?;
            let own = std::process::id();
            let all = d.observer.top_level().map_err(x_failed("listing windows"))?;
            Ok(all.iter().filter(|w| w.pid != Some(own)).map(|w| s.window_ref(w, screen)).collect())
        })
        .await
    }

    async fn observe(&self, window_id: &str) -> BackendResult<NativeObservation> {
        let id = window_id.to_owned();
        self.with_display("capturing the window", Access::Read, move |d, s| {
            let window = current(d, s, &id)?;
            let screen = d.observer.screen_size().map_err(x_failed("reading the screen"))?;
            let image = d.screen.grab_rect(window.rect).map_err(|e| not_found(format!("the window is not on the screen: {e}")))?;
            // The part on screen: a window partly off screen is captured clipped.
            let area = Rect { x: window.rect.x.max(0), y: window.rect.y.max(0), width: image.width, height: image.height };
            let (w, h, jpeg) = encode(&image);
            let capture = Capture { epoch: epoch(window.rect, screen, (w, h)), area, scaled: (w, h) };
            s.captures.insert(id.clone(), capture);
            let window = WindowRef { window_id: id, app_id: window.app_id, title: window.title, epoch: capture.epoch };
            Ok(NativeObservation { window: Some(window), width: w, height: h, image: jpeg })
        })
        .await
    }

    async fn capture_display(&self) -> BackendResult<NativeObservation> {
        self.with_display("capturing the display", Access::Read, |d, _| {
            let image = d.screen.grab().map_err(x_failed("capturing the display"))?;
            let (width, height, image) = encode(&image);
            Ok(NativeObservation { window: None, width, height, image })
        })
        .await
    }

    async fn act(&self, action: ValidatedAction) -> BackendResult<()> {
        // Queueing behind a capture or a slow window query consumes the same
        // deadline as injection. Releases must still run when it has elapsed.
        let deadline = Instant::now() + Step::time_limit(&action.input);
        self.with_display("sending input", Access::Write, move |d, s| {
            // A release is sent wherever the pointer and the window are.
            match &action.input {
                Input::ButtonUp(b) => return d.injector.button(button(*b), false).map_err(|e| failed(e.to_string())),
                Input::KeyUp(name) => return key(&mut d.injector, key_keysym(name)?, false).map_err(|e| failed(e.to_string())),
                _ => {}
            }
            let id = &action.window.window_id;
            let window = current(d, s, id)?;
            let capture = s.captures.get(id).copied().ok_or_else(|| not_found("observe the window first"))?;
            // Positions are of the picture it was dragged in, wherever the window is by now.
            if matches!(action.input, Input::MovePointer { dragging: true, .. }) {
                return send(d, &window, &Step::plan(action.input, capture)?, deadline);
            }
            let screen = d.observer.screen_size().map_err(x_failed("reading the screen"))?;
            if capture.epoch != action.window.epoch || epoch(window.rect, screen, capture.scaled) != action.window.epoch {
                return Err(not_found("the window, screen or capture size changed since the observation"));
            }
            let step = Step::plan(action.input, capture)?;
            send(d, &window, &step, deadline)
        })
        .await
    }

    async fn resolve_application(&self, name: &str) -> BackendResult<AppRef> {
        Err(not_found(format!("finding installed applications ({name:?}) is not built for Linux yet")))
    }

    async fn default_browser(&self) -> BackendResult<AppRef> {
        Err(not_found("finding the default browser is not built for Linux yet"))
    }

    async fn open(&self, _app_id: &str, _url: Option<&str>) -> BackendResult<()> {
        Err(BackendError::new(BackendErrorKind::Unsupported, "opening applications is not built for Linux yet"))
    }

    async fn focus(&self, window_id: &str) -> BackendResult<()> {
        let deadline = Instant::now() + CALL_TIMEOUT;
        let id = window_id.to_owned();
        self.with_display("focusing the window", Access::Write, move |d, s| {
            let window = current(d, s, &id)?;
            before_deadline(deadline).map_err(x_failed("focusing the window"))?;
            match d.observer.focus(window.id) {
                Ok(true) => Ok(()),
                Ok(false) => Err(BackendError::new(BackendErrorKind::Permission, "the window did not take the keyboard")),
                Err(e) => Err(not_found(e.to_string())),
            }
        })
        .await
    }

    async fn watch_person(&self, watch: bool) {
        let (session, person) = (self.session.clone(), Arc::clone(&self.person));
        // Starting talks to the display, and stopping joins the monitor's thread.
        let _ = tokio::task::spawn_blocking(move || {
            let mut p = lock(&person);
            let Ok(session) = session else { return };
            if !watch {
                *p = Person::default();
            } else if p.monitor.is_none() {
                let last = Arc::clone(&p.last);
                match ActivityMonitor::start(&session, move |_| *lock(&last) = Some(Instant::now())) {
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
        // Wait for the display lock off the worker's event loop. Opening a
        // fresh connection would have no record of the keys to release.
        let state = Arc::clone(&self.state);
        tokio::task::spawn_blocking(move || {
            let mut state = lock(&state);
            let Some(display) = state.display.as_mut() else { return Ok(()) };
            display.injector.try_release_all().map_err(x_failed("releasing input"))
        })
        .await
        .map_err(|_| failed("releasing input failed unexpectedly"))?
    }
}

fn before_deadline(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "the deadline for sending input expired"));
    }
    Ok(())
}

/// Every click or wheel notch has its own pair of edges. Always finish
/// the up edge, even if the press took the rest of the input budget.
fn taps(count: u32, deadline: Instant, mut button: impl FnMut(bool) -> io::Result<()>) -> io::Result<()> {
    for _ in 0..count {
        before_deadline(deadline)?;
        button(true)?;
        button(false)?;
    }
    Ok(())
}

/// Brings the window to the front, checks it is on top where the pointer acts, and sends the
/// step. Nothing is sent unless every check passes. While dragging, the focus is left alone.
fn send(d: &mut Display, window: &TopWindow, step: &Step, deadline: Instant) -> BackendResult<()> {
    before_deadline(deadline).map_err(x_failed("sending input"))?;
    if !matches!(step, Step::Move { dragging: true, .. }) {
        match d.observer.focus(window.id) {
            Ok(true) => {}
            Ok(false) => {
                return Err(BackendError::new(BackendErrorKind::Permission, "the window did not take the keyboard; nothing was sent"));
            }
            Err(e) => return Err(not_found(e.to_string())),
        }
    }
    let inj = &mut d.injector;
    let at = match step {
        Step::Click { at: Some(at), .. } | Step::Wheel { at: Some(at), .. } | Step::Move { to: at, .. } => Some(*at),
        Step::Click { at: None, .. } | Step::Wheel { at: None, .. } | Step::Button { .. } => {
            Some(inj.pointer().map_err(x_failed("reading the pointer"))?)
        }
        Step::Type(_) | Step::Keys(_) | Step::Key { .. } => None,
    };
    if let Some((x, y)) = at {
        let top = d.observer.window_at(x, y).map_err(x_failed("reading the window under the pointer"))?;
        if top.is_none_or(|t| t.id != window.id) {
            return Err(not_found(format!("another window covers ({x}, {y}) on screen; nothing was sent")));
        }
    }
    // A slow focus or hit test cannot authorize a late press.
    before_deadline(deadline).map_err(x_failed("sending input"))?;
    let go = |inj: &Injector, at: &Option<(i32, i32)>| at.map_or(Ok(()), |(x, y)| inj.move_to(x, y));
    let sent = match step {
        Step::Click { at, button, count } => go(inj, at).and_then(|()| taps(u32::from(*count), deadline, |down| inj.button(*button, down))),
        Step::Move { to, .. } => inj.move_to(to.0, to.1),
        Step::Button { button, down } => inj.button(*button, *down),
        Step::Wheel { at, dx, dy } => go(inj, at).and_then(|()| {
            // Positive dy scrolls down (button 5), positive dx right (button 7); a line a notch.
            taps(dy.unsigned_abs(), deadline, |down| inj.button(if *dy > 0 { 5 } else { 4 }, down))?;
            taps(dx.unsigned_abs(), deadline, |down| inj.button(if *dx > 0 { 7 } else { 6 }, down))
        }),
        Step::Type(text) => type_text(inj, text, deadline),
        Step::Keys(chords) => press_chords(inj, chords, deadline),
        Step::Key { keysym, down } => key(inj, *keysym, *down),
    };
    sent.map_err(|e| input_error(&e))
}

/// A key this keyboard lacks sent nothing; anything else may have partly happened.
fn input_error(e: &io::Error) -> BackendError {
    let kind = if e.kind() == io::ErrorKind::Unsupported { BackendErrorKind::Unsupported } else { BackendErrorKind::Failed };
    BackendError::new(kind, e.to_string())
}

fn no_key(keysym: u32) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, format!("no key on this keyboard gives keysym {keysym:#x}"))
}

/// Presses or lets go of the key that gives `keysym`.
fn key(inj: &mut Injector, keysym: u32, down: bool) -> io::Result<()> {
    let place = inj.place(keysym).ok_or_else(|| no_key(keysym))?;
    inj.key(place.keycode, down)
}

fn type_text(inj: &mut Injector, text: &str, deadline: Instant) -> io::Result<()> {
    let mut borrowed = None;
    let mut result = Ok(());
    for (typed, c) in text.chars().enumerate() {
        if Instant::now() >= deadline {
            result = Err(io::Error::other(format!("typing took too long; {typed} characters went in")));
            break;
        }
        let keysym = if c == '\n' { 0xff0d } else { keys::char_keysym(c) };
        match inj.type_keysym(keysym) {
            Ok(b) => borrowed = b.or(borrowed),
            Err(e) => {
                result = Err(io::Error::other(format!("{e}; {typed} characters went in")));
                break;
            }
        }
        std::thread::sleep(KEY_PACE); // the typing pace, not a wait for state
    }
    if let Some(spare) = borrowed {
        inj.give_back(spare);
    }
    result
}

fn press_chords(inj: &mut Injector, chords: &[Vec<u32>], deadline: Instant) -> io::Result<()> {
    for chord in chords {
        before_deadline(deadline)?;
        let codes: Vec<u8> =
            chord.iter().map(|sym| inj.place(*sym).map(|p| p.keycode).ok_or_else(|| no_key(*sym))).collect::<io::Result<_>>()?;
        let mut attempted = 0;
        let pressed = codes.iter().try_for_each(|k| {
            std::thread::sleep(KEY_PACE); // the key pace, not a wait for state
            before_deadline(deadline)?;
            attempted += 1;
            inj.key(*k, true)
        });
        let mut result = pressed;
        for k in codes[..attempted].iter().rev() {
            result = result.and(inj.key(*k, false));
        }
        result?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicks_and_wheel_notches_respect_the_original_deadline() {
        let mut edges = Vec::new();
        let mut record = |down| {
            edges.push(down);
            Ok(())
        };
        taps(2, Instant::now() + CALL_TIMEOUT, &mut record).unwrap();
        let error = taps(2, Instant::now(), record).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(input_error(&error).kind, BackendErrorKind::Failed);
        assert_eq!(edges, [true, false, true, false]);
    }

    #[test]
    fn capture_pixels_map_to_the_centre_of_their_screen_pixels() {
        let c = Capture { epoch: 0, area: Rect { x: 100, y: 50, width: 2560, height: 1600 }, scaled: (1280, 800) };
        assert_eq!(c.to_screen(0, 0), (101, 51));
        assert_eq!(c.to_screen(1279, 799), (100 + 2559, 50 + 1599));
        let same = Capture { epoch: 0, area: Rect { x: 0, y: 0, width: 640, height: 480 }, scaled: (640, 480) };
        assert_eq!(same.to_screen(10, 20), (10, 20));
    }

    #[test]
    fn large_captures_fit_the_box_and_keep_their_shape() {
        assert_eq!(fit(800, 600), (800, 600));
        assert_eq!(fit(2560, 1600), (1280, 800));
        assert_eq!(fit(3840, 1080), (1280, 360));
        assert_eq!(fit(1000, 2000), (400, 800));
    }

    #[test]
    fn chords_become_keysyms_in_pressing_order() {
        assert_eq!(chord_keysyms("ctrl+shift+t").ok(), Some(vec![0xffe3, 0xffe1, u32::from(b't')]));
        assert_eq!(chord_keysyms("Enter").ok(), Some(vec![0xff0d]));
        assert_eq!(chord_keysyms("ctrl+bogus").map_err(|e| e.kind), Err(BackendErrorKind::Unsupported));
    }

    #[test]
    fn bgrx_rows_become_packed_rgb() {
        // Two pixels a row and a stride of three pixels: the padding is skipped.
        let pixels = [1, 2, 3, 0, 4, 5, 6, 0, 9, 9, 9, 9, 7, 8, 9, 0, 10, 11, 12, 0, 9, 9, 9, 9];
        let image = Image { width: 2, height: 2, stride: 12, pixels: &pixels };
        assert_eq!(rgb(&image), [3, 2, 1, 6, 5, 4, 9, 8, 7, 12, 11, 10]);
    }

    #[test]
    fn a_backend_without_a_session_refuses_with_its_reason() {
        let e = SessionError { kind: SessionErrorKind::NoInteractiveSession, message: "no login".into() };
        let b = LinuxBackend::on(Err(e));
        assert!(!b.interactive_session_available());
        assert!(!b.capabilities().screen_capture_permission);
        assert_eq!(
            session_error(&SessionError { kind: SessionErrorKind::Wayland, message: String::new() }).kind,
            BackendErrorKind::Unsupported
        );
    }
}
