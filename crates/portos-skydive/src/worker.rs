//! W11a: the worker's call library. The route's messages `start-call`, `say`, `end-call` and
//! `get-status` as methods on [`Session`], with their typed refusals; the plugin route (wire Task
//! 11b) only maps messages to them.
//!
//! One call at a time. `say` starts a call when none runs and waits for it to open: the core takes
//! text only once `session.created` has come (it drops text said before).
//!
//! **Every method blocks** (a connect, a graceful stop, a wait for the call to open). From async
//! code, call them inside `tokio::task::spawn_blocking` on an `Arc<Session>`: `Session` is
//! `Send + Sync`.

use std::mem;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use portos_computer_use::call_history::CallHistory;
use portos_jsonrpc::{RpcError, error_codes};
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::systems::lifecycle::{CONNECT_TIMEOUT_NS, CREATED_TIMEOUT_NS};
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_session::edge::audio::{AudioStats, Microphone};
use portos_skydive_session::edge::ui::{USER_TEXT_MAX, call_state, phase_label, reason_code, timings_json};
use portos_skydive_session::session::{self, Refusal, STOP_GRACE, SessionDeps, SessionHandle, SessionReport, SessionStatus, Watch};
use portos_skydive_transport::connect::ConnectTimings;
use serde_json::{Value, json};

use crate::Status;

mod history;
mod retry;

use history::Attempt;
use retry::{Plan, Retry};

/// Whether this process runs on the interactive desktop a call can see and drive.
pub trait Desktop: Send + Sync {
    fn interactive(&self) -> bool;
}

/// This computer's desktop: interactive while the user's input desktop is up (not locked, not at
/// the sign-in screen or a UAC prompt, not disconnected, not session 0). Elsewhere than Windows,
/// always.
pub struct ThisDesktop;

impl Desktop for ThisDesktop {
    fn interactive(&self) -> bool {
        #[cfg(windows)]
        return portos_windows_desktop::input_desktop_available();
        #[cfg(not(windows))]
        return true;
    }
}

/// Builds a call's deps (credentials, profile, media and input lanes) when one starts.
pub type MakeDeps = Box<dyn Fn() -> Result<SessionDeps, RpcError> + Send + Sync>;

/// How long `say` waits for a call to open: the core's own deadlines (the data channel, then
/// `session.created`) end it before this, plus a stop's grace.
pub const OPEN_WAIT: Duration = Duration::from_nanos(CONNECT_TIMEOUT_NS + CREATED_TIMEOUT_NS).saturating_add(STOP_GRACE);

/// A call already runs: end it first.
const ALREADY_RUNNING: Refusal =
    Refusal { code: error_codes::CONFLICT, reason: "SKYDIVE_ALREADY_RUNNING", message: "a call is already running" };
/// Longer than one `input.text.append` carries; `data.maxBytes` says the limit.
const TEXT_TOO_LONG: Refusal =
    Refusal { code: error_codes::INVALID_PARAMS, reason: "TEXT_TOO_LONG", message: "the text is too long to say" };
/// Nothing to say.
const TEXT_EMPTY: Refusal = Refusal { code: error_codes::INVALID_PARAMS, reason: "TEXT_EMPTY", message: "the text is empty" };
/// The desktop is locked, at the sign-in screen or an administrator (UAC) prompt, disconnected, or
/// this is not the user's session.
const NOT_INTERACTIVE: Refusal = Refusal {
    code: error_codes::UNAVAILABLE,
    reason: "SKYDIVE_NOT_INTERACTIVE",
    message: "calls need the user's desktop: unlock it, sign in, or answer the administrator (UAC) prompt",
};
/// The call did not open within [`OPEN_WAIT`] and has not ended either; nothing was said.
const NOT_OPEN: Refusal =
    Refusal { code: error_codes::TIMEOUT, reason: "SKYDIVE_NOT_OPEN", message: "the call did not open in time; nothing was said" };

enum Slot {
    /// The last call's status, once one has ended (boxed: it is large and read rarely).
    Idle {
        last: Option<Box<SessionStatus>>,
    },
    Starting,
    Deleting,
    Running {
        generation: u64,
        handle: Box<SessionHandle>,
        attempt: Arc<Attempt>,
        retry: Arc<Retry>,
    },
    Ending {
        watch: Watch,
    },
}

/// The call library: at most one call at a time.
pub struct Session {
    make: MakeDeps,
    desktop: Box<dyn Desktop>,
    slot: Mutex<Slot>,
    /// Woken when the slot leaves `Starting`, `Deleting` or `Ending`.
    turn: Condvar,
    generations: Mutex<u64>,
    history: Mutex<Option<CallHistory>>,
    /// Set by [`Session::close`]: no call starts any more.
    closed: AtomicBool,
}

const _: () = {
    const fn shared<T: Send + Sync + 'static>() {}
    shared::<Session>();
};

/// The factor between the microphone's RMS and the level the droid's bars show.
const MIC_GAIN: f32 = 4.0;
/// The steps of the level, so the droid's four short bars get an update only when one would move.
const MIC_STEPS: f32 = 20.0;

/// What `get-status` reads: the route's call state, and the current or last call's status.
#[derive(Debug, Clone)]
pub struct CallStatus {
    /// `idle`, `connecting`, `open` or `closing`.
    pub call_state: &'static str,
    /// The running call's status, or the last call's once it has ended; `None` while one starts
    /// and before the first.
    pub session: Option<SessionStatus>,
}

impl CallStatus {
    fn reason(session: &SessionStatus) -> Option<&'static str> {
        session.end_reason.or_else(|| session.reason.map(reason_code))
    }

    /// The route's call phase, flags, microphone availability, refusal count and notice.
    #[must_use]
    pub fn attributes(&self) -> Status {
        let s = self.session.as_ref();
        let open = s.filter(|_| self.call_state == "open");
        Status {
            call_state: self.call_state.into(),
            // The session watch's own reason (`SECURE_DESKTOP`) stands before the close reason.
            reason: s.and_then(Self::reason).map(Into::into),
            paused: s.is_some_and(|s| s.paused),
            busy: s.is_some_and(|s| s.busy),
            thinking: open.is_some_and(|s| s.thinking),
            microphone: open.and_then(|s| s.audio.as_ref()).map_or_else(Default::default, AudioStats::microphone_state),
            // The watcher can first sample the last refusal after the call has ended.
            refused: s.map_or(0, |s| s.elevated_refusals),
            ink_drawn: s.map_or(0, |s| s.ink_drawn),
            notice: s.and_then(|s| s.notice.map(|notice| notice.code().into())),
        }
    }

    /// How loud the user is now, 0 (silence) to 1: the microphone's level while the call is open and the
    /// microphone is live, steps of 1/20, so the droid's level bars get a change only when they would move.
    /// Speech sits well below full scale, so the raw level is boosted before it is clamped.
    #[must_use]
    pub fn mic_level(&self) -> f32 {
        let audio = self.session.as_ref().filter(|_| self.call_state == "open").and_then(|s| s.audio.as_ref());
        let Some(audio) = audio.filter(|a| a.microphone_state() == Microphone::Live) else { return 0.0 };
        let level = if audio.up_level.is_finite() { (audio.up_level * MIC_GAIN).clamp(0.0, 1.0) } else { 0.0 };
        (level * MIC_STEPS).round() / MIC_STEPS
    }

    /// `get-status`'s result: the attributes, the session's `phase` (`connecting`,
    /// `awaiting_created`, `open`, `closing`, `closed`), the connect timings and the counters.
    /// Labels, times and counts only: never an id, a header, SDP or the server's reason (I13).
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut v = Value::Object(self.attributes().attributes());
        if let Some(s) = &self.session {
            v["phase"] = json!(phase_label(s.phase));
            v["opened"] = json!(s.opened);
            v["ended"] = json!(s.ended);
            v["timings"] = timings_json(&s.timings);
            v["perf"] = s.perf.to_json();
            v["latency"] = json!(s.latency);
            v["latency"]["estimates"] = json!({
                "ice_rtt": "STUN estimate for the selected ICE path carrying the data channel",
                "speech_to_first_event": "Client-side estimate from the last voiced sample to the first transport receipt",
                "speech_to_first_command": "Client-side estimate from the last voiced sample to the first command receipt",
                "encoder_work_estimate": "Media Foundation estimate from successful submission to output, including internal buffering",
            });
            v["loop"] = s.stats.to_json();
            if let Some(overflow) = s.overflow() {
                v["overflow"] = json!(overflow);
            }
            v["media"] = json!({
                "captureRestarts": s.media.restarts, "encoderRestarts": s.media.encoder_restarts, "setup": s.media.setup_json(),
            });
            let h = &s.hooks;
            v["hooks"] = json!({
                "physical": h.physical,
                "injected": h.injected,
                "motionIgnored": h.deadzone,
                "callbackUs": spread(&h.callback_us),
                "lateMs": spread(&h.late_ms),
            });
            let t = &s.transport;
            v["transport"] = json!({ "textsSent": t.texts_sent, "forwarded": t.forwarded, "ringFull": t.ring_full });
            if let Some(recording) = &s.recording {
                v["recording"] = recording.json();
            }
            if let Some(dropped) = s.trace_dropped {
                v["traceDropped"] = json!(dropped);
            }
        }
        v
    }
}

/// Ends an `Ending` slot: idle, with the call's last status, however the end went (a panicking
/// stop or join included), so no later call waits on it for ever.
struct EndGuard<'a> {
    session: &'a Session,
    watch: Watch,
}

impl Drop for EndGuard<'_> {
    fn drop(&mut self) {
        *self.session.lock() = Slot::Idle { last: Some(Box::new(self.watch.status())) };
        self.session.turn.notify_all();
    }
}

/// Puts the slot back to idle if a start unwinds before it is done.
struct StartGuard<'a> {
    session: &'a Session,
    armed: bool,
    last: Option<Box<SessionStatus>>,
}

impl Drop for StartGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            *self.session.lock() = Slot::Idle { last: self.last.take() };
            self.session.turn.notify_all();
        }
    }
}

impl Session {
    #[must_use]
    pub fn new(make: MakeDeps, desktop: Box<dyn Desktop>) -> Self {
        let slot = Mutex::new(Slot::Idle { last: None });
        Self {
            make,
            desktop,
            slot,
            turn: Condvar::new(),
            generations: Mutex::new(0),
            history: Mutex::default(),
            closed: AtomicBool::new(false),
        }
    }

    pub(crate) fn configure_history(&self, dir: Option<&Path>) {
        *self.history.lock().unwrap_or_else(PoisonError::into_inner) = dir.map(CallHistory::in_dir);
    }

    fn lock(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The slot once no call is starting or ending. A call that ended by itself is joined first,
    /// outside the lock (the slot says `Ending` meanwhile), and becomes the last call; with
    /// `retry`, one whose history the server refused starts again (`retry`).
    fn settled(&self, retry: bool) -> MutexGuard<'_, Slot> {
        loop {
            let guard = self.lock();
            let slot = self
                .turn
                .wait_while(guard, |s| matches!(s, Slot::Starting | Slot::Deleting | Slot::Ending { .. }))
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(slot) = self.join_finished(slot, retry) {
                return slot;
            }
        }
    }

    /// The worker's existing watcher reaps a call that ended on its own, even with no further RPC.
    pub(crate) fn checkpoint(&self) {
        let (watch, attempt) = match &*self.lock() {
            Slot::Running { handle, attempt, .. } => (handle.watch(), attempt.clone()),
            _ => return,
        };
        attempt.checkpoint(&watch, false);
    }

    pub(crate) fn reap_finished(&self) {
        drop(self.join_finished(self.lock(), true));
    }

    fn join_finished<'a>(&'a self, mut slot: MutexGuard<'a, Slot>, retry: bool) -> Option<MutexGuard<'a, Slot>> {
        let refused = matches!(&*slot, Slot::Running { handle, retry: r, .. } if retry && r.due(&handle.status()));
        if !refused && !matches!(&*slot, Slot::Running { handle, .. } if handle.is_finished()) {
            return Some(slot);
        }
        if refused && let Slot::Running { generation, handle, attempt, retry } = mem::replace(&mut *slot, Slot::Starting) {
            drop(slot);
            self.retry(generation, *handle, attempt, &retry);
            return None;
        }
        let (handle, watch, attempt) = Self::take_running(&mut slot)?;
        drop(slot);
        let ended = EndGuard { session: self, watch };
        Self::finish_call(*handle, &ended.watch, &attempt);
        None
    }

    fn finish_call(handle: SessionHandle, watch: &Watch, attempt: &Attempt) {
        let report = handle.join();
        attempt.finish(&watch.status(), &report);
    }

    /// Takes the running call out of the slot, leaving it `Ending`.
    fn take_running(slot: &mut Slot) -> Option<(Box<SessionHandle>, Watch, Arc<Attempt>)> {
        let Slot::Running { handle, .. } = &*slot else { return None };
        let watch = handle.watch();
        match mem::replace(slot, Slot::Ending { watch: watch.clone() }) {
            Slot::Running { handle, attempt, .. } => Some((handle, watch, attempt)),
            _ => None,
        }
    }

    /// Reserve the idle slot across disk I/O. Even a simultaneous hotkey or say must wait.
    /// Refuse immediately during start and teardown, including while the writers drain.
    pub(crate) fn delete_data(
        &self,
        scope: crate::delete::Scope,
        remove: impl FnOnce() -> Result<Value, RpcError>,
    ) -> Result<Value, RpcError> {
        let mut slot = self.lock();
        let finished = match &*slot {
            Slot::Idle { .. } => None,
            Slot::Running { handle, .. } if handle.is_finished() => Self::take_running(&mut slot),
            _ => return Err(crate::delete::BUSY.to_rpc_error()),
        };
        let previous = mem::replace(&mut *slot, Slot::Deleting);
        drop(slot);
        // Forgetting the model's memory keeps the previous call and its recording in status.
        let mut reset = StartGuard { session: self, armed: true, last: None };
        if let Some((handle, watch, attempt)) = finished {
            Self::finish_call(*handle, &watch, &attempt);
            if scope == crate::delete::Scope::History {
                reset.last = Some(Box::new(watch.status()));
            }
        } else if let Slot::Idle { last } = previous
            && scope == crate::delete::Scope::History
        {
            reset.last = last;
        }
        remove()
    }

    /// `start-call`: connects a call. Returns once the transport is starting; it opens after.
    ///
    /// A call that is closing but has not ended yet still runs: `start` refuses it
    /// (`SKYDIVE_ALREADY_RUNNING`), where `say` ends it and starts the next.
    ///
    /// # Errors
    /// `SKYDIVE_CALL_ENDED` once [closed](Self::close), `SKYDIVE_ALREADY_RUNNING` while a call
    /// runs, then `SKYDIVE_NOT_INTERACTIVE` off the user's desktop, and the connect's own errors
    /// (`session::Session::start`).
    pub fn start(&self) -> Result<CallStatus, RpcError> {
        self.start_with_recording(false)
    }

    /// Starts a call, also enabling recording for this call when requested.
    pub fn start_with_recording(&self, record: bool) -> Result<CallStatus, RpcError> {
        self.start_with_options(record, None)
    }

    pub(crate) fn start_with_options(&self, record: bool, press: Option<[u32; 2]>) -> Result<CallStatus, RpcError> {
        let mut slot = self.settled(true);
        // Read under the lock `close`'s end takes after setting it: a start either sees it, or
        // runs before that end, which then ends its call.
        if self.closed.load(Ordering::SeqCst) {
            return Err(session::CALL_ENDED.to_rpc_error());
        }
        let Slot::Idle { last } = &mut *slot else { return Err(ALREADY_RUNNING.to_rpc_error()) };
        if !self.desktop.interactive() {
            return Err(NOT_INTERACTIVE.to_rpc_error());
        }
        let mut last = last.take();
        *slot = Slot::Starting;
        drop(slot);
        self.turn.notify_all();
        let mut guard = StartGuard { session: self, armed: true, last: None };
        let history = self.history.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let (attempt, checkpoint) = Attempt::begin(history);
        let mut timings = ConnectTimings::default();
        let started = retry::connect(&self.make, Plan { record, press, checkpoint, step: None }, &mut timings);
        match &started {
            Ok((handle, _)) => attempt.checkpoint(&handle.watch(), true),
            Err(error) => attempt.failed(error, &timings),
        }
        guard.armed = false;
        let mut slot = self.lock();
        let result = match started {
            Ok((handle, retry)) => {
                let generation = self.next_generation();
                *slot = Slot::Running { generation, handle: Box::new(handle), attempt: Arc::new(attempt), retry };
                Ok(Self::read(&slot))
            }
            Err(e) => {
                // Connecting reset the droid's counter. Restore the last call's diagnostics
                // without publishing its refusals as new head shakes.
                if let Some(previous) = &mut last {
                    previous.elevated_refusals = 0;
                    previous.ink_drawn = 0;
                }
                *slot = Slot::Idle { last };
                Err(e)
            }
        };
        self.turn.notify_all();
        result
    }

    fn next_generation(&self) -> u64 {
        let mut g = self.generations.lock().unwrap_or_else(PoisonError::into_inner);
        *g += 1;
        *g
    }

    /// `say`: says `text` in the call, starting one if none runs, once it is open.
    ///
    /// # Errors
    /// `TEXT_EMPTY` or `TEXT_TOO_LONG` (`INVALID_PARAMS`) before anything starts; `start`'s
    /// refusals; the connect's `STAGE_TIMEOUT` or `SKYDIVE_CALL_ENDED` if the call ended before it
    /// opened; `SKYDIVE_NOT_OPEN` if it is still not open after [`OPEN_WAIT`]; `SKYDIVE_BUSY`.
    pub fn say(&self, text: String) -> Result<(), RpcError> {
        self.say_with_recording(text, false)
    }

    /// Says text and enables recording if this request starts a call.
    pub fn say_with_recording(&self, text: String, record: bool) -> Result<(), RpcError> {
        if text.is_empty() {
            return Err(TEXT_EMPTY.to_rpc_error());
        }
        if text.len() > USER_TEXT_MAX {
            return Err(TEXT_TOO_LONG.to_rpc_error().with_data("maxBytes", json!(USER_TEXT_MAX)));
        }
        let generation = self.running_or_start(record)?;
        self.wait_open(generation)?;
        match &*self.lock() {
            // A call that has ended since refuses it itself (`SKYDIVE_CALL_ENDED`).
            Slot::Running { generation: g, handle, .. } if *g == generation => handle.say(text, TextSource::Typed),
            _ => Err(session::CALL_ENDED.to_rpc_error()),
        }
    }

    /// The running call's generation (starting one if none runs). A call that is closing is ended
    /// first (its threads joined): text goes to the next one.
    fn running_or_start(&self, record: bool) -> Result<u64, RpcError> {
        let mut started = false;
        loop {
            let slot = self.settled(true);
            if let Slot::Running { generation, handle, .. } = &*slot {
                if !closing(handle.status().phase) || started {
                    return Ok(*generation);
                }
                drop(slot);
                let _ = self.end();
                continue;
            }
            drop(slot);
            if started {
                // It started and has already ended: say why.
                return Err(Self::ended_error(self.status().session.as_ref()));
            }
            match self.start_with_recording(record) {
                Ok(_) => started = true,
                // Another caller started one meanwhile: use it.
                Err(e) if e.data.as_ref().and_then(|d| d["reason"].as_str()) == Some(ALREADY_RUNNING.reason) => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// Waits for call `generation` to open, on the UI cell's wake, looking again every
    /// [`retry::LOOK`] while the server may still refuse its history. A refused call starts
    /// again under the same generation, with a new [`OPEN_WAIT`].
    fn wait_open(&self, generation: u64) -> Result<(), RpcError> {
        let mut deadline = Instant::now();
        let mut current = None;
        loop {
            let slot = self.turn.wait_while(self.lock(), |s| matches!(s, Slot::Starting)).unwrap_or_else(PoisonError::into_inner);
            let (watch, retry) = match &*slot {
                Slot::Running { generation: g, handle, retry, .. } if *g == generation => (handle.watch(), retry.clone()),
                other => return Err(Self::ended_error(Self::read(other).session.as_ref())),
            };
            drop(slot);
            if !current.as_ref().is_some_and(|r| Arc::ptr_eq(r, &retry)) {
                (deadline, current) = (Instant::now() + OPEN_WAIT, Some(retry.clone()));
            }
            let s = watch.status();
            if retry.due(&s) {
                drop(self.join_finished(self.lock(), true));
                continue;
            }
            let pending = retry.pending(&s);
            match s.phase {
                Phase::Open if !pending => return Ok(()),
                Phase::Closing | Phase::Closed => return Err(Self::ended_error(Some(&s))),
                Phase::Open | Phase::Connecting | Phase::AwaitingCreated => {}
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(NOT_OPEN.to_rpc_error());
            }
            let _ = watch.wait_change(s.changes, if pending { left.min(retry::LOOK) } else { left });
        }
    }

    /// Why a call ended before it opened: a secure desktop that stayed up, the granted display
    /// gone, the computer gone to sleep, the connect stage that ran out of time, the close reason
    /// (`ends::refusal`), else ended.
    fn ended_error(s: Option<&SessionStatus>) -> RpcError {
        s.and_then(end_refusal).unwrap_or_else(|| session::CALL_ENDED.to_rpc_error())
    }

    /// `end-call`: ends the call gracefully (`UserStop`, then up to [`STOP_GRACE`]) and waits for
    /// its threads. `None` when no call was running.
    pub fn end(&self) -> Option<SessionReport> {
        let mut slot = self.settled(false);
        let (handle, watch, attempt) = Self::take_running(&mut slot)?;
        drop(slot);
        self.turn.notify_all();
        let ended = EndGuard { session: self, watch };
        let report = handle.stop();
        attempt.finish(&ended.watch.status(), &report);
        drop(ended);
        Some(report)
    }

    /// Ends the call, as [`Self::end`], for good: from now on `start` and `say` refuse to start
    /// one (`SKYDIVE_CALL_ENDED`), so a command still running on another thread when the worker
    /// shuts down cannot start a call after this one ended.
    pub fn close(&self) -> Option<SessionReport> {
        self.closed.store(true, Ordering::SeqCst);
        self.end()
    }

    /// `get-status`: never waits for a start or an end and never joins a thread; a call that has
    /// ended by itself reads `idle` and is joined by the next `start`, `say` or `end`.
    #[must_use]
    pub fn status(&self) -> CallStatus {
        Self::read(&self.lock())
    }

    /// A polling reader can notice even a call that started and ended between
    /// two reads. Sample the worker's total under the same lock as the slot.
    pub(crate) fn status_json(&self) -> Value {
        let slot = self.lock();
        let status = Self::read(&slot);
        let started = *self.generations.lock().unwrap_or_else(PoisonError::into_inner);
        drop(slot);
        let mut value = status.to_json();
        value["callsStarted"] = json!(started);
        value
    }

    /// Injects a partial index write on the next recorded microphone packet.
    #[cfg(feature = "test-util")]
    pub fn fail_next_mic_write(&self) {
        if let Slot::Running { handle, .. } = &*self.lock() {
            handle.fail_next_mic_write();
        }
    }

    /// Waits until the status may have changed (a call starts or ends, or the running call's state
    /// changes), at most `timeout`. A change that came just before the wait may only be seen at
    /// the timeout: a watcher reads [`Self::status`] after each wait and compares. Blocks: never
    /// for an async thread.
    pub fn wait_change(&self, timeout: Duration) {
        let slot = self.lock();
        let (watch, retry) = match &*slot {
            Slot::Running { handle, retry, .. } => (handle.watch(), retry.clone()),
            Slot::Idle { .. } | Slot::Starting | Slot::Deleting | Slot::Ending { .. } => {
                let _ = self.turn.wait_timeout(slot, timeout);
                return;
            }
        };
        drop(slot);
        let s = watch.status();
        // Its frames going out are no change: look again when the refusal can no longer come.
        let _ = watch.wait_change(s.changes, if retry.pending(&s) { timeout.min(retry::LOOK) } else { timeout });
    }

    fn read(slot: &Slot) -> CallStatus {
        match slot {
            Slot::Idle { last } => CallStatus { call_state: "idle", session: last.as_deref().cloned() },
            Slot::Deleting => CallStatus { call_state: "idle", session: None },
            Slot::Starting => CallStatus { call_state: "connecting", session: None },
            Slot::Running { handle, retry, .. } => {
                let s = handle.status();
                // Closed but its threads not yet ended: still closing.
                let state = if retry.holds(&s) {
                    "connecting"
                } else if s.ended {
                    "idle"
                } else if closing(s.phase) {
                    "closing"
                } else {
                    call_state(s.phase)
                };
                CallStatus { call_state: state, session: Some(s) }
            }
            Slot::Ending { watch } => CallStatus { call_state: "closing", session: Some(watch.status()) },
        }
    }
}

/// The quantiles status reports, in thousandths.
const P50: u64 = 500;
const P90: u64 = 900;
const P99: u64 = 990;

/// A hook timing distribution for status: power-of-two bucket bounds, with the exact maximum.
fn spread(s: &portos_skydive_input::timing::Spread) -> Value {
    json!({ "count": s.count, "p50": s.quantile(P50), "p90": s.quantile(P90), "p99": s.quantile(P99), "max": s.max })
}

fn end_refusal(status: &SessionStatus) -> Option<RpcError> {
    for r in [&session::SECURE_DESKTOP, &session::DISPLAY_LOST, &session::SUSPENDED] {
        if status.end_reason == Some(r.reason) {
            return Some(r.to_rpc_error());
        }
    }
    status.timeout_error().or_else(|| status.reason.and_then(crate::ends::refusal).map(session::Refusal::to_rpc_error))
}

impl Drop for Session {
    /// A running call ends as `end` ends it.
    fn drop(&mut self) {
        let _ = self.end();
    }
}

const fn closing(phase: Phase) -> bool {
    matches!(phase, Phase::Closing | Phase::Closed)
}

/// How many threads calls in this process have started and not yet joined (0: nothing leaked).
#[must_use]
pub fn unjoined_threads() -> usize {
    session::unjoined_threads()
}

#[cfg(test)]
mod tests {
    use super::*;
    use portos_skydive_session::edge::MediaStats;
    use portos_skydive_session::edge::transport::TransportCounts;
    use portos_skydive_session::run_loop::LoopStats;
    use portos_skydive_transport::connect::ConnectTimings;

    struct Locked;

    impl Desktop for Locked {
        fn interactive(&self) -> bool {
            false
        }
    }

    /// Always interactive: these tests must not depend on this computer's screen being unlocked.
    struct Interactive;

    impl Desktop for Interactive {
        fn interactive(&self) -> bool {
            true
        }
    }

    fn never() -> MakeDeps {
        Box::new(|| panic!("no call may start"))
    }

    fn reason(e: &RpcError) -> Option<&str> {
        e.data.as_ref().and_then(|d| d["reason"].as_str())
    }

    #[test]
    fn deletion_settles_server_ended_history_before_a_late_checkpoint() {
        use portos_testkit::skydive::{FakeSkydive, Script};
        let home = portos_testkit::TestHome::new();
        let dir = home.home.instance_data_dir("wifedive");
        std::fs::create_dir_all(&dir).unwrap();
        let fake = FakeSkydive::start(Script::input_text());
        let config = crate::SkydiveConfig {
            display: crate::config::DisplayChoice::Primary,
            data_dir: Some(dir.clone()),
            endpoint: Some(fake.endpoint()),
            auth_file: Some(dir.join("unused")),
            analytics: false,
            ..Default::default()
        };
        let cell = Arc::new(Mutex::new(Some(config.clone())));
        let make = Box::new(move || {
            let mut deps = crate::deps::session_deps(&config)?;
            deps.credentials = Arc::new(portos_skydive_transport::FakeCredentials::dummy());
            Ok(deps)
        });
        let session = Session::new(make, Box::new(Interactive));
        session.configure_history(Some(&dir));
        session.say("open".into()).unwrap();
        let (watch, attempt) = match &*session.lock() {
            Slot::Running { handle, attempt, .. } => (handle.watch(), attempt.clone()),
            _ => panic!("call did not start"),
        };
        assert!(dir.join("calls.pending").exists());
        fake.push(json!({"type":"session.closed","event_id":"closed","reason":"server"}));
        let deadline = Instant::now() + Duration::from_secs(15);
        while !matches!(&*session.lock(), Slot::Running { handle, .. } if handle.is_finished()) {
            assert!(Instant::now() < deadline, "server close did not finish");
            std::thread::yield_now();
        }
        session
            .delete_data(crate::delete::Scope::All, || {
                assert!(matches!(*session.lock(), Slot::Deleting));
                assert!(dir.join("calls.jsonl").exists() && !dir.join("calls.pending").exists());
                crate::delete::remove(&cell, &crate::analytics::Analytics::default(), crate::delete::Scope::All)
            })
            .unwrap();
        // A watcher that copied the attempt before deletion must no longer own a writer.
        attempt.checkpoint(&watch, true);
        session.reap_finished();
        drop(session);
        for name in ["calls.jsonl", "calls.jsonl.tmp", "calls.pending", "calls.pending.tmp"] {
            assert!(!dir.join(name).exists());
        }
    }

    #[test]
    fn text_is_checked_before_anything_starts() {
        let s = Session::new(never(), Box::new(Interactive));
        let e = s.say(String::new()).unwrap_err();
        assert_eq!((e.code, reason(&e)), (error_codes::INVALID_PARAMS, Some("TEXT_EMPTY")));
        let e = s.say("x".repeat(USER_TEXT_MAX + 1)).unwrap_err();
        assert_eq!((e.code, reason(&e)), (error_codes::INVALID_PARAMS, Some("TEXT_TOO_LONG")));
        assert_eq!(e.data.as_ref().map(|d| d["maxBytes"].clone()), Some(json!(USER_TEXT_MAX)));
        assert_eq!(s.status().call_state, "idle");
    }

    #[test]
    fn no_call_starts_off_the_interactive_desktop() {
        let s = Session::new(never(), Box::new(Locked));
        let e = s.start().unwrap_err();
        assert_eq!((e.code, reason(&e)), (error_codes::UNAVAILABLE, Some("SKYDIVE_NOT_INTERACTIVE")));
        let e = s.say("hi".into()).unwrap_err();
        assert_eq!(reason(&e), Some("SKYDIVE_NOT_INTERACTIVE"));
    }

    #[test]
    fn a_failed_start_leaves_the_slot_idle() {
        let s = Session::new(Box::new(|| Err(RpcError::new(error_codes::UNAVAILABLE, "no credentials"))), Box::new(Interactive));
        assert_eq!(s.start().unwrap_err().message, "no credentials");
        assert_eq!(s.status().call_state, "idle");
        assert!(s.end().is_none());
        assert_eq!(
            s.status().to_json(),
            json!({ "callState": "idle", "reason": null, "paused": false, "busy": false, "thinking": false,
                "microphone": "absent", "refused": {"count": 0, "reason": "ELEVATED_TARGET"}, "inkDrawn": 0, "notice": null })
        );
    }

    #[test]
    fn the_mic_level_is_the_open_calls_live_microphone_in_steps() {
        let audio = |up_level: f32, microphone| AudioStats { opened: true, microphone: Some(microphone), up_level, ..Default::default() };
        let call = |state, audio| CallStatus { call_state: state, session: Some(open_status(audio)) };
        let live = portos_skydive_audio::DeviceState::Live;
        assert_eq!(call("open", Some(audio(0.0, live))).mic_level(), 0.0, "silence");
        assert_eq!(call("open", Some(audio(0.1, live))).mic_level(), 0.4, "speech is boosted, in steps of 0.05");
        assert_eq!(call("open", Some(audio(0.5, live))).mic_level(), 1.0, "and clamped");
        assert_eq!(call("open", Some(audio(f32::NAN, live))).mic_level(), 0.0, "not a number is silence");
        assert_eq!(call("closing", Some(audio(0.1, live))).mic_level(), 0.0, "no call open");
        assert_eq!(call("open", None).mic_level(), 0.0, "no audio yet");
        let lost = portos_skydive_audio::DeviceState::Lost;
        assert_eq!(call("open", Some(audio(0.1, lost))).mic_level(), 0.0, "a lost microphone");
    }

    fn open_status(audio: Option<AudioStats>) -> SessionStatus {
        SessionStatus {
            phase: Phase::Open,
            reason: None,
            detail: None,
            paused: false,
            busy: false,
            thinking: false,
            elevated_refusals: 0,
            ink_drawn: 0,
            end_reason: None,
            notice: None,
            ended: false,
            opened: true,
            changes: 1,
            timings: ConnectTimings::default(),
            timeout: None,
            stats: LoopStats::default(),
            transport: TransportCounts::default(),
            media: MediaStats::default(),
            hooks: portos_skydive_session::edge::hooks::SourceStats::default(),
            audio,
            latency: portos_skydive_session::latency::LatencySummary::default(),
            perf: portos_skydive_session::perf::Snapshot::default(),
            recording: None,
            trace_dropped: None,
        }
    }

    /// A call the transport's overflow ended reads `connection_lost`, with the overflow, in the
    /// public status (the engine's own test checks the close itself).
    #[test]
    fn a_transport_overflow_reads_connection_lost_with_the_overflow() {
        use portos_skydive_core::input::bus::CloseReason;
        use portos_skydive_core::overflow::{Overflow, OverflowSource};
        let overflow = Overflow { source: OverflowSource::TransportOutput, capacity: 64, fill: 64 };
        let ended = SessionStatus { reason: Some(CloseReason::TransportOverflow(overflow)), ended: true, ..open_status(None) };
        let public = CallStatus { call_state: "idle", session: Some(ended) }.to_json();
        assert_eq!(public["reason"], "connection_lost");
        assert_eq!(public["overflow"], json!(overflow));
    }

    #[test]
    fn closing_hides_thinking_from_a_stale_open_watch() {
        let stale_open = SessionStatus {
            phase: Phase::Open,
            reason: None,
            detail: None,
            paused: false,
            busy: false,
            thinking: true,
            elevated_refusals: 2,
            ink_drawn: 3,
            end_reason: None,
            notice: None,
            ended: false,
            opened: true,
            changes: 1,
            timings: ConnectTimings::default(),
            timeout: None,
            stats: LoopStats::default(),
            transport: TransportCounts::default(),
            media: MediaStats::default(),
            hooks: portos_skydive_session::edge::hooks::SourceStats::default(),
            audio: None,
            latency: portos_skydive_session::latency::LatencySummary::default(),
            perf: portos_skydive_session::perf::Snapshot::default(),
            recording: None,
            trace_dropped: None,
        };
        let mut status = CallStatus { call_state: "open", session: Some(stale_open) };
        assert!(status.attributes().thinking);
        status.call_state = "closing";
        assert!(!status.attributes().thinking);
        let json = status.to_json();
        assert_eq!(json["callState"], "closing");
        assert_eq!(json["thinking"], false);
        assert_eq!(json["refused"]["count"], 2);
        assert_eq!(json["inkDrawn"], 3);
    }

    #[test]
    fn get_status_reports_the_loops_tick_times_and_wake_lateness() {
        let mut open = open_status(None);
        let s = &mut open.stats;
        s.ticks = 100;
        for _ in 0..99 {
            s.tick_times.record(200_000);
        }
        s.tick_times.record(6_000_000);
        (s.slow_ticks, s.over_budget) = (1, 1);
        s.wake_lateness.record(50_000);
        s.wake_lateness.record(1_500_000);
        (s.late_wakes, s.timer_fallbacks) = (1, 2);
        let json = CallStatus { call_state: "open", session: Some(open) }.to_json();
        assert_eq!(
            json["loop"],
            json!({
                "ticks": 100, "lateTicks": 0, "missedBoundaries": 0, "wokenTicks": 0,
                "tickP50Us": 209, "tickP99Us": 209, "tickMaxUs": 6_000, "ticksOver2ms": 1, "ticksOver5ms": 1,
                "wakeLateP99Us": 1_500, "wakeLateMaxUs": 1_500, "wakesLateOver1ms": 1, "timerFallbacks": 2,
            }),
            "percentiles at bucket resolution, in µs"
        );
    }

    #[test]
    fn status_reports_how_long_our_hook_callbacks_took_and_how_late_they_ran() {
        let mut open = open_status(None);
        let (work, late) = (portos_skydive_input::timing::AtomicSpread::default(), portos_skydive_input::timing::AtomicSpread::default());
        for us in [40, 40, 40, 3_000] {
            work.record(us);
        }
        late.record(0);
        late.record(16);
        open.hooks.callback_us = work.snapshot();
        open.hooks.late_ms = late.snapshot();
        let json = CallStatus { call_state: "open", session: Some(open) }.to_json();
        assert_eq!(json["hooks"]["callbackUs"], json!({ "count": 4, "p50": 63, "p90": 3_000, "p99": 3_000, "max": 3_000 }));
        assert_eq!(json["hooks"]["lateMs"], json!({ "count": 2, "p50": 0, "p90": 16, "p99": 16, "max": 16 }));
    }

    /// Once closed (the worker shuts down), nothing starts a call: not `start`, not `say`.
    #[test]
    fn a_closed_session_starts_no_call() {
        let made = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = std::sync::Arc::clone(&made);
        let make = Box::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
            Err(RpcError::new(error_codes::UNAVAILABLE, "no credentials"))
        });
        let s = Session::new(make, Box::new(Interactive));
        assert!(s.close().is_none());
        assert_eq!(reason(&s.start().unwrap_err()), Some("SKYDIVE_CALL_ENDED"));
        assert_eq!(reason(&s.say("hi".into()).unwrap_err()), Some("SKYDIVE_CALL_ENDED"));
        assert_eq!(made.load(Ordering::SeqCst), 0, "no call was made");
    }

    /// Only `SKYDIVE_ALREADY_RUNNING` sends `say` back to use another caller's call; any other
    /// conflict is the answer.
    #[test]
    fn say_returns_another_conflict() {
        let make = Box::new(|| Err(RpcError::new(error_codes::CONFLICT, "elsewhere").with_data("reason", json!("OTHER"))));
        let s = Session::new(make, Box::new(Interactive));
        let e = s.say("hi".into()).unwrap_err();
        assert_eq!((e.code, reason(&e)), (error_codes::CONFLICT, Some("OTHER")));
    }

    #[test]
    fn a_start_that_panics_leaves_the_slot_idle() {
        let s = Session::new(never(), Box::new(Interactive));
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.start())).is_err());
        assert_eq!(s.status().call_state, "idle");
    }

    #[test]
    fn refusals_are_typed() {
        for (r, code) in [
            (&ALREADY_RUNNING, error_codes::CONFLICT),
            (&TEXT_TOO_LONG, error_codes::INVALID_PARAMS),
            (&TEXT_EMPTY, error_codes::INVALID_PARAMS),
            (&NOT_INTERACTIVE, error_codes::UNAVAILABLE),
            (&NOT_OPEN, error_codes::TIMEOUT),
        ] {
            let e = r.to_rpc_error();
            assert_eq!((e.code, reason(&e)), (code, Some(r.reason)));
            assert!(e.kind().is_some());
        }
    }
}
