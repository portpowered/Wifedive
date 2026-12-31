//! The avatar page server: a loopback HTTP server for the droid's webview.
//!
//! It serves the page (`assets/`), the character (a character pack's files
//! at `/v1/character/<path>`, or the VRM model and its emotes), streams the
//! droid's state to the page as server-sent events, and passes the page's
//! clicks, call offers and speaking flags to the worker as [`AvatarRequest`]s.
//! The brain's `camera` tool asks the page for a picture through it
//! ([`Camera`]): a `look` event out, the page's JPEG back. Its `gesture`
//! tool has the page play a gesture ([`Gestures`]): a `gesture` event out.
//!
//! The droid's `generative-ui` surface ([`Surfaces`]) reaches the page on its
//! own stream, `GET /v1/surface/events`, which `a2ui.js` draws; a click on a
//! surface's button comes back as `POST /v1/surface/action`, and the user
//! putting the surface away as `POST /v1/surface/hide`.
//!
//! The subtitles ask for a line's readings (furigana, pinyin, romanization)
//! on `POST /v1/readings` ([`readings`]), and draw them as ruby.
//!
//! The window's menu asks for the tray's actions on `/v1/tray` (`GET` for
//! what it can do, `POST` to do one), which the worker runs with
//! `portos-tray` ([`crate::tray`]).
//!
//! Wifedive and the local Grok delegate show an input line under the droid
//! ([`line`]): each frame carries it ([`Frame::line`]), and its commands
//! are `POST /v1/say`, `/v1/mic` and `/v1/stop`.
//!
//! Every request must carry the server's random token (`?t=`) and a `Host`
//! of `127.0.0.1:<port>` or `localhost:<port>` (against DNS rebinding);
//! anything else gets an empty 403.

mod http;
pub mod line;
pub mod readings;
mod routes;
#[cfg(test)]
mod tests;
pub mod voice;

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::sync::{Semaphore, broadcast, mpsc, oneshot, watch};
use tokio::time::timeout;

use http::Head;
use portos_jsonrpc::{RpcError, error_codes};

use crate::character::Pack;
use crate::machine::MachineError;
use crate::settings::typed;
use crate::surface::Surfaces;
pub use line::Line;

const PAGE: &[u8] = include_bytes!("../../assets/index.html");
/// The complete avatar.js served to the page. The headless camera probe instruments
/// this same bundle so its script order and dependencies stay in sync.
pub const SCRIPT: &[u8] = concat!(
    "\"use strict\";\n(() => {\n",
    include_str!("../../assets/avatar/setup.js"),
    include_str!("../../assets/avatar/character.js"),
    include_str!("../../assets/avatar/page.js"),
    include_str!("../../assets/avatar/call.js"),
    include_str!("../../assets/avatar/pcm.js"),
    include_str!("../../assets/avatar.js"),
    "})();\n",
)
.as_bytes();
const CALL_BUTTON: &[u8] = include_bytes!("../../assets/call-button.js");
const CAPTIONS: &[u8] = include_bytes!("../../assets/captions.js");
const INPUT_LINE: &[u8] = include_bytes!("../../assets/inputline.js");
const PERF_PANEL: &[u8] = include_bytes!("../../assets/perfpanel.js");
const STYLE: &[u8] = concat!(
    include_str!("../../assets/avatar.css"),
    include_str!("../../assets/avatar/controls.css"),
    include_str!("../../assets/avatar/perf.css")
)
.as_bytes();
const SUBTITLES: &[u8] = include_bytes!("../../assets/subtitles.css");
const VRM_RUNTIME: &[u8] = include_bytes!("../../assets/vrm.js");
const OUTLINE: &[u8] = include_bytes!("../../assets/outline.js");
const CHARACTERS: &[u8] = include_bytes!("../../assets/characters.js");
const A2UI_SCRIPT: &[u8] = include_bytes!("../../assets/a2ui.js");
const A2UI_STYLE: &[u8] = include_bytes!("../../assets/a2ui.css");
// The shared Port OS brand assets (repository `assets/brand`).
const TOKENS: &[u8] = include_bytes!("../../../../assets/brand/tokens.css");
const TYPE_SCALE: &[u8] = include_bytes!("../../../../assets/brand/type.css");
// The error card, shared with the tray's windows.
const ERROR_CARD: &[u8] = include_bytes!("../../../../assets/brand/error-card.css");
const ERRORS: &[u8] = include_bytes!("../../../../assets/brand/errors.js");
const FONT: &[u8] = include_bytes!("../../../../assets/brand/manrope.woff2");
const ICON: &[u8] = include_bytes!("../../../../assets/brand/portos.ico");

const HTML: &str = "text/html; charset=utf-8";
const JAVASCRIPT: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const GLTF_BINARY: &str = "model/gltf-binary";
const WOFF2: &str = "font/woff2";
const ICO: &str = "image/x-icon";
const TEXT: &str = "text/plain; charset=utf-8";
const JSON: &str = "application/json";
const PNG: &str = "image/png";

/// A comment line on the event stream this often keeps it open.
const KEEPALIVE: Duration = Duration::from_secs(15);
/// How long `/v1/call` waits for the worker's answer: longer than the
/// brain takes to answer or fail with a typed error, even when it restarts
/// a wedged Codex for the call ([`crate::codex::Deadlines::call_within`]).
fn call_timeout() -> Duration {
    crate::codex::Deadlines::default().call_within() + Duration::from_secs(5)
}
/// How long handing a request to the worker may wait on a full channel.
const FORWARD_TIMEOUT: Duration = Duration::from_secs(5);
/// A click is answered within this: it may wait for Codex to start
/// ([`crate::codex::Deadlines::starting_click`], 8 s).
const WAKE_TIMEOUT: Duration = Duration::from_secs(12);
/// Typed text is answered within this: with no call up, `say` starts one
/// and waits for it to open (wifedive: about 11.5 s at most).
const SAY_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a model or emote file may take to send.
const FILE_TIMEOUT: Duration = Duration::from_secs(120);
/// After a response, unread request bytes are drained for this long so that
/// closing does not reset the connection before the client reads it.
const LINGER: Duration = Duration::from_secs(2);
/// Connections served at once; more are closed straight away.
const MAX_CONNECTIONS: usize = 64;
/// Frames an event stream may fall behind before it skips to the latest.
const FRAME_BACKLOG: usize = 32;
/// How long the `camera` tool waits for the page's picture.
pub const LOOK_TIMEOUT: Duration = Duration::from_secs(5);
/// The largest picture the page may send (its own cap is the same).
pub const MAX_PICTURE: usize = 64 * 1024;

/// What the page shows: the droid's state, caption, sign-in and call.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize)]
#[allow(clippy::struct_excessive_bools)] // the page's flags, sent as JSON
pub struct Frame {
    /// "setup", "idle", "listening", "thinking", "speaking" or "error".
    pub state: String,
    pub caption: Option<String>,
    /// In the "error" state, the code of what went wrong (its `data.reason`,
    /// such as `CODEX_EXITED`, or its `data.type`) when there is one: the
    /// page's error card says what it means and what to do. The caption is
    /// the message.
    pub reason: Option<String>,
    /// The caption is the voice call's transcript of what the droid just
    /// said. The page's subtitles show those words in time with the voice,
    /// so it hides such a caption during a call; any other caption (a text
    /// reply, an error) always shows.
    pub caption_spoken: bool,
    pub login: Option<crate::codex::Login>,
    /// The page starts a WebRTC call on a "listening" frame only when true.
    pub voice: bool,
    /// Stream the call through the worker instead of making a WebRTC offer.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pcm: bool,
    /// The call also opens the camera, so the brain's `camera` tool can ask
    /// for a picture (the `camera` setting). The page never opens the camera
    /// without it.
    pub camera: bool,
    /// The call also shows the realtime model a frame when the user starts
    /// speaking (`camera` on a Realtime API call).
    pub camera_stills: bool,
    /// A wake word listens: the idle page says "Waiting" rather than
    /// "Sleeping".
    pub wake_word: bool,
    /// The page plays its short sounds (the `sounds` setting): as a click
    /// wakes the droid, as the call connects, as it ends or fails.
    pub sounds: bool,
    /// Codex is starting (it may be started again after a start that
    /// failed): a click waits for it, and the page says so.
    pub starting: bool,
    pub session: Option<String>,
    /// A reply to another agent's session: the page brings the window
    /// forward to show it. Only in the frame that carries it.
    pub say: Option<Say>,
    /// Another agent's text for the voice call to answer (`start-session`
    /// on `voice = "realtime"`): once its call is up and the droid is not
    /// speaking, the page sends it on the call's own `oai-events` channel
    /// as the user's item, then `response.create`, and posts its id to
    /// `/v1/call-text`. In every frame until then, or until the session ends.
    pub call_text: Option<CallText>,
    /// Another agent started a session: the page plays the sound a click on
    /// Talk plays. A new number each time; only in the frame that carries it.
    pub wake: Option<u64>,
    /// Come forward now: a new number for each `show-avatar` message (the
    /// tray's click). The page passes it to the window as "show". Only in
    /// the frame that carries it.
    pub show: Option<u64>,
    /// Wifedive's or the local delegate's input line under the droid.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<Line>,
    /// `voice = "wifedive"`: where the wifedive call is, from the route's
    /// attributes (`connecting`, `listening`, `thinking`, `working`, `paused` or
    /// `ended`), while one is up; the session is then the call's. Not sent
    /// with no call, nor with another voice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call: Option<&'static str>,
    /// A notice for the active wifedive call, shown once per session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_notice: Option<crate::wifedive::cards::CallNotice>,
    /// `voice = "wifedive"`: the performance panel under the droid, while a call is open and the
    /// wifedive instance's `performance_stats` is on. Not sent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub perf: Option<crate::wifedive::perf::Panel>,
}

/// The reply to a session another agent started (`start-session` with
/// `initialText`, e.g. Claude Code saying "your code just finished") on
/// `voice = "off"`: the user did not ask, so the droid comes forward and
/// shows it. With a voice, the call says the reply instead.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Say {
    /// New for each reply, so a page shows each one once.
    pub id: u64,
    pub text: String,
}

/// Another agent's text for the Realtime API call ([`Frame::call_text`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CallText {
    /// New for each text, so a page sends each one once.
    pub id: u64,
    pub text: String,
    /// Time the worker accepted the request. Waiting for playback cannot
    /// refresh its authorization, and the page cannot set this timestamp.
    #[serde(skip)]
    pub requested: std::time::Instant,
}

/// The avatar process and sequence number of a confirmed Windows shortcut press.
pub type ShortcutPress = [u32; 2];

/// What the page asks of the worker.
#[derive(Debug)]
pub enum AvatarRequest {
    /// `POST /v1/wake`: a click on the character. Reply whether the droid
    /// takes it, or why not (the page gets a 409 with the reason).
    Wake {
        press: Option<ShortcutPress>,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// An authenticated loopback socket for the named voice session.
    Stream {
        session: String,
        socket: Box<voice::Socket>,
    },
    StreamEnded(String),
    /// `POST /v1/call`: the page's SDP offer. Reply with the SDP answer, or
    /// an error text (the page gets a 502 with it).
    Call {
        sdp: String,
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// `POST /v1/speaking`: whether the droid's voice is audible.
    Speaking(bool),
    /// `POST /v1/ended`: the page closed the call on its side.
    Ended,
    /// `POST /v1/call-text`: the page sent [`Frame::call_text`] of this id
    /// into the call.
    CallTextSent(u64),
    /// `POST /v1/call-up`: the call's connection is up (the page plays the
    /// connect chime): the voice can be heard from now on.
    CallUp,
    /// `POST /v1/dismissed`: the user closed the error state's card.
    Dismissed,
    /// `POST /v1/ended` with the body `hang-up`: the user pressed End call.
    /// The session ends, whatever it is doing, as `end-session` ends it.
    HangUp,
    /// `GET /v1/tray` (`action` none) and `POST /v1/tray`: the window
    /// menu's tray actions. Reply with what the menu can do now, or why the
    /// action did not happen.
    Tray {
        action: Option<crate::tray::TrayAction>,
        reply: oneshot::Sender<Result<crate::tray::TrayStatus, String>>,
    },
    /// `GET /v1/tasks`: the local Wifedive task snapshot.
    Tasks {
        cursor: Option<String>,
        reply: crate::wifedive::TasksReply,
    },
    /// `POST /v1/surface/action`: a click on a surface's button, as the
    /// brain turn it makes ([`Surfaces::action`]). Reply whether the turn
    /// started.
    Action {
        external: bool,
        text: String,
        reply: oneshot::Sender<Result<(), MachineError>>,
    },
    /// A command bound to the local input line the person saw.
    LocalLine {
        scope: u64,
        command: line::Command,
        reply: oneshot::Sender<bool>,
    },
    /// `POST /v1/say`: Enter in the input line (wifedive): the typed text,
    /// trimmed, for the call. Reply whether it went into the call; the page
    /// keeps the text when it did not.
    Say {
        text: String,
        reply: oneshot::Sender<bool>,
    },
    /// `POST /v1/mic` with `on` or `off`: the input line's microphone.
    Mic {
        on: bool,
    },
    /// `POST /v1/stop`: the input line's Stop: the call ends.
    Stop,
    /// The native shortcut registration result, sent by the authenticated page.
    Hotkey(serde_json::Map<String, serde_json::Value>),
}

/// The running server; dropping it stops it.
pub struct AvatarServer {
    shared: Arc<Shared>,
}

struct Shared {
    port: u16,
    token: String,
    model: Option<PathBuf>,
    emotes: Option<PathBuf>,
    character: Option<Pack>,
    requests: mpsc::Sender<AvatarRequest>,
    usage: crate::codex::usage::Usage,
    latest: Mutex<Frame>,
    frames: broadcast::Sender<Frame>,
    /// Picture requests to the open pages (`event: look`).
    looks: broadcast::Sender<u64>,
    next_look: AtomicU64,
    /// Picture requests waiting for a page's answer, by id.
    pending: Mutex<HashMap<u64, Pending>>,
    /// Gestures for the open pages to play (`event: gesture`), as JSON.
    gestures: broadcast::Sender<String>,
    next_gesture: AtomicU64,
    /// The gesture last played, and until when it plays.
    playing: Mutex<Option<(String, std::time::Instant)>>,
    /// The `generative-ui` surface the page draws.
    surfaces: Surfaces,
    stop: watch::Sender<bool>,
}

/// A picture request: the first JPEG answers it; it fails when every page
/// asked says it has no camera.
struct Pending {
    reply: oneshot::Sender<Option<Vec<u8>>>,
    /// Pages that have not answered yet.
    waiting: usize,
}

impl AvatarServer {
    /// Binds `127.0.0.1:port` (0 = any free port) and starts serving.
    ///
    /// `model` is the `.vrm` file served at `/v1/model.vrm` (none, or a
    /// missing file, is a 404: the page then shows its CSS eyes). `emotes` is
    /// a directory served at `/v1/emotes/<name>` (plain file names only); a
    /// gesture's name there serves its definition ([`crate::gestures`]).
    /// `character` is a checked character pack, whose files (its manifest
    /// and the assets it lists, nothing else) are served at
    /// `/v1/character/<path>`; with none that is a 404 and the page tries the
    /// model.
    pub async fn start(
        port: u16,
        model: Option<PathBuf>,
        emotes: Option<PathBuf>,
        character: Option<Pack>,
        requests: mpsc::Sender<AvatarRequest>,
    ) -> std::io::Result<AvatarServer> {
        let token = new_token()?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        let port = listener.local_addr()?.port();
        let (frames, _) = broadcast::channel(FRAME_BACKLOG);
        let (looks, _) = broadcast::channel(FRAME_BACKLOG);
        let (gestures, _) = broadcast::channel(FRAME_BACKLOG);
        let (stop, _) = watch::channel(false);
        let shared = Arc::new(Shared {
            port,
            token,
            model,
            emotes,
            character,
            requests,
            usage: crate::codex::usage::Usage::new(),
            latest: Mutex::new(Frame::default()),
            frames,
            looks,
            next_look: AtomicU64::new(0),
            pending: Mutex::new(HashMap::new()),
            gestures,
            next_gesture: AtomicU64::new(0),
            playing: Mutex::new(None),
            surfaces: Surfaces::new(),
            stop,
        });
        tokio::spawn(accept(listener, Arc::clone(&shared)));
        Ok(AvatarServer { shared })
    }

    #[must_use]
    pub(crate) fn usage(&self) -> crate::codex::usage::Usage {
        self.shared.usage.clone()
    }

    #[must_use]
    pub fn port(&self) -> u16 {
        self.shared.port
    }

    /// The random token every request must carry as `?t=`.
    #[must_use]
    pub fn token(&self) -> &str {
        &self.shared.token
    }

    /// The page's address, token included.
    #[must_use]
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/?t={}", self.shared.port, self.shared.token)
    }

    /// Makes `frame` the latest; every open event stream gets it, and new
    /// streams start with it.
    pub fn publish(&self, frame: Frame) {
        let mut latest = self.shared.latest();
        *latest = frame.clone();
        // No open streams is not an error.
        let _ = self.shared.frames.send(frame);
    }

    /// Stops accepting connections and ends the event streams.
    pub fn stop(&self) {
        self.shared.stop.send_replace(true);
    }

    /// The surface the page draws: the route's `generative-ui` messages and
    /// the brain's surface tools change it.
    #[must_use]
    pub fn surfaces(&self) -> Surfaces {
        self.shared.surfaces.clone()
    }

    /// A handle that asks the open pages for a camera picture.
    #[must_use]
    pub fn camera(&self) -> Camera {
        Camera { shared: Arc::clone(&self.shared) }
    }

    /// A handle that has the open pages play gestures.
    #[must_use]
    pub fn gestures(&self) -> Gestures {
        Gestures { shared: Arc::clone(&self.shared) }
    }
}

/// Has the avatar page play a gesture: the brain's `gesture` tool.
#[derive(Clone)]
pub struct Gestures {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Gestures {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Gestures")
    }
}

/// The gesture tool was given a name that is no gesture.
pub const UNKNOWN_GESTURE: &str = "UNKNOWN_GESTURE";

impl Gestures {
    /// Every gesture the page can play: the built-ins and the `emotes`
    /// folder's definitions.
    #[must_use]
    pub fn all(&self) -> Vec<crate::gestures::Gesture> {
        crate::gestures::all(self.shared.emotes.as_deref())
    }

    /// Tells the open pages to play gesture `name`. It returns once they
    /// are told, with the gesture; the page plays it for `duration_ms`.
    /// The same gesture already playing is not started again: the brain's
    /// `gesture` tool and the droid's words ([`crate::said`]) may both ask
    /// for the wave the droid is making.
    ///
    /// # Errors
    /// [`UNKNOWN_GESTURE`] (`INVALID_PARAMS`) for a name that is no
    /// gesture; [`NO_AVATAR_PAGE`] when no page is open to show it.
    pub fn show(&self, name: &str) -> Result<crate::gestures::Gesture, RpcError> {
        self.play(name, None)
    }

    /// The page plays one head shake for each counted refusal, even if one is already playing.
    pub(crate) fn show_refusal_shakes(&self, count: u64) -> Result<crate::gestures::Gesture, RpcError> {
        self.play(crate::gestures::SHAKE_HEAD, Some(count))
    }

    fn play(&self, name: &str, repeat: Option<u64>) -> Result<crate::gestures::Gesture, RpcError> {
        let shared = &self.shared;
        let Some(gesture) = crate::gestures::find(shared.emotes.as_deref(), name) else {
            let known: Vec<String> = self.all().into_iter().map(|g| g.name).collect();
            // Invalid params carry no `data.type` of their own; this one is
            // typed, as the printer plugin's are.
            return Err(typed(
                error_codes::INVALID_PARAMS,
                UNKNOWN_GESTURE,
                format!("there is no gesture {name:?}; the gestures are: {}", known.join(", ")),
            )
            .with_data("type", serde_json::json!("INVALID_PARAMS")));
        };
        let now = std::time::Instant::now();
        let mut playing = shared.playing.lock().unwrap_or_else(PoisonError::into_inner);
        if repeat.is_none() && playing.as_ref().is_some_and(|(name, until)| *name == gesture.name && now < *until) {
            return Ok(gesture);
        }
        let id = shared.next_gesture.fetch_add(1, Ordering::Relaxed) + 1;
        let mut event = serde_json::json!({"id": id, "name": gesture.name, "ms": gesture.duration_ms});
        if let Some(count) = repeat {
            event["repeat"] = count.into();
        }
        if shared.gestures.receiver_count() == 0 || shared.gestures.send(event.to_string()).is_err() {
            return Err(typed(error_codes::UNAVAILABLE, NO_AVATAR_PAGE, "no avatar page is open to show the gesture"));
        }
        *playing = Some((gesture.name.clone(), now + Duration::from_millis(gesture.duration_ms)));
        Ok(gesture)
    }
}

/// Asks the avatar page for what its camera sees now: the brain's `camera`
/// tool. The picture is held in memory only, for the one answer.
#[derive(Clone)]
pub struct Camera {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Camera {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Camera")
    }
}

/// No page is open to take the picture or show the gesture.
pub const NO_AVATAR_PAGE: &str = "NO_AVATAR_PAGE";
/// The page has no camera open: no voice call, the setting is off, or the
/// camera is blocked or missing.
pub const NO_CAMERA: &str = "NO_CAMERA";
/// The page did not answer in time.
pub const CAMERA_TIMEOUT: &str = "CAMERA_TIMEOUT";

/// The `camera` tool's error when there is no camera picture to be had.
#[must_use]
pub fn no_camera(why: &str) -> RpcError {
    typed(error_codes::UNAVAILABLE, NO_CAMERA, why)
}

impl Camera {
    /// The page's current camera picture, a JPEG of at most [`MAX_PICTURE`]
    /// bytes, within `within`.
    ///
    /// # Errors
    /// [`NO_AVATAR_PAGE`], [`NO_CAMERA`] or [`CAMERA_TIMEOUT`].
    pub async fn look(&self, within: Duration) -> Result<Vec<u8>, RpcError> {
        let shared = &self.shared;
        let id = shared.next_look.fetch_add(1, Ordering::Relaxed) + 1;
        let (reply, answer) = oneshot::channel();
        // Under the lock, so an answer cannot come before the request is known.
        {
            let mut pending = shared.pending();
            let pages = shared.looks.receiver_count();
            if pages == 0 || shared.looks.send(id).is_err() {
                return Err(typed(error_codes::UNAVAILABLE, NO_AVATAR_PAGE, "no avatar page is open to take the picture"));
            }
            pending.insert(id, Pending { reply, waiting: pages });
        }
        let answer = timeout(within, answer).await;
        shared.pending().remove(&id);
        match answer {
            Ok(Ok(Some(jpeg))) => Ok(jpeg),
            Ok(Ok(None) | Err(_)) => {
                Err(no_camera("the avatar page has no camera open (it opens one only during a voice call with the camera setting on)"))
            }
            Err(_) => Err(typed(error_codes::TIMEOUT, CAMERA_TIMEOUT, "the avatar page did not send the picture in time")),
        }
    }
}

impl Drop for AvatarServer {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Shared {
    fn latest(&self) -> MutexGuard<'_, Frame> {
        self.latest.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn pending(&self) -> MutexGuard<'_, HashMap<u64, Pending>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A page's answer to picture request `id`: a JPEG, or none. False when
    /// no such request waits (never asked, answered or given up).
    fn answer(&self, id: u64, picture: Option<Vec<u8>>) -> bool {
        let mut pending = self.pending();
        let Some(p) = pending.get_mut(&id) else { return false };
        if picture.is_none() {
            p.waiting = p.waiting.saturating_sub(1);
            if p.waiting > 0 {
                return true;
            }
        }
        if let Some(p) = pending.remove(&id) {
            let _ = p.reply.send(picture);
        }
        true
    }

    /// A receiver for frames after the latest, and the latest itself.
    fn subscribe(&self) -> (broadcast::Receiver<Frame>, Frame) {
        let latest = self.latest();
        (self.frames.subscribe(), latest.clone())
    }

    fn authorized(&self, head: &Head) -> bool {
        let token = http::query_param(&head.query, "t").unwrap_or("");
        let token_ok = http::constant_time_eq(token.as_bytes(), self.token.as_bytes());
        let host_ok = head.host.as_deref().is_some_and(|host| {
            let Some((name, port)) = host.rsplit_once(':') else { return false };
            port == self.port.to_string() && (name == "127.0.0.1" || name.eq_ignore_ascii_case("localhost"))
        });
        token_ok && host_ok
    }

    async fn stopped(&self) {
        let mut stop = self.stop.subscribe();
        // An error means the sender is gone, which also means stopped.
        let _ = stop.wait_for(|stopped| *stopped).await;
    }

    /// Hands a request to the worker; false when it is gone or not taking any.
    async fn forward(&self, request: AvatarRequest) -> bool {
        matches!(timeout(FORWARD_TIMEOUT, self.requests.send(request)).await, Ok(Ok(())))
    }
}

const HEX: &[u8; 16] = b"0123456789abcdef";

fn new_token() -> std::io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| std::io::Error::other(format!("no OS randomness: {e}")))?;
    Ok(bytes.iter().flat_map(|b| [char::from(HEX[usize::from(b >> 4)]), char::from(HEX[usize::from(b & 15)])]).collect())
}

async fn accept(listener: TcpListener, shared: Arc<Shared>) {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let conn = tokio::select! {
            () = shared.stopped() => break,
            conn = listener.accept() => conn,
        };
        match conn {
            Ok((stream, _)) => {
                // Over the limit: drop (close) the connection.
                let Ok(permit) = Arc::clone(&slots).try_acquire_owned() else { continue };
                let shared = Arc::clone(&shared);
                tokio::spawn(async move {
                    routes::serve(stream, &shared).await;
                    drop(permit);
                });
            }
            // E.g. out of file handles: back off rather than spin.
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
}
