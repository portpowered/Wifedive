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
//! Every request must carry the server's random token (`?t=`) and a `Host`
//! of `127.0.0.1:<port>` or `localhost:<port>` (against DNS rebinding);
//! anything else gets an empty 403.

mod http;
pub mod readings;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, broadcast, mpsc, oneshot, watch};
use tokio::time::{Instant, interval_at, timeout};

use http::{Head, ReadError};
use portos_jsonrpc::{RpcError, error_codes};

use crate::character::Pack;
use crate::machine::MachineError;
use crate::settings::typed;
use crate::surface::{Stale, Surfaces};

const PAGE: &[u8] = include_bytes!("../../assets/index.html");
const SCRIPT: &[u8] = include_bytes!("../../assets/avatar.js");
const CAPTIONS: &[u8] = include_bytes!("../../assets/captions.js");
const STYLE: &[u8] = include_bytes!("../../assets/avatar.css");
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
}

/// What the page asks of the worker.
#[derive(Debug)]
pub enum AvatarRequest {
    /// `POST /v1/wake`: a click on the character. Reply whether the droid
    /// takes it, or why not (the page gets a 409 with the reason).
    Wake { reply: oneshot::Sender<Result<(), String>> },
    /// `POST /v1/call`: the page's SDP offer. Reply with the SDP answer, or
    /// an error text (the page gets a 502 with it).
    Call { sdp: String, reply: oneshot::Sender<Result<String, String>> },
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
    /// `POST /v1/ended` with the body `hang-up`: the user pressed End call.
    /// The session ends, whatever it is doing, as `end-session` ends it.
    HangUp,
    /// `GET /v1/tray` (`action` none) and `POST /v1/tray`: the window
    /// menu's tray actions. Reply with what the menu can do now, or why the
    /// action did not happen.
    Tray { action: Option<crate::tray::TrayAction>, reply: oneshot::Sender<Result<crate::tray::TrayStatus, String>> },
    /// `POST /v1/surface/action`: a click on a surface's button, as the
    /// brain turn it makes ([`Surfaces::action`]). Reply whether the turn
    /// started.
    Action { text: String, reply: oneshot::Sender<Result<(), MachineError>> },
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
        if playing.as_ref().is_some_and(|(name, until)| *name == gesture.name && now < *until) {
            return Ok(gesture);
        }
        let id = shared.next_gesture.fetch_add(1, Ordering::Relaxed) + 1;
        let event = serde_json::json!({"id": id, "name": gesture.name, "ms": gesture.duration_ms}).to_string();
        if shared.gestures.receiver_count() == 0 || shared.gestures.send(event).is_err() {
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
                    serve(stream, &shared).await;
                    drop(permit);
                });
            }
            // E.g. out of file handles: back off rather than spin.
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
}

async fn serve(mut stream: TcpStream, shared: &Shared) {
    let _ = stream.set_nodelay(true);
    match http::read_head(&mut stream).await {
        Ok(head) => {
            if route(&mut stream, shared, head).await == Done::Respond {
                linger(&mut stream).await;
            }
        }
        Err(ReadError::Gone) => {}
        Err(ReadError::Bad) => {
            http::status(&mut stream, 400).await;
            linger(&mut stream).await;
        }
        Err(ReadError::TooLarge) => {
            http::status(&mut stream, 413).await;
            linger(&mut stream).await;
        }
    }
}

/// How a route left the connection.
#[derive(PartialEq, Eq)]
enum Done {
    /// A response was written; drain and close.
    Respond,
    /// A stream ended, or the client is gone: just close.
    Close,
}

/// The page's commands to the worker: `POST` only, each an [`AvatarRequest`].
const COMMANDS: &[&str] = &["/v1/wake", "/v1/speaking", "/v1/ended", "/v1/call", "/v1/call-text", "/v1/call-up"];

async fn route(stream: &mut TcpStream, shared: &Shared, mut head: Head) -> Done {
    if !shared.authorized(&head) {
        // The browser's own favicon probe carries no token: a quiet 404 rather
        // than a 403. The page links the icon with its token.
        let status = if head.path == "/favicon.ico" { 404 } else { 403 };
        http::status(stream, status).await;
        return Done::Respond;
    }
    let get = matches!(head.method.as_str(), "GET" | "HEAD");
    let head_only = head.method == "HEAD";
    let post = head.method == "POST";
    let asset = match head.path.as_str() {
        "/" | "/index.html" => Some((PAGE, HTML)),
        "/avatar.js" => Some((SCRIPT, JAVASCRIPT)),
        "/captions.js" => Some((CAPTIONS, JAVASCRIPT)),
        "/avatar.css" => Some((STYLE, CSS)),
        "/subtitles.css" => Some((SUBTITLES, CSS)),
        "/vrm.js" => Some((VRM_RUNTIME, JAVASCRIPT)),
        "/outline.js" => Some((OUTLINE, JAVASCRIPT)),
        "/characters.js" => Some((CHARACTERS, JAVASCRIPT)),
        "/a2ui.js" => Some((A2UI_SCRIPT, JAVASCRIPT)),
        "/a2ui.css" => Some((A2UI_STYLE, CSS)),
        "/tokens.css" => Some((TOKENS, CSS)),
        "/type.css" => Some((TYPE_SCALE, CSS)),
        "/error-card.css" => Some((ERROR_CARD, CSS)),
        "/errors.js" => Some((ERRORS, JAVASCRIPT)),
        "/manrope.woff2" => Some((FONT, WOFF2)),
        "/favicon.ico" => Some((ICON, ICO)),
        _ => None,
    };
    if let Some((body, kind)) = asset {
        if get {
            http::respond(stream, 200, Some(kind), body, head_only).await;
        } else {
            http::status(stream, 405).await;
        }
        return Done::Respond;
    }
    let path = head.path.clone();
    match path.as_str() {
        "/v1/model.vrm" | "/v1/events" | "/v1/surface/events" if !get => http::status(stream, 405).await,
        "/v1/model.vrm" => match &shared.model {
            Some(model) => send_file(stream, model, GLTF_BINARY, head_only).await,
            None => http::status(stream, 404).await,
        },
        "/v1/events" => return events(stream, shared, head_only).await,
        "/v1/surface/events" => return surface_events(stream, shared, head_only).await,
        "/v1/surface/action" | "/v1/surface/hide" if !post => http::status(stream, 405).await,
        "/v1/surface/action" | "/v1/surface/hide" => return surface_post(stream, shared, &mut head).await,
        "/v1/readings" if !post => http::status(stream, 405).await,
        "/v1/readings" => return readings_post(stream, &mut head).await,
        "/v1/tray" if !get && !post => http::status(stream, 405).await,
        "/v1/tray" => return tray(stream, shared, &mut head, post).await,
        _ if COMMANDS.contains(&path.as_str()) && !post => http::status(stream, 405).await,
        _ if COMMANDS.contains(&path.as_str()) => return command(stream, shared, &mut head).await,
        _ => {
            if let Some(look) = path.strip_prefix("/v1/look/") {
                if !post {
                    http::status(stream, 405).await;
                    return Done::Respond;
                }
                return picture(stream, shared, look, &mut head).await;
            }
            if let Some(file) = path.strip_prefix("/v1/character/") {
                if get {
                    character_file(stream, shared, file, head_only).await;
                } else {
                    http::status(stream, 405).await;
                }
                return Done::Respond;
            }
            match path.strip_prefix("/v1/emotes/") {
                Some(name) if get => emote(stream, shared, name, head_only).await,
                Some(_) => http::status(stream, 405).await,
                None => http::status(stream, 404).await,
            }
        }
    }
    Done::Respond
}

/// Serves `/v1/emotes/<name>`: a gesture's definition (what the page's VRM
/// runtime asks for: a bare name), else a plain file name inside the emotes
/// directory.
async fn emote(stream: &mut TcpStream, shared: &Shared, raw: &str, head_only: bool) {
    if let Some(gesture) = http::percent_decode(raw).and_then(|name| crate::gestures::find(shared.emotes.as_deref(), &name)) {
        http::respond(stream, 200, Some(JSON), gesture.definition.as_bytes(), head_only).await;
        return;
    }
    let (Some(dir), Some(name)) = (&shared.emotes, emote_name(raw)) else {
        http::status(stream, 404).await;
        return;
    };
    let kind = match Path::new(&name).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("vrma" | "glb") => GLTF_BINARY,
        Some("json") => JSON,
        _ => "application/octet-stream",
    };
    send_file(stream, &dir.join(name), kind, head_only).await;
}

/// Serves `/v1/character/<path>`: the pack's manifest or one of the assets
/// it lists; anything else is a 404.
async fn character_file(stream: &mut TcpStream, shared: &Shared, raw: &str, head_only: bool) {
    let Some(pack) = &shared.character else {
        http::status(stream, 404).await;
        return;
    };
    let Some(file) =
        http::percent_decode(raw).filter(|f| (f == crate::character::MANIFEST || crate::character::plain_path(f)) && pack.has(f))
    else {
        http::status(stream, 404).await;
        return;
    };
    let kind = match Path::new(&file).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("js") => JAVASCRIPT,
        Some("json") => JSON,
        Some("png") => PNG,
        Some("webp") => "image/webp",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("css") => CSS,
        Some("glb" | "vrm" | "vrma") => GLTF_BINARY,
        _ => "application/octet-stream",
    };
    send_file(stream, &pack.dir.join(&file), kind, head_only).await;
}

/// The decoded emote name, when it is a plain file name: letters, digits,
/// `-`, `_`, `.` and spaces, not starting with a dot, no `..`.
fn emote_name(raw: &str) -> Option<String> {
    let name = http::percent_decode(raw)?;
    let plain = !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && !name.contains("..")
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ' '));
    plain.then_some(name)
}

/// Sends a file from disk; a missing file (or a directory) is a 404.
async fn send_file(stream: &mut TcpStream, path: &Path, kind: &str, head_only: bool) {
    let opened = async {
        let file = tokio::fs::File::open(path).await?;
        let meta = file.metadata().await?;
        Ok::<_, std::io::Error>((file, meta))
    };
    let (file, meta) = match opened.await {
        Ok((file, meta)) if meta.is_file() => (file, meta),
        _ => {
            http::status(stream, 404).await;
            return;
        }
    };
    let len = meta.len();
    let send = async {
        stream.write_all(&http::head_bytes(200, Some(kind), len)).await?;
        if !head_only {
            tokio::io::copy(&mut file.take(len), stream).await?;
        }
        stream.flush().await
    };
    let _ = timeout(FILE_TIMEOUT, send).await;
}

/// `GET /v1/events`: the latest frame, then every published frame, as SSE.
async fn events(stream: &mut TcpStream, shared: &Shared, head_only: bool) -> Done {
    let sse = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n";
    if head_only {
        let _ = timeout(http::WRITE_TIMEOUT, stream.write_all(sse.as_bytes())).await;
        return Done::Respond;
    }
    let (mut frames, first) = shared.subscribe();
    let mut looks = shared.looks.subscribe();
    let mut gestures = shared.gestures.subscribe();
    let mut out = sse.as_bytes().to_vec();
    out.extend_from_slice(&data(&first));
    let mut keepalive = interval_at(Instant::now() + KEEPALIVE, KEEPALIVE);
    let (mut reader, mut writer) = stream.split();
    let mut sink = [0u8; 512];
    loop {
        if !out.is_empty() {
            let write = async {
                writer.write_all(&out).await?;
                writer.flush().await
            };
            if !matches!(timeout(http::WRITE_TIMEOUT, write).await, Ok(Ok(()))) {
                break;
            }
        }
        out = tokio::select! {
            () = shared.stopped() => break,
            read = reader.read(&mut sink) => match read {
                // The client closed (or sent junk we ignore).
                Ok(0) | Err(_) => break,
                Ok(_) => Vec::new(),
            },
            _ = keepalive.tick() => b": ka\n\n".to_vec(),
            frame = frames.recv() => match frame {
                Ok(frame) => data(&frame),
                // Fell behind: skip to the latest rather than replay old states.
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let (fresh, latest) = shared.subscribe();
                    frames = fresh;
                    data(&latest)
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
            look = looks.recv() => match look {
                Ok(id) => format!("event: look\ndata: {{\"id\":{id}}}\n\n").into_bytes(),
                // A missed request times out on the worker's side.
                Err(broadcast::error::RecvError::Lagged(_)) => Vec::new(),
                Err(broadcast::error::RecvError::Closed) => break,
            },
            gesture = gestures.recv() => match gesture {
                Ok(json) => format!("event: gesture
data: {json}

").into_bytes(),
                // Old gestures are not worth replaying.
                Err(broadcast::error::RecvError::Lagged(_)) => Vec::new(),
                Err(broadcast::error::RecvError::Closed) => break,
            },
        };
    }
    Done::Close
}

/// `POST /v1/look/<id>` with a JPEG body: the page's picture for request
/// `id`. `POST /v1/look/<id>/none`: the page has no camera open. 204 when
/// a waiting request took it; 404 when no request with that id waits (only
/// the worker issues ids); 400 for a body that is not a JPEG; 413 over
/// [`MAX_PICTURE`]. The picture is never written anywhere.
async fn picture(stream: &mut TcpStream, shared: &Shared, look: &str, head: &mut Head) -> Done {
    let (id, none) = match look.strip_suffix("/none") {
        Some(id) => (id, true),
        None => (look, false),
    };
    let Ok(id) = id.parse::<u64>() else {
        http::status(stream, 404).await;
        return Done::Respond;
    };
    if head.content_length > MAX_PICTURE {
        http::status(stream, 413).await;
        return Done::Respond;
    }
    let body = match http::read_body(stream, head).await {
        Ok(body) => body,
        Err(ReadError::Gone) => return Done::Close,
        Err(ReadError::Bad) => {
            http::status(stream, 400).await;
            return Done::Respond;
        }
        Err(ReadError::TooLarge) => {
            http::status(stream, 413).await;
            return Done::Respond;
        }
    };
    let picture = if none {
        None
    } else if body.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(body)
    } else {
        http::status(stream, 400).await;
        return Done::Respond;
    };
    let status = if shared.answer(id, picture) { 204 } else { 404 };
    http::status(stream, status).await;
    Done::Respond
}

/// `GET /v1/surface/events`: the surface (or `null`) now, then after every
/// change, as SSE. A page that falls behind gets the latest only.
async fn surface_events(stream: &mut TcpStream, shared: &Shared, head_only: bool) -> Done {
    let sse = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n";
    if head_only {
        let _ = timeout(http::WRITE_TIMEOUT, stream.write_all(sse.as_bytes())).await;
        return Done::Respond;
    }
    let mut surfaces = shared.surfaces.watch();
    let mut out = sse.as_bytes().to_vec();
    // Serialized JSON has no raw newlines: one `data:` line per surface.
    out.extend_from_slice(format!("data: {}\n\n", *surfaces.borrow_and_update()).as_bytes());
    let mut keepalive = interval_at(Instant::now() + KEEPALIVE, KEEPALIVE);
    let (mut reader, mut writer) = stream.split();
    let mut sink = [0u8; 512];
    loop {
        if !out.is_empty() {
            let write = async {
                writer.write_all(&out).await?;
                writer.flush().await
            };
            if !matches!(timeout(http::WRITE_TIMEOUT, write).await, Ok(Ok(()))) {
                break;
            }
        }
        out = tokio::select! {
            () = shared.stopped() => break,
            read = reader.read(&mut sink) => match read {
                Ok(0) | Err(_) => break,
                Ok(_) => Vec::new(),
            },
            _ = keepalive.tick() => b": ka\n\n".to_vec(),
            changed = surfaces.changed() => match changed {
                Ok(()) => format!("data: {}\n\n", *surfaces.borrow_and_update()).into_bytes(),
                Err(_) => break,
            },
        };
    }
    Done::Close
}

/// `POST /v1/surface/action` and `/v1/surface/hide`, with a JSON body
/// `{"surfaceId", "componentId"}` (hide: `surfaceId` only). The page names
/// the surface and the button; what the click does is read from the surface
/// the droid holds. 204 when taken; 409 when the page is behind the droid
/// (another surface, no such button) or, for a click, the droid is busy
/// with a turn; 503 when it is not ready or not running.
async fn surface_post(stream: &mut TcpStream, shared: &Shared, head: &mut Head) -> Done {
    let body = match http::read_body(stream, head).await {
        Ok(body) => body,
        Err(ReadError::Gone) => return Done::Close,
        Err(ReadError::Bad) => {
            http::status(stream, 400).await;
            return Done::Respond;
        }
        Err(ReadError::TooLarge) => {
            http::status(stream, 413).await;
            return Done::Respond;
        }
    };
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    let field = |key: &str| body.get(key).and_then(serde_json::Value::as_str);
    let stale = |why: Stale| match why {
        Stale::Surface => &b"the droid no longer holds this surface"[..],
        Stale::Button => &b"the surface has no such button"[..],
    };
    let (Some(surface), hide) = (field("surfaceId"), head.path == "/v1/surface/hide") else {
        http::status(stream, 400).await;
        return Done::Respond;
    };
    if hide {
        match shared.surfaces.hide(surface) {
            Ok(()) => http::status(stream, 204).await,
            Err(why) => http::respond(stream, 409, Some(TEXT), stale(why), false).await,
        }
        return Done::Respond;
    }
    let Some(component) = field("componentId") else {
        http::status(stream, 400).await;
        return Done::Respond;
    };
    let text = match shared.surfaces.action(surface, component) {
        Ok(text) => text,
        Err(why) => {
            http::respond(stream, 409, Some(TEXT), stale(why), false).await;
            return Done::Respond;
        }
    };
    let (reply, started) = oneshot::channel();
    if !shared.forward(AvatarRequest::Action { text, reply }).await {
        http::respond(stream, 503, Some(TEXT), b"the agent is not running", false).await;
        return Done::Respond;
    }
    match timeout(FORWARD_TIMEOUT, started).await {
        Ok(Ok(Ok(()))) => http::status(stream, 204).await,
        Ok(Ok(Err(MachineError::Busy))) => {
            http::respond(stream, 409, Some(TEXT), b"the droid is still working on the last request", false).await;
        }
        Ok(Ok(Err(_))) => http::respond(stream, 503, Some(TEXT), b"the droid is not set up yet", false).await,
        Ok(Err(_)) | Err(_) => http::respond(stream, 503, Some(TEXT), b"the agent did not answer", false).await,
    }
    Done::Respond
}

/// One SSE event carrying `frame` as JSON.
fn data(frame: &Frame) -> Vec<u8> {
    match serde_json::to_string(frame) {
        Ok(json) => format!("data: {json}\n\n").into_bytes(),
        Err(_) => Vec::new(),
    }
}

/// The POST routes: read the body, hand the request to the worker.
async fn command(stream: &mut TcpStream, shared: &Shared, head: &mut Head) -> Done {
    let body = match http::read_body(stream, head).await {
        Ok(body) => body,
        Err(ReadError::Gone) => return Done::Close,
        Err(ReadError::Bad) => {
            http::status(stream, 400).await;
            return Done::Respond;
        }
        Err(ReadError::TooLarge) => {
            http::status(stream, 413).await;
            return Done::Respond;
        }
    };
    let request = match head.path.as_str() {
        "/v1/wake" => {
            wake(stream, shared).await;
            return Done::Respond;
        }
        "/v1/ended" => match body.trim_ascii() {
            b"" => AvatarRequest::Ended,
            b"hang-up" => AvatarRequest::HangUp,
            _ => {
                http::status(stream, 400).await;
                return Done::Respond;
            }
        },
        "/v1/call-text" => {
            let Some(id) = std::str::from_utf8(body.trim_ascii()).ok().and_then(|id| id.parse().ok()) else {
                http::status(stream, 400).await;
                return Done::Respond;
            };
            AvatarRequest::CallTextSent(id)
        }
        "/v1/call-up" => AvatarRequest::CallUp,
        "/v1/speaking" => match body.trim_ascii() {
            b"1" => AvatarRequest::Speaking(true),
            b"0" => AvatarRequest::Speaking(false),
            _ => {
                http::status(stream, 400).await;
                return Done::Respond;
            }
        },
        _ => {
            call(stream, shared, body).await;
            return Done::Respond;
        }
    };
    let status = if shared.forward(request).await { 204 } else { 503 };
    http::status(stream, status).await;
    Done::Respond
}

/// `POST /v1/readings` with a subtitle line as UTF-8 text: 200 with its
/// [`readings::Line`] as JSON; 400 for text that is not UTF-8, 413 for more
/// than [`readings::MAX_TEXT`] bytes.
async fn readings_post(stream: &mut TcpStream, head: &mut Head) -> Done {
    if head.content_length > readings::MAX_TEXT {
        http::status(stream, 413).await;
        return Done::Respond;
    }
    let body = match http::read_body(stream, head).await {
        Ok(body) => body,
        Err(ReadError::Gone) => return Done::Close,
        Err(ReadError::Bad) => {
            http::status(stream, 400).await;
            return Done::Respond;
        }
        Err(ReadError::TooLarge) => {
            http::status(stream, 413).await;
            return Done::Respond;
        }
    };
    let Ok(text) = std::str::from_utf8(&body) else {
        http::status(stream, 400).await;
        return Done::Respond;
    };
    match serde_json::to_vec(&readings::line(text)) {
        Ok(json) => http::respond(stream, 200, Some(JSON), &json, false).await,
        Err(_) => http::status(stream, 500).await,
    }
    Done::Respond
}

/// How long the page waits for the tray (two `portos-tray` runs, or three).
const TRAY_TIMEOUT: Duration = Duration::from_secs(35);

/// `GET /v1/tray`: 200 with the [`crate::tray::TrayStatus`] JSON. `POST
/// /v1/tray` with `choose-agent`, `settings`, `setup` or
/// `start-at-sign-in on|off`: 200
/// with the status after it, 409 with the reason when it did not happen
/// (no tray, none running), 400 for another body, 503 when the worker is
/// gone or the tray does not answer.
async fn tray(stream: &mut TcpStream, shared: &Shared, head: &mut Head, post: bool) -> Done {
    let action = if post {
        let body = match http::read_body(stream, head).await {
            Ok(body) => body,
            Err(ReadError::Gone) => return Done::Close,
            Err(ReadError::Bad | ReadError::TooLarge) => {
                http::status(stream, 400).await;
                return Done::Respond;
            }
        };
        let Some(action) = std::str::from_utf8(&body).ok().and_then(crate::tray::TrayAction::parse) else {
            http::respond(stream, 400, Some(TEXT), b"unknown tray action", false).await;
            return Done::Respond;
        };
        Some(action)
    } else {
        None
    };
    let (reply, taken) = oneshot::channel();
    if !shared.forward(AvatarRequest::Tray { action, reply }).await {
        http::respond(stream, 503, Some(TEXT), b"the agent is not running", false).await;
        return Done::Respond;
    }
    match timeout(TRAY_TIMEOUT, taken).await {
        Ok(Ok(Ok(status))) => {
            let body = serde_json::to_vec(&status).unwrap_or_default();
            http::respond(stream, 200, Some(JSON), &body, false).await;
        }
        Ok(Ok(Err(reason))) => http::respond(stream, 409, Some(TEXT), reason.as_bytes(), false).await,
        _ => http::respond(stream, 503, Some(TEXT), b"the tray is not answering", false).await,
    }
    Done::Respond
}

/// `POST /v1/wake`: 204 when the droid takes the click, 409 with the
/// reason when it cannot (Codex not ready, setting up), 503 when the worker
/// is gone. While Codex starts, the answer waits for it, 8 s at most.
async fn wake(stream: &mut TcpStream, shared: &Shared) {
    let (reply, taken) = oneshot::channel();
    if !shared.forward(AvatarRequest::Wake { reply }).await {
        http::respond(stream, 503, Some(TEXT), b"the agent is not running", false).await;
        return;
    }
    match timeout(WAKE_TIMEOUT, taken).await {
        Ok(Ok(Ok(()))) => http::status(stream, 204).await,
        Ok(Ok(Err(reason))) => http::respond(stream, 409, Some(TEXT), reason.as_bytes(), false).await,
        _ => http::respond(stream, 503, Some(TEXT), b"the agent is not answering", false).await,
    }
}

/// `POST /v1/call`: relays the SDP offer and answers with the worker's SDP.
async fn call(stream: &mut TcpStream, shared: &Shared, body: Vec<u8>) {
    let Ok(sdp) = String::from_utf8(body) else {
        http::status(stream, 400).await;
        return;
    };
    if sdp.trim().is_empty() {
        http::status(stream, 400).await;
        return;
    }
    let (reply, answer) = oneshot::channel();
    if !shared.forward(AvatarRequest::Call { sdp, reply }).await {
        http::respond(stream, 503, Some(TEXT), b"the agent is not running", false).await;
        return;
    }
    let answer = tokio::select! {
        () = shared.stopped() => Err("the avatar server stopped".to_owned()),
        answer = timeout(call_timeout(), answer) => match answer {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => Err("the agent dropped the call".to_owned()),
            Err(_) => Err("the agent did not answer the call in time".to_owned()),
        },
    };
    match answer {
        Ok(sdp) => http::respond(stream, 200, Some("application/sdp"), sdp.as_bytes(), false).await,
        Err(error) => http::respond(stream, 502, Some(TEXT), error.as_bytes(), false).await,
    }
}

/// Closes our side, then drains what the client still sends (a body we did
/// not read) for a moment, so the close does not reset the connection
/// before the client has read the response.
async fn linger(stream: &mut TcpStream) {
    if stream.shutdown().await.is_err() {
        return;
    }
    let drain = async {
        let mut sink = [0u8; 8192];
        let mut left = 4 * http::MAX_BODY;
        while left > 0 {
            match stream.read(&mut sink).await {
                Ok(0) | Err(_) => break,
                Ok(n) => left = left.saturating_sub(n),
            }
        }
    };
    let _ = timeout(LINGER, drain).await;
}
