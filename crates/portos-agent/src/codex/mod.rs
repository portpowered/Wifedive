//! The droid's brain: a `codex app-server` child process with its own
//! `CODEX_HOME` ([`home`]). Text turns run as Codex turns; a voice call is
//! Codex's realtime call (GPT-Live), whose WebRTC media the avatar page
//! holds, as Echo's bridge holds it on the Echo.
//!
//! The client is portos-rs's `portos-codex`, shared with Echo. Its IO is
//! driven by its caller, so one task here owns it: it runs the droid's calls
//! one at a time and, between them, passes Codex's notifications on as
//! [`BrainEvent`]s and refuses Codex's other requests (unattended, the droid
//! gets no approval requests).
//!
//! With the `camera` setting the droid's threads have one client-side tool,
//! `camera` ([`CAMERA_TOOL`]): Codex calls it (`item/tool/call`), the avatar
//! page sends what its camera sees now ([`Camera`]), and the picture goes back
//! to the turn as an image. It is held in memory only, for that one answer.
//!
//! With an avatar page server the threads also have `gesture`
//! ([`GESTURE_TOOL`]): the page plays a gesture (a wave, a nod) on the
//! droid's character ([`Gestures`]), in a text turn or a call.
//!
//! The droid's threads also have the surface tools ([`SURFACE_TOOLS`]):
//! `show_surface`, `update_surface` and `close_surface` take the
//! `generative-ui` messages' bodies and change the surface the avatar page
//! draws ([`Surfaces`]). They answer at once, in any turn.
//!
//! With a voice (`voice` not `off`) the threads also have `end_call`
//! ([`END_CALL_TOOL`]): the droid hangs up the voice call
//! ([`BrainEvent::HangUp`]) once its goodbye has played. In a text turn
//! there is no call to hang up, and it says so.
//!
//! A Codex that does not answer a request in time ([`CODEX_TIMEOUT`],
//! [`CALL_TIMEOUT`]) is taken to be wedged: the owner kills it, with what it
//! started, and starts a fresh one ([`Owner::restart`]). `thread/start` and
//! `account/read` change nothing the user can see, so they are sent once
//! more to the fresh Codex while the caller waits; anything else fails with
//! its typed error and the next request goes to the fresh Codex. A turn
//! that was sent is never sent again.

pub mod home;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use codex_jsonrpc::{Error, Limits, Message, RemoteError, RequestId};
use portos_codex::protocol::ThreadStartResult;
use portos_codex::{
    ChildLauncher, ClientError, ClientInfo, CodexChild, CodexEvent, CodexIo, EventKind, ProcessError, RealtimeStart, ThreadStart,
    TurnError, client,
};
use portos_jsonrpc::{RpcError, error_codes};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use crate::avatar::{Camera, Gestures, LOOK_TIMEOUT, no_camera};
use crate::settings::{Voice, typed};
use crate::surface::{self, Surfaces};
use crate::voices::{self, Catalogue};

/// Each request to Codex, and the voice call's answer, must come within this.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// `thread/start` must come within this. A fresh Codex answers it in under
/// a second, and in a few on a machine whose CPU is saturated; one that has
/// not answered in ten has wedged. A voice call waits for it, so a wedged
/// Codex is restarted and the call started on the fresh one well before
/// the page would give up.
const THREAD_START_TIMEOUT: Duration = Duration::from_secs(10);
/// `initialize` must come within this on the first attempt to start Codex,
/// and within two, then three times this on the next ones
/// ([`Deadlines::initialize_within`]). A fresh Codex answers it in under a
/// second; on a machine whose CPU is saturated it once did not answer at
/// all, and a fresh one started again did at once. On the user's machine,
/// after a restart, Codex answered it 10 to 14 seconds after it was
/// started: with ten seconds for every attempt, each was killed just before
/// it would have answered, and the droid stayed stuck for three minutes.
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(20);
/// The first wait before Codex is started again after a start that failed.
const START_RETRY: Duration = Duration::from_secs(1);
/// A click while Codex is starting waits for it this long at most: well
/// within the page's 10 seconds for a click to get its session.
const STARTING_CLICK: Duration = Duration::from_secs(8);
/// A Codex being stopped, and what it started, must be gone within this.
const SHUTDOWN_WITHIN: Duration = Duration::from_secs(5);
/// Agent turns can run tools for a long time (a build, a hand-off).
const TURN_TIMEOUT: Duration = Duration::from_mins(15);
/// `thread/realtime/listVoices` must come within this: Codex answers it
/// from a list it has, at once. A list not had in time is not a reason to
/// restart Codex; the built-in one stands in.
const VOICES_TIMEOUT: Duration = Duration::from_secs(5);
/// The longest line read from Codex.
const MAX_LINE: usize = 16 * 1024 * 1024;
/// Notifications Codex may send while a request waits for its reply.
const MAX_NOTIFICATIONS: usize = 1024;

/// How long the droid waits for Codex. Tests shorten them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Deadlines {
    /// Each request, and the voice call's answer.
    pub request: Duration,
    /// `thread/start`.
    pub thread_start: Duration,
    /// `initialize`, as Codex starts the first time; later attempts wait
    /// longer ([`Deadlines::initialize_within`]).
    pub initialize: Duration,
    /// The first wait before Codex is started again after a start that
    /// failed; the next waits are 2, 5, then 30 times as long.
    pub start_retry: Duration,
    /// How long a click while Codex is starting waits for it.
    pub starting_click: Duration,
}

impl Default for Deadlines {
    fn default() -> Self {
        Deadlines {
            request: REQUEST_TIMEOUT,
            thread_start: THREAD_START_TIMEOUT,
            initialize: INITIALIZE_TIMEOUT,
            start_retry: START_RETRY,
            starting_click: STARTING_CLICK,
        }
    }
}

impl Deadlines {
    /// The wait before Codex is started again after `failed` starts in a
    /// row failed: 1, 2, 5, then 30 times [`Deadlines::start_retry`] (1 s,
    /// 2 s, 5 s, then every 30 s).
    #[must_use]
    pub fn start_backoff(&self, failed: u32) -> Duration {
        self.start_retry
            * match failed {
                0 | 1 => 1,
                2 => 2,
                3 => 5,
                _ => 30,
            }
    }

    /// How long attempt `attempt` (from 1) to start Codex waits for
    /// `initialize`: 1, 2, then 3 times [`Deadlines::initialize`] (20 s,
    /// 40 s, then 60 s). A Codex slower to start than one attempt allows is
    /// not killed again and again: a later attempt waits for it.
    #[must_use]
    pub fn initialize_within(&self, attempt: u32) -> Duration {
        self.initialize * attempt.clamp(1, 3)
    }

    /// The longest a voice call waits for Codex's answer: a `thread/start`
    /// that does not come, a restart (the old Codex stopped, the new one
    /// initialized), `thread/start` again, then the call's start.
    #[must_use]
    pub fn call_within(&self) -> Duration {
        self.thread_start * 2 + SHUTDOWN_WITHIN * 2 + self.request * 2
    }
}

/// Codex did not answer a request in time.
pub const CODEX_TIMEOUT: &str = "CODEX_TIMEOUT";
/// Codex did not answer the voice call in time.
pub const CALL_TIMEOUT: &str = "CALL_TIMEOUT";

/// Whether a Codex that did not start may start if tried again: it did not
/// answer `initialize` in time, or exited as it started (both seen on a
/// machine under load). A missing program or a refusal stays as it is.
#[must_use]
pub fn may_start_later(e: &RpcError) -> bool {
    let reason = e.data.as_ref().and_then(|d| d.get("reason")).and_then(Value::as_str);
    matches!(reason, Some(CODEX_TIMEOUT | "CODEX_EXITED"))
}

/// Whether `e` says Codex did not answer in time: it has wedged.
fn timed_out(e: &RpcError) -> bool {
    let reason = e.data.as_ref().and_then(|d| d.get("reason")).and_then(Value::as_str);
    matches!(reason, Some(CODEX_TIMEOUT | CALL_TIMEOUT))
}

/// What Codex tells the droid between calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrainEvent {
    /// A line of the voice call's transcript, by `role` (`user`, `assistant`).
    Transcript {
        role: String,
        text: String,
    },
    /// More of a line of the call's transcript as it is said, by `role`.
    TranscriptDelta {
        role: String,
        text: String,
    },
    /// Codex closed a call on `thread`: hung up, lost, or replaced by a
    /// new one; `reason` as Codex says it (`requested`,
    /// `transport_closed`, [`HISTORY_RECOVERY_REQUIRED`]).
    CallClosed {
        thread: String,
        reason: Option<String>,
    },
    LoginCompleted {
        success: bool,
    },
    /// The brain called `end_call` during a voice call: hang up once the
    /// goodbye has played.
    HangUp,
    /// A turn started (`true`) or ended (`false`) on Codex: during a call,
    /// the work the voice handed it.
    Working(bool),
    /// Codex exited; the reason.
    Exited(String),
}

/// A `ChatGPT` device-code sign-in in progress.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Login {
    pub url: String,
    pub code: String,
}

pub struct CodexBrain {
    cmds: mpsc::Sender<Cmd>,
    /// Bumped by [`CodexBrain::new_thread`] and [`CodexBrain::end_call`]:
    /// a running turn is interrupted, so neither waits for it.
    cancel: watch::Sender<u64>,
    child: SharedChild,
}

/// The running Codex: the IO's owner replaces it when it wedges, and
/// [`CodexBrain::stop`] takes it for good.
#[derive(Default)]
struct ChildSlot {
    child: Option<CodexChild>,
    stopped: bool,
}

type SharedChild = Arc<tokio::sync::Mutex<ChildSlot>>;

/// How to start a Codex: the first one and each one after a restart.
struct Launch {
    program: PathBuf,
    codex_home: PathBuf,
    client: ClientInfo,
    deadlines: Deadlines,
}

impl Launch {
    /// Starts `program app-server` and initializes it; its stderr goes to
    /// ours. A Codex that does not initialize within `initialize` is
    /// killed, with what it started.
    async fn start(&self, initialize: Duration) -> Result<(CodexChild, CodexIo), RpcError> {
        let program = &self.program;
        let launcher = ChildLauncher::new(program, self.client.clone()).pipe_stderr();
        let mut child = launcher.spawn(&self.codex_home, &user_home(), &[]).map_err(|e| match e {
            ProcessError::Spawn(e) => not_found(program, &e.text()),
            _ => not_found(program, "it did not start"),
        })?;
        let limits = Limits {
            line_bytes: MAX_LINE,
            pending_requests: 128,
            notifications: MAX_NOTIFICATIONS,
            request_timeout: self.deadlines.request,
        };
        let mut io = child.take_io(limits).map_err(|_| not_found(program, "no stdio"))?;
        if let Some(stderr) = child.take_stderr() {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    eprintln!("codex: {line}");
                }
            });
        }
        let initialized = match tokio::time::timeout(initialize, client::initialize(&mut io, &self.client)).await {
            Ok(r) => r.map_err(|e| client_error("initialize", e)),
            Err(_) => Err(rpc_error("initialize", Error::Deadline)),
        };
        if let Err(e) = initialized {
            // Killed while its pipes are open: one that saw them close
            // would exit first, leaving what it started behind.
            kill_tree(child).await;
            drop(io);
            return Err(e);
        }
        Ok((child, io))
    }
}

/// Kills Codex and what it started (its MCP servers, a command it was
/// running), then reaps it.
async fn kill_tree(mut child: CodexChild) {
    if let Some(pid) = child.id() {
        let _ = tokio::time::timeout(SHUTDOWN_WITHIN, kill_descendants(pid)).await;
    }
    if child.shutdown(SHUTDOWN_WITHIN).await.is_err() {
        eprintln!("agent: the old codex app-server did not exit");
    }
}

/// Kills `pid`'s process tree: `taskkill /T` walks it from the parent, so
/// it runs while the parent is still there.
#[cfg(windows)]
async fn kill_descendants(pid: u32) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let taskkill = std::env::var_os("SystemRoot")
        .map_or_else(|| PathBuf::from("taskkill.exe"), |root| PathBuf::from(root).join("System32").join("taskkill.exe"));
    let _ = tokio::process::Command::new(taskkill)
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .await;
}

/// Kills `pid`'s descendants, found with `pgrep -P` while their parents are
/// still there; the caller kills `pid`.
#[cfg(unix)]
async fn kill_descendants(pid: u32) {
    use std::process::Stdio;
    let mut parents = vec![pid];
    let mut found = Vec::new();
    while let Some(parent) = parents.pop() {
        let Ok(out) = tokio::process::Command::new("pgrep").arg("-P").arg(parent.to_string()).stderr(Stdio::null()).output().await else {
            return;
        };
        for child in String::from_utf8_lossy(&out.stdout).split_whitespace().filter_map(|p| p.parse::<u32>().ok()) {
            found.push(child.to_string());
            parents.push(child);
        }
    }
    if !found.is_empty() {
        let _ = tokio::process::Command::new("kill").arg("-KILL").args(&found).stderr(Stdio::null()).status().await;
    }
}

/// Codex's reason for closing a call whose history it could not save: the
/// thread takes no more calls until it is reloaded.
pub const HISTORY_RECOVERY_REQUIRED: &str = "history_recovery_required";

/// What Codex says when a call starts on such a thread.
const HISTORY_RECOVERY_MESSAGE: &str = "history recovery required";

/// `voice = "realtime"` refused by a Codex that is not Echo's patched build.
pub const REALTIME_NEEDS_PATCHED_CODEX: &str = "REALTIME_NEEDS_PATCHED_CODEX";

/// What the stock Codex says when it refuses a call on the Realtime API
/// (v2): it calls only GPT-Live's (v3) and v1 over `WebRTC`.
const STOCK_REFUSAL: &str = "require realtime v1 or v3";

/// The error for [`REALTIME_NEEDS_PATCHED_CODEX`], with what Codex said.
#[must_use]
pub fn realtime_needs_patched_codex(codex_said: &str) -> RpcError {
    typed(
        error_codes::UNAVAILABLE,
        REALTIME_NEEDS_PATCHED_CODEX,
        format!(
            "voice = \"realtime\" needs Echo's patched Codex, and this Codex refused the call ({codex_said}): \
             set voice = \"live\", or install the patched Codex"
        ),
    )
}

type Reply<T> = oneshot::Sender<Result<T, RpcError>>;

enum Cmd {
    SignedIn(Reply<bool>),
    Login(Reply<Login>),
    Turn(String, Reply<String>),
    Call(String, Voice, Option<String>, Option<Opening>, Reply<String>),
    /// Another agent's text and the brain's answer to it, into the call
    /// that is up ([`CodexBrain::answer_in_call`]).
    AnswerInCall(Opening, Reply<()>),
    EndCall(oneshot::Sender<()>),
    NewThread,
    ForgetThread(String),
    /// The `live_instructions` setting, for the calls from now on.
    LiveInstructions(Option<String>),
    /// Whether GPT-Live calls from now on are direct, and whether each line
    /// heard brings the window in front ([`CodexBrain::set_direct`]).
    Direct {
        on: bool,
        screen: bool,
    },
    /// Codex's voices (`thread/realtime/listVoices`).
    ListVoices(Reply<Catalogue>),
}

fn not_found(program: &Path, why: &str) -> RpcError {
    typed(error_codes::UNAVAILABLE, "CODEX_NOT_FOUND", format!("cannot start Codex at {}: {why}", program.display()))
}

fn exited() -> RpcError {
    typed(error_codes::UNAVAILABLE, "CODEX_EXITED", "codex app-server closed")
}

/// The user's home directory: where the droid's shell commands start.
fn user_home() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map_or_else(|| PathBuf::from("."), PathBuf::from)
}

impl CodexBrain {
    /// Starts `program app-server` with `CODEX_HOME=codex_home` and
    /// initializes it. Events go to `events` until Codex exits. With a
    /// `camera`, the droid's threads have the `camera` tool; with
    /// `gestures`, the `gesture` tool; with `surfaces`, the surface tools;
    /// with `hang_up` (a voice), the `end_call` tool.
    pub async fn start(
        program: &Path,
        codex_home: &Path,
        events: mpsc::Sender<BrainEvent>,
        camera: Option<Camera>,
        gestures: Option<Gestures>,
        surfaces: Option<Surfaces>,
        hang_up: bool,
    ) -> Result<CodexBrain, RpcError> {
        Self::start_with(program, codex_home, events, camera, gestures, surfaces, hang_up, Deadlines::default()).await
    }

    /// [`CodexBrain::start`] with these deadlines, as its first attempt.
    #[allow(clippy::too_many_arguments)] // `start`'s, and the deadlines
    pub(crate) async fn start_with(
        program: &Path,
        codex_home: &Path,
        events: mpsc::Sender<BrainEvent>,
        camera: Option<Camera>,
        gestures: Option<Gestures>,
        surfaces: Option<Surfaces>,
        hang_up: bool,
        deadlines: Deadlines,
    ) -> Result<CodexBrain, RpcError> {
        Self::start_attempt(program, codex_home, events, camera, gestures, surfaces, hang_up, deadlines, 1).await
    }

    /// [`CodexBrain::start_with`] as attempt `attempt` (from 1) to start
    /// Codex, which waits [`Deadlines::initialize_within`] for it.
    #[allow(clippy::too_many_arguments)] // `start`'s, the deadlines and the attempt
    pub(crate) async fn start_attempt(
        program: &Path,
        codex_home: &Path,
        events: mpsc::Sender<BrainEvent>,
        camera: Option<Camera>,
        gestures: Option<Gestures>,
        surfaces: Option<Surfaces>,
        hang_up: bool,
        deadlines: Deadlines,
        attempt: u32,
    ) -> Result<CodexBrain, RpcError> {
        if !program.is_file() {
            return Err(not_found(program, "no such file"));
        }
        let client = ClientInfo::new("portos_agent", "Port OS agent", env!("CARGO_PKG_VERSION"));
        let launch = Launch { program: program.to_owned(), codex_home: codex_home.to_owned(), client, deadlines };
        let (child, io) = launch.start(deadlines.initialize_within(attempt)).await?;
        // Events reach the droid in order, through one task that may wait
        // for room; the IO's owner never does.
        let (forward, mut forwarded) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(event) = forwarded.recv().await {
                if events.send(event).await.is_err() {
                    break;
                }
            }
        });
        let (cmds, cmds_rx) = mpsc::channel(16);
        let (cancel, _) = watch::channel(0);
        let (answers, answers_rx) = mpsc::unbounded_channel();
        let child = Arc::new(tokio::sync::Mutex::new(ChildSlot { child: Some(child), stopped: false }));
        let owner = Owner {
            io,
            launch,
            child: Arc::clone(&child),
            forward,
            tools: Tools { camera, gestures, surfaces, hang_up, answers, generation: 0 },
            cancel: cancel.clone(),
            thread: None,
            cwd: user_home(),
            alive: true,
            late: None,
            live_instructions: None,
            voices: None,
            voices_asked: false,
            model: None,
            model_chosen: false,
            direct: false,
            direct_call: None,
            turn_running: false,
            direct_screen: false,
            screen_session: None,
            turn: None,
            turn_fresh: false,
            replaced: None,
            pending_line: None,
            writing: Writing::default(),
            lines: Lines::default(),
        };
        tokio::spawn(owner.run(cmds_rx, answers_rx));
        Ok(CodexBrain { cmds, cancel, child })
    }

    async fn ask<T>(&self, cmd: impl FnOnce(Reply<T>) -> Cmd) -> Result<T, RpcError> {
        let (tx, rx) = oneshot::channel();
        self.cmds.send(cmd(tx)).await.map_err(|_| exited())?;
        rx.await.map_err(|_| exited())?
    }

    /// Whether Codex has a signed-in account.
    pub async fn signed_in(&self) -> Result<bool, RpcError> {
        self.ask(Cmd::SignedIn).await
    }

    /// Starts a `ChatGPT` device-code sign-in; `LoginCompleted` follows.
    pub async fn login(&self) -> Result<Login, RpcError> {
        self.ask(Cmd::Login).await
    }

    /// Interrupts the turn that is running, if any ([`TURN_CANCELLED`]).
    fn cancel_turn(&self) {
        self.cancel.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Forgets the conversation: the next turn or call starts a new thread.
    /// A turn still running is interrupted.
    pub async fn new_thread(&self) {
        self.cancel_turn();
        let _ = self.cmds.send(Cmd::NewThread).await;
    }

    /// Forgets `thread` if it is the conversation's, so the next turn or
    /// call starts a new one; a turn running goes on.
    pub async fn forget_thread(&self, thread: String) {
        let _ = self.cmds.send(Cmd::ForgetThread(thread)).await;
    }

    /// Runs one agent turn and returns its final message.
    pub async fn turn(&self, text: &str) -> Result<String, RpcError> {
        self.ask(|tx| Cmd::Turn(text.to_owned(), tx)).await
    }

    /// Codex's voices for each `voice` setting
    /// (`thread/realtime/listVoices`), asked now. Kept for the calls from
    /// now on.
    ///
    /// # Errors
    /// Codex refused (an older Codex has no such method), did not answer
    /// within [`VOICES_TIMEOUT`], or listed none.
    pub async fn list_voices(&self) -> Result<Catalogue, RpcError> {
        self.ask(Cmd::ListVoices).await
    }

    /// Starts a realtime call with the page's SDP offer; returns the answer.
    /// `speaker` is the voice it speaks in (the `voice_name` setting),
    /// passed to Codex as it is when Codex lists it. GPT-Live speaks in the
    /// `ChatGPT` account's voice unless the call names one, and a voice
    /// Codex's list does not have is left out, as Echo leaves it out, so
    /// the call still starts; the Realtime API takes `speaker` when it is
    /// one of its voices (Codex's list, or [`FALLBACK_REALTIME_VOICES`]
    /// when Codex cannot be asked), otherwise `marin`.
    ///
    /// # Errors
    /// [`REALTIME_NEEDS_PATCHED_CODEX`] when the stock Codex refuses
    /// `voice = "realtime"`; otherwise Codex's refusal or failure.
    pub async fn call(&self, offer: &str, voice: Voice, speaker: Option<&str>) -> Result<String, RpcError> {
        self.call_opening(offer, voice, speaker, None).await
    }

    /// [`CodexBrain::call`], opening on GPT-Live with another agent's text
    /// and the brain's answer to it ([`Opening`]): the voice speaks the
    /// answer as the peer connects. Other voices take no opening.
    ///
    /// # Errors
    /// As [`CodexBrain::call`].
    pub async fn call_opening(
        &self,
        offer: &str,
        voice: Voice,
        speaker: Option<&str>,
        opening: Option<Opening>,
    ) -> Result<String, RpcError> {
        self.ask(|tx| Cmd::Call(offer.to_owned(), voice, speaker.map(str::to_owned), opening, tx)).await
    }

    /// Puts another agent's text and the brain's answer to it into the
    /// GPT-Live call that is up: the text as the user's item
    /// (`thread/realtime/appendText`, which the voice takes as context and
    /// does not answer), then the answer as speech the voice says
    /// (`thread/realtime/appendSpeech`), as Echo delivers a wake into a live
    /// call.
    ///
    /// # Errors
    /// No call's thread, or Codex refused or did not answer either request.
    pub async fn answer_in_call(&self, opening: Opening) -> Result<(), RpcError> {
        self.ask(|tx| Cmd::AnswerInCall(opening, tx)).await
    }

    /// The persona and instructions GPT-Live gets first in every call from
    /// now on (the `live_instructions` setting), before the droid's own
    /// rules; `None` for none.
    pub async fn set_live_instructions(&self, text: Option<String>) {
        let _ = self.cmds.send(Cmd::LiveInstructions(text)).await;
    }

    /// Makes GPT-Live calls from now on direct (the `direct_speech`
    /// setting): the brain hears each line the user says, as a new turn
    /// or, while one runs, as input it reads before its next step, without
    /// stopping it; GPT-Live only listens, and speaks the brain's messages.
    /// No hand-off from GPT-Live comes first. With `screen` (the
    /// `direct_screen` setting), each line comes with the window in front
    /// ([`Owner::front_window`]), so the brain answers "what is on my
    /// screen?" in one step.
    pub async fn set_direct(&self, on: bool, screen: bool) {
        let _ = self.cmds.send(Cmd::Direct { on, screen }).await;
    }

    /// Ends the voice call, if one is up. A turn still running is
    /// interrupted, so the hang-up does not wait for it.
    pub async fn end_call(&self) {
        self.cancel_turn();
        let (tx, rx) = oneshot::channel();
        if self.cmds.send(Cmd::EndCall(tx)).await.is_ok() {
            let _ = rx.await;
        }
    }

    /// Stops Codex, for good: it is not restarted.
    pub async fn stop(&self) {
        let child = {
            let mut slot = self.child.lock().await;
            slot.stopped = true;
            slot.child.take()
        };
        if let Some(mut child) = child {
            let _ = child.shutdown(SHUTDOWN_WITHIN).await;
        }
    }
}

/// The droid's client-side tools, and where their answers go: the IO's
/// owner writes them, to the Codex that asked (its `generation`).
struct Tools {
    camera: Option<Camera>,
    gestures: Option<Gestures>,
    surfaces: Option<Surfaces>,
    /// The `end_call` tool: the droid has a voice.
    hang_up: bool,
    answers: mpsc::UnboundedSender<Answer>,
    /// Which Codex this is: bumped by each restart.
    generation: u64,
}

/// A tool's answer: the Codex it is for, the request and the result.
type Answer = (u64, RequestId, Value);

/// The `camera` tool's name.
pub const CAMERA_TOOL: &str = "camera";

/// The `camera` tool as `thread/start`'s `dynamicTools` declares it. Codex
/// may run the brain's tools from JavaScript (its code mode), where a tool's
/// answer is one string and a picture is seen only once passed to `image()`:
/// the answer is the picture alone, so that string is its `data:` URL.
fn camera_tool() -> Value {
    json!({
        "name": CAMERA_TOOL,
        "description": "Look through this computer's camera during a voice call. Returns the picture it sees now, as an image \
            (from JavaScript, a `data:` URL string: look at it with `image(await tools.camera({}))`). \
            Call it once whenever the person asks what you see or shows you something.",
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
    })
}

/// The `gesture` tool's name.
pub const GESTURE_TOOL: &str = "gesture";

/// The `gesture` tool as `thread/start`'s `dynamicTools` declares it: the
/// gestures there are now, each with what it means.
fn gesture_tool(gestures: &Gestures) -> Value {
    let all = gestures.all();
    let list: Vec<String> = all.iter().map(|g| format!("{} ({})", g.name, g.description.trim_end_matches('.'))).collect();
    let names: Vec<&str> = all.iter().map(|g| g.name.as_str()).collect();
    json!({
        "name": GESTURE_TOOL,
        "description": format!(
            "Show a gesture on your character in the droid's window: a short movement, then back to normal. \
            Call it when the person asks you to wave, nod and so on, or when one fits what you say. \
            It returns at once; the gesture plays while you go on. The gestures: {}.",
            list.join("; ")
        ),
        "inputSchema": {
            "type": "object",
            "properties": {"name": {"type": "string", "enum": names, "description": "Which gesture."}},
            "required": ["name"],
            "additionalProperties": false,
        },
    })
}

/// The `gesture` tool's answer: what is showing, or the typed error as text.
fn gesture_answer(shown: Result<crate::gestures::Gesture, RpcError>) -> Value {
    match shown {
        Ok(g) => json!({"contentItems": [
            {"type": "inputText", "text": format!("Showing {} on the droid's character for {} ms.", g.name, g.duration_ms)},
        ], "success": true}),
        Err(e) => {
            let text = serde_json::to_string(&e).unwrap_or_else(|_| e.message.clone());
            json!({"contentItems": [{"type": "inputText", "text": text}], "success": false})
        }
    }
}

/// The `end_call` tool's name.
pub const END_CALL_TOOL: &str = "end_call";

/// The `end_call` tool as `thread/start`'s `dynamicTools` declares it.
fn end_call_tool() -> Value {
    json!({
        "name": END_CALL_TOOL,
        "description": "Hang up the voice call. Use it when the person says goodbye or asks you to stop, end the call or hang up; \
            say a short goodbye first. The call ends once your goodbye has played. Only for a voice call, not a text request.",
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
    })
}

/// The `end_call` tool's answer: in a call (`in_call`), that it is ending;
/// in a text turn, that there is no call to hang up.
fn end_call_answer(in_call: bool) -> Value {
    let (text, success) = if in_call {
        ("The call is ending: it hangs up as soon as your goodbye has played. Say nothing more.", true)
    } else {
        ("There is no voice call to hang up: this is a text request. Just answer it.", false)
    };
    json!({"contentItems": [{"type": "inputText", "text": text}], "success": success})
}

/// The surface tools' names: each takes the `generative-ui` message's body.
pub const SURFACE_TOOLS: [&str; 3] = ["show_surface", "update_surface", "close_surface"];

/// The surface tools as `thread/start`'s `dynamicTools` declares them.
fn surface_tools() -> Vec<Value> {
    let a2ui = json!({
        "type": "array",
        "description": "A2UI 1.0 messages, applied in order. Each is {\"version\": \"1.0\"} plus one of createSurface {surfaceId, catalogId}, \
            updateComponents {surfaceId, components} or updateDataModel {surfaceId, path, value}.",
        "items": {"type": "object"},
    });
    let components = surface::catalog::names().join(", ");
    vec![
        json!({
            "name": SURFACE_TOOLS[0],
            "description": format!("Show a card of UI in your window, beside your face: replaces any surface shown. a2ui starts with \
                createSurface (catalogId {}), then updateComponents with a component whose id is \"root\". Components: {components}. \
                A Button's action {{\"event\": {{\"name\", \"context\"}}}} comes back to you as a turn when it is clicked.", surface::catalog::BASIC_CATALOG),
            "inputSchema": {
                "type": "object",
                "properties": {"surfaceId": {"type": "string"}, "a2ui": a2ui},
                "required": ["surfaceId", "a2ui"],
            },
        }),
        json!({
            "name": SURFACE_TOOLS[1],
            "description": "Change the surface shown: updateComponents (by id) and updateDataModel messages, no createSurface.",
            "inputSchema": {
                "type": "object",
                "properties": {"surfaceId": {"type": "string"}, "a2ui": a2ui},
                "required": ["surfaceId", "a2ui"],
            },
        }),
        json!({
            "name": SURFACE_TOOLS[2],
            "description": "Take the surface away.",
            "inputSchema": {"type": "object", "properties": {"surfaceId": {"type": "string"}}, "required": ["surfaceId"]},
        }),
    ]
}

/// A surface tool's call, answered as text: what changed, or the typed
/// error (as JSON) for the brain to correct its surface.
fn surface_answer(surfaces: &Surfaces, tool: &str, arguments: &Value) -> Value {
    let done = match tool {
        "show_surface" => surfaces.show(arguments).map(|sequence| format!("Shown, sequence {sequence}.")),
        "update_surface" => surfaces.update(arguments).map(|sequence| format!("Updated, sequence {sequence}.")),
        _ => surfaces.close(arguments).map(|()| "Closed.".to_owned()),
    };
    match done {
        Ok(text) => json!({"contentItems": [{"type": "inputText", "text": text}], "success": true}),
        Err(e) => {
            let text = serde_json::to_string(&e).unwrap_or_else(|_| e.message.clone());
            json!({"contentItems": [{"type": "inputText", "text": text}], "success": false})
        }
    }
}

/// `thread/start`: an ephemeral thread in `cwd`, with the droid's tools.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ThreadParams<'a> {
    #[serde(flatten)]
    base: ThreadStart<'a>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    dynamic_tools: Vec<Value>,
    /// The model, when the droid picks it ([`Owner::thread_model`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    /// The droid's own settings again ([`own_settings`]), as overrides:
    /// Codex layers a project's `.codex/config.toml` over its home's, and
    /// the droid's folder may hold the person's own (`~/.codex`).
    #[serde(skip_serializing_if = "serde_json::Map::is_empty")]
    config: serde_json::Map<String, Value>,
}

/// The settings the droid writes in its Codex home's `config.toml`
/// ([`home::config_toml`]) that no other Codex config may change: the
/// model, its effort and its service tier.
fn own_settings(codex_home: &Path) -> serde_json::Map<String, Value> {
    const KEYS: [&str; 3] = ["model", "model_reasoning_effort", "service_tier"];
    let Some(config) = std::fs::read_to_string(codex_home.join("config.toml")).ok().and_then(|t| t.parse::<toml::Table>().ok()) else {
        return serde_json::Map::new();
    };
    KEYS.iter().filter_map(|k| Some(((*k).to_owned(), Value::String(config.get(*k)?.as_str()?.to_owned())))).collect()
}

/// The `camera` tool's answer: the picture alone (see [`camera_tool`]), or
/// the typed error as text.
fn camera_answer(picture: Result<Vec<u8>, RpcError>) -> Value {
    match picture {
        Ok(jpeg) => {
            let url = format!("data:image/jpeg;base64,{}", base64::engine::general_purpose::STANDARD.encode(jpeg));
            json!({"contentItems": [{"type": "inputImage", "imageUrl": url}], "success": true})
        }
        Err(e) => {
            let text = serde_json::to_string(&e).unwrap_or_else(|_| e.message.clone());
            json!({"contentItems": [{"type": "inputText", "text": text}], "success": false})
        }
    }
}

/// The task that owns Codex's IO.
#[allow(clippy::struct_excessive_bools)] // independent states, not a mode
struct Owner {
    io: CodexIo,
    launch: Launch,
    child: SharedChild,
    forward: mpsc::UnboundedSender<BrainEvent>,
    tools: Tools,
    cancel: watch::Sender<u64>,
    thread: Option<String>,
    cwd: PathBuf,
    /// Codex's output is still open.
    alive: bool,
    /// The request Codex did not answer in time during this command, if
    /// any: Codex is restarted once the command has its answer.
    late: Option<&'static str>,
    /// The `live_instructions` setting ([`CodexBrain::set_live_instructions`]).
    live_instructions: Option<String>,
    /// Codex's voices, once it has listed them ([`Owner::list_voices`]).
    voices: Option<Catalogue>,
    /// Whether Codex was asked for its voices: one that refused is not
    /// asked again before each call.
    voices_asked: bool,
    /// The model the droid's threads run on ([`Owner::thread_model`]):
    /// `None` leaves it to Codex.
    model: Option<String>,
    /// Whether [`Owner::model`] was chosen.
    model_chosen: bool,
    /// GPT-Live calls are direct ([`CodexBrain::set_direct`]).
    direct: bool,
    /// The thread of the direct call that is up, if one is.
    direct_call: Option<String>,
    /// A turn is running on Codex (`turn/started` until `turn/completed`).
    turn_running: bool,
    /// Each line heard on a direct call brings the window in front.
    direct_screen: bool,
    /// The computer-use session [`Owner::front_window`] observes in.
    screen_session: Option<String>,
    /// The turn running on Codex, and whether it has had no item yet.
    turn: Option<String>,
    turn_fresh: bool,
    /// A hand-off's turn, interrupted, and the line to hear when it ends.
    replaced: Option<String>,
    pending_line: Option<String>,
    /// The lines this direct call passed to the brain lately.
    lines: Lines,
    /// The brain's message being written, said a sentence at a time.
    writing: Writing,
}

impl Owner {
    async fn run(mut self, mut cmds: mpsc::Receiver<Cmd>, mut answers: mpsc::UnboundedReceiver<Answer>) {
        loop {
            tokio::select! {
                cmd = cmds.recv() => match cmd {
                    Some(cmd) => {
                        self.command(cmd).await;
                        if let Some(method) = self.late.take()
                            && self.alive
                        {
                            let _ = self.restart(method).await;
                        }
                    }
                    None => break,
                },
                // A tool's answer; the IO writes it on its next turn round.
                // One for a Codex since restarted is dropped.
                Some((generation, id, answer)) = answers.recv() => {
                    if generation == self.tools.generation {
                        let _ = self.io.respond(&id, &answer);
                    }
                }
                message = self.io.next_event(), if self.alive => {
                    if let Ok(message) = message {
                        let heard = self.watch(&message);
                        aside(&self.forward, &self.tools, true, &mut self.io, message);
                        if let Some((thread, heard)) = heard {
                            self.hear(&thread, heard).await;
                        }
                    } else {
                        self.alive = false;
                        let _ = self.forward.send(BrainEvent::Exited("codex app-server closed its output".into()));
                    }
                }
            }
        }
    }

    async fn command(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::SignedIn(reply) => {
                // Reading the account changes nothing: asked again of a
                // fresh Codex when this one does not answer.
                let mut r = self.signed_in().await;
                if r.as_ref().is_err_and(timed_out) && self.restart("account/read").await.is_ok() {
                    r = self.signed_in().await;
                }
                let r = self.noted("account/read", r);
                let _ = reply.send(r);
            }
            Cmd::Login(reply) => {
                const METHOD: &str = "account/login/start";
                let r = match client::start_device_login(&mut self.io).await {
                    Ok(login) => Ok(Login { url: login.url, code: login.code.expose().clone() }),
                    Err(ClientError::Unexpected) => {
                        Err(typed(error_codes::INTERNAL_ERROR, "CODEX_LOGIN_UNEXPECTED", "unexpected sign-in reply"))
                    }
                    Err(e) => Err(client_error(METHOD, e)),
                };
                let r = self.noted(METHOD, r);
                let _ = reply.send(r);
            }
            Cmd::Turn(text, reply) => {
                let r = match self.thread().await {
                    // Only a turn that was never sent is late (`NotSent`);
                    // one that was is `OUTCOME_UNKNOWN`, and never resent.
                    Ok(thread) => {
                        let r = self.turn(&thread, &text).await;
                        self.noted("turn/start", r)
                    }
                    Err(e) => Err(e),
                };
                let _ = reply.send(r);
            }
            Cmd::Call(offer, voice, speaker, opening, reply) => {
                let r = match self.thread().await {
                    Ok(thread) => {
                        let r = self.call(&thread, &offer, voice, speaker.as_deref(), opening.as_ref()).await;
                        self.noted("thread/realtime/start", r)
                    }
                    Err(e) => Err(e),
                };
                // A thread Codex no longer takes calls on: the next call
                // starts a new one.
                if r.as_ref().is_err_and(|e| e.message.contains(HISTORY_RECOVERY_MESSAGE)) {
                    self.thread = None;
                }
                let _ = reply.send(r);
            }
            Cmd::AnswerInCall(opening, reply) => {
                let r = self.answer_in_call(&opening).await;
                let _ = reply.send(r);
            }
            Cmd::EndCall(reply) => {
                self.direct_call = None;
                if let Some(thread) = &self.thread {
                    const METHOD: &str = "thread/realtime/stop";
                    let r = client::stop_call(&mut self.io, thread).await.map_err(|e| client_error(METHOD, e));
                    let _ = self.noted(METHOD, r);
                }
                let _ = reply.send(());
            }
            Cmd::NewThread => self.thread = None,
            Cmd::LiveInstructions(text) => self.live_instructions = text,
            Cmd::Direct { on, screen } => {
                self.direct = on;
                self.direct_screen = on && screen;
            }
            Cmd::ListVoices(reply) => {
                let _ = reply.send(self.list_voices().await);
            }
            Cmd::ForgetThread(thread) => {
                if self.thread.as_deref() == Some(thread.as_str()) {
                    self.thread = None;
                }
            }
        }
    }

    /// Notes that Codex did not answer `method` in time, when `r` says so:
    /// it is restarted once the command has its answer.
    fn noted<T>(&mut self, method: &'static str, r: Result<T, RpcError>) -> Result<T, RpcError> {
        if r.as_ref().is_err_and(timed_out) {
            self.late = Some(method);
        }
        r
    }

    /// `thread/realtime/listVoices`, answered within [`VOICES_TIMEOUT`]; the
    /// list is kept for the calls from now on.
    async fn list_voices(&mut self) -> Result<Catalogue, RpcError> {
        const METHOD: &str = voices::METHOD;
        self.voices_asked = true;
        let id = self.io.begin_request(METHOD, &json!({})).map_err(|e| rpc_error(METHOD, e))?;
        let Ok(reply) = tokio::time::timeout(VOICES_TIMEOUT.min(self.launch.deadlines.request), self.io.wait_reply_detailed(&id)).await
        else {
            self.io.cancel(&id);
            return Err(rpc_error(METHOD, Error::Deadline));
        };
        let reply = reply.map_err(|e| match e.remote {
            Some(remote) => refused(METHOD, &remote),
            None => rpc_error(METHOD, e.error),
        })?;
        let catalogue = Catalogue::from_codex(&reply)
            .ok_or_else(|| typed(error_codes::INTERNAL_ERROR, "CODEX_VOICES_UNEXPECTED", "codex listed no voices"))?;
        self.voices = Some(catalogue.clone());
        Ok(catalogue)
    }

    /// The voices a call may name: Codex's, asked once if they were not,
    /// or `None` when Codex could not list them.
    async fn known_voices(&mut self) -> Option<&Catalogue> {
        if self.voices.is_none()
            && !self.voices_asked
            && let Err(e) = self.list_voices().await
        {
            eprintln!("agent: codex did not list its voices: {}", e.message);
        }
        self.voices.as_ref()
    }

    async fn signed_in(&mut self) -> Result<bool, RpcError> {
        client::signed_in(&mut self.io).await.map_err(|e| client_error("account/read", e))
    }

    /// Kills this Codex, with what it started, and starts a fresh one; the
    /// conversation's thread was this Codex's and is gone with it. When no
    /// Codex starts, the droid is told it exited.
    async fn restart(&mut self, method: &str) -> Result<(), RpcError> {
        self.thread = None;
        self.late = None;
        let mut slot = self.child.lock().await;
        if slot.stopped {
            return Err(exited());
        }
        eprintln!("agent: codex did not answer {method}; restarting it");
        if let Some(old) = slot.child.take() {
            kill_tree(old).await;
        }
        match self.launch.start(self.launch.deadlines.initialize).await {
            Ok((child, io)) => {
                slot.child = Some(child);
                self.io = io;
                self.alive = true;
                self.tools.generation += 1;
                eprintln!("agent: codex restarted");
                Ok(())
            }
            Err(e) => {
                eprintln!("agent: codex did not start again: {}", e.message);
                self.io.close(Error::Disconnected);
                self.alive = false;
                let _ =
                    self.forward.send(BrainEvent::Exited(format!("codex did not answer {method}, and did not start again: {}", e.message)));
                Err(e)
            }
        }
    }

    /// The conversation's thread, started if there is none. A Codex that
    /// does not answer `thread/start` is restarted and asked once more.
    async fn thread(&mut self) -> Result<String, RpcError> {
        if let Some(id) = &self.thread {
            return Ok(id.clone());
        }
        let mut r = self.start_thread().await;
        if r.as_ref().is_err_and(timed_out) && self.restart("thread/start").await.is_ok() {
            r = self.start_thread().await;
        }
        let id = self.noted("thread/start", r)?;
        self.thread = Some(id.clone());
        Ok(id)
    }

    /// The model a thread runs on, chosen once. The `model` setting (in
    /// Codex's `config.toml`) when there is one: Codex uses it, so `None`.
    /// Otherwise the default of the models Codex lists for the account
    /// (`model/list`): a thread started with no model runs on Codex's own
    /// default, which an account may not have (Codex 0.171's
    /// `gpt-6.3-astra` with a `ChatGPT` account), and then every turn
    /// fails. `None` too when Codex lists none.
    async fn thread_model(&mut self) -> Option<String> {
        if self.model_chosen {
            return self.model.clone();
        }
        let configured = std::fs::read_to_string(self.launch.codex_home.join("config.toml"))
            .ok()
            .and_then(|text| text.parse::<toml::Table>().ok())
            .is_some_and(|config| config.get("model").is_some_and(toml::Value::is_str));
        let model = if configured { None } else { self.listed_default_model().await };
        if let Some(model) = &model {
            eprintln!("agent: codex threads run on {model}, Codex's default for this account");
        }
        self.model.clone_from(&model);
        self.model_chosen = true;
        model
    }

    /// The default of the models Codex lists (`model/list`), or the first
    /// it shows; `None` when it lists none or does not answer.
    async fn listed_default_model(&mut self) -> Option<String> {
        const METHOD: &str = "model/list";
        let id = self.io.begin_request(METHOD, &json!({})).ok()?;
        let Ok(reply) = tokio::time::timeout(self.launch.deadlines.thread_start, self.io.wait_reply_detailed(&id)).await else {
            self.io.cancel(&id);
            eprintln!("agent: codex did not answer {METHOD} in time");
            return None;
        };
        let reply = reply.ok()?;
        let models = reply.get("data").and_then(Value::as_array)?;
        let shown = || models.iter().filter(|m| m.get("hidden").and_then(Value::as_bool) != Some(true));
        let pick = shown().find(|m| m.get("isDefault").and_then(Value::as_bool) == Some(true)).or_else(|| shown().next())?;
        pick.get("model").or_else(|| pick.get("id")).and_then(Value::as_str).map(str::to_owned)
    }

    /// `thread/start`, answered within [`Deadlines::thread_start`].
    async fn start_thread(&mut self) -> Result<String, RpcError> {
        const METHOD: &str = "thread/start";
        let mut dynamic_tools = if self.tools.surfaces.is_some() { surface_tools() } else { Vec::new() };
        if self.tools.camera.is_some() {
            dynamic_tools.push(camera_tool());
        }
        if let Some(gestures) = &self.tools.gestures {
            dynamic_tools.push(gesture_tool(gestures));
        }
        if self.tools.hang_up {
            dynamic_tools.push(end_call_tool());
        }
        let model = self.thread_model().await;
        let config = own_settings(&self.launch.codex_home);
        let params = ThreadParams { base: ThreadStart::ephemeral().in_dir(&self.cwd), dynamic_tools, model, config };
        let id = self.io.begin_request(METHOD, &params).map_err(|e| rpc_error(METHOD, e))?;
        let Ok(reply) = tokio::time::timeout(self.launch.deadlines.thread_start, self.io.wait_reply_detailed(&id)).await else {
            self.io.cancel(&id);
            return Err(rpc_error(METHOD, Error::Deadline));
        };
        let reply = reply.map_err(|e| match e.remote {
            Some(remote) => refused(METHOD, &remote),
            None => rpc_error(METHOD, e.error),
        })?;
        serde_json::from_value::<ThreadStartResult>(reply)
            .map(|started| started.thread.id)
            .map_err(|_| typed(error_codes::INTERNAL_ERROR, "CODEX_THREAD_UNEXPECTED", "unexpected thread/start reply"))
    }

    async fn turn(&mut self, thread: &str, text: &str) -> Result<String, RpcError> {
        let mut cancel = self.cancel.subscribe();
        let cancelled = async move {
            let _ = cancel.changed().await;
        };
        let started = Instant::now();
        let forward = self.forward.clone();
        // The IO is the turn's until it ends, so no tool answer could be
        // written before then: a tool call in a text turn is answered at once.
        let tools = &self.tools;
        let done = client::run_turn_until(&mut self.io, thread, text, TURN_TIMEOUT, cancelled, |io, message| {
            aside(&forward, tools, false, io, message);
        })
        .await;
        // The turn's own `turn/completed` is read by the turn, not here: its
        // end is reported however it ended.
        let _ = self.forward.send(BrainEvent::Working(false));
        done.map_err(|e| turn_error(e, started.elapsed()))
    }

    /// [`CodexBrain::answer_in_call`]: `appendText` then `appendSpeech`, each
    /// answered within [`Deadlines::request`]. Neither is a turn, and a
    /// Codex late with one is restarted like any other.
    async fn answer_in_call(&mut self, opening: &Opening) -> Result<(), RpcError> {
        const TEXT: &str = "thread/realtime/appendText";
        const SPEECH: &str = "thread/realtime/appendSpeech";
        let Some(thread) = self.thread.clone() else {
            return Err(typed(error_codes::UNAVAILABLE, "CALL_NOT_UP", "no voice call is up"));
        };
        let r = self.append(TEXT, &json!({"threadId": thread, "role": "user", "text": opening.text})).await;
        self.noted(TEXT, r)?;
        let r = self.append(SPEECH, &json!({"threadId": thread, "text": bounded(&opening.answer)})).await;
        self.noted(SPEECH, r)
    }

    /// A request whose reply carries nothing, answered within
    /// [`Deadlines::request`]; Codex's messages meanwhile wait for the IO's
    /// next turn round.
    async fn append(&mut self, method: &'static str, params: &Value) -> Result<(), RpcError> {
        let id = self.io.begin_request(method, params).map_err(|e| rpc_error(method, e))?;
        let Ok(reply) = tokio::time::timeout(self.launch.deadlines.request, self.io.wait_reply_detailed(&id)).await else {
            self.io.cancel(&id);
            return Err(rpc_error(method, Error::Deadline));
        };
        reply.map(|_| ()).map_err(|e| match e.remote {
            Some(remote) => refused(method, &remote),
            None => rpc_error(method, e.error),
        })
    }

    async fn call(
        &mut self,
        thread: &str,
        offer: &str,
        voice: Voice,
        speaker: Option<&str>,
        opening: Option<&Opening>,
    ) -> Result<String, RpcError> {
        let start = if voice == Voice::Realtime {
            // The Realtime API on the Platform route: Echo's patch 0005.
            let known = self.known_voices().await;
            let speaker =
                speaker.filter(|s| known.map_or_else(|| FALLBACK_REALTIME_VOICES.contains(s), |c| c.realtime_has(s))).unwrap_or("marin");
            RealtimeStart::realtime(thread, offer, "gpt-realtime-2.1", speaker, "low")
        } else {
            RealtimeStart::new(thread, offer)
        };
        // GPT-Live: a voice Codex does not list is left out, so the
        // account's voice speaks rather than the call failing. Without a
        // list from Codex, the voice goes as it is.
        let speaker = match (voice, &self.voices, speaker) {
            (Voice::Live, Some(c), Some(s)) if !c.live_has(s) => {
                eprintln!("agent: codex does not list the voice {s:?} for GPT-Live; the account's voice speaks");
                None
            }
            _ => speaker,
        };
        let direct = self.direct && voice == Voice::Live;
        let tools = (self.tools.camera.is_some(), self.tools.gestures.is_some(), self.tools.hang_up);
        let mut params = if direct { direct_call_params(&start, speaker) } else { call_params(&start, voice, speaker, tools) };
        with_live_instructions(&mut params, voice, self.live_instructions.as_deref());
        with_opening(&mut params, voice, opening);
        let forward = self.forward.clone();
        let tools = &self.tools;
        let within = self.launch.deadlines.request;
        let r = start_call(&mut self.io, &params, thread, within, |io, message| aside(&forward, tools, true, io, message)).await;
        if r.is_ok() {
            eprintln!("codex note: thread/realtime/sdp{}", if direct { " (direct)" } else { "" });
        }
        self.direct_call = (direct && r.is_ok()).then(|| thread.to_owned());
        r
    }

    /// Keeps the state a direct call needs from Codex's `message`: whether
    /// a turn runs, and whether the call is still up. During a direct call,
    /// what the brain should hear or say: a line the user said, or a
    /// message the brain wrote.
    fn watch(&mut self, message: &Message) -> Option<(String, Heard)> {
        let Message::Notification { method, params, .. } = message else { return None };
        let turn_id = || params.pointer("/turn/id").and_then(Value::as_str).map(str::to_owned);
        let mut resumed = None;
        match method.as_str() {
            "turn/started" => {
                self.turn_running = true;
                self.turn = turn_id();
                self.turn_fresh = true;
            }
            "turn/completed" => {
                self.turn_running = false;
                self.turn = None;
                if self.replaced.is_some() && self.replaced == turn_id() {
                    self.replaced = None;
                    resumed = self.pending_line.take();
                }
            }
            _ => {}
        }
        let thread = self.direct_call.clone()?;
        if let Some(BrainEvent::CallClosed { thread: closed, .. }) = brain_event(message)
            && closed == thread
        {
            self.direct_call = None;
            self.replaced = None;
            self.pending_line = None;
            self.lines.clear();
            self.writing = Writing::default();
            return None;
        }
        if let Some(line) = resumed {
            return Some((thread, Heard::User(line)));
        }
        if let Some(BrainEvent::Transcript { role, text }) = brain_event(message)
            && role == "user"
            && !text.trim().is_empty()
        {
            // GPT-Live handed this line over already, sooner.
            return self.lines.first_time(&text, Source::Transcript).then_some((thread, Heard::User(text)));
        }
        if method == "item/agentMessage/delta"
            && let (Some(item), Some(delta)) = (params.get("itemId").and_then(Value::as_str), params.get("delta").and_then(Value::as_str))
        {
            return self.writing.wrote(item, delta).map(|said| (thread, Heard::Brain(said)));
        }
        if method == "item/completed"
            && params.pointer("/item/type").and_then(Value::as_str) == Some("agentMessage")
            && let Some(text) = params.pointer("/item/text").and_then(Value::as_str)
        {
            let item = params.pointer("/item/id").and_then(Value::as_str).unwrap_or_default();
            return self.writing.done(item, text).map(|rest| (thread, Heard::Brain(rest)));
        }
        if method == "item/started" && params.pointer("/item/type").and_then(Value::as_str) == Some("userMessage") {
            let fresh = std::mem::take(&mut self.turn_fresh);
            let line = params.pointer("/item/content/0/text").and_then(Value::as_str).and_then(delegated_line);
            if let Some(line) = line {
                eprintln!("codex note: GPT-Live handed a line to the brain during a direct call");
                let first = self.lines.first_time(&line, Source::HandOff);
                // A turn Codex started for the hand-off alone: it runs again
                // with the window in front, or not at all when the line was
                // heard already.
                if let Some(turn) = self.turn.clone().filter(|_| fresh && (self.direct_screen || !first)) {
                    return Some((thread, Heard::Replace { turn, line: first.then_some(line) }));
                }
            }
        }
        None
    }

    /// A direct call's [`Heard`]: the user's line goes to the brain, as a
    /// new turn or, while one runs, as input it reads before its next step
    /// (`thread/inject_items`, which does not stop the step); the brain's
    /// message goes to GPT-Live to say (`thread/realtime/appendSpeech`).
    async fn hear(&mut self, thread: &str, heard: Heard) {
        if let Heard::Replace { turn, line } = heard {
            if let Err(e) = self.append("turn/interrupt", &json!({"threadId": thread, "turnId": turn})).await {
                eprintln!("codex note: direct turn/interrupt: {}", e.message);
                return;
            }
            self.replaced = Some(turn);
            self.pending_line = line;
            return;
        }
        let seen = match &heard {
            Heard::User(_) if self.direct_screen => self.front_window(thread).await,
            _ => None,
        };
        let (method, params) = match &heard {
            Heard::User(text) if self.turn_running => {
                let mut content = vec![json!({"type": "input_text", "text": text})];
                if let Some(seen) = &seen {
                    content.push(json!({"type": "input_text", "text": seen.note}));
                    content.push(json!({"type": "input_image", "image_url": seen.image}));
                }
                ("thread/inject_items", json!({"threadId": thread, "items": [{"type": "message", "role": "user", "content": content}]}))
            }
            Heard::User(text) => {
                let mut input = vec![json!({"type": "text", "text": text})];
                if let Some(seen) = &seen {
                    input.push(json!({"type": "text", "text": seen.note}));
                    input.push(json!({"type": "image", "url": seen.image}));
                }
                ("turn/start", json!({"threadId": thread, "input": input}))
            }
            Heard::Brain(text) => ("thread/realtime/appendSpeech", json!({"threadId": thread, "text": bounded(text)})),
            Heard::Replace { .. } => return,
        };
        // A second line heard before Codex says the turn started joins it.
        if method == "turn/start" {
            self.turn_running = true;
        }
        let r = self.append(method, &params).await;
        match self.noted(method, r) {
            Ok(()) => eprintln!("codex note: direct {method}"),
            Err(e) => {
                eprintln!("agent: direct call: {method}: {}", e.message);
                if method == "turn/start" {
                    self.turn_running = false;
                }
            }
        }
    }
}

impl Owner {
    /// The window in front, observed through Codex's own `portos` MCP
    /// server (`mcpServer/tool/call`), so the computer-use plugin's
    /// allowlist and consent apply as to any tool call of the brain's. One
    /// session serves the call; an expired one is replaced once. `None`
    /// when it cannot be had within [`SCREEN_TIMEOUT`] (nothing allowed in
    /// front, no computer-use instance): the line goes on alone.
    async fn front_window(&mut self, thread: &str) -> Option<Seen> {
        let started = Instant::now();
        for _ in 0..2 {
            let session = if let Some(s) = self.screen_session.clone() {
                s
            } else {
                let r = self.control(thread, "computer-use/start-session", json!({})).await?;
                let s = find_str(&r.body, "sessionId")?.to_owned();
                self.screen_session = Some(s.clone());
                s
            };
            let r = self.control(thread, "computer-use/observe", json!({"sessionId": session, "include": ["image"]})).await?;
            if r.error.contains("SESSION_EXPIRED") {
                self.screen_session = None;
                continue;
            }
            let (Some(image), Some(observation)) = (r.image, find_str(&r.body, "observationId")) else {
                eprintln!("codex note: direct screen: no window ({})", r.error);
                return None;
            };
            let target = find(&r.body, "target").map_or_default(Value::to_string);
            let title = find_str(&r.body, "title").unwrap_or_default();
            eprintln!("codex note: direct screen in {} ms", started.elapsed().as_millis());
            return Some(Seen {
                note: format!(
                    "(The window in front as this was said, titled {title:?}, with computer-use sessionId {session:?}, \
                     observationId {observation:?}, target {target}:)"
                ),
                image,
            });
        }
        None
    }

    /// The `portos` MCP server's `control` tool, to the `computer` route.
    async fn control(&mut self, thread: &str, message: &str, body: Value) -> Option<ToolAnswer> {
        const METHOD: &str = "mcpServer/tool/call";
        let params = json!({"threadId": thread, "server": "portos", "tool": "control",
            "arguments": {"target": "computer", "message": message, "body": body}});
        let id = self.io.begin_request(METHOD, &params).ok()?;
        let Ok(reply) = tokio::time::timeout(SCREEN_TIMEOUT, self.io.wait_reply_detailed(&id)).await else {
            self.io.cancel(&id);
            eprintln!("codex note: direct screen: {message} timed out");
            return None;
        };
        match reply {
            Ok(v) => Some(ToolAnswer::from_mcp(&v)),
            Err(e) => {
                eprintln!("codex note: direct screen: {message}: {}", e.error);
                None
            }
        }
    }
}

/// How long [`Owner::front_window`] waits for each tool call.
const SCREEN_TIMEOUT: Duration = Duration::from_millis(1500);

/// The window in front, for the brain ([`Owner::front_window`]).
struct Seen {
    /// What the picture is, with the IDs to act on it.
    note: String,
    /// A `data:` URL.
    image: String,
}

/// A `control` tool result: the route's answer, its image, and the error
/// text of a failed call.
#[derive(Debug, Default, PartialEq)]
struct ToolAnswer {
    body: Value,
    image: Option<String>,
    error: String,
}

impl ToolAnswer {
    fn from_mcp(result: &Value) -> Self {
        let mut answer = Self::default();
        let failed = result.get("isError").and_then(Value::as_bool).unwrap_or(false);
        for block in result.get("content").and_then(Value::as_array).into_iter().flatten() {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let text = block.get("text").and_then(Value::as_str).unwrap_or_default();
                    if failed {
                        answer.error = text.chars().take(300).collect();
                    } else if let Ok(v) = serde_json::from_str(text) {
                        answer.body = v;
                    }
                }
                Some("image") => {
                    let mime = block.get("mimeType").and_then(Value::as_str).unwrap_or("image/png");
                    if let Some(data) = block.get("data").and_then(Value::as_str) {
                        answer.image = Some(format!("data:{mime};base64,{data}"));
                    }
                }
                _ => {}
            }
        }
        answer
    }
}

/// The first value under `key` anywhere in `v`.
fn find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).or_else(|| m.values().find_map(|x| find(x, key))),
        Value::Array(a) => a.iter().find_map(|x| find(x, key)),
        _ => None,
    }
}

fn find_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    find(v, key).and_then(Value::as_str)
}

/// What a direct call passes on ([`Owner::watch`]).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Heard {
    /// A line the user said, for the brain.
    User(String),
    /// A message the brain wrote, for GPT-Live to say.
    Brain(String),
    /// A turn Codex started for a line GPT-Live handed over: it is
    /// interrupted, and the line, if any, heard again when it ends.
    Replace { turn: String, line: Option<String> },
}

/// Where a line the user said came from ([`Lines`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Source {
    /// GPT-Live's transcript of the user (`thread/realtime/transcript/done`).
    Transcript,
    /// GPT-Live's hand-off of it (`<realtime_delegation>`), which often
    /// comes seconds before the transcript.
    HandOff,
}

/// The lines a direct call passed to the brain lately, so that the same
/// line, coming once as a hand-off and once as a transcript, is heard once.
#[derive(Default)]
struct Lines(Vec<(String, Source, Instant)>);

impl Lines {
    /// How long a line waits for its other copy: GPT-Live may write the
    /// user's transcript only after it has said the brain's answer, half a
    /// minute or more after it handed the line over.
    const PAIRED_WITHIN: Duration = Duration::from_secs(90);

    /// Whether `line` is new: not the other copy of one heard lately (which
    /// is then forgotten, so the user may say it again).
    fn first_time(&mut self, line: &str, from: Source) -> bool {
        let key = same_words(line);
        self.0.retain(|(_, _, at)| at.elapsed() < Self::PAIRED_WITHIN);
        if let Some(i) = self.0.iter().position(|(k, src, _)| *k == key && *src != from) {
            self.0.remove(i);
            return false;
        }
        self.0.push((key, from, Instant::now()));
        true
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

/// `text` in lower case, words only, so two transcripts of a line match.
fn same_words(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect::<Vec<_>>().join(" ")
}

/// The user's line in the message Codex makes of a GPT-Live hand-off
/// (`<realtime_delegation><input>…</input>…`).
fn delegated_line(text: &str) -> Option<String> {
    let rest = text.trim_start().strip_prefix("<realtime_delegation>")?;
    let start = rest.find("<input>")? + "<input>".len();
    let len = rest[start..].find("</input>")?;
    let line = rest[start..start + len]
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    (!line.trim().is_empty()).then_some(line)
}

/// What GPT-Live is told on a direct call ([`CodexBrain::set_direct`]):
/// it only listens and repeats. The brain hears the user without it and
/// has every tool itself.
pub const LIVE_DIRECT_RULE: &str = "You are only the ears and the mouth of an assistant on this computer. The backend hears everything the user says directly, at the same time as you, and does all the work and all the answering itself. So never delegate anything to the backend and never answer, greet, comment or fill silence yourself: when the user speaks, say nothing. When the backend gives you text to say, say exactly that text, word for word, and nothing else.";

/// `thread/realtime/start`'s params for a direct call: GPT-Live gets
/// [`LIVE_DIRECT_RULE`] instead of the hand-off rules, and Codex leaves the
/// brain's answers to the droid (`clientManagedHandoffs`), which says them
/// itself ([`Owner::hear`]).
fn direct_call_params(start: &RealtimeStart<'_>, speaker: Option<&str>) -> Value {
    let mut params = serde_json::to_value(start).unwrap_or_default();
    if let Some(speaker) = speaker {
        params["voice"] = json!(speaker);
    }
    params["initialItems"] = json!([{"role": "developer", "text": LIVE_DIRECT_RULE}]);
    params["clientManagedHandoffs"] = json!(true);
    // GPT-Live says nothing of its own when it hands work over ("let me
    // check"): on a direct call the brain already has the line.
    params["delegationAckFiller"] = json!(false);
    params
}

/// What GPT-Live is told when the droid has the camera. GPT-Live cannot
/// take images and, untold, answers what it "sees" itself; Codex's own
/// prompt for it calls the brain "the backend".
pub const LIVE_CAMERA_RULE: &str = "This computer's camera is on, but you have no vision: you cannot see the camera or anything \
else. The backend can: it has a camera tool that shows it what the camera sees now. So every question about what is visible \
(what you see, what colour or what thing is in front of the user, what they hold or show) is a task for the backend, like any \
other: delegate it to the backend in that same response, every time, even when you answered a similar question before. Saying \
that you are looking does not look; only delegating does. Never name a colour, a thing or any detail the backend has not told \
you.";

/// What GPT-Live is told when the brain has the `gesture` tool. GPT-Live
/// cannot move the character and, untold, waves in words.
pub const LIVE_GESTURE_RULE: &str = "You have a character on this computer's screen. You cannot move it yourself, but the backend \
can: it has a gesture tool that plays wave, nod, shake_head, thumbs_up, happy, sad, surprised or thinking on it. Whenever the \
user asks you to wave, nod, shake your head, give a thumbs up or make any other gesture or face, delegate the request to the \
backend at once; saying hello is not waving. Then say a few words, and never say you cannot move.";

/// What GPT-Live is told when the brain has the `end_call` tool. GPT-Live
/// cannot hang up and, untold, says goodbye and stays on the line.
pub const LIVE_HANG_UP_RULE: &str = "You cannot end this call yourself, but the backend can: it has an end_call tool that hangs \
up. Whenever the user says goodbye or that they are done, or asks you to stop, end the call or hang up, delegate \"hang up the \
call\" to the backend at once, in that same response, and say only a short goodbye. Saying goodbye does not hang up; only \
delegating does. The call ends once your goodbye has played; never say that you cannot hang up.";

/// `thread/realtime/start`'s params. On GPT-Live, `speaker` names the
/// voice (`RealtimeStart` has no setter for it on `v3` yet; portos-rs
/// should get one), and the call starts with GPT-Live's rules as
/// developer items: [`LIVE_GESTURE_RULE`] with the `gesture` tool,
/// [`LIVE_CAMERA_RULE`] with the camera, [`LIVE_HANG_UP_RULE`] with the
/// `end_call` tool. `tools` says which the brain has: (camera, gesture,
/// `end_call`). Told as the call starts, they are
/// instructions; appended once it is up, GPT-Live may answer them aloud.
/// With the camera, the brain's messages also reach GPT-Live as quiet
/// commentary, so it does not voice a progress note as if it were the
/// answer; the brain's final answer still comes back as the hand-off's
/// result.
fn call_params(start: &RealtimeStart<'_>, voice: Voice, speaker: Option<&str>, tools: (bool, bool, bool)) -> Value {
    let (camera, gestures, hang_up) = tools;
    let mut params = serde_json::to_value(start).unwrap_or_default();
    if voice != Voice::Live {
        return params;
    }
    if let Some(speaker) = speaker {
        params["voice"] = json!(speaker);
    }
    let rules: Vec<Value> = [(gestures, LIVE_GESTURE_RULE), (camera, LIVE_CAMERA_RULE), (hang_up, LIVE_HANG_UP_RULE)]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, text)| json!({"role": "developer", "text": text}))
        .collect();
    if !rules.is_empty() {
        params["initialItems"] = Value::Array(rules);
    }
    if camera {
        params["codexResponseHandoffMode"] = json!("commentary");
    }
    params
}

/// Puts the `live_instructions` setting first in a GPT-Live call's
/// `initialItems`, as a developer item before the droid's rules
/// ([`call_params`]), which it cannot take away. Other voices take none.
fn with_live_instructions(params: &mut Value, voice: Voice, text: Option<&str>) {
    let Some(text) = text.filter(|t| voice == Voice::Live && !t.trim().is_empty()) else { return };
    let mut items = match params.get_mut("initialItems").map(Value::take) {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    };
    items.insert(0, json!({"role": "developer", "text": text}));
    params["initialItems"] = Value::Array(items);
}

/// Another agent's text (`start-session`'s `initialText`) and the brain's
/// answer to it, for the voice to speak: as a GPT-Live call's opening
/// ([`with_opening`]) or into the call that is up
/// ([`CodexBrain::answer_in_call`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opening {
    pub text: String,
    pub answer: String,
}

/// What GPT-Live is told, after the text, of the brain's answer to it: it
/// speaks the answer as its reply. Measured on the Echo (portos-echo #591):
/// a typed request opened as the user's item alone gets no voice turn when
/// it needs a tool, and text appended later is not spoken; a finished
/// answer in the history at call creation is.
pub const OPENING_ANSWERED: &str = "The agent has already done the user's typed request above. Speak its answer to the user now \
as your reply, briefly; do not delegate the request again. The agent's answer: ";

/// The brain's message as it is written: each finished sentence is said at
/// once, so the first one is heard before the message ends.
#[derive(Default)]
struct Writing {
    item: String,
    text: String,
    /// How much of `text` was said.
    said: usize,
}

impl Writing {
    /// `delta` of message `item` was written: the sentences it finished.
    fn wrote(&mut self, item: &str, delta: &str) -> Option<String> {
        if self.item != item {
            *self = Self { item: item.to_owned(), ..Self::default() };
        }
        self.text.push_str(delta);
        let end = sentences_end(&self.text[self.said..])? + self.said;
        let said = self.text[self.said..end].trim().to_owned();
        self.said = end;
        (!said.is_empty()).then_some(said)
    }

    /// Message `item` is done as `text`: what of it was not said yet.
    fn done(&mut self, item: &str, text: &str) -> Option<String> {
        let said = if self.item == item && text.starts_with(&self.text[..self.said]) { self.said } else { 0 };
        *self = Self::default();
        let rest = text[said..].trim();
        (!rest.is_empty()).then(|| rest.to_owned())
    }
}

/// Where the last finished sentence of `text` ends: after a `.`, `!`, `?`
/// or `:` and the space that follows it, or after a line break. A full stop
/// with no space after it yet (`3.5`, or a sentence still being written)
/// is not an end.
fn sentences_end(text: &str) -> Option<usize> {
    let mut end = None;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let next = chars.peek().map(|&(_, n)| n);
        if c == '\n' || (matches!(c, '.' | '!' | '?' | ':') && next.is_some_and(char::is_whitespace)) {
            end = Some(i + c.len_utf8());
        }
    }
    end
}

/// The answer's share of a GPT-Live item (Codex refuses an item past 8192
/// tokens, about four bytes each).
const ANSWER_MAX_BYTES: usize = 16_384;

/// `text` cut to at most [`ANSWER_MAX_BYTES`], on a character boundary.
fn bounded(text: &str) -> &str {
    if text.len() <= ANSWER_MAX_BYTES {
        return text;
    }
    let mut end = ANSWER_MAX_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Ends a GPT-Live call's `initialItems` with the [`Opening`]: the text as
/// the user's item, then [`OPENING_ANSWERED`] and the answer as a developer
/// item, after the persona and the droid's rules. Other voices take none.
fn with_opening(params: &mut Value, voice: Voice, opening: Option<&Opening>) {
    let Some(opening) = opening.filter(|_| voice == Voice::Live) else { return };
    let mut items = match params.get_mut("initialItems").map(Value::take) {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    };
    items.push(json!({"role": "user", "text": opening.text}));
    items.push(json!({"role": "developer", "text": format!("{OPENING_ANSWERED}{}", bounded(&opening.answer))}));
    params["initialItems"] = Value::Array(items);
}

/// `thread/realtime/start` with [`call_params`], which `RealtimeStart`
/// cannot carry: the SDP answer, or a typed `CALL_*` error. Messages that
/// are not the call's go to `aside`.
async fn start_call(
    io: &mut CodexIo,
    params: &Value,
    thread: &str,
    within: Duration,
    mut aside: impl FnMut(&mut CodexIo, Message),
) -> Result<String, RpcError> {
    const METHOD: &str = "thread/realtime/start";
    // The stock Codex refuses a Realtime API call only once it has started
    // it, with a message about AVAS: the error says what to do instead.
    let failed = |why: &str| {
        if why.contains(STOCK_REFUSAL) {
            realtime_needs_patched_codex(why)
        } else {
            typed(error_codes::UNAVAILABLE, "CALL_FAILED", if why.is_empty() { "the call was refused" } else { why })
        }
    };
    let id = io.begin_request(METHOD, params).map_err(|e| rpc_error(METHOD, e))?;
    let driven = tokio::time::timeout(within, async {
        io.wait_reply_detailed(&id).await.map_err(|e| match e.remote {
            Some(remote) => failed(&remote.message),
            None => rpc_error(METHOD, e.error),
        })?;
        let mut started = false;
        loop {
            let message = io.next_event().await.map_err(|e| rpc_error(METHOD, e))?;
            if let Message::Notification { method, params, .. } = &message
                && params.get("threadId").and_then(Value::as_str) == Some(thread)
            {
                let text = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default();
                match method.as_str() {
                    "thread/realtime/started" if !started => {
                        started = true;
                        continue;
                    }
                    "thread/realtime/sdp" if params.get("sdp").and_then(Value::as_str).is_some() => return Ok(text("sdp").to_owned()),
                    "thread/realtime/error" => return Err(failed(text("message"))),
                    "thread/realtime/closed" if started => return Err(failed(text("reason"))),
                    _ => {}
                }
            }
            aside(io, message);
        }
    })
    .await;
    driven.unwrap_or_else(|_| {
        io.cancel(&id);
        Err(typed(error_codes::TIMEOUT, CALL_TIMEOUT, "Codex did not answer the call in time"))
    })
}

/// A message no call is waiting for: a surface, `camera` or `gesture` tool call is
/// answered, any other request is refused, a notification the droid acts on
/// is passed on. `wait` is false while a text turn holds the IO: a tool
/// that must wait for the page answers at once that it cannot.
fn aside(forward: &mpsc::UnboundedSender<BrainEvent>, tools: &Tools, wait: bool, io: &mut CodexIo, message: Message) {
    if let Message::Request { id, method, params } = &message
        && method == "item/tool/call"
        && let Some(surfaces) = &tools.surfaces
        && let Some(tool) = params.get("tool").and_then(Value::as_str).filter(|t| SURFACE_TOOLS.contains(t))
    {
        // The tool's name only: the surface can carry what the user said.
        eprintln!("codex note: {tool} tool");
        let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
        let _ = io.respond(id, &surface_answer(surfaces, tool, &arguments));
        return;
    }
    if let Message::Request { id, method, params } = &message
        && method == "item/tool/call"
        && params.get("tool").and_then(Value::as_str) == Some(GESTURE_TOOL)
        && let Some(gestures) = &tools.gestures
    {
        // Telling the page does not wait: answered here, in a turn or a call.
        let name = params.pointer("/arguments/name").and_then(Value::as_str).unwrap_or_default();
        let shown = gestures.show(name);
        match &shown {
            Ok(g) => eprintln!("codex note: gesture tool {}", g.name),
            Err(e) => eprintln!("agent: gesture tool: {}", e.message),
        }
        let _ = io.respond(id, &gesture_answer(shown));
        return;
    }
    if let Message::Request { id, method, params } = &message
        && method == "item/tool/call"
        && params.get("tool").and_then(Value::as_str) == Some(END_CALL_TOOL)
        && tools.hang_up
    {
        // A call's turn: the droid hangs up once its goodbye has played.
        // A text turn has no call to hang up.
        eprintln!("codex note: end_call tool{}", if wait { "" } else { " in a text turn" });
        if wait {
            let _ = forward.send(BrainEvent::HangUp);
        }
        let _ = io.respond(id, &end_call_answer(wait));
        return;
    }
    if let Message::Request { id, method, params } = &message
        && method == "item/tool/call"
        && params.get("tool").and_then(Value::as_str) == Some(CAMERA_TOOL)
        && let Some(camera) = &tools.camera
    {
        if wait {
            eprintln!("codex note: camera tool");
            let (camera, answers, id, generation) = (camera.clone(), tools.answers.clone(), id.clone(), tools.generation);
            tokio::spawn(async move {
                let picture = camera.look(LOOK_TIMEOUT).await;
                if let Err(e) = &picture {
                    eprintln!("agent: camera tool: {}", e.message);
                }
                let _ = answers.send((generation, id, camera_answer(picture)));
            });
        } else {
            let busy = no_camera("the camera answers only the voice call's turns, not a text turn");
            let _ = io.respond(id, &camera_answer(Err(busy)));
        }
        return;
    }
    if let Message::Notification { method, params, .. } = &message {
        // The call's lifecycle, for the daemon log; never the params, which
        // can name the account.
        if method.starts_with("thread/realtime/") && !method.contains("delta") {
            let role = params.get("role").and_then(Value::as_str).unwrap_or_default();
            eprintln!("codex note: {method} {role}");
        }
        // The brain's own turns during a call: the kind of each step only.
        if method == "item/started" || method == "turn/completed" {
            let kind = params.pointer("/item/type").or_else(|| params.pointer("/turn/status")).and_then(Value::as_str).unwrap_or_default();
            eprintln!("codex note: {method} {kind}{}", why_turn_failed(params));
        }
        if method == "item/completed" && params.pointer("/item/type").and_then(Value::as_str) == Some("mcpToolCall") {
            eprintln!("codex note: tool {}", tool_outcome(&params["item"]));
        }
        if let Some(event) = brain_event(&message) {
            let _ = forward.send(event);
        }
    }
    if let Message::Request { method, .. } = &message {
        eprintln!("codex note: refused {method}");
    }
    client::refuse_requests(io, message);
}

/// A finished MCP tool call, for the daemon log: the Port OS message it
/// sent, how it ended and, when it failed, why. Never the body or the
/// answer, which can hold what the person typed or what is on the screen.
fn tool_outcome(item: &Value) -> String {
    let tool = item.get("tool").and_then(Value::as_str).unwrap_or_default();
    let message = item.pointer("/arguments/message").and_then(Value::as_str).unwrap_or_default();
    let status = item.get("status").and_then(Value::as_str).unwrap_or_default();
    let failed = status == "failed" || item.get("result").and_then(|r| r.get("isError")).and_then(Value::as_bool) == Some(true);
    let why = item
        .pointer("/error/message")
        .and_then(Value::as_str)
        .or_else(|| if failed { item.pointer("/result/content/0/text").and_then(Value::as_str) } else { None })
        .map_or_else(String::new, |m| format!(": {}", m.chars().take(200).collect::<String>()));
    format!("{tool} {message} {status}{why}")
}

/// Why a turn failed, for the daemon log: Codex's kind of error and its
/// message (which names a model or a limit, not the account), or nothing.
fn why_turn_failed(params: &Value) -> String {
    let Some(error) = params.pointer("/turn/error").filter(|e| !e.is_null()) else { return String::new() };
    let kind = error.get("codexErrorInfo").map_or_else(String::new, |k| k.as_str().map_or_else(|| k.to_string(), str::to_owned));
    let message: String = error.get("message").and_then(Value::as_str).unwrap_or_default().chars().take(300).collect();
    format!(" ({kind}: {message})")
}

fn brain_event(message: &Message) -> Option<BrainEvent> {
    if let Message::Notification { method, .. } = message
        && let Some(on) = match method.as_str() {
            "turn/started" => Some(true),
            "turn/completed" => Some(false),
            _ => None,
        }
    {
        return Some(BrainEvent::Working(on));
    }
    // portos-codex reads only a transcript's `done`; its deltas are read here.
    if let Message::Notification { method, params, .. } = message
        && method == "thread/realtime/transcript/delta"
    {
        let text = |key: &str| params.get(key).and_then(Value::as_str).map(str::to_owned);
        return Some(BrainEvent::TranscriptDelta { role: text("role")?, text: text("delta")? });
    }
    Some(match CodexEvent::from_message(message)?.kind {
        EventKind::TranscriptDone { role, text, .. } => BrainEvent::Transcript { role, text },
        EventKind::CallClosed { thread_id, reason } => BrainEvent::CallClosed { thread: thread_id, reason },
        EventKind::LoginCompleted { success, .. } => BrainEvent::LoginCompleted { success },
    })
}

/// The reason a turn stopped by [`CodexBrain::end_call`] or
/// [`CodexBrain::new_thread`] reports.
pub const TURN_CANCELLED: &str = "TURN_CANCELLED";

/// Codex answered a request with an error: nothing it asked for was done.
fn refused(method: &str, e: &RemoteError) -> RpcError {
    typed(error_codes::UNAVAILABLE, "CODEX_REFUSED", format!("codex refused {method}: {} (error {})", e.message, e.code))
}

/// A request that failed; nothing it asked for was done.
fn rpc_error(method: &str, e: Error) -> RpcError {
    match e {
        Error::Disconnected => exited(),
        Error::Deadline => typed(error_codes::TIMEOUT, CODEX_TIMEOUT, format!("codex did not answer {method} in time")),
        // Only without its body, which `refused` reports.
        Error::Remote(code) | Error::RemoteTransient(code) => {
            typed(error_codes::UNAVAILABLE, "CODEX_REFUSED", format!("codex refused {method} (error {code})"))
        }
        // Each of these closes the connection.
        Error::Malformed | Error::LineTooLong | Error::EventsFull => {
            typed(error_codes::UNAVAILABLE, "CODEX_EXITED", format!("codex app-server connection closed: {e}"))
        }
        _ => RpcError::new(error_codes::INTERNAL_ERROR, format!("codex {method}: {e}")),
    }
}

fn client_error(method: &str, e: ClientError) -> RpcError {
    match e {
        ClientError::Rpc(e) => rpc_error(method, e),
        ClientError::Refused(e) => refused(method, &e),
        ClientError::Unexpected => RpcError::new(error_codes::INTERNAL_ERROR, format!("unexpected {method} reply")),
    }
}

/// A turn that may have been sent may have acted.
fn turn_error(e: TurnError, elapsed: Duration) -> RpcError {
    match e {
        TurnError::NotSent(e) => rpc_error("turn/start", e),
        TurnError::Refused(e) => refused("turn/start", &e),
        TurnError::OutcomeUnknown(Error::Deadline) if elapsed >= TURN_TIMEOUT => {
            typed(error_codes::OUTCOME_UNKNOWN, "TURN_TIMEOUT", "the agent turn did not finish in time")
        }
        TurnError::OutcomeUnknown(Error::Cancelled) => typed(
            error_codes::OUTCOME_UNKNOWN,
            TURN_CANCELLED,
            "the agent turn was stopped (call ended or conversation reset); it may have acted",
        ),
        TurnError::OutcomeUnknown(e) => typed(
            error_codes::OUTCOME_UNKNOWN,
            "CODEX_LOST",
            format!("{}; the agent may or may not have acted", rpc_error("turn/start", e).message),
        ),
        TurnError::Failed(why) => {
            typed(error_codes::OUTCOME_UNKNOWN, "TURN_FAILED", why.as_ref().map_or("the turn failed", |why| why.text()))
        }
        TurnError::Interrupted => typed(error_codes::OUTCOME_UNKNOWN, "TURN_FAILED", "the agent turn was interrupted"),
    }
}

/// FALLBACK ONLY: the Realtime API's (`v2`) voices when Codex cannot list
/// them ([`CodexBrain::list_voices`]). GPT-Live (`v3`) has others; `marin`
/// is in both.
pub use crate::editable::FALLBACK_REALTIME_VOICES;

#[cfg(test)]
pub(crate) mod tests;
