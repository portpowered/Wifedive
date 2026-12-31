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

use crate::avatar::{AvatarRequest, AvatarServer, CallText, Frame, Line, Say};
use crate::codex::{BrainEvent, CodexBrain, Deadlines, Login, Opening, TURN_CANCELLED, home, may_start_later};
use crate::machine::{Effect, Event, Machine, MachineError, Origin, State};
use crate::said::{Role, Said};
use crate::settings::{AvatarMode, Settings, Voice, typed};
use crate::surface::{self, Surfaces};
use crate::voices::{self, Catalogue};
use crate::wake;
use crate::wifedive::CallLink;
use crate::wifedive::view::CallView;

/// The one route this plugin offers.
pub const ROUTE_ID: &str = "assistant";
const INTERFACE: &str = "assistant-session";
const TICK: Duration = Duration::from_millis(250);
/// How long a failure of the wifedive call link shows as an error.
const REFUSAL_SHOWN: Duration = Duration::from_secs(8);

/// Whether the droid's error is a failure of the wifedive call link
/// (`failure`) and it has shown long enough since `since`, or its card was
/// `dismissed`.
fn refusal_over(failure: Option<&str>, wifedive: bool, in_error: bool, since: Option<Instant>, now: Instant, dismissed: bool) -> bool {
    let link = if wifedive { crate::wifedive::is_call_failure } else { crate::wifedive::is_link_failure };
    in_error && failure.is_some_and(link) && (dismissed || since.is_some_and(|t| now.saturating_duration_since(t) >= REFUSAL_SHOWN))
}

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
    /// A Wifedive droid's sign-in home: the person's own `CODEX_HOME` when they are
    /// signed in to Codex there ([`own_codex_sign_in`]), the one Wifedive calls read too.
    /// None: the droid signs in through [`Paths::codex_home`].
    pub own_codex_home: Option<PathBuf>,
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
        sign_in: bool,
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
    /// `voice = "wifedive"`: never keeps the keyboard (`--wifedive`).
    wifedive: bool,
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
        let child = window_command(&self.program, &self.url, &self.data, self.camera, self.wifedive, self.call_wav.as_deref())
            .spawn()
            .map_err(|e| {
                typed(
                    error_codes::UNAVAILABLE,
                    "AVATAR_WINDOW_FAILED",
                    format!("cannot open the avatar window ({}): {e}", self.program.display()),
                )
            })?;
        self.child = Some(child);
        Ok(())
    }

    /// The window's process, while it runs: its top-level windows are what
    /// a wifedive call never sees or clicks (`start-call`'s `own_windows`).
    fn pid(&mut self) -> Option<u32> {
        if !self.running() {
            return None;
        }
        self.child.as_ref().map(std::process::Child::id)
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
    usage: crate::codex::usage::Usage,
    cmds: mpsc::Sender<Cmd>,
    surfaces: Surfaces,
    status: watch::Receiver<Status>,
    url: Option<String>,
    task: JoinHandle<()>,
    window: SharedWindow,
    #[cfg(test)]
    hooks: TestHooks,
}

/// What tests reach into a running droid with.
#[cfg(test)]
struct TestHooks {
    /// The wake loop's channel, to say the wake word was heard.
    heard: mpsc::Sender<()>,
    /// What the wifedive call link was asked to send (none with another
    /// voice).
    link_asked: Option<Arc<Mutex<Vec<&'static str>>>>,
}

impl Droid {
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
        DroidHandle {
            usage: self.usage.clone(),
            cmds: self.cmds.clone(),
            surfaces: self.surfaces.clone(),
            window: Arc::clone(&self.window),
        }
    }
}

impl Drop for Droid {
    fn drop(&mut self) {
        self.task.abort();
        lock_window(&self.window).close();
    }
}

/// The wake word's loop, with `detector`, paused while `paused` says so;
/// none without a detector, or, with why in `problems`, if it cannot start.
fn wake_loop(
    settings: &Settings,
    detector: Option<Box<dyn wake::Detector>>,
    paused: watch::Receiver<bool>,
    heard: mpsc::Sender<()>,
    problems: &mut Vec<String>,
) -> Option<wake::WakeLoop> {
    wake::spawn_wake_loop(wake::source(settings), detector?, paused, heard)
        .inspect_err(|e| problems.push(format!("no wake word: {}", e.message)))
        .ok()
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
/// lets the webview open the camera; `wifedive` keeps the window out of
/// screen capture and off the keyboard. Only the page's own calls use the
/// optional WAV microphone.
///
/// Its stdin is a pipe this worker holds and never writes to: the window
/// exits when it closes (`--exit-with-stdin`). The system closes it however
/// this worker ends, killed outright included (by the daemon after its
/// shutdown budget, or by the user), so the window and its webview never
/// outlive the droid.
fn window_command(program: &Path, url: &str, data: &Path, camera: bool, wifedive: bool, call_wav: Option<&Path>) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    command.arg(url).arg("--data").arg(data).arg("--exit-with-stdin").stdin(std::process::Stdio::piped());
    if camera {
        command.arg("--camera");
    }
    if wifedive {
        command.arg("--wifedive");
    } else if let Some(wav) = call_wav {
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
    Stream {
        session: String,
        event: stream::Update,
    },
}

struct Actor {
    machine: Machine,
    settings: Settings,
    avatar: AvatarServer,
    brain: Option<Arc<CodexBrain>>,
    stream: Option<stream::Factory>,
    external: Option<external::Factory>,
    conversation: Option<crate::codex::Respond>,
    external_job: Option<AbortOnDrop>,
    stream_task: Option<AbortOnDrop>,
    /// The startup account check, cancelled with the droid.
    usage_task: Option<AbortOnDrop>,
    login_check: sign_in::LoginCheck,
    frame: Frame,
    login: Option<Login>,
    /// The code of the last failure ([`Actor::fail`]), for the page while
    /// the droid is in the "error" state.
    failure: Option<String>,
    /// A direct request may have run. Restarting Codex cannot settle it.
    direct_warning: Option<String>,
    /// When the droid last failed ([`Actor::fail`]).
    failed_at: Option<Instant>,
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
    /// The droid's window, for its own windows' handles (wifedive).
    window: SharedWindow,
    /// `voice = "wifedive"`: Talk and End call go to the Skydive route.
    link: Option<CallLink>,
    /// Where the wifedive call is ([`call`]).
    call: CallView,
    /// Input line state ([`line`]): microphone or local task scope.
    line: Line,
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

/// Finds the Codex executable: the configured path, then the one Port OS
/// ships beside the worker, then `PATH` ([`crate::codex_bundle::locate`]).
#[must_use]
pub fn find_codex(configured: Option<&Path>, beside: Option<&Path>) -> Option<PathBuf> {
    crate::codex_bundle::locate(configured, beside).map(|(path, _)| path)
}

fn exe(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

impl Paths {
    /// Where the droid checks and makes its `ChatGPT` sign-in.
    #[must_use]
    pub fn sign_in_home(&self) -> &Path {
        self.own_codex_home.as_deref().unwrap_or(&self.codex_home)
    }
}

/// The person's own Codex home (`$CODEX_HOME`, else `~/.codex`) when they are signed in
/// to Codex there: Wifedive's calls read that sign-in (the runtime's `start_config`), so a
/// Wifedive droid never asks them to sign in again.
#[must_use]
pub fn own_codex_sign_in() -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let own = var("CODEX_HOME").or_else(|| var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(|h| h.join(".codex")))?;
    own.join("auth.json").is_file().then_some(own)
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

/// Sends commands to a [`Droid`].
#[derive(Clone)]
pub struct DroidHandle {
    usage: crate::codex::usage::Usage,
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
        self.show(false).await
    }

    async fn show(&self, sign_in: bool) -> Result<(), RpcError> {
        lock_window(&self.window).open()?;
        let (reply, rx) = oneshot::channel();
        self.cmds.send(Cmd::Show { sign_in, reply }).await.map_err(|_| stopped())?;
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
                self.surfaces.external_writer().show(body)?;
                if let Err(e) = self.show_avatar().await {
                    eprintln!("agent: {}", e.message);
                }
                Ok(None)
            }
            "update-surface" => self.surfaces.external_writer().update(body).map(|_| None),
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

mod actor;
mod brain_events;
mod external;
/// The avatar input line.
mod line;
mod sign_in;
mod startup;
mod state;
mod stream;
mod worker;

pub use worker::AgentPlugin;

/// The wifedive call's side of the droid.
mod call;

#[cfg(test)]
mod tests;
