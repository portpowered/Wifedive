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
//! With a Codex voice (`live` or `realtime`) the threads also have `end_call`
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

mod calls;
mod direct;
pub mod home;
mod launch;
mod owner;
pub(crate) mod tools;
pub mod usage;

pub use calls::{LIVE_CAMERA_RULE, LIVE_DIRECT_RULE, LIVE_GESTURE_RULE, LIVE_HANG_UP_RULE, OPENING_ANSWERED, Opening};
pub(crate) use direct::delegate::{Answer as AgentAnswer, Respond};
use direct::{Lines, Writing};
pub use tools::{CAMERA_TOOL, END_CALL_TOOL, GESTURE_TOOL, SURFACE_TOOLS};

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use codex_jsonrpc::{Error, RemoteError, RequestId};
use portos_codex::{ClientError, ClientInfo, CodexChild, CodexIo, TurnError};
use portos_jsonrpc::{RpcError, error_codes};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};

use crate::avatar::{Camera, Gestures};
use crate::settings::{Voice, typed};
use crate::surface::Surfaces;
use crate::voices::Catalogue;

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
#[derive(Debug, Clone, PartialEq)]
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
    /// A spoken request may have acted before its reply was lost.
    DirectFailed(RpcError),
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
    Usage(usage::Usage, Reply<Value>),
    SignedIn(Reply<bool>),
    Login(Reply<Login>),
    Turn(String, u64, Reply<String>),
    Call(String, Voice, Option<String>, Option<Opening>, Option<Respond>, Reply<String>),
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

fn forward_events(events: mpsc::Sender<BrainEvent>) -> mpsc::UnboundedSender<BrainEvent> {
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
    forward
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
    #[allow(clippy::too_many_arguments)] // `start`'s, deadlines and attempt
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
        let forward = forward_events(events);
        let (cmds, cmds_rx) = mpsc::channel(16);
        let (cancel, _) = watch::channel(0);
        let (answers, answers_rx) = mpsc::unbounded_channel();
        let tools = Tools {
            calls: portos_inference::CallLedger::default(),
            usage: None,
            camera,
            gestures,
            surfaces,
            hang_up,
            answers,
            generation: 0,
        };
        let owner = Owner::new(launch, child, io, forward, tools, cancel.clone());
        let child = Arc::clone(&owner.child);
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
        let generation = *self.cancel.borrow();
        self.ask(|tx| Cmd::Turn(text.to_owned(), generation, tx)).await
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
        self.ask(|tx| Cmd::Call(offer.to_owned(), voice, speaker.map(str::to_owned), opening, None, tx)).await
    }

    pub(crate) async fn call_with_agent(&self, offer: &str, speaker: Option<&str>, agent: Respond) -> Result<String, RpcError> {
        self.ask(|tx| Cmd::Call(offer.to_owned(), Voice::Live, speaker.map(str::to_owned), None, Some(agent), tx)).await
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
    calls: portos_inference::CallLedger,
    usage: Option<usage::Usage>,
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

/// The task that owns Codex's IO.
#[allow(clippy::struct_excessive_bools)] // independent states, not a mode
struct Owner {
    usage_read: Option<usage::Pending>,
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
    /// A timed-out request or failed handoff interruption. Codex is
    /// restarted once the command has its answer.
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
    inbox: direct::delegate::Inbox,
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
    pending_line: Option<direct::Spoken>,
    /// The lines this direct call passed to the brain lately.
    lines: Lines,
    /// The brain's message being written, said a sentence at a time.
    writing: Writing,
}

impl Owner {
    fn new(
        launch: Launch,
        child: CodexChild,
        io: CodexIo,
        forward: mpsc::UnboundedSender<BrainEvent>,
        tools: Tools,
        cancel: watch::Sender<u64>,
    ) -> Self {
        Self {
            usage_read: None,
            io,
            launch,
            child: Arc::new(tokio::sync::Mutex::new(ChildSlot { child: Some(child), stopped: false })),
            forward,
            tools,
            cancel,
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
            inbox: direct::delegate::Inbox::default(),
            turn_running: false,
            direct_screen: false,
            screen_session: None,
            turn: None,
            turn_fresh: false,
            replaced: None,
            pending_line: None,
            writing: Writing::default(),
            lines: Lines::default(),
        }
    }
}

/// The reason a turn stopped by [`CodexBrain::end_call`] or
/// [`CodexBrain::new_thread`] reports.
pub const TURN_CANCELLED: &str = "TURN_CANCELLED";

/// A request may have run before the connection or reply was lost.
pub(crate) const CODEX_LOST: &str = "CODEX_LOST";

/// Codex answered a request with an error: nothing it asked for was done.
fn refused(method: &str, e: &RemoteError) -> RpcError {
    if method.starts_with("account/") {
        return rpc_error(method, e.error());
    }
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
            CODEX_LOST,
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
