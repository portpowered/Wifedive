//! The plugin: one `assistant` route over the droid, with two interfaces:
//! `assistant-session` (talk to it) and `generative-ui` (show a surface in
//! its window, [`crate::surface`]).
//!
//! [`Droid`] is an actor. One task owns the [`Machine`] and feeds it from the
//! wake loop, the avatar page, Codex and the route; it runs the machine's
//! effects and publishes every change to the avatar page (an SSE frame) and
//! to Port OS (the route's attributes).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use portos_domain::protocol::RoutesEnumerateResult;
use portos_domain::protocol::{
    AttributesQueryParams, DispatchParams, DispatchResult, HealthResult, HealthStatus, InstanceStartParams, Outcome,
};
use portos_domain::{Availability, CAPABILITY_PREFIX, InterfaceRef, Message, MessageHeader, WorkerRoute};
use portos_jsonrpc::{RpcError, error_codes};
use portos_plugin_sdk::{Context, Plugin};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::avatar::{AvatarRequest, AvatarServer, CallText, Frame, Say};
use crate::codex::{BrainEvent, CodexBrain, Deadlines, Login, Opening, TURN_CANCELLED, home, may_start_later};
use crate::machine::{Effect, Event, Machine, MachineError, Origin, State};
use crate::said::{Role, Said};
use crate::settings::{AvatarMode, Settings, Voice, typed};
use crate::surface::{self, Surfaces};
use crate::voices::{self, Catalogue};
use crate::wake;

/// The one route this plugin offers.
pub const ROUTE_ID: &str = "assistant";
const INTERFACE: &str = "assistant-session";
const TICK: Duration = Duration::from_millis(250);

fn ns() -> String {
    format!("{CAPABILITY_PREFIX}{INTERFACE}")
}

/// What the droid shows to Port OS and to `doctor`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    pub state: String,
    pub session: Option<String>,
    pub origin: Option<String>,
    pub caption: Option<String>,
    pub login: Option<Login>,
    /// Why the droid is degraded (no Codex, no microphone, ...), if it is.
    pub problem: Option<String>,
}

impl Status {
    /// The route's attributes (`assistant-session`).
    #[must_use]
    pub fn attributes(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("state".into(), json!(self.state));
        m.insert("session-id".into(), self.session.as_ref().map_or(Value::Null, |s| json!(s)));
        m.insert("origin".into(), self.origin.as_ref().map_or(Value::Null, |s| json!(s)));
        m
    }
}

/// Where the droid keeps and finds things.
#[derive(Debug, Clone)]
pub struct Paths {
    /// The droid's own `CODEX_HOME`.
    pub codex_home: PathBuf,
    /// The Codex executable.
    pub codex: PathBuf,
    /// The `portos` executable and home its Codex uses as MCP server.
    pub portos: PathBuf,
    pub portos_home: PathBuf,
    /// The `portos-avatar` window executable.
    pub avatar_window: PathBuf,
    /// The window's webview data folder (`WebView2`'s user data folder),
    /// [`webview_data_dir`]: under the instance's data, never beside the
    /// installed window executable.
    pub avatar_data: PathBuf,
    /// The droid's character pack, checked ([`crate::character::resolve`]):
    /// none, or why the configured one is not loaded (the page then shows
    /// the model or the droid's face, and the status says why).
    pub character: Result<Option<crate::character::Pack>, String>,
}

enum Cmd {
    Start {
        text: Option<String>,
        origin: Origin,
        reply: oneshot::Sender<Result<(String, String), MachineError>>,
    },
    End {
        id: String,
        reply: oneshot::Sender<Result<(), MachineError>>,
    },
    /// Put a show signal in the next frame (`show-avatar`).
    Show {
        reply: oneshot::Sender<()>,
    },
    /// Ask Codex for its voices and keep them (`list-voices`).
    ListVoices {
        reply: oneshot::Sender<Result<Catalogue, RpcError>>,
    },
}

/// The avatar window process, when the droid has one (`avatar = "window"`).
struct Window {
    program: PathBuf,
    url: String,
    /// The webview's data folder (`--data`).
    data: PathBuf,
    /// Whether the droid opens a window at all.
    wanted: bool,
    /// The window may open the camera (the `camera` setting).
    camera: bool,
    /// What the window's microphone plays instead (`call_wav`).
    call_wav: Option<PathBuf>,
    child: Option<std::process::Child>,
}

impl Window {
    /// Whether the window process is running (reaps it when it has exited).
    fn running(&mut self) -> bool {
        match self.child.as_mut().map(std::process::Child::try_wait) {
            Some(Ok(None)) => true,
            Some(_) => {
                self.child = None;
                false
            }
            None => false,
        }
    }

    /// Opens the window when it is wanted and not running.
    fn open(&mut self) -> Result<(), RpcError> {
        if !self.wanted || self.running() {
            return Ok(());
        }
        let child = window_command(&self.program, &self.url, &self.data, self.camera, self.call_wav.as_deref()).spawn().map_err(|e| {
            typed(
                error_codes::UNAVAILABLE,
                "AVATAR_WINDOW_FAILED",
                format!("cannot open the avatar window ({}): {e}", self.program.display()),
            )
        })?;
        self.child = Some(child);
        Ok(())
    }

    fn close(&mut self) {
        if let Some(mut w) = self.child.take() {
            let _ = w.kill();
            let _ = w.wait();
        }
    }
}

type SharedWindow = Arc<Mutex<Window>>;

fn lock_window(w: &SharedWindow) -> MutexGuard<'_, Window> {
    w.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A running droid. Dropping it stops everything it started.
pub struct Droid {
    cmds: mpsc::Sender<Cmd>,
    surfaces: Surfaces,
    status: watch::Receiver<Status>,
    url: Option<String>,
    task: JoinHandle<()>,
    window: SharedWindow,
}

impl Droid {
    /// Starts the avatar server, the window (when asked for), Codex and the
    /// wake loop. Only the avatar server must start: anything else that
    /// fails leaves the droid degraded, with the reason in its status.
    pub async fn start(settings: Settings, paths: Paths, detector: Option<Box<dyn wake::Detector>>) -> Result<Droid, RpcError> {
        Self::start_with(settings, paths, detector, Deadlines::default()).await
    }

    /// [`Droid::start`] with these deadlines for Codex.
    pub(crate) async fn start_with(
        settings: Settings,
        paths: Paths,
        detector: Option<Box<dyn wake::Detector>>,
        deadlines: Deadlines,
    ) -> Result<Droid, RpcError> {
        let (requests_tx, requests) = mpsc::channel(32);
        let emotes = settings.vrm.as_ref().and_then(|v| v.parent()).map(|d| d.join("emotes"));
        let mut problems = Vec::new();
        let character = match &paths.character {
            Ok(pack) => pack.clone(),
            Err(problem) => {
                eprintln!("agent: {problem}");
                problems.push(problem.clone());
                None
            }
        };
        let avatar = AvatarServer::start(settings.avatar_port, settings.vrm.clone(), emotes, character, requests_tx)
            .await
            .map_err(|e| typed(error_codes::UNAVAILABLE, "AVATAR_SERVER_FAILED", format!("cannot start the avatar server: {e}")))?;
        let url = avatar.url();
        let surfaces = avatar.surfaces();
        let mut window = Window {
            program: paths.avatar_window.clone(),
            url: url.clone(),
            data: paths.avatar_data.clone(),
            wanted: settings.avatar == AvatarMode::Window,
            camera: settings.sees(),
            call_wav: settings.call_wav.clone(),
            child: None,
        };
        // A window that does not open leaves the droid running: the tray's
        // `show-avatar` tries again.
        if let Err(e) = window.open() {
            eprintln!("agent: {}", e.message);
        }
        let window = Arc::new(Mutex::new(window));

        let (paused_tx, paused) = watch::channel(false);
        let (wake_tx, wakes) = mpsc::channel(4);
        let wake_loop = match detector {
            Some(detector) => match wake::spawn_wake_loop(wake::source(&settings), detector, paused, wake_tx) {
                Ok(l) => Some(l),
                Err(e) => {
                    problems.push(format!("no wake word: {}", e.message));
                    None
                }
            },
            None => None,
        };

        let (status_tx, status) = watch::channel(Status::default());
        let (cmds_tx, cmds) = mpsc::channel(16);
        let mut actor = Actor {
            machine: Machine::new(settings.session_idle).hang_up_when_quiet(settings.hang_up_when_quiet),
            frame: Frame::default(),
            settings,
            avatar,
            brain: None,
            login: None,
            failure: None,
            signed_in_early: false,
            call_up: false,
            call_connected: false,
            calls_pending: 0,
            realtime_evidence: None,
            data: None,
            said: 0,
            words: Said::default(),
            next_say: None,
            shown: 0,
            next_show: None,
            answer_in_call: None,
            opening: None,
            call_text: None,
            call_texts: 0,
            woken: 0,
            next_wake: None,
            problems,
            status: status_tx,
            paused: paused_tx,
            wake_loop,
            tray: None,
            starting: Some((1, None)),
            held: Vec::new(),
            starting_click: deadlines.starting_click,
            starter: None,
            start_codex: None,
        };
        actor.handle(Event::SetupNeeded("Starting Codex".into()));
        let task = tokio::spawn(actor.run(paths, deadlines, cmds, requests, wakes));
        Ok(Droid { cmds: cmds_tx, surfaces, status, url: Some(url), task, window })
    }

    /// The avatar page's URL, with its token.
    #[must_use]
    pub fn url(&self) -> Option<&str> {
        self.url.as_deref()
    }

    #[must_use]
    pub fn status(&self) -> Status {
        self.status.borrow().clone()
    }

    /// Changes of status, for publishing.
    #[must_use]
    pub fn watch(&self) -> watch::Receiver<Status> {
        self.status.clone()
    }

    /// A cheap handle for commands, usable without holding the plugin's lock.
    #[must_use]
    pub fn handle(&self) -> DroidHandle {
        DroidHandle { cmds: self.cmds.clone(), surfaces: self.surfaces.clone(), window: Arc::clone(&self.window) }
    }
}

impl Drop for Droid {
    fn drop(&mut self) {
        self.task.abort();
        lock_window(&self.window).close();
    }
}

/// Asks `brain` for Codex's voices and keeps them in `data` ([`voices::FILE`]).
async fn list_voices(brain: &CodexBrain, data: Option<PathBuf>) -> Result<Catalogue, RpcError> {
    let catalogue = brain.list_voices().await?;
    if let Some(data) = data {
        let kept = catalogue.clone();
        let written = tokio::task::spawn_blocking(move || voices::write(&data, &kept)).await;
        if let Ok(Err(e)) = written {
            eprintln!("agent: cannot keep codex's voices: {e}");
        }
    }
    Ok(catalogue)
}

fn stopped() -> RpcError {
    typed(error_codes::UNAVAILABLE, "AGENT_STOPPED", "the droid has stopped")
}

fn machine_error(e: MachineError) -> RpcError {
    match e {
        MachineError::Busy => typed(error_codes::CONFLICT, "AGENT_BUSY", "the droid is still working on the last request"),
        MachineError::NotFound => typed(error_codes::NOT_FOUND, "SESSION_NOT_FOUND", "no such session"),
        MachineError::NotReady => typed(error_codes::UNAVAILABLE, "AGENT_NOT_READY", "the droid is not set up yet"),
    }
}

/// The command that starts the droid's window. Its webview keeps its data
/// in `data`: without `--data`, `WebView2` would create its user data folder
/// beside the executable, inside the installed plugin release. `camera`
/// lets the webview open the camera. `call_wav` is a WAV file its
/// microphone plays instead of the real one (`--call-wav`).
///
/// Its stdin is a pipe this worker holds and never writes to: the window
/// exits when it closes (`--exit-with-stdin`). The system closes it however
/// this worker ends, killed outright included (by the daemon after its
/// shutdown budget, or by the user), so the window and its webview never
/// outlive the droid.
fn window_command(program: &Path, url: &str, data: &Path, camera: bool, call_wav: Option<&Path>) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    command.arg(url).arg("--data").arg(data).arg("--exit-with-stdin").stdin(std::process::Stdio::piped());
    if camera {
        command.arg("--camera");
    }
    if let Some(wav) = call_wav {
        command.arg("--call-wav").arg(wav);
    }
    command
}

enum Done {
    Brain(Result<Box<CodexBrain>, RpcError>),
    /// A start of Codex failed, and it is tried again: this is the next
    /// attempt, and why the last one failed.
    Starting {
        attempt: u32,
        why: String,
    },
    Signed(Result<Option<Login>, RpcError>),
    Turn {
        session: String,
        result: Result<String, RpcError>,
    },
    /// Codex answered the page's call, or failed to; with a problem for the
    /// droid's status when the failure is one the user must fix.
    CallSettled(Option<String>),
}

struct Actor {
    machine: Machine,
    settings: Settings,
    avatar: AvatarServer,
    brain: Option<Arc<CodexBrain>>,
    frame: Frame,
    login: Option<Login>,
    /// The code of the last failure ([`Actor::fail`]), for the page while
    /// the droid is in the "error" state.
    failure: Option<String>,
    /// Codex reported the sign-in complete before the droid had its
    /// device code (a fast sign-in races `account/login/start`'s reply).
    signed_in_early: bool,
    call_up: bool,
    /// The page reported the call's connection up (`/v1/call-up`): what the
    /// voice says from now on is heard.
    call_connected: bool,
    /// Calls the page asked for that Codex has not answered yet (each
    /// bounded by the call's timeouts): the session does not idle out
    /// meanwhile.
    calls_pending: u32,
    /// The Codex and the data folder for [`crate::doctor::record_realtime`].
    realtime_evidence: Option<(PathBuf, PathBuf)>,
    /// The instance's data folder, where Codex's voices are kept
    /// ([`voices::FILE`]).
    data: Option<PathBuf>,
    /// Replies said to come forward so far: the next one's [`Say::id`].
    said: u64,
    /// The call's transcript, read for the gestures the droid says it makes.
    words: Said,
    /// The reply to say in the next frame.
    next_say: Option<Say>,
    /// `show-avatar` messages so far: the next frame's [`Frame::show`].
    shown: u64,
    next_show: Option<u64>,
    /// Another agent's text whose turn is running (`voice = "live"`): its
    /// session and the text. The answer goes to the voice call.
    answer_in_call: Option<(String, String)>,
    /// What the session's next call opens with (`voice = "live"`): the
    /// text and the answer, kept until the page makes its call.
    opening: Option<(String, Opening)>,
    /// Another agent's text for the page to send into the call (`voice =
    /// "realtime"`, [`Frame::call_text`]), with its session.
    call_text: Option<(String, CallText)>,
    call_texts: u64,
    /// Sessions other agents started: the next frame's [`Frame::wake`].
    woken: u64,
    next_wake: Option<u64>,
    problems: Vec<String>,
    status: watch::Sender<Status>,
    paused: watch::Sender<bool>,
    wake_loop: Option<wake::WakeLoop>,
    /// The `portos-tray` beside `portos`, for the window's menu.
    tray: Option<crate::tray::Tray>,
    /// Codex is starting: the attempt (1 for the first), and why the last
    /// one failed once one has.
    starting: Option<(u32, Option<String>)>,
    /// Clicks waiting for Codex to start: each one's deadline and reply.
    held: Vec<(Instant, oneshot::Sender<Result<(), String>>)>,
    /// How long a click waits for Codex to start.
    starting_click: Duration,
    /// The task starting Codex; stopped with the droid.
    starter: Option<AbortOnDrop>,
    /// Starts Codex again (a new [`Actor::starter`]) after it stopped.
    start_codex: Option<Box<dyn Fn() -> AbortOnDrop + Send>>,
}

/// A task stopped when this is dropped.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Why a click waiting for Codex to start is refused, once it has waited
/// [`Deadlines::starting_click`].
const STILL_STARTING: &str = "Codex is still starting";
/// Codex stopped ([`BrainEvent::Exited`]): the page's code for it.
const CODEX_EXITED: &str = "CODEX_EXITED";

/// An error's code for the page: its `data.reason`, else its `data.type`.
fn code(e: &RpcError) -> Option<String> {
    let reason = e.data.as_ref().and_then(|d| d.get("reason")).and_then(Value::as_str);
    reason.or_else(|| e.kind()).map(str::to_owned)
}

impl Actor {
    async fn run(
        mut self,
        paths: Paths,
        deadlines: Deadlines,
        mut cmds: mpsc::Receiver<Cmd>,
        mut requests: mpsc::Receiver<AvatarRequest>,
        mut wakes: mpsc::Receiver<()>,
    ) {
        let (done_tx, mut done) = mpsc::channel::<Done>(16);
        let (events_tx, mut events) = mpsc::channel::<BrainEvent>(64);
        let start = done_tx.clone();
        self.realtime_evidence = paths.codex_home.parent().map(|data| (paths.codex.clone(), data.to_owned()));
        self.data = paths.codex_home.parent().map(Path::to_owned);
        self.tray = Some(crate::tray::Tray::beside(&paths.portos, &paths.portos_home));
        let camera = self.settings.sees().then(|| self.avatar.camera());
        let (gestures, surfaces) = (Some(self.avatar.gestures()), Some(self.avatar.surfaces()));
        // The droid can hang up a call only when it has a voice.
        let hang_up = self.settings.voice != Voice::Off;
        // A Codex that does not initialize in time, or exits as it starts
        // (seen under heavy load), is killed and started again, after 1, 2,
        // 5, then every 30 seconds, until one starts. Each attempt waits
        // longer for it (20, 40, then 60 seconds), so one slower to start
        // than the first allows is not killed again and again.
        // A Codex that stops later (it did not answer, and a fresh one did
        // not start in time) is started again the same way.
        let live_instructions = self.settings.live_instructions.clone();
        let direct = self.settings.direct();
        let direct_screen = self.settings.direct_screen;
        let start_codex = move || {
            let (paths, events_tx, start) = (paths.clone(), events_tx.clone(), start.clone());
            let (camera, gestures, surfaces, live_instructions) =
                (camera.clone(), gestures.clone(), surfaces.clone(), live_instructions.clone());
            AbortOnDrop(tokio::spawn(async move {
                let mut attempt = 1;
                loop {
                    eprintln!("agent: starting codex (attempt {attempt})");
                    let (camera, gestures, surfaces) = (camera.clone(), gestures.clone(), surfaces.clone());
                    let brain = CodexBrain::start_attempt(
                        &paths.codex,
                        &paths.codex_home,
                        events_tx.clone(),
                        camera,
                        gestures,
                        surfaces,
                        hang_up,
                        deadlines,
                        attempt,
                    )
                    .await;
                    match brain {
                        Err(e) if may_start_later(&e) => {
                            let wait = deadlines.start_backoff(attempt);
                            eprintln!(
                                "agent: codex did not start (attempt {attempt}): {}; trying again in {} ms",
                                e.message,
                                wait.as_millis()
                            );
                            attempt += 1;
                            if start.send(Done::Starting { attempt, why: e.message }).await.is_err() {
                                return;
                            }
                            tokio::time::sleep(wait).await;
                        }
                        brain => {
                            if let Ok(brain) = &brain {
                                eprintln!("agent: codex started (attempt {attempt})");
                                brain.set_live_instructions(live_instructions).await;
                                brain.set_direct(direct, direct_screen).await;
                            }
                            let _ = start.send(Done::Brain(brain.map(Box::new))).await;
                            return;
                        }
                    }
                }
            }))
        };
        self.starter = Some(start_codex());
        self.start_codex = Some(Box::new(start_codex));
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                Some(cmd) = cmds.recv() => self.command(cmd, &done_tx),
                Some(req) = requests.recv() => self.request(req, &done_tx),
                Some(()) = wakes.recv() => {
                    let _ = self.wake(Origin::Wake, &done_tx);
                }
                Some(event) = events.recv() => self.brain_event(event, &done_tx),
                Some(d) = done.recv() => {
                    self.done(d, &done_tx);
                    self.settle_clicks(&done_tx);
                }
                _ = tick.tick() => {
                    self.settle_clicks(&done_tx);
                    if self.calls_pending > 0 {
                        self.handle(Event::Activity);
                    }
                    let _ = self.try_handle(Event::Tick, &done_tx);
                }
            }
        }
    }

    fn command(&mut self, cmd: Cmd, done: &mpsc::Sender<Done>) {
        match cmd {
            Cmd::Start { text, origin, reply } => {
                if self.brain.is_none() {
                    let _ = reply.send(Err(MachineError::NotReady));
                    return;
                }
                let r = self.start(text, origin, done);
                let _ = reply.send(r);
            }
            Cmd::End { id, reply } => {
                let _ = reply.send(self.try_handle(Event::EndSession(id), done));
            }
            Cmd::Show { reply } => {
                self.shown += 1;
                self.next_show = Some(self.shown);
                self.apply(Vec::new(), None);
                let _ = reply.send(());
            }
            Cmd::ListVoices { reply } => match self.brain.clone() {
                Some(brain) => {
                    let data = self.data.clone();
                    tokio::spawn(async move {
                        let _ = reply.send(list_voices(&brain, data).await);
                    });
                }
                None => {
                    let _ = reply.send(Err(machine_error(MachineError::NotReady)));
                }
            },
        }
    }

    /// `start-session`. Another agent's session is the one a click on Talk
    /// opens for the voice: with a voice, the page makes its call, and the
    /// text goes into that call. On GPT-Live the brain answers the text
    /// first (a turn), and the voice says the answer: as the call opens, or
    /// into the call that is up. On the Realtime API the page sends the
    /// text into the call, and the voice answers it. With `voice = "off"`
    /// the text is a turn whose reply is shown.
    fn start(&mut self, text: Option<String>, origin: Origin, done: &mpsc::Sender<Done>) -> Result<(String, String), MachineError> {
        let voice = self.settings.voice;
        let remote = origin == Origin::PortOs && voice != Voice::Off;
        let asleep = self.machine.session().is_none();
        // The last text is still waiting for its call.
        if remote && text.is_some() && self.waiting_for_call() {
            return Err(MachineError::Busy);
        }
        match (voice, text) {
            (Voice::Realtime, Some(text)) if remote => {
                self.try_handle(Event::Join(origin), done)?;
                self.call_texts += 1;
                let session = self.machine.session().unwrap_or_default().to_owned();
                self.call_text = Some((session, CallText { id: self.call_texts, text }));
                eprintln!("agent: another agent's text waits for the voice call");
            }
            (Voice::Live, Some(text)) if remote => {
                self.try_handle(Event::StartSession { text: Some(text.clone()), origin }, done)?;
                let session = self.machine.session().unwrap_or_default().to_owned();
                self.answer_in_call = Some((session, text));
            }
            (_, text) => self.try_handle(Event::StartSession { text, origin }, done)?,
        }
        // The sound a click on Talk makes, for a session that opens.
        if remote && asleep {
            self.woken += 1;
            self.next_wake = Some(self.woken);
        }
        self.apply(Vec::new(), None);
        Ok((self.machine.session().unwrap_or_default().to_owned(), self.machine.state().as_str().to_owned()))
    }

    /// `/v1/call-text`: the page sent [`Actor::call_text`] into the call.
    fn call_text_sent(&mut self, id: u64) {
        if self.call_text.as_ref().is_some_and(|(_, t)| t.id == id) {
            eprintln!("agent: the page sent another agent's text into the voice call");
            self.call_text = None;
        }
        self.handle(Event::Activity);
    }

    /// Another agent's text is waiting for this session's call.
    fn waiting_for_call(&self) -> bool {
        let session = self.machine.session();
        let this = |s: &String| Some(s.as_str()) == session;
        self.opening.as_ref().is_some_and(|(s, _)| this(s)) || self.call_text.as_ref().is_some_and(|(s, _)| this(s))
    }

    fn request(&mut self, req: AvatarRequest, done: &mpsc::Sender<Done>) {
        match req {
            // A click on a surface's button: a turn, as if the user said it.
            AvatarRequest::Action { text, reply } => {
                let started = if self.brain.is_some() {
                    self.try_handle(Event::StartSession { text: Some(text), origin: Origin::User }, done)
                } else {
                    Err(MachineError::NotReady)
                };
                let _ = reply.send(started);
            }
            // A click while Codex is starting waits for it, a while.
            AvatarRequest::Wake { reply } if self.codex_starting() => {
                eprintln!("agent: a click waits for codex to start");
                self.held.push((Instant::now() + self.starting_click, reply));
            }
            AvatarRequest::Wake { reply } => {
                let _ = reply.send(self.wake(Origin::User, done));
            }
            AvatarRequest::Tray { action, reply } => {
                let tray = self.tray.clone();
                tokio::spawn(async move {
                    let answer = match (tray, action) {
                        (None, _) => Err(crate::tray::NOT_INSTALLED.to_owned()),
                        (Some(tray), None) => Ok(tray.status().await),
                        (Some(tray), Some(action)) => tray.act(action).await,
                    };
                    if let Err(why) = &answer {
                        eprintln!("agent: tray action {action:?} not done: {why}");
                    }
                    let _ = reply.send(answer);
                });
            }
            AvatarRequest::Speaking(on) => self.handle(Event::Speaking(on)),
            AvatarRequest::CallTextSent(id) => self.call_text_sent(id),
            AvatarRequest::CallUp => self.on_call_up(),
            AvatarRequest::Ended => {
                // The peer going away does not end Codex's side of the call.
                self.end_call();
                self.handle(Event::CallEnded);
            }
            // End call: the session ends whatever it is doing (a turn is
            // interrupted), as `end-session` ends it.
            AvatarRequest::HangUp => {
                eprintln!("agent: the user hung up");
                if let Some(id) = self.machine.session().map(str::to_owned) {
                    self.handle(Event::EndSession(id));
                } else {
                    self.end_call();
                    self.handle(Event::CallEnded);
                }
            }
            AvatarRequest::Call { sdp, reply } => {
                let refused = if self.brain.is_none() {
                    Some("Codex isn't ready")
                } else if self.settings.voice == Voice::Off {
                    Some("the voice is off")
                } else if self.machine.session().is_none() {
                    Some("the session ended before the call started")
                } else {
                    None
                };
                let (Some(brain), None) = (self.brain.clone(), refused) else {
                    let why = refused.unwrap_or("Codex isn't ready");
                    eprintln!("agent: voice call refused: {why}");
                    let _ = reply.send(Err(why.to_owned()));
                    return;
                };
                self.call_up = true;
                self.call_connected = false;
                self.words = Said::default();
                // Setting the call up is not the user being quiet: the
                // session does not idle out while Codex answers, and its
                // idle time counts from when they can talk. A slow window
                // or a slow answer does not close it first.
                self.calls_pending += 1;
                self.handle(Event::Activity);
                let (voice, speaker) = (self.settings.voice, self.settings.voice_name.clone());
                eprintln!("agent: voice call requested");
                let done = done.clone();
                let evidence = self.realtime_evidence.clone().filter(|_| voice == Voice::Realtime);
                tokio::spawn(async move {
                    let answer = brain.call(&sdp, voice, speaker.as_deref()).await;
                    // The stock Codex refusing the Realtime API: the droid's
                    // status says so until the setting or Codex changes.
                    let mut problem = None;
                    if let Err(e) = &answer {
                        eprintln!("agent: voice call failed: {}", e.message);
                        let reason = e.data.as_ref().and_then(|d| d.get("reason")).and_then(Value::as_str);
                        if reason == Some(crate::codex::REALTIME_NEEDS_PATCHED_CODEX) {
                            problem = Some(e.message.clone());
                        }
                    }
                    // What the doctor tells of `voice = "realtime"`: a call
                    // Codex answered, or the stock Codex's refusal.
                    if let Some((codex, data)) = evidence
                        && (answer.is_ok() || problem.is_some())
                    {
                        let refusal = problem.clone();
                        let _ = tokio::task::spawn_blocking(move || crate::doctor::record_realtime(&data, &codex, refusal)).await;
                    }
                    let _ = done.send(Done::CallSettled(problem)).await;
                    let answer = answer.map_err(|e| e.message);
                    let _ = reply.send(answer);
                });
            }
        }
    }

    /// Plays the gestures the droid said it makes (see [`crate::said`]).
    fn play_said(&self, play: Vec<&'static str>) {
        for name in play {
            eprintln!("agent: the droid said it makes gesture {name}");
            if let Err(e) = self.avatar.gestures().show(name) {
                eprintln!("agent: gesture {name}: {}", e.message);
            }
        }
    }

    fn brain_event(&mut self, event: BrainEvent, done: &mpsc::Sender<Done>) {
        match event {
            BrainEvent::Transcript { role, text } => {
                if let Some(role) = Role::from_codex(&role) {
                    let play = self.words.done(role, &text);
                    self.play_said(play);
                }
                if role == "assistant" && !text.trim().is_empty() {
                    self.frame.caption = Some(text);
                    self.frame.caption_spoken = true;
                }
                self.handle(Event::Activity);
            }
            BrainEvent::Working(on) => self.handle(Event::Working(on)),
            BrainEvent::TranscriptDelta { role, text } => {
                if let Some(role) = Role::from_codex(&role) {
                    let play = self.words.delta(role, &text);
                    self.play_said(play);
                }
                self.handle(Event::Activity);
            }
            BrainEvent::CallClosed { thread, reason } => {
                // Only the close of the call that is up ends it: Codex also
                // closes a call it replaces with the one being set up, and
                // reports again the close of a call already hung up.
                let current = self.call_up && self.calls_pending == 0;
                let spoiled = reason.as_deref() == Some(crate::codex::HISTORY_RECOVERY_REQUIRED);
                // A call Codex ended on its side (a lost connection) can
                // leave its thread taking no more calls until it is reloaded:
                // the next call starts a new thread. Not while a call is
                // being set up on it.
                if (current || spoiled)
                    && self.calls_pending == 0
                    && let Some(brain) = self.brain.clone()
                {
                    tokio::spawn(async move { brain.forget_thread(thread).await });
                }
                if current {
                    eprintln!("agent: Codex ended the voice call ({})", reason.as_deref().unwrap_or("no reason"));
                    self.words = Said::default();
                    self.call_up = false;
                    self.call_connected = false;
                    self.handle(Event::CallEnded);
                }
            }
            BrainEvent::LoginCompleted { success } => {
                self.login = None;
                if success {
                    self.signed_in_early = true;
                    self.handle(Event::SetupDone);
                } else {
                    self.signed_in_early = false;
                    self.ask_login(done);
                }
            }
            // The brain called `end_call`: the session ends once the
            // droid's goodbye has played (the machine's ticks).
            BrainEvent::HangUp => {
                eprintln!("agent: the droid hangs up");
                self.handle(Event::HangUp);
            }
            // The call or turn going on fails; Codex is started again, as
            // when the droid starts, and the droid is ready once it is.
            BrainEvent::Exited(why) => {
                eprintln!("agent: codex stopped ({why}); starting it again");
                self.brain = None;
                self.call_up = false;
                self.call_connected = false;
                self.fail(Some(CODEX_EXITED.to_owned()), "Codex stopped".into());
                if let Some(start_codex) = &self.start_codex {
                    self.starting = Some((1, Some(format!("Codex stopped: {why}"))));
                    self.starter = Some(start_codex());
                    self.handle(Event::SetupNeeded("Starting Codex again".into()));
                } else {
                    self.problems.push(format!("Codex stopped: {why}"));
                }
            }
        }
    }

    fn done(&mut self, d: Done, done: &mpsc::Sender<Done>) {
        match d {
            Done::CallSettled(problem) => {
                self.calls_pending = self.calls_pending.saturating_sub(1);
                if let Some(problem) = problem
                    && !self.problems.contains(&problem)
                {
                    self.problems.push(problem);
                }
                self.handle(Event::Activity);
            }
            Done::Starting { attempt, why } => {
                self.starting = Some((attempt, Some(why)));
                self.handle(Event::SetupNeeded(format!("Codex is starting (attempt {attempt})")));
            }
            Done::Brain(Ok(brain)) => {
                self.starting = None;
                let brain: Arc<CodexBrain> = Arc::from(brain);
                self.brain = Some(Arc::clone(&brain));
                self.signed_in_early = false;
                self.ask_login(done);
                // The voices the settings window offers, as this Codex
                // lists them; the built-in ones stand in when it cannot.
                let data = self.data.clone();
                tokio::spawn(async move {
                    if let Err(e) = list_voices(&brain, data).await {
                        eprintln!("agent: codex did not list its voices ({}); the settings offer the built-in ones", e.message);
                    }
                });
            }
            Done::Brain(Err(e)) => {
                self.starting = None;
                self.problems.push(e.message.clone());
                self.fail(code(&e), format!("Codex is not available: {}", e.message));
            }
            Done::Signed(Ok(None)) => {
                self.signed_in_early = false;
                self.login = None;
                self.handle(Event::SetupDone);
            }
            Done::Signed(Ok(Some(_))) if std::mem::take(&mut self.signed_in_early) => {
                self.login = None;
                self.handle(Event::SetupDone);
            }
            Done::Signed(Ok(Some(login))) => {
                self.login = Some(login);
                self.handle(Event::SetupNeeded("Sign in to ChatGPT".into()));
            }
            Done::Signed(Err(e)) => {
                self.problems.push(e.message.clone());
                self.fail(code(&e), format!("Codex sign-in failed: {}", e.message));
            }
            Done::Turn { session, result } => {
                if self.machine.session() != Some(session.as_str()) {
                    return;
                }
                let in_call = self.answer_in_call.take().filter(|(s, _)| *s == session).map(|(_, text)| text);
                match result {
                    // Another agent's text on GPT-Live: the voice says the
                    // answer, in the call that is up or as the call opens.
                    Ok(reply) if let Some(text) = in_call => {
                        let answer = if reply.trim().is_empty() { "Done.".to_owned() } else { reply };
                        let opening = Opening { text, answer };
                        if self.call_connected {
                            self.say_in_call(opening);
                        } else {
                            eprintln!("agent: the answer to another agent's text waits for the voice call");
                            self.opening = Some((session, opening));
                        }
                        self.handle(Event::TurnHandedOff);
                    }
                    Ok(reply) => {
                        // Another agent started this session: the user is
                        // not looking, so come forward and show the reply.
                        if self.machine.origin() == Some(Origin::PortOs) && !reply.trim().is_empty() {
                            self.said += 1;
                            self.next_say = Some(Say { id: self.said, text: reply.clone() });
                        }
                        self.handle(Event::TurnFinished(reply));
                    }
                    // The call was hung up during the turn, which stopped it:
                    // the session ends, as a hang-up between turns ends it.
                    Err(e) if e.data.as_ref().and_then(|d| d.get("reason")).and_then(Value::as_str) == Some(TURN_CANCELLED) => {
                        self.handle(Event::EndSession(session));
                    }
                    Err(e) => self.fail(code(&e), e.message.clone()),
                }
            }
        }
    }

    /// Why the droid is degraded: Codex failing to start (while it is tried
    /// again), then the other problems.
    fn problem(&self) -> Option<String> {
        let starting =
            self.starting.as_ref().and_then(|(attempt, why)| Some(format!("Codex is starting (attempt {attempt}): {}", why.as_ref()?)));
        let all: Vec<&str> = starting.as_deref().into_iter().chain(self.problems.iter().map(String::as_str)).collect();
        (!all.is_empty()).then(|| all.join("; "))
    }

    /// Checks the account; signs in with a device code when signed out.
    fn ask_login(&self, done: &mpsc::Sender<Done>) {
        let Some(brain) = self.brain.clone() else { return };
        let done = done.clone();
        tokio::spawn(async move {
            let r = match brain.signed_in().await {
                Ok(true) => Ok(None),
                Ok(false) => brain.login().await.map(Some),
                Err(e) => Err(e),
            };
            let _ = done.send(Done::Signed(r)).await;
        });
    }

    /// The page's call is connected: an answer waiting for it goes in now.
    /// Given at the call's start instead (`initialItems`), GPT-Live took
    /// some 17 seconds to say it; put into the call once it is up, it says
    /// it at once.
    fn on_call_up(&mut self) {
        if !self.call_up {
            return;
        }
        self.call_connected = true;
        self.handle(Event::CallConnected);
        let session = self.machine.session().map(str::to_owned);
        if let Some(opening) = self.opening.take().filter(|(s, _)| Some(s) == session.as_ref()).map(|(_, o)| o) {
            self.say_in_call(opening);
        }
    }

    /// GPT-Live says another agent's text's answer in the call that is up.
    fn say_in_call(&self, opening: Opening) {
        let Some(brain) = self.brain.clone() else { return };
        eprintln!("agent: the answer to another agent's text goes into the voice call");
        tokio::spawn(async move {
            if let Err(e) = brain.answer_in_call(opening).await {
                eprintln!("agent: the answer did not reach the voice call: {}", e.message);
            }
        });
    }

    fn end_call(&mut self) {
        self.call_connected = false;
        if std::mem::take(&mut self.call_up)
            && let Some(brain) = self.brain.clone()
        {
            tokio::spawn(async move { brain.end_call().await });
        }
    }

    /// Codex is starting, or the droid is reading whether it is signed in:
    /// a click waits for it rather than being refused.
    fn codex_starting(&self) -> bool {
        self.starting.is_some() || (self.brain.is_some() && self.login.is_none() && matches!(self.machine.state(), State::Setup(_)))
    }

    /// Answers the clicks waiting for Codex: each is taken (or refused, as
    /// any click) once Codex is up, or refused once it has waited too long.
    fn settle_clicks(&mut self, done: &mpsc::Sender<Done>) {
        if self.held.is_empty() {
            return;
        }
        if !self.codex_starting() {
            for (_, reply) in std::mem::take(&mut self.held) {
                let _ = reply.send(self.wake(Origin::User, done));
            }
            return;
        }
        let now = Instant::now();
        let (late, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.held).into_iter().partition(|(by, _)| *by <= now);
        self.held = waiting;
        for (_, reply) in late {
            eprintln!("agent: wake ignored: {STILL_STARTING}");
            let _ = reply.send(Err(STILL_STARTING.to_owned()));
        }
    }

    /// A wake (a click or the wake word): the session it opens or finds, or
    /// why the droid cannot take it, which the worker logs.
    fn wake(&mut self, origin: Origin, done: &mpsc::Sender<Done>) -> Result<(), String> {
        let taken = if self.brain.is_some() { self.try_handle(Event::Wake(origin), done) } else { Err(MachineError::NotReady) };
        taken.map_err(|_| {
            let why = match self.machine.state() {
                State::Setup(_) if self.brain.is_some() => "Sign in to ChatGPT first",
                _ => "Codex isn't ready",
            };
            eprintln!("agent: wake ignored: {why}");
            why.to_owned()
        })
    }

    /// The droid failed: the "error" state, with the caption `message` and
    /// the page's `reason` (`code`).
    fn fail(&mut self, code: Option<String>, message: String) {
        self.failure = code;
        self.handle(Event::Failed(message));
    }

    /// Handles an event nobody waits on: a refusal is not an error here.
    fn handle(&mut self, event: Event) {
        if let Ok(effects) = self.machine.handle(event, Instant::now()) {
            self.apply(effects, None);
        }
    }

    fn try_handle(&mut self, event: Event, done: &mpsc::Sender<Done>) -> Result<(), MachineError> {
        let effects = self.machine.handle(event, Instant::now())?;
        self.apply(effects, Some(done));
        Ok(())
    }

    fn apply(&mut self, effects: Vec<Effect>, done: Option<&mpsc::Sender<Done>>) {
        // A reply to say is in the one frame that carries it, so a page that
        // connects later does not say it again.
        self.frame.say = self.next_say.take();
        self.frame.show = self.next_show.take();
        self.frame.wake = self.next_wake.take();
        for effect in effects {
            match effect {
                Effect::Show(state) => {
                    if matches!(state, State::Idle | State::Thinking) {
                        self.frame.caption = None;
                        self.frame.caption_spoken = false;
                    }
                    state.as_str().clone_into(&mut self.frame.state);
                }
                Effect::Caption(text) => {
                    self.frame.caption = Some(text);
                    self.frame.caption_spoken = false;
                }
                Effect::RunTurn { session, text } => {
                    if let (Some(brain), Some(done)) = (self.brain.clone(), done) {
                        let done = done.clone();
                        tokio::spawn(async move {
                            let result = brain.turn(&text).await;
                            let _ = done.send(Done::Turn { session, result }).await;
                        });
                    } else {
                        // Not reachable: a turn needs a ready machine, and
                        // the machine is ready only with a brain.
                        self.frame.caption = Some("Codex is not available".into());
                        self.frame.caption_spoken = false;
                    }
                }
                Effect::EndCall => {
                    self.end_call();
                    if let Some(brain) = self.brain.clone() {
                        tokio::spawn(async move { brain.new_thread().await });
                    }
                }
            }
        }
        self.publish();
    }

    fn publish(&mut self) {
        // What waited for a session's call goes with the session.
        let session = self.machine.session().map(str::to_owned);
        let this = |s: &String| Some(s) == session.as_ref();
        if !self.answer_in_call.as_ref().is_some_and(|(s, _)| this(s)) {
            self.answer_in_call = None;
        }
        if !self.opening.as_ref().is_some_and(|(s, _)| this(s)) {
            self.opening = None;
        }
        if !self.call_text.as_ref().is_some_and(|(s, _)| this(s)) {
            self.call_text = None;
        }
        self.frame.call_text = self.call_text.as_ref().map(|(_, t)| t.clone());
        let state = self.machine.state();
        self.frame.state = state.as_str().to_owned();
        self.frame.session = self.machine.session().map(str::to_owned);
        self.frame.reason = if matches!(state, State::Error(_)) { self.failure.clone() } else { None };
        self.frame.login = self.login.clone();
        self.frame.voice = self.settings.voice != Voice::Off && self.brain.is_some();
        self.frame.camera = self.settings.sees();
        self.frame.camera_stills = self.settings.stills();
        self.frame.wake_word = self.wake_loop.is_some();
        self.frame.sounds = self.settings.sounds;
        self.frame.starting = self.codex_starting();
        self.avatar.publish(self.frame.clone());
        let _ = self.paused.send(self.machine.session().is_some() || !matches!(state, State::Idle | State::Error(_)));
        let status = Status {
            state: self.frame.state.clone(),
            session: self.frame.session.clone(),
            origin: self.machine.origin().map(|o| o.as_str().to_owned()),
            caption: self.frame.caption.clone(),
            login: self.login.clone(),
            problem: self.problem(),
        };
        self.status.send_if_modified(|s| {
            let changed = *s != status;
            *s = status;
            changed
        });
    }
}

/// Finds the Codex executable: the configured path, then the one Port OS
/// ships beside the worker, then `PATH` ([`crate::codex_bundle::locate`]).
#[must_use]
pub fn find_codex(configured: Option<&Path>, beside: Option<&Path>) -> Option<PathBuf> {
    crate::codex_bundle::locate(configured, beside).map(|(path, _)| path)
}

fn exe(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// The Port OS home of an instance, from its data directory
/// (`<home>/instances/<id>/data`).
#[must_use]
pub fn portos_home(data_directory: &Path) -> Option<PathBuf> {
    data_directory.parent()?.parent()?.parent().map(Path::to_owned)
}

/// The avatar window's webview data folder, from the instance's data
/// directory: `<data>/webview`.
#[must_use]
pub fn webview_data_dir(data_directory: &Path) -> PathBuf {
    data_directory.join("webview")
}

#[derive(Default)]
struct Inner {
    settings: Option<Settings>,
    droid: Option<Droid>,
    publisher: Option<JoinHandle<()>>,
}

/// The agent plugin.
#[derive(Default)]
pub struct AgentPlugin {
    inner: Mutex<Inner>,
}

impl AgentPlugin {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn status(&self) -> Status {
        self.lock().droid.as_ref().map_or_else(Status::default, Droid::status)
    }

    async fn start_droid(&self, params: &InstanceStartParams) -> Result<(Settings, Droid), RpcError> {
        let settings = Settings::from_config(&params.config)?;
        let detector = wake::detector(&settings)?;
        let data = PathBuf::from(&params.data_directory);
        let worker_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_owned));
        let portos = settings
            .portos_path
            .clone()
            .or_else(|| worker_dir.as_ref().map(|d| d.join(exe("portos"))))
            .unwrap_or_else(|| PathBuf::from(exe("portos")));
        let portos_home = portos_home(&data)
            .ok_or_else(|| typed(error_codes::INTERNAL_ERROR, "DATA_DIRECTORY_UNEXPECTED", "unexpected data directory"))?;
        let codex_home = data.join("codex");
        let spec = home::HomeSpec {
            portos: portos.clone(),
            portos_home: portos_home.clone(),
            model: settings.model.clone(),
            unattended: settings.unattended,
            name: settings.name.clone(),
            camera: settings.sees(),
            voice: settings.voice != Voice::Off,
            effort: settings.reasoning_effort.clone(),
            service_tier: settings.service_tier.clone(),
            direct: settings.direct(),
            instructions: settings.codex_instructions.clone(),
        };
        if settings.camera && !settings.sees() {
            eprintln!("agent: the camera needs a voice call (voice = \"off\"); it stays off");
        }
        home::write(&codex_home, &spec)
            .map_err(|e| typed(error_codes::INTERNAL_ERROR, "CODEX_HOME_FAILED", format!("cannot write {}: {e}", codex_home.display())))?;
        let codex = find_codex(settings.codex_path.as_deref(), worker_dir.as_deref()).unwrap_or_else(|| PathBuf::from(exe("codex")));
        let avatar_window = worker_dir.map_or_else(|| PathBuf::from(exe("portos-avatar")), |d| d.join(exe("portos-avatar")));
        let avatar_data = webview_data_dir(&data);
        let bundled = portos.parent().and_then(crate::agents::installed_dir);
        let character = crate::character::resolve(settings.character.as_deref(), bundled.as_deref(), &data);
        let paths = Paths { codex_home, codex, portos, portos_home, avatar_window, avatar_data, character };
        let droid = Droid::start(settings.clone(), paths, detector).await?;
        // The page's URL (with its token), for opening it in another
        // webview or browser; readable only by this user, like the home.
        if let Some(url) = droid.url() {
            let _ = std::fs::write(data.join("avatar-url"), url);
        }
        Ok((settings, droid))
    }
}

impl Plugin for AgentPlugin {
    async fn validate_config(&self, config: &Value) -> Result<(), RpcError> {
        let settings = Settings::from_config(config)?;
        wake::detector(&settings).map(|_| ())
    }

    async fn start(&self, ctx: Context, params: InstanceStartParams) -> Result<(), RpcError> {
        let (settings, droid) = self.start_droid(&params).await?;
        let mut changes = droid.watch();
        let publisher = tokio::spawn(async move {
            let mut revision = 1;
            let mut last = Map::new();
            while changes.changed().await.is_ok() {
                let attrs = changes.borrow_and_update().attributes();
                if attrs != last {
                    revision += 1;
                    ctx.publish_attributes(ROUTE_ID, revision, attrs.clone()).await;
                    last = attrs;
                }
            }
        });
        let mut g = self.lock();
        if let Some(p) = g.publisher.replace(publisher) {
            p.abort();
        }
        g.settings = Some(settings);
        g.droid = Some(droid);
        Ok(())
    }

    async fn routes(&self) -> Result<RoutesEnumerateResult, RpcError> {
        let name = self
            .lock()
            .settings
            .as_ref()
            .map(|s| s.name.clone())
            .ok_or_else(|| typed(error_codes::UNAVAILABLE, "NOT_STARTED", "not started"))?;
        Ok(RoutesEnumerateResult {
            revision: 1,
            routes: vec![WorkerRoute {
                native_id: ROUTE_ID.into(),
                display_name: name,
                interfaces: vec![
                    InterfaceRef { name: ns(), version: "1.0".into(), messages: None, configuration: None },
                    InterfaceRef {
                        name: surface::namespace(),
                        version: "1.0".into(),
                        messages: None,
                        configuration: Some(surface::configuration()),
                    },
                ],
                availability: Availability::Ready,
                attributes: self.status().attributes(),
                ontological_types: vec!["VOICE_ASSISTANT".into()],
                manufacturer: None,
                model: None,
                mac_addresses: Vec::new(),
            }],
        })
    }

    async fn dispatch(&self, params: DispatchParams) -> Result<DispatchResult, RpcError> {
        if params.local_route_id != ROUTE_ID {
            return Err(RpcError::new(error_codes::NOT_FOUND, format!("no route {:?}", params.local_route_id)));
        }
        let h = &params.message.header;
        let body = &params.message.body;
        let surface_message = h.namespace == surface::namespace();
        if h.namespace != ns() && !surface_message {
            return Err(RpcError::new(error_codes::UNSUPPORTED, format!("unsupported message {}/{}", h.namespace, h.name)));
        }
        let droid =
            self.lock().droid.as_ref().map(Droid::handle).ok_or_else(|| typed(error_codes::UNAVAILABLE, "NOT_STARTED", "not started"))?;
        if surface_message {
            let response = droid.surface_message(h, body).await?;
            return Ok(DispatchResult { outcome: Outcome::Completed, response });
        }
        let response = match h.name.as_str() {
            "start-session" => {
                let text = body.get("initialText").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned);
                let (session, state) = droid.start_session(text, Origin::PortOs).await?;
                // The droid's window opens, if it was closed, and comes
                // forward, as `show-avatar` does: its page makes the call.
                if let Err(e) = droid.show_avatar().await {
                    eprintln!("agent: {}", e.message);
                }
                Some(Message {
                    header: MessageHeader {
                        namespace: h.namespace.clone(),
                        name: "start-session-response".into(),
                        version: h.version.clone(),
                    },
                    body: json!({"sessionId": session, "state": state}),
                })
            }
            "end-session" => {
                let id = body
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| typed(error_codes::INVALID_PARAMS, "SESSION_ID_REQUIRED", "end-session needs sessionId"))?;
                droid.end_session(id).await?;
                None
            }
            // Port OS Desktop's own messages, for the tray: not in the
            // canonical interface, and never sent by Port OS Cloud.
            "show-avatar" => {
                droid.show_avatar().await?;
                None
            }
            "close-avatar" => {
                droid.close_avatar();
                None
            }
            // Codex's voices, asked now and kept for `portos agent
            // settings` (the settings window, when its list is stale).
            "list-voices" => {
                let catalogue = droid.list_voices().await?;
                Some(Message {
                    header: MessageHeader {
                        namespace: h.namespace.clone(),
                        name: "list-voices-response".into(),
                        version: h.version.clone(),
                    },
                    body: serde_json::to_value(&catalogue).unwrap_or(Value::Null),
                })
            }
            other => return Err(RpcError::new(error_codes::UNSUPPORTED, format!("unsupported message {INTERFACE}/{other}"))),
        };
        Ok(DispatchResult { outcome: Outcome::Completed, response })
    }

    async fn query_attributes(&self, _params: AttributesQueryParams) -> Result<Map<String, Value>, RpcError> {
        Ok(self.status().attributes())
    }

    async fn health(&self) -> HealthResult {
        let status = self.status();
        match status.problem {
            Some(detail) => HealthResult { status: HealthStatus::Degraded, detail: Some(detail) },
            None if status.state == "error" => HealthResult { status: HealthStatus::Degraded, detail: status.caption },
            None => HealthResult { status: HealthStatus::Ok, detail: None },
        }
    }

    async fn stop(&self) {
        let (droid, publisher) = {
            let mut g = self.lock();
            (g.droid.take(), g.publisher.take())
        };
        if let Some(p) = publisher {
            p.abort();
        }
        drop(droid);
    }
}

/// Sends commands to a [`Droid`].
#[derive(Clone)]
pub struct DroidHandle {
    cmds: mpsc::Sender<Cmd>,
    surfaces: Surfaces,
    window: SharedWindow,
}

impl DroidHandle {
    /// Starts (or continues) a session; with `text`, runs it as a turn.
    /// Returns the session id and the state.
    pub async fn start_session(&self, text: Option<String>, origin: Origin) -> Result<(String, String), RpcError> {
        let (reply, rx) = oneshot::channel();
        self.cmds.send(Cmd::Start { text, origin, reply }).await.map_err(|_| stopped())?;
        rx.await.map_err(|_| stopped())?.map_err(machine_error)
    }

    /// Asks Codex for its voices now and keeps them in the instance's data
    /// folder ([`voices::FILE`]).
    pub async fn list_voices(&self) -> Result<Catalogue, RpcError> {
        let (reply, rx) = oneshot::channel();
        self.cmds.send(Cmd::ListVoices { reply }).await.map_err(|_| stopped())?;
        rx.await.map_err(|_| stopped())?
    }

    pub async fn end_session(&self, id: &str) -> Result<(), RpcError> {
        let (reply, rx) = oneshot::channel();
        self.cmds.send(Cmd::End { id: id.to_owned(), reply }).await.map_err(|_| stopped())?;
        rx.await.map_err(|_| stopped())?.map_err(machine_error)
    }

    /// Brings the droid's face forward: opens the window again if it was
    /// closed, and puts a show signal in the next frame, which the page
    /// passes to its window.
    pub async fn show_avatar(&self) -> Result<(), RpcError> {
        lock_window(&self.window).open()?;
        let (reply, rx) = oneshot::channel();
        self.cmds.send(Cmd::Show { reply }).await.map_err(|_| stopped())?;
        rx.await.map_err(|_| stopped())
    }

    /// The surface the droid's window draws.
    #[must_use]
    pub fn surfaces(&self) -> &Surfaces {
        &self.surfaces
    }

    /// A `generative-ui` message, and its response if it has one. A shown
    /// surface brings the window forward (and opens it if it was closed).
    async fn surface_message(&self, h: &MessageHeader, body: &Value) -> Result<Option<Message>, RpcError> {
        let reply = |name: &str, body: Value| {
            Some(Message { header: MessageHeader { namespace: h.namespace.clone(), name: name.into(), version: h.version.clone() }, body })
        };
        match h.name.as_str() {
            "show-surface" => {
                self.surfaces.show(body)?;
                if let Err(e) = self.show_avatar().await {
                    eprintln!("agent: {}", e.message);
                }
                Ok(None)
            }
            "update-surface" => self.surfaces.update(body).map(|_| None),
            "close-surface" => self.surfaces.close(body).map(|()| None),
            "get-surface" => Ok(reply("get-surface-response", self.surfaces.get(body)?)),
            "get-components" => Ok(reply("get-components-response", surface::components())),
            other => Err(RpcError::new(error_codes::UNSUPPORTED, format!("unsupported message {}/{other}", surface::INTERFACE))),
        }
    }

    /// Closes the droid's window. The droid keeps running; `show_avatar`
    /// opens it again.
    pub fn close_avatar(&self) {
        lock_window(&self.window).close();
    }
}

#[cfg(test)]
mod tests;
