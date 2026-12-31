//! The owner's Roborock through Port OS Cloud: [`PortOsRobot`] (remote-control moves),
//! [`PortOsCamera`] (the camera session over `rtc-session`), [`PortOsSpeaker`] (sounds over the
//! session, `media-player/play-audio` when the session has no audio) and [`PortOsRig`], which
//! starts and stops them in the right order, or (a stationary run) opens the camera only.
//!
//! Everything goes through a [`Messenger`]: one capability message to the robot's endpoint and its
//! reply. [`EndpointMessenger`] is the real one, over this computer's Port OS link; tests use a
//! fake. The message bodies follow the Port OS capability interfaces (`remote-control`,
//! `rtc-session`, `media-player`) as the backend's `port` CLI sends them.
//!
//! Nothing here logs a token, a PIN, SDP or an endpoint ID.

use std::cell::Cell;
use std::fmt::{self, Write as _};
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use base64::Engine as _;
use portos_cloud::controller::{BlockingController, ControllerError, HoldCancel, HoldEnd, Sent};
use serde_json::{Value, json};
use skydive_rtc::PacketPath;
use skydive_sim::{Bounds, Pose};

use crate::SAMPLE_RATE;
use crate::gate::MicGate;
use crate::pantilt::PanTiltCamera;
use crate::robot::{
    BatchLimits, Camera, CameraFrame, Line, MoveCmd, Moved, Parts, Robot, RobotError, SOUND_FRAME, SilentSpeaker, Speaker, StationaryRobot,
};
use crate::rtc::RtcCamera;

/// How long `start-session` may take (it drives a docked robot off its dock).
const SESSION_TIMEOUT: Duration = Duration::from_secs(45);
/// How early a held move's successor is sent, so a hold drives without a stop between moves.
const HOLD_LEAD: Duration = Duration::from_millis(150);
/// How long a move may take beyond its own duration (re-entering remote control after 30 s idle
/// adds a few seconds, plus the trip through Port OS Cloud).
const MOVE_MARGIN: Duration = Duration::from_secs(15);
/// How long the robot may take to accept a move (or a batch): it answers on accept.
const ACCEPT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long `stop-session` may take.
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the robot may take to answer a camera offer.
const CAMERA_TIMEOUT: Duration = Duration::from_secs(30);
/// How long `disconnect-session` may take.
const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long `play-audio` may take.
const PLAY_TIMEOUT: Duration = Duration::from_secs(15);
/// How long remote control goes without a move before it gets a zero move: the Roborock drops
/// remote control about 30 s after its last move (entering it again takes Port OS 8–14 s), and
/// Port OS skips a status read for a move within 20 s of the last. Port OS's own pad sends one
/// every 15 s too. A `stop-session` does not count.
pub const KEEP_ALIVE: Duration = Duration::from_secs(15);
/// The camera session's lease, in seconds, when the caller names none.
pub const DEFAULT_SESSION_SECS: u32 = 3600;

/// How long a dropped hold is retried before the camera is given up: Port OS detaches a shared
/// subscriber 30 s after its last hold closed.
const HOLD_RETRY_FOR: Duration = Duration::from_secs(25);
/// How long after a failed hold the next one is opened.
const HOLD_RETRY_EVERY: Duration = Duration::from_secs(1);

/// One capability message to the robot and its reply.
pub trait Messenger: Send + Sync {
    /// Sends `interface/message` with `body` and waits up to `timeout` for the reply message
    /// (`{header, body}`), or `null` when the robot acknowledged without one.
    fn send(&self, interface: &str, message: &str, body: Value, timeout: Duration) -> Result<Value, ControllerError>;

    /// [`send`](Self::send), and the ID of the message request that carried it, for a message
    /// whose effect lasts only while that request is held (a shared camera session).
    fn send_request(&self, interface: &str, message: &str, body: Value, timeout: Duration) -> Result<Sent, ControllerError>;

    /// Holds message request `request_id` open until Port OS ends it or `cancel` closes it.
    fn hold(&self, request_id: &str, cancel: &HoldCancel) -> Result<HoldEnd, ControllerError>;
}

/// Keeps a message request held on its own thread (`skydive-hold`) until Port OS ends it or this
/// is dropped. A hold that fails is opened again every second for up to 25 s, so a lost connection
/// does not lose a shared camera.
pub struct Held {
    cancel: HoldCancel,
    thread: Option<JoinHandle<()>>,
    revoked: Arc<AtomicBool>,
}

impl Held {
    /// Starts holding `request_id` through `messenger`.
    ///
    /// # Errors
    /// The thread cannot start.
    pub fn start(messenger: Arc<dyn Messenger>, request_id: String) -> Result<Held, RobotError> {
        let cancel = HoldCancel::new();
        let stop = cancel.clone();
        let revoked = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&revoked);
        let thread = std::thread::Builder::new()
            .name("skydive-hold".into())
            .spawn(move || {
                if hold_loop(messenger.as_ref(), &request_id, &stop).is_some() {
                    signal.store(true, Ordering::Release);
                }
            })
            .map_err(|e| RobotError::Unavailable(format!("hold thread: {e}")))?;
        Ok(Held { cancel, thread: Some(thread), revoked })
    }

    /// Whether the hold has ended: nothing keeps the session open any more.
    #[must_use]
    pub fn ended(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// [`Held`]'s thread. A first 404 can also mean that a generic RTC
/// provider has no subscriber hold. It must honor the signed media limit.
/// Once a hold failed, a 404 on reacquisition ends access.
fn hold_loop(messenger: &dyn Messenger, request_id: &str, cancel: &HoldCancel) -> Option<HoldEnd> {
    let mut failing_since: Option<Instant> = None;
    loop {
        match messenger.hold(request_id, cancel) {
            Ok(HoldEnd::Gone) if failing_since.is_none() => return None,
            Ok(end) => {
                match &end {
                    HoldEnd::Released(reason) => tracing::warn!(reason, "Port OS ended the shared camera session"),
                    HoldEnd::Gone => tracing::warn!("the shared camera session is gone"),
                    HoldEnd::Cancelled => {}
                }
                return Some(end);
            }
            Err(e) if is_sign_in_error(&e) || matches!(e, ControllerError::Refused { .. }) => {
                tracing::warn!(error = %e, "the shared camera session cannot be held");
                return Some(HoldEnd::Gone);
            }
            Err(e) => {
                let since = *failing_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= HOLD_RETRY_FOR {
                    tracing::warn!(error = %e, "the shared camera session could not be held again");
                    return Some(HoldEnd::Gone);
                }
                tracing::debug!(error = %e, "holding the shared camera session again");
                if wait_cancelled(cancel, HOLD_RETRY_EVERY) {
                    return Some(HoldEnd::Cancelled);
                }
            }
        }
    }
}

/// Waits up to `d`; true as soon as `cancel` is cancelled.
fn wait_cancelled(cancel: &HoldCancel, d: Duration) -> bool {
    let until = Instant::now() + d;
    while Instant::now() < until {
        if cancel.is_cancelled() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20).min(until.saturating_duration_since(Instant::now())));
    }
    cancel.is_cancelled()
}

/// What a Port OS ID names: an endpoint (`me/ep/...`) or one of its routes (`me/r/...`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdKind {
    Endpoint,
    Route,
}

/// The full Port OS ID (`port1/principals/<owner>/endpoints/<uuid>`) for an ID as people copy it:
/// a full ID is kept; a short one (`me/ep/<base64url>` or `me/r/<base64url>`, as Port OS shows
/// them) or a bare UUID is the linked principal's.
///
/// # Errors
///
/// When the ID has none of those shapes, or is short and the link names no principal.
pub fn full_id(id: &str, kind: IdKind, principal: Option<&str>) -> Result<String, String> {
    let id = id.trim();
    if id.starts_with("port1/") {
        return Ok(id.to_owned());
    }
    let (short, collection) = match kind {
        IdKind::Endpoint => ("me/ep/", "endpoints"),
        IdKind::Route => ("me/r/", "routes"),
    };
    let uuid = if let Some(b64) = id.strip_prefix(short) {
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(b64.trim_end_matches('=')).ok();
        bytes.and_then(|b| <[u8; 16]>::try_from(b).ok()).map(|b| uuid_text(&b))
    } else {
        is_uuid(id).then(|| id.to_ascii_lowercase())
    };
    let uuid = uuid.ok_or_else(|| format!("`{id}` is not a Port OS {collection} ID (port1/..., {short}... or a UUID)"))?;
    let principal = principal.ok_or("this computer's Port OS link names no principal; run `portos cloud link`, or give the full ID")?;
    Ok(format!("{principal}/{collection}/{uuid}"))
}

fn uuid_text(b: &[u8; 16]) -> String {
    let mut s = String::with_capacity(36);
    for (i, byte) in b.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            s.push('-');
        }
        let _ = write!(s, "{byte:02x}");
    }
    s
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36 && s.char_indices().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() })
}

/// The robot's Port OS endpoint (and optionally one of its routes) over this computer's link.
///
/// It remembers the first sign-in failure (no link, an expired injected token, a revoked link):
/// [`signed_out`](Self::signed_out), and [`on_signed_out`](Self::on_signed_out) is told once, so a
/// run can end instead of sending into a sign-in that is gone.
pub struct EndpointMessenger {
    controller: BlockingController,
    endpoint: String,
    route: Option<String>,
    signed_out: Mutex<Option<ControllerError>>,
    on_signed_out: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

/// A failure that no retry fixes: there is no Port OS sign-in, the injected token expired, or the
/// link was revoked.
#[must_use]
pub fn is_sign_in_error(e: &ControllerError) -> bool {
    matches!(e, ControllerError::NotLinked | ControllerError::TokenExpired | ControllerError::Unauthorized)
}

impl EndpointMessenger {
    #[must_use]
    pub fn new(controller: BlockingController, endpoint: impl Into<String>, route: Option<String>) -> EndpointMessenger {
        EndpointMessenger { controller, endpoint: endpoint.into(), route, signed_out: Mutex::new(None), on_signed_out: Mutex::new(None) }
    }

    /// Calls `f` once, the first time a message or read fails for want of a sign-in.
    pub fn on_signed_out(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.on_signed_out.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(f));
    }

    /// The first sign-in failure, if there was one.
    #[must_use]
    pub fn signed_out(&self) -> Option<ControllerError> {
        self.signed_out.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Takes `e`, a sign-in failure seen outside a message (the token watch: an injected token
    /// about to expire), as if a message had failed with it: [`signed_out`](Self::signed_out)
    /// keeps the first one, and [`on_signed_out`](Self::on_signed_out) is told once. Messages
    /// still go out after it, so the run can halt the robot with the token it has left.
    pub fn mark_signed_out(&self, e: ControllerError) {
        let _ = self.watch::<()>(Err(e));
    }

    fn watch<T>(&self, result: Result<T, ControllerError>) -> Result<T, ControllerError> {
        if let Err(e) = &result
            && is_sign_in_error(e)
        {
            let first = {
                let mut seen = self.signed_out.lock().unwrap_or_else(PoisonError::into_inner);
                let first = seen.is_none();
                seen.get_or_insert_with(|| e.clone());
                first
            };
            if first && let Some(f) = self.on_signed_out.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
                f();
            }
        }
        result
    }

    /// Only enable continuous control when this endpoint also offers Stop.
    pub fn camera_controls(&self) -> Result<[[bool; 4]; 2], ControllerError> {
        let endpoint = self.watch(self.controller.endpoint(&self.endpoint))?;
        let camera = endpoint["interfaces"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|i| i["name"].as_str().is_some_and(|s| s.rsplit('/').next() == Some("camera")));
        let has = |cmd: &str| {
            camera.is_some_and(|i| {
                ["messages", "commands"].iter().any(|key| i[key].as_array().is_some_and(|a| a.iter().any(|v| v == cmd || v["name"] == cmd)))
            })
        };
        let allowed = |key: &str, enabled: bool| {
            ["UP", "DOWN", "LEFT", "RIGHT"].map(|dir| {
                enabled && camera.is_some_and(|i| i["configuration"][key].as_array().is_none_or(|dirs| dirs.iter().any(|d| d == dir)))
            })
        };
        Ok([
            allowed("supportedPtzStepDirections", has("step-ptz")),
            allowed("supportedPtzMoveDirections", has("move-ptz") && has("stop-ptz")),
        ])
    }

    /// The robot's remote-control configuration as Port OS describes it (a read; nothing is sent to
    /// the robot): `Ok(None)` when the endpoint has no remote control.
    ///
    /// # Errors
    /// The endpoint could not be read (a sign-in failure among them).
    pub fn read_remote_control(&self) -> Result<Option<RemoteControl>, ControllerError> {
        let endpoint = self.watch(self.controller.endpoint(&self.endpoint))?;
        Ok(remote_control_from_endpoint(&endpoint, self.route.as_deref()))
    }

    /// The robot's remote-control bounds as Port OS describes them (a read; nothing is sent to the
    /// robot). `None` when the endpoint cannot be read or has no remote-control configuration.
    #[must_use]
    pub fn bounds(&self) -> Option<Bounds> {
        self.remote_control().map(|rc| rc.bounds)
    }

    /// The robot's remote-control bounds and whether it offers `move-batch` (a read; nothing is
    /// sent to the robot). `None` when the endpoint cannot be read or has no remote control.
    #[must_use]
    pub fn remote_control(&self) -> Option<RemoteControl> {
        match self.read_remote_control() {
            Ok(rc) => rc,
            Err(e) => {
                tracing::warn!(error = %e, "cannot read the robot's endpoint for its bounds");
                None
            }
        }
    }
}

impl fmt::Debug for EndpointMessenger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EndpointMessenger").finish_non_exhaustive()
    }
}

impl Messenger for EndpointMessenger {
    fn send(&self, interface: &str, message: &str, body: Value, timeout: Duration) -> Result<Value, ControllerError> {
        let started = Instant::now();
        let result = self.watch(self.controller.send_via(&self.endpoint, self.route.as_deref(), interface, message, body, timeout));
        // The message's name, how long it took and whether it worked: never its body or the IDs.
        let ms = started.elapsed().as_millis();
        match &result {
            Ok(_) => tracing::debug!(interface, message, ms, "Port OS message answered"),
            Err(e) => tracing::debug!(interface, message, ms, error = %e, "Port OS message failed"),
        }
        result
    }

    fn send_request(&self, interface: &str, message: &str, body: Value, timeout: Duration) -> Result<Sent, ControllerError> {
        let started = Instant::now();
        let result = self.watch(self.controller.send_request_via(&self.endpoint, self.route.as_deref(), interface, message, body, timeout));
        let ms = started.elapsed().as_millis();
        match &result {
            Ok(_) => tracing::debug!(interface, message, ms, "Port OS message answered"),
            Err(e) => tracing::debug!(interface, message, ms, error = %e, "Port OS message failed"),
        }
        result
    }

    fn hold(&self, request_id: &str, cancel: &HoldCancel) -> Result<HoldEnd, ControllerError> {
        self.watch(self.controller.hold(request_id, cancel))
    }
}

/// What the robot's remote control takes: its bounds, and what `move-batch` takes when offered.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RemoteControl {
    pub bounds: Bounds,
    /// The route reports `maxBatchMoves` and `maxBatchDuration`: it runs a list of moves back to
    /// back with `remote-control/move-batch`.
    pub move_batch: Option<BatchLimits>,
}

impl From<Bounds> for RemoteControl {
    /// `bounds` without `move-batch`.
    fn from(bounds: Bounds) -> RemoteControl {
        RemoteControl { bounds, move_batch: None }
    }
}

/// The remote-control bounds in an endpoint as `GET /endpoints` returns it: the route's
/// configuration when `route` is given and has one, otherwise the endpoint's. Keys it lacks keep
/// [`Bounds::default`]'s values.
#[must_use]
pub fn bounds_from_endpoint(endpoint: &Value, route: Option<&str>) -> Option<Bounds> {
    remote_control_from_endpoint(endpoint, route).map(|rc| rc.bounds)
}

/// [`bounds_from_endpoint`], and the `move-batch` limits when the configuration reports both
/// `maxBatchMoves` and `maxBatchDuration` (milliseconds); without them no batch is sent.
#[must_use]
pub fn remote_control_from_endpoint(endpoint: &Value, route: Option<&str>) -> Option<RemoteControl> {
    let is_remote_control = |i: &Value| i["name"].as_str().is_some_and(|n| n == "remote-control" || n.ends_with("/remote-control"));
    let from = |interfaces: &Value| interfaces.as_array()?.iter().find(|i| is_remote_control(i)).cloned();
    let routes = endpoint["routes"].as_array().into_iter().flatten();
    let route_interface = routes.filter(|r| route.is_none_or(|id| r["id"] == id)).find_map(|r| from(&r["interfaces"]));
    let interface = route_interface.or_else(|| from(&endpoint["interfaces"])).filter(|i| i["configuration"].is_object())?;
    let config = &interface["configuration"];
    let mut b = Bounds::default();
    let float = |key: &str, into: &mut f64| {
        if let Some(v) = config[key].as_f64() {
            *into = v;
        }
    };
    float("minVelocity", &mut b.min_velocity);
    float("maxVelocity", &mut b.max_velocity);
    float("minOmega", &mut b.min_omega);
    float("maxOmega", &mut b.max_omega);
    let int = |key: &str, into: &mut u32| {
        if let Some(v) = config[key].as_u64().and_then(|v| u32::try_from(v).ok()) {
            *into = v;
        }
    };
    int("minDuration", &mut b.min_duration_ms);
    int("maxDuration", &mut b.max_duration_ms);
    int("durationIncrement", &mut b.duration_increment_ms);
    let limit = |key: &str| config[key].as_u64().and_then(|v| u32::try_from(v).ok()).filter(|v| *v > 0);
    let move_batch = limit("maxBatchMoves").zip(limit("maxBatchDuration")).map(|(max_moves, max_ms)| BatchLimits { max_moves, max_ms });
    Some(RemoteControl { bounds: b, move_batch })
}

/// A Port OS failure as a robot error. A message that may have reached the robot without a reply
/// is [`RobotError::OutcomeUnknown`], never a retry-safe error: that includes a timeout, which
/// the controller client reports only before sending, because another messenger may not make that
/// promise and a lost move is cheaper to report than a repeated one.
#[must_use]
pub fn robot_error(e: ControllerError) -> RobotError {
    match e {
        ControllerError::Refused { code, message } => {
            let norm = code.to_ascii_lowercase().replace('-', "_");
            if norm.ends_with("outcome_unknown") || norm.ends_with("timed_out") {
                RobotError::OutcomeUnknown(message)
            } else if norm.ends_with("move_in_progress") {
                RobotError::MoveInProgress
            } else if matches!(norm.as_str(), "remote_control_not_active" | "remote_control_not_started" | "not_active") {
                RobotError::NotActive
            } else if norm.ends_with("not_carried_out") {
                RobotError::NotCarriedOut(message)
            } else if norm.ends_with("out_of_range") {
                RobotError::OutOfRange(message)
            } else if norm.ends_with("busy") {
                RobotError::SoundBusy
            } else if norm.ends_with("out_of_time") || message.contains("remote_control_out_of_time") {
                RobotError::OutOfTime(message)
            } else {
                RobotError::Unavailable(format!("refused ({code}): {message}"))
            }
        }
        e @ (ControllerError::Timeout | ControllerError::OutcomeUnknown) => RobotError::OutcomeUnknown(e.to_string()),
        e @ (ControllerError::NotLinked | ControllerError::TokenExpired) => RobotError::NotSignedIn(e.to_string()),
        e @ ControllerError::Unauthorized => RobotError::LinkRevoked(e.to_string()),
        e @ ControllerError::Http(_) => RobotError::Unavailable(e.to_string()),
    }
}

/// The reply message's body (`{header, body}`), or the value itself when it has no body.
/// A reply's `body`, or the reply itself when it has none.
pub(crate) fn body_of(reply: &Value) -> &Value {
    reply.get("body").filter(|b| b.is_object()).unwrap_or(reply)
}

#[derive(Default)]
struct RobotState {
    /// `start-session` succeeded and no `end-session` was sent since.
    started: bool,
    /// The last `seqNum` sent. It keeps counting for the robot's whole life, across idle drops
    /// and sessions, so it always rises.
    seq_num: u64,
    /// Stops sent: a move held by `move_and_wait` ends when this changes.
    stops: u64,
    /// Go home's `stop-session` failed and no stop has gone through since: the robot may still be
    /// driving although remote control was ended.
    stop_owed: bool,
}

/// The robot's moves over `remote-control`: `start-session`, `move` (answered on accept; a newer
/// move takes over), `move-batch` when offered, `stop-session` (halts at once), `end-session`, and
/// going home through `robotic-vacuum-cleaner/return-to-dock`.
pub struct PortOsRobot {
    messenger: Arc<dyn Messenger>,
    bounds: Bounds,
    move_batch: Option<BatchLimits>,
    state: Mutex<RobotState>,
    moving: AtomicBool,
    /// Wakes a move held by `move_and_wait` when a stop is sent.
    halted: Condvar,
}

impl PortOsRobot {
    /// The robot behind `messenger`, whose moves must respect `bounds` (see
    /// [`EndpointMessenger::bounds`]).
    #[must_use]
    pub fn new(messenger: Arc<dyn Messenger>, bounds: Bounds) -> PortOsRobot {
        PortOsRobot {
            messenger,
            bounds,
            move_batch: None,
            state: Mutex::new(RobotState::default()),
            moving: AtomicBool::new(false),
            halted: Condvar::new(),
        }
    }

    /// Whether the endpoint offers `move-batch` (see [`EndpointMessenger::remote_control`]).
    #[must_use]
    pub fn with_move_batch(mut self, offered: Option<BatchLimits>) -> PortOsRobot {
        self.move_batch = offered;
        self
    }

    /// The next `seqNum`.
    fn next_seq_num(&self) -> u64 {
        let mut state = self.state();
        state.seq_num += 1;
        state.seq_num
    }

    fn state(&self) -> std::sync::MutexGuard<'_, RobotState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether remote control was started and not ended.
    #[must_use]
    pub fn started(&self) -> bool {
        self.state().started
    }

    /// Forgets remote control without ending it: somebody else has taken it over.
    pub(crate) fn disown(&self) {
        let mut state = self.state();
        state.started = false;
        state.stop_owed = false;
    }

    /// Whether a `stop-session` is owed at the end of a run: remote control is on, or go home's
    /// own stop failed.
    #[must_use]
    pub fn halt_owed(&self) -> bool {
        let state = self.state();
        state.started || state.stop_owed
    }

    fn check(&self, m: MoveCmd) -> Result<(), RobotError> {
        const EPS: f64 = 1e-9;
        let b = &self.bounds;
        if !(b.min_velocity - EPS..=b.max_velocity + EPS).contains(&m.velocity) {
            return Err(RobotError::OutOfRange(format!("velocity {} outside {}..{}", m.velocity, b.min_velocity, b.max_velocity)));
        }
        if !(b.min_omega - EPS..=b.max_omega + EPS).contains(&m.omega) {
            return Err(RobotError::OutOfRange(format!("omega {} outside {}..{}", m.omega, b.min_omega, b.max_omega)));
        }
        let inc = b.duration_increment_ms.max(1);
        if !(b.min_duration_ms..=b.max_duration_ms).contains(&m.duration_ms) || !m.duration_ms.is_multiple_of(inc) {
            return Err(RobotError::OutOfRange(format!(
                "duration {} ms is not a multiple of {inc} ms within {}..{} ms",
                m.duration_ms, b.min_duration_ms, b.max_duration_ms
            )));
        }
        Ok(())
    }
}

/// Clears the moving flag when the move's call returns.
struct Moving<'a>(&'a AtomicBool);

impl Drop for Moving<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Robot for PortOsRobot {
    fn bounds(&self) -> Bounds {
        self.bounds
    }

    /// Sends `start-session` unless remote control is already started: after the first, the robot
    /// re-enters remote control by itself on the next move, even after 30 s idle. Only a robot
    /// back on its dock needs it again ([`RobotError::NotActive`] from a move clears the flag).
    fn start_session(&self) -> Result<(), RobotError> {
        if self.started() {
            return Ok(());
        }
        self.messenger.send("remote-control", "start-session", json!({}), SESSION_TIMEOUT).map_err(robot_error)?;
        self.state().started = true;
        Ok(())
    }

    fn move_and_wait(&self, seq: u64, m: MoveCmd) -> Result<Moved, RobotError> {
        // Taken first: a stop from here on ends the hold (the controls drop a step whose stop came
        // before they decided to send it).
        let stops = self.state().stops;
        self.check(m)?;
        if self.moving.swap(true, Ordering::AcqRel) {
            return Err(RobotError::MoveInProgress);
        }
        let _moving = Moving(&self.moving);
        let seq_num = self.next_seq_num();
        let body = json!({ "velocity": m.velocity, "omega": m.omega, "duration": m.duration_ms, "seqNum": seq_num });
        let length = Duration::from_millis(u64::from(m.duration_ms));
        let sent = Instant::now();
        match self.messenger.send("remote-control", "move", body, length + MOVE_MARGIN) {
            Ok(reply) => {
                // `move` answers once the robot accepts it, not when it is done, and a newer move
                // takes over a running one. So the move is held here for its length: one move at
                // a time, and a held button's next move goes out just before this one ends. A
                // stop ends the hold at once.
                let done = sent + length.saturating_sub(HOLD_LEAD);
                let mut state = self.state();
                while state.stops == stops
                    && let Some(left) = done.checked_duration_since(Instant::now())
                {
                    state = self.halted.wait_timeout(state, left).unwrap_or_else(PoisonError::into_inner).0;
                }
                drop(state);
                Ok(moved(seq, body_of(&reply)))
            }
            Err(e) => {
                let e = robot_error(e);
                if e == RobotError::NotActive {
                    self.state().started = false;
                }
                Err(e)
            }
        }
    }

    /// Sends one `move`, answered on accept. A robot that dropped remote control after 30 s idle
    /// re-enters it on this move by itself; "not active" is reported but asks for no
    /// `start-session` (the `seqNum` keeps rising).
    fn send_move(&self, _seq: u64, m: MoveCmd) -> Result<(), RobotError> {
        self.check(m)?;
        let body = json!({ "velocity": m.velocity, "omega": m.omega, "duration": m.duration_ms, "seqNum": self.next_seq_num() });
        self.messenger.send("remote-control", "move", body, ACCEPT_TIMEOUT).map(|_| ()).map_err(robot_error)
    }

    fn keep_alive(&self) -> Option<Duration> {
        Some(KEEP_ALIVE)
    }

    /// Whole seconds where the route allows them: Port OS answers a whole-second move as soon as
    /// the robot accepts it (and corrects its rate for the robot), but any other duration only
    /// after it has run and a robot stop has followed (about 0.3 s more). A held button sends its
    /// next step on the last one's reply, so a 650 ms step would stop the robot between steps.
    fn step_bounds(&self) -> Bounds {
        whole_seconds(self.bounds)
    }

    /// Sends `stop-session` at once: nothing here waits for a running move.
    fn stop(&self) -> Result<(), RobotError> {
        self.state().stops += 1;
        self.halted.notify_all();
        let result = self.messenger.send("remote-control", "stop-session", json!({}), STOP_TIMEOUT).map(|_| ()).map_err(robot_error);
        if result.is_ok() {
            self.state().stop_owed = false;
        }
        result
    }

    /// `stop-session`, `end-session`, then `robotic-vacuum-cleaner/return-to-dock`, in that order.
    /// Each is sent even if one before it failed (the owner asked for the robot to go home); the
    /// first failure is returned.
    fn go_home(&self) -> Result<(), RobotError> {
        let stopped = self.stop();
        self.state().stop_owed = stopped.is_err();
        let ended = {
            self.state().started = false;
            self.messenger.send("remote-control", "end-session", json!({}), SESSION_TIMEOUT).map(|_| ()).map_err(robot_error)
        };
        let docking =
            self.messenger.send("robotic-vacuum-cleaner", "return-to-dock", json!({}), SESSION_TIMEOUT).map(|_| ()).map_err(robot_error);
        stopped.and(ended).and(docking)
    }

    fn batch_limits(&self) -> Option<BatchLimits> {
        self.move_batch
    }

    /// One `move-batch`: `{"seqNum", "moves": [{"velocity", "omega", "duration"}]}`, answered after
    /// it has run. Every move is checked against the bounds, and the batch against the route's
    /// limits, before anything is sent. Port OS refuses a batch longer than the request's time left
    /// before any motion ([`RobotError::OutOfTime`]).
    fn send_batch(&self, _seq: u64, moves: &[MoveCmd]) -> Result<(), RobotError> {
        let Some(limits) = self.move_batch else {
            return Err(RobotError::Unavailable("the robot does not offer move-batch".into()));
        };
        for m in moves {
            self.check(*m)?;
        }
        let total: u64 = moves.iter().map(|m| u64::from(m.duration_ms)).sum();
        if moves.len() > limits.max_moves as usize || total > u64::from(limits.max_ms) {
            return Err(RobotError::OutOfRange(format!(
                "a batch of {} moves and {total} ms: at most {} moves and {} ms",
                moves.len(),
                limits.max_moves,
                limits.max_ms
            )));
        }
        let elements: Vec<Value> =
            moves.iter().map(|m| json!({ "velocity": m.velocity, "omega": m.omega, "duration": m.duration_ms })).collect();
        let body = json!({ "seqNum": self.next_seq_num(), "moves": elements });
        let timeout = Duration::from_millis(total) + MOVE_MARGIN;
        self.messenger.send("remote-control", "move-batch", body, timeout).map(|_| ()).map_err(robot_error)
    }

    /// Sends `end-session` if remote control was started. The flag clears whatever the answer, so
    /// it is never sent twice.
    fn end_session(&self) -> Result<(), RobotError> {
        if !std::mem::take(&mut self.state().started) {
            return Ok(());
        }
        self.messenger.send("remote-control", "end-session", json!({}), SESSION_TIMEOUT).map(|_| ()).map_err(robot_error)
    }
}

/// A move reply's body: `distanceMetres`, `turnedDegrees` and `pose` (`point.coordinates` in
/// metres, `heading` in degrees counter-clockwise).
fn moved(seq: u64, body: &Value) -> Moved {
    let pose = &body["pose"];
    let coords = pose["point"]["coordinates"].as_array();
    let xy = coords.and_then(|c| Some((c.first()?.as_f64()?, c.get(1)?.as_f64()?)));
    let heading = pose["heading"].as_f64();
    Moved {
        seq,
        distance_m: body["distanceMetres"].as_f64().unwrap_or(0.0).abs(),
        turned_deg: body["turnedDegrees"].as_f64().unwrap_or(0.0),
        tilted_deg: 0.0,
        pose: xy.zip(heading).map(|((x, y), h)| Pose { x, y, heading: h.to_radians() }),
    }
}

/// Which kind of camera session to ask for (`camera_session` in `--config`, `--camera-session`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum CameraSession {
    /// The camera's own peer answers this run alone (`SINGLE_PEER`, the default; the Roborock).
    #[default]
    Single,
    /// Port OS's relay answers and shares the camera's stream (`SHARED`). For cameras whose own
    /// peer this run cannot reach, such as a Ring.
    Shared,
}

impl CameraSession {
    /// `sessionMode` in the offer.
    #[must_use]
    pub fn wire(self) -> &'static str {
        match self {
            CameraSession::Single => "SINGLE_PEER",
            CameraSession::Shared => "SHARED",
        }
    }
}

/// How the camera session is opened.
#[derive(Clone, PartialEq, Eq)]
pub struct CameraOptions {
    /// The camera's PIN, when the robot asks for one (`camera_pin_required`).
    pub pin: Option<String>,
    /// The session's lease in seconds.
    pub session_secs: u32,
    /// The kind of session. A single-peer offer leaves `sessionMode` out, as it always has.
    pub session: CameraSession,
}

impl Default for CameraOptions {
    fn default() -> Self {
        CameraOptions { pin: None, session_secs: DEFAULT_SESSION_SECS, session: CameraSession::Single }
    }
}

impl fmt::Debug for CameraOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CameraOptions")
            .field("pin", &self.pin.as_ref().map(|_| "<hidden>"))
            .field("session_secs", &self.session_secs)
            .field("session", &self.session)
            .finish()
    }
}

/// The `initiate-session-with-offer` body.
fn offer_body(session_id: &str, offer: &str, opts: &CameraOptions) -> Value {
    let mut body = json!({
        "sessionId": session_id,
        "sessionDomain": "cli",
        "sessionDuration": opts.session_secs,
        "offer": { "format": "SDP", "value": offer },
    });
    if let Some(pin) = &opts.pin {
        body["authorization"] = json!([{ "type": "ROBOROCK_PIN", "pin": pin }]);
    }
    if opts.session == CameraSession::Shared {
        body["sessionMode"] = json!(opts.session.wire());
    }
    body
}

/// The SDP in an `answer-generated` reply: `answer.value` as a string, or `answer.value.sdp`.
#[must_use]
pub fn answer_sdp(reply: &Value) -> Option<String> {
    let value = &body_of(reply)["answer"]["value"];
    value.as_str().or_else(|| value["sdp"].as_str()).map(str::to_owned)
}

/// A random UUID (version 4) for the camera session.
fn session_id() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        // No OS randomness: the standard library's random per-process hash keys, with a counter.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        for (i, chunk) in bytes.chunks_mut(8).enumerate() {
            let mut h = std::hash::RandomState::new().build_hasher();
            h.write_u64(n);
            h.write_usize(i);
            chunk.copy_from_slice(&h.finish().to_be_bytes());
        }
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = bytes.iter().fold(String::with_capacity(32), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    });
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// Tilt (positive up), pan (positive right) and coordinate references returned by Ring.
#[derive(Debug, Clone, Copy)]
pub struct Position {
    pub moved: f64,
    pub degrees: [f64; 2],
    pub anchored: [bool; 2],
}
impl Position {
    fn read(body: &Value, pan: bool) -> Option<Self> {
        let moving = [body["tiltMoving"].as_bool()?, body["panMoving"].as_bool()?];
        if moving[usize::from(pan)]
            || !matches!(body["tiltReference"].as_str()?, "BOTTOM_END" | "SESSION_START")
            || !matches!(body["panReference"].as_str()?, "LEFT_END" | "SESSION_START")
        {
            return None;
        }
        let moved = body["movedDegrees"].as_f64()?;
        let degrees = [body["tiltDegrees"].as_f64()?, body["panDegrees"].as_f64()?];
        if !(0.0..=360.0).contains(&moved) || degrees.iter().any(|x| x.abs() > 360.0) {
            return None;
        }
        Some(Self { moved, degrees, anchored: [body["tiltReference"] == "BOTTOM_END", body["panReference"] == "LEFT_END"] })
    }
}

/// The robot's camera session: the controller offers over its packet path (which must carry
/// reachable candidates: there is no trickle ICE), the robot answers through
/// `rtc-session/initiate-session-with-offer`, and closing sends `disconnect-session`.
pub struct PortOsCamera {
    rtc: RtcCamera,
    messenger: Arc<dyn Messenger>,
    session_id: String,
    disconnected: AtomicBool,
    /// A shared session's message request, held while the camera is open.
    held: Mutex<Option<Held>>,
}

impl PortOsCamera {
    /// The ID of this camera's RTC session: the `sessionId` its pan-tilt messages name.
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Opens the camera session.
    ///
    /// # Errors
    /// The robot refused the offer, its answer had no usable SDP, or the session could not be set
    /// up. A session the robot may have started is disconnected first.
    pub fn open(messenger: Arc<dyn Messenger>, path: Box<dyn PacketPath>, opts: &CameraOptions) -> Result<PortOsCamera, RobotError> {
        Self::open_with_speaker(messenger, path, opts, true)
    }

    /// A receive-only shared viewer still receives the camera microphone.
    pub fn open_with_speaker(
        messenger: Arc<dyn Messenger>,
        path: Box<dyn PacketPath>,
        opts: &CameraOptions,
        speaker: bool,
    ) -> Result<PortOsCamera, RobotError> {
        let session_id = session_id();
        let may_exist = Cell::new(false);
        let held = Cell::new(None);
        let opened = RtcCamera::open_with_speaker(path, speaker, |offer| {
            let body = offer_body(&session_id, offer, opts);
            // A shared session lasts while its request is held, and Port OS wants the first hold
            // within 30 s of the answer: hold it before ICE starts.
            let reply = match opts.session {
                CameraSession::Single => messenger.send("rtc-session", "initiate-session-with-offer", body, CAMERA_TIMEOUT),
                CameraSession::Shared => {
                    messenger.send_request("rtc-session", "initiate-session-with-offer", body, CAMERA_TIMEOUT).and_then(|sent| {
                        held.set(Some(
                            Held::start(Arc::clone(&messenger), sent.request_id).map_err(|e| ControllerError::Http(e.to_string()))?,
                        ));
                        Ok(sent.reply)
                    })
                }
            };
            may_exist.set(matches!(reply, Ok(_) | Err(ControllerError::OutcomeUnknown | ControllerError::Timeout)));
            let reply = reply.map_err(|e| match e {
                ControllerError::Refused { code, .. } if code == "camera_pin_required" => {
                    RobotError::Unavailable("the robot's camera needs its PIN".into())
                }
                // No sound: one that says so elsewhere is about the speaker.
                ControllerError::Refused { code, .. } if code.to_ascii_lowercase().ends_with("busy") => {
                    RobotError::Unavailable("the robot's camera is in use, maybe still by a session that was just closed".into())
                }
                e => robot_error(e),
            })?;
            answer_sdp(&reply).ok_or_else(|| RobotError::Unavailable("the robot's camera answer has no SDP".into()))
        });
        match opened {
            Ok(rtc) => Ok(PortOsCamera { rtc, messenger, session_id, disconnected: AtomicBool::new(false), held: Mutex::new(held.take()) }),
            Err(e) => {
                drop(held.take());
                if may_exist.get() {
                    disconnect(messenger.as_ref(), &session_id);
                }
                Err(e)
            }
        }
    }

    /// The WebRTC session: pictures received, the round trip, the microphone.
    #[must_use]
    pub fn rtc(&self) -> &RtcCamera {
        &self.rtc
    }

    /// Whether Port OS has ended a shared session. Of a session of its own nothing is known.
    #[must_use]
    pub fn over(&self) -> bool {
        self.held.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(Held::ended)
    }

    pub(crate) fn revoked(&self) -> bool {
        self.held.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|held| held.revoked.load(Ordering::Acquire))
    }

    /// A single bounded step on cameras offering Port OS camera/step-ptz.
    pub fn step_ptz(&self, direction: &str) -> Result<(), RobotError> {
        self.step_receipt(direction).map(drop)
    }

    /// The estimated turn in degrees, if reported. A zero means the head was at its limit.
    ///
    /// # Errors
    /// As for a single camera step. Never retry a lost acknowledgement.
    pub fn step_receipt(&self, direction: &str) -> Result<Option<f64>, RobotError> {
        let receipt = self
            .messenger
            .send("camera", "step-ptz", json!({"sessionId": self.session_id, "direction":direction}), MOVE_MARGIN)
            .map_err(robot_error)?;
        let body = &receipt["body"];
        tracing::info!(
            direction,
            moved_degrees = body["movedDegrees"].as_f64(),
            pan_degrees = body["panDegrees"].as_f64(),
            tilt_degrees = body["tiltDegrees"].as_f64(),
            "camera step acknowledged"
        );
        Ok(body["movedDegrees"].as_f64())
    }

    /// Only bounded turns. A lost release can never request an indefinite rotation.
    pub fn turn(&self, direction: &str, millis: Option<u32>) -> Result<Position, RobotError> {
        let mut body = json!({"sessionId": self.session_id,"direction":direction});
        let command = match millis {
            None => "step-ptz",
            Some(ms @ 100..=2000) => {
                body["seconds"] = json!(f64::from(ms) / 1000.0);
                "move-ptz"
            }
            _ => return Err(RobotError::OutOfRange("use 100 to 2000 ms".into())),
        };
        self.position(command, body, matches!(direction, "LEFT" | "RIGHT"))
    }
    /// May be sent concurrently with a timed turn.
    pub fn stop_axis(&self, pan: bool) -> Result<Position, RobotError> {
        self.position("stop-ptz", json!({"sessionId":self.session_id, "axis": if pan {"PAN"} else {"TILT"}}), pan)
    }
    fn position(&self, command: &str, body: Value, pan: bool) -> Result<Position, RobotError> {
        let reply = self.messenger.send("camera", command, body, MOVE_MARGIN).map_err(robot_error)?;
        Position::read(body_of(&reply), pan).ok_or_else(|| RobotError::OutcomeUnknown(format!("missing or invalid {command} receipt")))
    }

    /// Stops the session's threads, then sends `disconnect-session` (once).
    pub fn close(&self) {
        self.rtc.close();
        if !self.disconnected.swap(true, Ordering::AcqRel) {
            disconnect(self.messenger.as_ref(), &self.session_id);
        }
        drop(self.held.lock().unwrap_or_else(PoisonError::into_inner).take());
    }
}

fn disconnect(messenger: &dyn Messenger, session_id: &str) {
    if let Err(e) = messenger.send("rtc-session", "disconnect-session", json!({ "sessionId": session_id }), DISCONNECT_TIMEOUT) {
        tracing::warn!(error = %e, "the robot's camera session did not disconnect cleanly");
    }
}

impl Drop for PortOsCamera {
    fn drop(&mut self) {
        self.close();
    }
}

impl Camera for PortOsCamera {
    fn latest(&self) -> Option<CameraFrame> {
        self.rtc.latest()
    }
}

impl Line for PortOsCamera {
    fn connected(&self) -> bool {
        self.rtc.connected()
    }
    fn send(&self, frame: &[i16; SOUND_FRAME]) -> bool {
        self.rtc.send_mixed_frame(frame)
    }
    fn sent(&self) -> u64 {
        self.rtc.outgoing_audio()
    }
}

/// The robot's speaker: a sound goes out over the camera session when the robot's answer took
/// its audio, otherwise (or when the session cannot take it) as a WAV through
/// `media-player/play-audio`. One sound at a time either way. A camera's speaker
/// ([`PortOsSpeaker::camera_only`]) has no media player to fall back on.
pub struct PortOsSpeaker {
    messenger: Arc<dyn Messenger>,
    camera: Option<Arc<PortOsCamera>>,
    /// Whether a sound the camera session cannot take goes through `media-player/play-audio`.
    media_player: bool,
    busy: Mutex<Busy>,
}

#[derive(Default)]
struct Busy {
    /// Until when the robot plays (or may play) the last sound, or another one it refused ours for.
    until: Option<Instant>,
    /// How often in a row the robot said that it is busy.
    refusals: u32,
    /// Until when the frames of a [`Line`] keep it.
    streams: Option<Instant>,
}

/// A line whose last frame is this long ago has ended: the pauses between two notes are shorter.
const STREAM_TAIL: Duration = Duration::from_millis(200);

/// The robot takes no new sound for this long after one has ended.
const PLAYED_TAIL: Duration = Duration::from_millis(600);
/// How long a robot that said it is busy is not sent another sound: every try carries the whole
/// sound. Doubles with each refusal in a row, up to the second value.
const REFUSED_WAIT: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(4));

impl PortOsSpeaker {
    #[must_use]
    pub fn new(messenger: Arc<dyn Messenger>, camera: Option<Arc<PortOsCamera>>) -> PortOsSpeaker {
        PortOsSpeaker { messenger, camera, media_player: true, busy: Mutex::default() }
    }

    /// A camera's speaker (such as a Ring's): sounds go out over `camera`'s session only, and are
    /// refused when its answer took no audio.
    #[must_use]
    pub fn camera_only(messenger: Arc<dyn Messenger>, camera: Arc<PortOsCamera>) -> PortOsSpeaker {
        PortOsSpeaker { messenger, camera: Some(camera), media_player: false, busy: Mutex::default() }
    }

    /// Whether the robot is (or may be) playing a sound.
    #[must_use]
    pub fn playing(&self) -> bool {
        let busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
        busy.streams.is_some_and(|u| u > Instant::now()) || self.plays_a_whole_sound(&busy)
    }

    fn plays_a_whole_sound(&self, busy: &Busy) -> bool {
        busy.until.is_some_and(|u| u > Instant::now()) || self.camera.as_ref().is_some_and(|c| c.rtc.playing())
    }
}

/// Not while a whole sound plays: both would go out over the same session.
impl Line for PortOsSpeaker {
    fn connected(&self) -> bool {
        let busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
        !self.plays_a_whole_sound(&busy) && self.camera.as_ref().is_some_and(|c| c.connected())
    }
    fn send(&self, frame: &[i16; SOUND_FRAME]) -> bool {
        let mut busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
        let taken = !self.plays_a_whole_sound(&busy) && self.camera.as_ref().is_some_and(|c| c.send(frame));
        if taken {
            busy.streams = Some(Instant::now() + STREAM_TAIL);
        }
        taken
    }
    fn sent(&self) -> u64 {
        self.camera.as_ref().map_or(0, |c| c.sent())
    }
}

/// Why a camera's speaker refuses a sound: its session's answer took no audio from us.
pub const NO_CAMERA_AUDIO: &str = "the camera's session takes no audio from us, and a camera has no media player";

/// How long `pcm` (48 kHz mono) plays.
fn length(pcm: &[i16]) -> Duration {
    Duration::from_millis(u64::try_from(pcm.len()).unwrap_or(u64::MAX).saturating_mul(1000) / u64::from(SAMPLE_RATE))
}

impl Speaker for PortOsSpeaker {
    fn line(&self) -> Option<&dyn Line> {
        self.camera.as_ref().filter(|c| c.rtc.sends_audio()).map(|_| self as &dyn Line)
    }

    fn play(&self, pcm: &[i16]) -> Result<(), RobotError> {
        let len = length(pcm);
        {
            let mut busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            if busy.streams.is_some_and(|u| u > now) || self.plays_a_whole_sound(&busy) {
                return Err(RobotError::SoundBusy);
            }
            if let Some(cam) = &self.camera
                && cam.rtc.sends_audio()
                && cam.rtc.connected()
            {
                match cam.rtc.play(pcm) {
                    Ok(()) => {
                        busy.until = Some(now + len);
                        return Ok(());
                    }
                    Err(RobotError::SoundBusy) => return Err(RobotError::SoundBusy),
                    Err(e) if self.media_player => {
                        tracing::warn!(error = %e, "the camera session cannot take the sound; playing it through media-player");
                    }
                    Err(e) => return Err(e),
                }
            }
            if !self.media_player {
                return Err(RobotError::Unavailable(NO_CAMERA_AUDIO.into()));
            }
            // Busy while the message is out.
            busy.until = Some(now + PLAY_TIMEOUT + len);
        }
        let audio = base64::engine::general_purpose::STANDARD.encode(wav(pcm));
        let body = json!({ "audio": { "data": audio, "mimeType": "audio/wav" }, "title": "Skydive" });
        let result = self.messenger.send("media-player", "play-audio", body, PLAY_TIMEOUT);
        let mut busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
        match result {
            Ok(_) => {
                *busy = Busy { until: Some(Instant::now() + len + PLAYED_TAIL), refusals: 0, streams: None };
                Ok(())
            }
            Err(e) => {
                let e = robot_error(e);
                let (wait, refusals) = match e {
                    // A sound that may be playing keeps the speaker busy (and the microphone shut).
                    RobotError::OutcomeUnknown(_) => (Some(len + PLAYED_TAIL), 0),
                    RobotError::SoundBusy => {
                        let (first, most) = REFUSED_WAIT;
                        (Some(most.min(first * (1 << busy.refusals.min(8)))), busy.refusals.saturating_add(1))
                    }
                    _ => (None, 0),
                };
                *busy = Busy { until: wait.map(|w| Instant::now() + w), refusals, streams: None };
                Err(e)
            }
        }
    }
}

/// `pcm` (48 kHz mono) as a 16-bit PCM WAV file.
#[must_use]
pub fn wav(pcm: &[i16]) -> Vec<u8> {
    let data_len = u32::try_from(pcm.len() * 2).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(44 + pcm.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36u32.saturating_add(data_len)).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // bytes per second
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in pcm {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// `b` with durations in whole seconds, when 1 s is one of its durations; else `b`.
#[must_use]
pub fn whole_seconds(b: Bounds) -> Bounds {
    let inc = b.duration_increment_ms.max(1);
    if 1000 % inc != 0 || b.min_duration_ms > 1000 || b.max_duration_ms < 1000 {
        return b;
    }
    Bounds { min_duration_ms: 1000, max_duration_ms: b.max_duration_ms / 1000 * 1000, duration_increment_ms: 1000, ..b }
}

/// The real robot wired for the panel: remote control and the camera session started together;
/// stopped remote control first. A camera-only rig opens the camera and nothing else: a
/// stationary one ([`PortOsRig::start_stationary`]) refuses every move, a pan-tilt one
/// ([`PortOsRig::start_pan_tilt`]) pans the camera on turns.
pub struct PortOsRig {
    /// Remote control. A camera-only rig never starts it and never hands it to the panel.
    pub robot: Arc<PortOsRobot>,
    pub camera: Arc<PortOsCamera>,
    /// The speaker. A silent stationary rig never hands it to the panel.
    pub speaker: Arc<PortOsSpeaker>,
    mode: RigMode,
    /// The ways a pan-tilt camera turns until it is stopped, as [`PanTiltCamera::turning_on`] takes them.
    turns_on: [bool; 4],
    messenger: Arc<dyn Messenger>,
}

/// What a [`PortOsRig`] drives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RigMode {
    /// The robot, through remote control.
    Robot,
    /// Nothing: the camera only.
    Stationary,
    /// The fixed camera's own negotiated RTC audio. No movement or media player.
    FixedVoice,
    /// The camera's pan and tilt, through `camera/step-ptz` and `camera/move-ptz`.
    PanTilt,
}

impl PortOsRig {
    /// Starts remote control (`start-session`) and opens the camera session over `path` at the
    /// same time: from the dock remote control takes Port OS 16–19 s and the camera about 6 s, and
    /// neither waits on the other. If one fails, the other is undone (remote control ended, the
    /// camera disconnected) and the first error is returned, remote control's before the camera's.
    ///
    /// # Errors
    /// The robot refused remote control, or the camera session could not be opened.
    pub fn start(
        messenger: Arc<dyn Messenger>,
        remote_control: impl Into<RemoteControl>,
        path: Box<dyn PacketPath>,
        opts: &CameraOptions,
    ) -> Result<PortOsRig, RobotError> {
        let rc = remote_control.into();
        let robot = Arc::new(PortOsRobot::new(Arc::clone(&messenger), rc.bounds).with_move_batch(rc.move_batch));
        let (started, camera) = std::thread::scope(|scope| {
            let opening = std::thread::Builder::new()
                .name("skydive-camera-open".into())
                .spawn_scoped(scope, || PortOsCamera::open(Arc::clone(&messenger), path, opts));
            let started = robot.start_session();
            let camera = match opening {
                Ok(handle) => handle.join().unwrap_or_else(|_| Err(RobotError::Unavailable("the camera thread panicked".into()))),
                Err(e) => Err(RobotError::Unavailable(format!("could not start the camera thread: {e}"))),
            };
            (started, camera)
        });
        match (started, camera) {
            (Ok(()), Ok(camera)) => {
                let camera = Arc::new(camera);
                let speaker = Arc::new(PortOsSpeaker::new(Arc::clone(&messenger), Some(Arc::clone(&camera))));
                Ok(PortOsRig { robot, camera, speaker, mode: RigMode::Robot, turns_on: [false; 4], messenger })
            }
            (Err(e), camera) => {
                if let Ok(camera) = camera {
                    camera.close();
                }
                Err(e)
            }
            (Ok(()), Err(e)) => {
                if let Err(end) = robot.end_session() {
                    tracing::warn!(error = %end, "remote control did not end cleanly");
                }
                Err(e)
            }
        }
    }

    /// Opens the camera session over `path` and leaves remote control alone, so a docked robot stays
    /// on its dock. The panel's robot is the real one: the caller starts remote control
    /// ([`Robot::start_session`]) when it first wants to drive.
    ///
    /// # Errors
    /// The camera session could not be opened.
    pub fn start_docked(
        messenger: Arc<dyn Messenger>,
        remote_control: impl Into<RemoteControl>,
        path: Box<dyn PacketPath>,
        opts: &CameraOptions,
    ) -> Result<PortOsRig, RobotError> {
        let rc = remote_control.into();
        let mut rig = PortOsRig::camera_only(Arc::clone(&messenger), path, opts, RigMode::Robot)?;
        rig.robot = Arc::new(PortOsRobot::new(messenger, rc.bounds).with_move_batch(rc.move_batch));
        Ok(rig)
    }

    /// Opens the camera session over `path` and nothing else: no `remote-control` message (the
    /// robot is never driven off its dock) and no sound is ever sent. The panel's robot refuses
    /// every move and its speaker every sound ([`RobotError::Stationary`]); stopping disconnects
    /// the camera only.
    ///
    /// # Errors
    /// The camera session could not be opened.
    pub fn start_stationary(
        messenger: Arc<dyn Messenger>,
        path: Box<dyn PacketPath>,
        opts: &CameraOptions,
    ) -> Result<PortOsRig, RobotError> {
        PortOsRig::camera_only(messenger, path, opts, RigMode::Stationary)
    }

    /// As [`Self::start_stationary`], with the camera's two-way audio when offered.
    /// No remote-control session or media player is ever started.
    ///
    /// # Errors
    /// The camera session could not be opened.
    pub fn start_fixed_voice(
        messenger: Arc<dyn Messenger>,
        path: Box<dyn PacketPath>,
        opts: &CameraOptions,
    ) -> Result<PortOsRig, RobotError> {
        PortOsRig::camera_only(messenger, path, opts, RigMode::FixedVoice)
    }

    /// Opens the camera session of a pan-tilt camera (such as a Ring) over `path`, like
    /// [`start_stationary`](PortOsRig::start_stationary), but the panel's robot is a
    /// [`PanTiltCamera`]: a turn pans the camera inside this session and STOP stops it. Nothing
    /// drives and no sound is sent.
    ///
    /// # Errors
    /// The camera session could not be opened.
    pub fn start_pan_tilt(messenger: Arc<dyn Messenger>, path: Box<dyn PacketPath>, opts: &CameraOptions) -> Result<PortOsRig, RobotError> {
        PortOsRig::camera_only(messenger, path, opts, RigMode::PanTilt)
    }

    /// A pan-tilt rig whose camera turns these ways (up, down, left, right) while a button is held,
    /// as [`EndpointMessenger::camera_controls`] says in its second row.
    #[must_use]
    pub fn turning_on(mut self, turns_on: [bool; 4]) -> PortOsRig {
        self.turns_on = turns_on;
        self
    }

    fn camera_only(
        messenger: Arc<dyn Messenger>,
        path: Box<dyn PacketPath>,
        opts: &CameraOptions,
        mode: RigMode,
    ) -> Result<PortOsRig, RobotError> {
        let camera = Arc::new(PortOsCamera::open(Arc::clone(&messenger), path, opts)?);
        let robot = Arc::new(PortOsRobot::new(Arc::clone(&messenger), Bounds::default()));
        let speaker = Arc::new(match mode {
            RigMode::FixedVoice | RigMode::PanTilt => PortOsSpeaker::camera_only(Arc::clone(&messenger), Arc::clone(&camera)),
            _ => PortOsSpeaker::new(Arc::clone(&messenger), Some(Arc::clone(&camera))),
        });
        Ok(PortOsRig { robot, camera, speaker, mode, turns_on: [false; 4], messenger })
    }

    /// Whether this rig opened the camera only (stationary or pan-tilt): remote control is never
    /// started, so there is no robot to halt or send home.
    #[must_use]
    pub fn stationary(&self) -> bool {
        self.mode != RigMode::Robot
    }

    /// The robot, camera and speaker for the panel. A stationary rig hands over a
    /// [`StationaryRobot`] with a [`SilentSpeaker`] unless voice was requested.
    /// A pan-tilt rig uses a [`PanTiltCamera`] and the camera's own RTC speaker.
    #[must_use]
    pub fn parts(&self) -> Parts {
        let speaker = Arc::clone(&self.speaker) as Arc<dyn Speaker>;
        let (robot, speaker): (Arc<dyn Robot>, Arc<dyn Speaker>) = match self.mode {
            RigMode::Robot => (Arc::clone(&self.robot) as Arc<dyn Robot>, speaker),
            RigMode::Stationary => (Arc::new(StationaryRobot::new(self.robot.bounds())), Arc::new(SilentSpeaker)),
            RigMode::FixedVoice => (Arc::new(StationaryRobot::new(self.robot.bounds())), speaker),
            RigMode::PanTilt => {
                let camera = PanTiltCamera::new(Arc::clone(&self.messenger), self.camera.session_id(), self.robot.bounds());
                (Arc::new(camera.turning_on(self.turns_on)), speaker)
            }
        };
        Parts { robot, camera: Arc::clone(&self.camera) as Arc<dyn Camera>, speaker }
    }

    /// A microphone gate shut while the robot's speaker plays, and for `tail` after.
    #[must_use]
    pub fn mic_gate(&self, tail: Duration) -> Arc<MicGate> {
        let speaker = Arc::clone(&self.speaker);
        Arc::new(MicGate::new(move || speaker.playing(), tail))
    }

    /// Halts the robot (`stop-session`, while remote control is on or go home's own stop failed)
    /// and ends remote control if the panel has not already, then closes the camera session
    /// (`disconnect-session`). A camera-only rig only closes the camera session. Twice is fine.
    pub fn stop(&self) {
        if self.stationary() {
            self.camera.close();
            return;
        }
        if self.robot.halt_owed()
            && let Err(e) = self.robot.stop()
        {
            tracing::warn!(error = %e, "the robot did not take the stop");
        }
        if let Err(e) = self.robot.end_session() {
            tracing::warn!(error = %e, "remote control did not end cleanly");
        }
        self.camera.close();
    }
}

impl Drop for PortOsRig {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod id_tests {
    use super::*;

    const P: &str = "port1/principals/p1";

    #[test]
    fn short_and_bare_ids_become_the_linked_principals() {
        let uuid = "11111111-2222-4333-8444-555555555555";
        let full = format!("{P}/endpoints/{uuid}");
        assert_eq!(full_id("me/ep/ERERESIiQzOERFVVVVVVVQ", IdKind::Endpoint, Some(P)).unwrap(), full);
        assert_eq!(full_id(uuid, IdKind::Endpoint, Some(P)).unwrap(), full);
        assert_eq!(full_id(&uuid.to_uppercase(), IdKind::Endpoint, Some(P)).unwrap(), full);
        assert_eq!(full_id(&full, IdKind::Endpoint, None).unwrap(), full, "a full ID is kept as it is");
        assert_eq!(
            full_id("me/r/qqqqqru7TMyN3e7u7u7u7g", IdKind::Route, Some(P)).unwrap(),
            format!("{P}/routes/aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee")
        );
    }

    #[test]
    fn a_wrong_shape_or_a_missing_principal_is_refused() {
        assert!(full_id("thermostat", IdKind::Endpoint, Some(P)).is_err());
        assert!(full_id("me/r/qqqqqru7TMyN3e7u7u7u7g", IdKind::Endpoint, Some(P)).is_err(), "a route is not an endpoint");
        assert!(full_id("me/ep/short", IdKind::Endpoint, Some(P)).is_err());
        assert!(full_id("me/ep/ERERESIiQzOERFVVVVVVVQ", IdKind::Endpoint, None).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_map_to_robot_errors() {
        let refused = |code: &str| robot_error(ControllerError::Refused { code: code.into(), message: "why".into() });
        assert_eq!(refused("remote_control_move_in_progress"), RobotError::MoveInProgress);
        assert_eq!(refused("remote_control_not_active"), RobotError::NotActive);
        assert_eq!(refused("remote_control_not_started"), RobotError::NotActive);
        assert_eq!(refused("remote_control_move_not_carried_out"), RobotError::NotCarriedOut("why".into()));
        assert_eq!(refused("not_carried_out"), RobotError::NotCarriedOut("why".into()));
        assert_eq!(refused("VALUE_OUT_OF_RANGE"), RobotError::OutOfRange("why".into()));
        assert_eq!(refused("value-out-of-range"), RobotError::OutOfRange("why".into()));
        assert_eq!(refused("talkback_busy"), RobotError::SoundBusy);
        assert!(matches!(refused("remote_control_out_of_time"), RobotError::OutOfTime(_)), "refused before motion");
        let provider = ControllerError::Refused { code: "PROVIDER_TIMEOUT".into(), message: "remote_control_out_of_time: 2 s left".into() };
        assert!(matches!(robot_error(provider), RobotError::OutOfTime(_)), "the reason in the message counts too");
        let plain_timeout = ControllerError::Refused { code: "PROVIDER_TIMEOUT".into(), message: "the robot did not answer".into() };
        assert!(matches!(robot_error(plain_timeout), RobotError::Unavailable(_)));
        assert!(matches!(refused("camera_refused"), RobotError::Unavailable(_)));
        assert!(matches!(robot_error(ControllerError::OutcomeUnknown), RobotError::OutcomeUnknown(_)));
        assert!(matches!(robot_error(ControllerError::Timeout), RobotError::OutcomeUnknown(_)));
        assert!(matches!(robot_error(ControllerError::NotLinked), RobotError::NotSignedIn(_)));
        assert!(matches!(robot_error(ControllerError::TokenExpired), RobotError::NotSignedIn(m) if m.contains("token --export")));
        assert!(matches!(robot_error(ControllerError::Unauthorized), RobotError::LinkRevoked(_)));
        assert!(matches!(robot_error(ControllerError::Http("down".into())), RobotError::Unavailable(_)));
    }

    #[test]
    fn bounds_come_from_the_route_then_the_endpoint() {
        let rc = |max_v: f64| json!({"name": "remote-control", "configuration": {"maxVelocity": max_v, "durationIncrement": 200}});
        let endpoint = json!({"interfaces": [rc(0.2)], "routes": [{"id": "r1", "interfaces": [rc(0.25)]}, {"id": "r2", "interfaces": []}]});
        let b = bounds_from_endpoint(&endpoint, Some("r1")).unwrap();
        assert!((b.max_velocity - 0.25).abs() < 1e-9);
        assert_eq!(b.duration_increment_ms, 200);
        assert_eq!(b.max_duration_ms, Bounds::default().max_duration_ms, "missing keys keep the defaults");
        let b = bounds_from_endpoint(&endpoint, Some("r2")).unwrap();
        assert!((b.max_velocity - 0.2).abs() < 1e-9, "a route without remote control falls back to the endpoint");
        assert!(bounds_from_endpoint(&json!({"interfaces": []}), None).is_none());
    }

    #[test]
    fn a_move_reply_reads_its_pose_distance_and_turn() {
        let body = json!({"distanceMetres": 0.31, "turnedDegrees": -2.5,
            "pose": {"point": {"type": "Point", "coordinates": [1.5, -0.5]}, "heading": 90.0, "relativeToGroupRouteId": "m"}});
        let m = moved(4, &body);
        assert_eq!(m.seq, 4);
        assert!((m.distance_m - 0.31).abs() < 1e-9 && (m.turned_deg + 2.5).abs() < 1e-9);
        let pose = m.pose.unwrap();
        assert!((pose.x - 1.5).abs() < 1e-9 && (pose.y + 0.5).abs() < 1e-9);
        assert!((pose.heading - std::f64::consts::FRAC_PI_2).abs() < 1e-9);
        assert_eq!(moved(1, &Value::Null).pose, None);
    }

    #[test]
    fn answers_carry_sdp_as_a_string_or_an_object() {
        let msg = |value: Value| json!({"header": {"name": "answer-generated"}, "body": {"answer": {"format": "SDP", "value": value}}});
        assert_eq!(answer_sdp(&msg(json!("v=0 a"))).as_deref(), Some("v=0 a"));
        assert_eq!(answer_sdp(&msg(json!({"sdp": "v=0 b", "streamToken": "t"}))).as_deref(), Some("v=0 b"));
        assert_eq!(answer_sdp(&msg(json!({"nothing": 1}))), None);
    }

    #[test]
    fn the_offer_body_names_the_session_and_hides_nothing_it_should_not_send() {
        let opts = CameraOptions { pin: Some("1234".into()), ..CameraOptions::default() };
        let body = offer_body("sid", "v=0", &opts);
        assert_eq!(body["sessionId"], "sid");
        assert_eq!(body["sessionDomain"], "cli");
        assert_eq!(body["sessionDuration"], DEFAULT_SESSION_SECS);
        assert_eq!(body["offer"], json!({"format": "SDP", "value": "v=0"}));
        assert_eq!(body["authorization"], json!([{"type": "ROBOROCK_PIN", "pin": "1234"}]));
        assert!(body.get("sessionMode").is_none(), "a single-peer offer leaves the mode out");
        let shared = CameraOptions { session: CameraSession::Shared, ..CameraOptions::default() };
        assert_eq!(offer_body("sid", "v=0", &shared)["sessionMode"], "SHARED");
        assert!(offer_body("sid", "v=0", &CameraOptions::default()).get("authorization").is_none());
        assert!(!format!("{opts:?}").contains("1234"), "Debug hides the PIN");
    }

    /// Answers holds from a script; sends are never made.
    struct Holds(Mutex<Vec<Result<HoldEnd, ControllerError>>>);

    impl Messenger for Holds {
        fn send(&self, _: &str, _: &str, _: Value, _: Duration) -> Result<Value, ControllerError> {
            unreachable!("only holds")
        }
        fn send_request(&self, _: &str, _: &str, _: Value, _: Duration) -> Result<Sent, ControllerError> {
            unreachable!("only holds")
        }
        fn hold(&self, _: &str, _: &HoldCancel) -> Result<HoldEnd, ControllerError> {
            self.0.lock().unwrap_or_else(PoisonError::into_inner).remove(0)
        }
    }

    #[test]
    fn a_dropped_hold_is_opened_again_and_port_os_ending_it_stops_it() {
        let script = Holds(Mutex::new(vec![
            Err(ControllerError::Timeout),
            Err(ControllerError::Http("reset".into())),
            Ok(HoldEnd::Released("SESSION_CLOSED".into())),
        ]));
        assert_eq!(hold_loop(&script, "req", &HoldCancel::new()), Some(HoldEnd::Released("SESSION_CLOSED".into())));
        let unsupported = Holds(Mutex::new(vec![Ok(HoldEnd::Gone)]));
        assert_eq!(hold_loop(&unsupported, "req", &HoldCancel::new()), None);
        let lost = Holds(Mutex::new(vec![Err(ControllerError::Timeout), Ok(HoldEnd::Gone)]));
        assert_eq!(hold_loop(&lost, "req", &HoldCancel::new()), Some(HoldEnd::Gone));
        let signed_out = Holds(Mutex::new(vec![Err(ControllerError::TokenExpired)]));
        assert_eq!(hold_loop(&signed_out, "req", &HoldCancel::new()), Some(HoldEnd::Gone), "no retry without a sign-in");
        let cancel = HoldCancel::new();
        cancel.cancel();
        let failing = Holds(Mutex::new(vec![Err(ControllerError::Timeout)]));
        assert_eq!(hold_loop(&failing, "req", &cancel), Some(HoldEnd::Cancelled), "a cancelled hold is not retried");
    }

    #[test]
    fn session_ids_are_v4_uuids() {
        let (a, b) = (session_id(), session_id());
        assert_ne!(a, b);
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "4");
        assert_eq!(a.matches('-').count(), 4);
    }

    #[test]
    fn wav_has_a_header_and_the_samples() {
        let w = wav(&[1, -2, 3]);
        assert_eq!(w.len(), 44 + 6);
        assert_eq!(&w[..4], b"RIFF");
        assert_eq!(&w[8..16], b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes([w[24], w[25], w[26], w[27]]), SAMPLE_RATE);
        assert_eq!(&w[44..], &[1, 0, 0xfe, 0xff, 3, 0]);
    }
}

#[cfg(test)]
mod position_tests {
    use super::Position;
    use serde_json::json;
    #[test]
    fn only_a_completed_turn_with_known_references_is_a_receipt() {
        let mut body = json!({"movedDegrees":10,"panDegrees":20,"tiltDegrees":4,
                         "panReference":"LEFT_END","tiltReference":"SESSION_START",
                         "panMoving":false,"tiltMoving":false});
        assert!(Position::read(&body, true).is_some());
        body["panMoving"] = json!(true);
        assert!(Position::read(&body, true).is_none());
        body["panMoving"] = json!(false);
        body["tiltReference"] = json!("unknown");
        assert!(Position::read(&body, true).is_none());
    }
}
