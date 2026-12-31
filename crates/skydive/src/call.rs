//! Starting a call, talking to it, watching it and ending it.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::latency::Stage;
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_core::systems::lifecycle::FATAL_ERRORS;
use portos_skydive_core::systems::text_input::TEXT_MAX;
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_session::edge::PicturesLane;
use portos_skydive_session::edge::audio::{AudioStart, SourceAudio};
use portos_skydive_session::edge::overlay::FakeOverlay;
use portos_skydive_session::edge::store::fallback::{self, Fallback};
use portos_skydive_session::edge::ui::server_label;
use portos_skydive_session::session::{OutputOptions, RefusalWatch, Session, SessionDeps, SessionHandle, SessionStatus};
use portos_skydive_transport::Profile;
use portos_skydive_transport::str0m_transport::Str0mConfig;

use crate::config::{Config, SentTap};
use crate::encode::SurfacePictures;
use crate::error::{Error, ErrorKind};
use crate::store::{Store, StoreNotice};
use crate::surface::Size;

/// How long [`start`] waits for the call to open after the connection is set up, by default.
const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
/// How long [`run`] sleeps between looks at its stop flag.
const WATCH: Duration = Duration::from_millis(50);
/// How often a refusal wait looks again (history frames are no status change).
const LOOK: Duration = Duration::from_millis(20);
/// How long a closing attempt may take to end (so the server's close code is in) and let its
/// store go.
const STOP_WAIT: Duration = Duration::from_secs(5);

/// Ends a [`run`] from another thread.
#[derive(Debug, Clone, Default)]
pub struct Stop(Arc<OnceLock<Instant>>);

impl Stop {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stop(&self) {
        self.0.get_or_init(Instant::now);
    }

    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.0.get().is_some()
    }

    /// When any clone first requested a stop. A late observer shares the same shutdown deadline.
    #[must_use]
    pub fn stopped_at(&self) -> Option<Instant> {
        self.0.get().copied()
    }
}

/// What a call is doing now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    pub open: bool,
    /// The model is working on something.
    pub thinking: bool,
    /// Actions run on the input sink so far, and how many were clicks.
    pub actions: u64,
    pub clicks: u64,
    /// Pictures sent to the model, and dropped because the connection was full.
    pub frames_sent: u64,
    pub frames_dropped: u64,
    pub ended: bool,
    /// Why it ended, once it has: `user_stop`, `hangup` (the model ended the call), `connection_lost`,
    /// `protocol_error`, ... When the server closed it: `server_idle_timeout`, `server_time_limit` (one call lasts
    /// no longer), `server_policy`, or `server` for any other reason.
    pub reason: Option<String>,
    /// Where the time of an action goes, once the call has some.
    pub timing: Timing,
    /// Every stage the engine times, with observations so far: the fine-grained breakdown behind
    /// [`Timing`], for measuring.
    pub stages: Vec<StageTime>,
}

/// One timed stage of the engine over the call so far, in microseconds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StageTime {
    /// The stage's stable name, such as `ice_rtt` or `change_to_send`.
    pub name: String,
    pub count: u64,
    pub p50_us: u64,
    pub p90_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
}

/// Where the time from a screen change to the model's answering action goes, in milliseconds.
///
/// `reaction = agent + action`. `agent` is from the change being visible to the command reaching
/// this machine: the picture's trip to the model, the model's thinking and the command's trip
/// back. `network` is the round trip to the model's server, so `model = agent - network` is an
/// estimate of the model's own time. `action` is ours: from command received to input landed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Timing {
    /// The median of the last 20 actions that answered a screen change.
    pub reaction_ms: Option<u64>,
    pub agent_ms: Option<u64>,
    pub action_ms: Option<u64>,
    /// The median ICE round trip to the model's server.
    pub network_ms: Option<u64>,
    /// `agent - network`: an estimate.
    pub model_ms: Option<u64>,
    /// How many actions the reaction is the median of.
    pub samples: u64,
    /// Clicks in the last minute.
    pub clicks_per_min: Option<u64>,
}

/// Something that happened in a call, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Open,
    Thinking(bool),
    /// The model ran more actions; the total so far.
    Actions(u64),
    Closed {
        reason: String,
    },
}

/// How a call went.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub reason: Option<String>,
    pub actions: u64,
    pub clicks: u64,
    pub frames_sent: u64,
    pub frames_dropped: u64,
    /// From the start to the call being open.
    pub connect: Option<Duration>,
}

/// A running call.
///
/// The server may refuse a saved conversation up to 5 s after the call opened (the engine's rule,
/// `portos_skydive_session::session::RefusalWatch`), later than [`start`] waits. Until then the call keeps
/// what it is made of: a refusal that comes after [`start`] returned makes the call again the same
/// way, on the next [`Call::status`], [`Call::poll_events`] or [`Call::is_finished`], and says the
/// instructions again. [`Call::notice`] then says so.
pub struct Call {
    handle: Mutex<Option<SessionHandle>>,
    /// What the call is made of, while the server may still refuse its saved conversation.
    again: Mutex<Option<Attempts>>,
    /// The last status of an attempt that was refused and could not be made again.
    gave_up: Mutex<Option<Status>>,
    last: Status,
    connect: Option<Duration>,
    notice: Mutex<Option<StoreNotice>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Why one attempt did not become the call.
enum Attempt {
    /// The server refused the offered history: start again with this fallback.
    Refused(Fallback),
    Failed(Error),
}

/// The attempts of one call: what it is made of and how far it has fallen back.
struct Attempts {
    parts: Parts,
    step: Option<Fallback>,
    /// The current attempt's.
    refusal: RefusalWatch,
    instructions: Option<String>,
    open_timeout: Duration,
    /// The host's stop: connecting gives up once it is set.
    stop: Option<Stop>,
}

impl Attempts {
    /// Connects attempts until one is open and not refused while [`start`] waits (falling back
    /// each time), then says the instructions to it.
    fn connect(&mut self) -> Result<SessionHandle, Error> {
        loop {
            let (deps, offered) = self.parts.deps(self.step)?;
            // The engine's own rule for a refused history (its worker retries by it too).
            self.refusal = RefusalWatch::new(self.step, self.parts.store.is_some(), offered);
            let handle = Session::start(deps)?;
            match self.attempt(&handle) {
                Ok(()) => return Ok(handle),
                Err(Attempt::Refused(next)) => {
                    drop(handle.stop());
                    self.fall_back(next)?;
                }
                Err(Attempt::Failed(e)) => {
                    drop(handle.stop());
                    return Err(e);
                }
            }
        }
    }

    /// Opens one attempt and says the instructions to it. An attempt that ends while it connects
    /// is checked for a refusal of its history: the server may refuse it before this thread has
    /// seen the call open, or while the instructions go out.
    fn attempt(&self, handle: &SessionHandle) -> Result<(), Attempt> {
        if let Err(e) = open(handle, self.open_timeout, self.stop.as_ref()) {
            return Err(self.refused_end(handle).map_or(Attempt::Failed(e), Attempt::Refused));
        }
        if self.refusal.next().is_some()
            && let Some(next) = self.refusal.refused(&await_refusal(handle, &self.refusal), true)
        {
            return Err(Attempt::Refused(next));
        }
        if let Some(text) = self.instructions.as_ref().filter(|t| !t.trim().is_empty())
            && let Err(e) = say(handle, text)
        {
            let refused = self.refused_end(handle);
            let failed = || Attempt::Failed(ending(handle).reason.map_or(e, |reason| ended_early(Some(reason))));
            return Err(refused.map_or_else(failed, Attempt::Refused));
        }
        Ok(())
    }

    /// The fallback, when the attempt has ended (or is ending) as the server refuses its history;
    /// `None` for one that has not begun to end, or ended otherwise.
    fn refused_end(&self, handle: &SessionHandle) -> Option<Fallback> {
        let s = handle.status();
        if s.reason.is_none() && !s.ended {
            return None;
        }
        self.refusal.refused(&await_refusal(handle, &self.refusal), true)
    }

    /// Changes the store for the next attempt after a refusal.
    fn fall_back(&mut self, next: Fallback) -> Result<(), Error> {
        fall_back(self.parts.store_dir(), next)?;
        tracing::warn!(step = ?next, "skydive: the server refused the saved history; the call starts again");
        self.step = Some(next);
        Ok(())
    }

    fn notice(&self, handle: &SessionHandle) -> Option<StoreNotice> {
        match self.step {
            Some(Fallback::WithoutItems) => Some(StoreNotice::HistoryDropped),
            Some(Fallback::Fresh) => Some(StoreNotice::StartedFresh),
            None => handle.status().notice.map(|_| StoreNotice::Unreadable),
        }
    }
}

/// Connects a call, waits for it to open and sends the instructions as its first message.
///
/// With a [`crate::Store`] the call continues what the store holds. When the server refuses the
/// saved conversation, the call starts again without it (tasks and notes kept), then fresh; see
/// [`Call::notice`].
///
/// It blocks: call it from a thread of your own (or `spawn_blocking`).
///
/// # Errors
/// `InvalidConfig`, `NotSignedIn`, `Unavailable` (safe to retry), `OutcomeUnknown` (the offer may
/// have reached the server), `Transport`, `StoreInUse` (another run took the store),
/// `StoreUnwritable` (the store could not be changed after the server refused its history),
/// `Ended` (the config's [`Stop`](crate::ConfigBuilder::stop) was set before the call opened).
pub fn start(config: Config) -> Result<Call, Error> {
    let started = Instant::now();
    let instructions = config.instructions.clone();
    let open_timeout = config.connect_timeout.unwrap_or(OPEN_TIMEOUT);
    let stop = config.stop.clone();
    let mut attempts =
        Attempts { parts: Parts::new(config), step: None, refusal: RefusalWatch::new(None, false, 0), instructions, open_timeout, stop };
    let handle = attempts.connect()?;
    let notice = attempts.notice(&handle);
    let connect = Some(started.elapsed());
    let again = attempts.refusal.may_refuse(&handle.status()).then_some(attempts);
    Ok(Call {
        handle: Mutex::new(Some(handle)),
        again: Mutex::new(again),
        gave_up: Mutex::new(None),
        last: Status::default(),
        connect,
        notice: Mutex::new(notice),
    })
}

/// Ends each part of a long text but the last.
const GOES_ON: &str = "\n(This goes on in the next message.)";
/// Begins each part but the first: a part may begin in the middle of something that was quoted.
const WENT_BEFORE: &str = "(This goes on where the last message stopped. If that was in the middle of something quoted, so is this.)\n";
/// How long the rest of a long text waits for the call to have room for it.
const ROOM_WAIT: Duration = Duration::from_secs(1);
/// Between the parts of a long text: a call that is given many at once ends as overloaded.
const PART_PAUSE: Duration = Duration::from_millis(50);

/// `text` in parts that the service takes: it takes no message over [`TEXT_MAX`] bytes. Cut between lines where the
/// lines are short enough.
fn parts(text: &str) -> Vec<String> {
    const ROOM: usize = TEXT_MAX - GOES_ON.len() - WENT_BEFORE.len();
    if text.len() <= TEXT_MAX {
        return vec![text.to_owned()];
    }
    let mut parts = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let part = if rest.len() <= ROOM {
            rest
        } else {
            let most = &rest[..rest.floor_char_boundary(ROOM)];
            // A line break near the start would leave next to nothing in this part.
            most.rfind('\n').filter(|at| *at >= ROOM / 2).map_or(most, |at| &most[..=at])
        };
        rest = &rest[part.len()..];
        let before = if parts.is_empty() { "" } else { WENT_BEFORE };
        let after = if rest.is_empty() { "" } else { GOES_ON };
        parts.push(format!("{before}{part}{after}"));
    }
    parts
}

/// Says `text`, however long it is.
fn say(handle: &SessionHandle, text: &str) -> Result<(), Error> {
    for (i, part) in parts(text).into_iter().enumerate() {
        if i > 0 {
            std::thread::sleep(PART_PAUSE);
        }
        let deadline = Instant::now() + ROOM_WAIT;
        loop {
            match handle.say(part.clone(), TextSource::Typed).map_err(Error::from) {
                Ok(()) => break,
                // Not from the start: that would be said twice.
                Err(e) if i > 0 && e.kind == ErrorKind::Unavailable && Instant::now() < deadline => std::thread::sleep(LOOK),
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

/// Waits for the call to open, giving up when `stop` is set (looking at it every [`WATCH`]).
fn open(handle: &SessionHandle, open_timeout: Duration, stop: Option<&Stop>) -> Result<(), Error> {
    let deadline = Instant::now() + open_timeout;
    let mut seen = 0;
    loop {
        if stop.is_some_and(Stop::is_stopped) {
            return Err(Error::new(ErrorKind::Ended, "stopped before the call opened"));
        }
        let s = handle.status();
        if s.phase == Phase::Open {
            return Ok(());
        }
        if s.ended || s.phase == Phase::Closed {
            return Err(ended_early(ending(handle).reason.or(s.reason)));
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(Error::new(ErrorKind::Unavailable, "the call did not open in time"));
        }
        let wait = if stop.is_some() { (deadline - now).min(WATCH) } else { deadline - now };
        seen = handle.watch().wait_change(seen, wait);
    }
}

/// A call that ended before the model was told anything. [`Error::reason`] says how, as [`Status::reason`] does.
fn ended_early(reason: Option<CloseReason>) -> Error {
    let reason = reason.map_or("closed", label);
    let mut e = Error::new(ErrorKind::Transport, format!("the call ended before it opened ({reason})"));
    e.reason = Some(reason.into());
    e
}

/// Waits while the server may still refuse the offered history ([`RefusalWatch::pending`]). If
/// the call is closing then, waits (up to [`STOP_WAIT`]) for it to end, so the status carries the
/// server's close code. Returns the status then.
fn await_refusal(handle: &SessionHandle, refusal: &RefusalWatch) -> SessionStatus {
    let watch = handle.watch();
    let mut seen = 0;
    let mut s = handle.status();
    while refusal.pending(&s) {
        seen = watch.wait_change(seen, LOOK);
        s = handle.status();
    }
    ending(handle)
}

/// The status of a call that is not open any more, once it has ended: why the server closed it is not known before.
fn ending(handle: &SessionHandle) -> SessionStatus {
    let watch = handle.watch();
    let mut seen = 0;
    let mut s = handle.status();
    let deadline = Instant::now() + STOP_WAIT;
    while s.phase != Phase::Open && !s.ended && Instant::now() < deadline {
        seen = watch.wait_change(seen, LOOK);
        s = handle.status();
    }
    s
}

/// Changes the store for the next attempt, retrying while the ended attempt's writer still holds
/// it.
fn fall_back(dir: Option<&std::path::Path>, step: Fallback) -> Result<(), Error> {
    let Some(dir) = dir else { return Ok(()) };
    let deadline = Instant::now() + STOP_WAIT;
    loop {
        match fallback::fall_back(dir, step) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(LOOK); // a poll interval inside a deadline loop: the writer is ending
            }
            Err(e) => {
                let mut err = Error::new(
                    ErrorKind::StoreUnwritable,
                    format!("the server refused the saved history and the store could not be changed ({:?})", e.kind()),
                );
                err.reason = Some("SKYDIVE_STORE_UNWRITABLE".into());
                return Err(err);
            }
        }
    }
}

/// Runs a call until the server ends it or `stop` is set, then ends it.
///
/// # Errors
/// As [`start`].
pub fn run(stop: &Stop, mut config: Config) -> Result<Report, Error> {
    config.stop.get_or_insert_with(|| stop.clone());
    let call = start(config)?;
    while !stop.is_stopped() && !call.is_finished() {
        std::thread::sleep(WATCH); // a poll interval on the host's stop flag
    }
    Ok(call.end())
}

impl Call {
    /// Says `text` to the model, as typed; one that is too long for a message in several.
    ///
    /// # Errors
    /// `Ended` once the call is over; `Unavailable` when the call is too busy to take it now.
    pub fn say(&self, text: &str) -> Result<(), Error> {
        let handle = lock(&self.handle);
        let handle = handle.as_ref().ok_or_else(|| Error::new(ErrorKind::Ended, "the call has ended"))?;
        say(handle, text)
    }

    /// Audio packets submitted on the current call’s outgoing track.
    #[must_use]
    pub fn audio_packets_sent(&self) -> u64 {
        lock(&self.handle).as_ref().and_then(|h| h.status().audio).map_or(0, |a| a.counts.sent)
    }

    /// Timing aggregates only, without commands, identifiers or media.
    #[must_use]
    pub fn latency_summary(&self) -> serde_json::Value {
        lock(&self.handle).as_ref().map_or(serde_json::Value::Null, |h| serde_json::json!(h.status().latency))
    }

    #[must_use]
    pub fn status(&self) -> Status {
        self.refresh();
        let handle = lock(&self.handle);
        match handle.as_ref() {
            Some(h) => status(&h.status()),
            None => Status { ended: true, ..lock(&self.gave_up).clone().unwrap_or_else(|| self.last.clone()) },
        }
    }

    /// Makes the call again when the server refused its saved conversation after [`start`]
    /// returned, as [`start`] does; lets what the call is made of go once no refusal can come.
    fn refresh(&self) {
        let mut again = lock(&self.again);
        let Some(attempts) = again.as_mut() else { return };
        let mut handle = lock(&self.handle);
        let Some(current) = handle.as_ref() else {
            *again = None;
            return;
        };
        let finished = current.is_finished();
        let s = current.status();
        if !finished {
            if !attempts.refusal.may_refuse(&s) {
                *again = None;
            }
            return;
        }
        let Some(next) = attempts.refusal.refused(&s, true) else {
            *again = None;
            return;
        };
        let ended = status(&s);
        if let Some(old) = handle.take() {
            drop(old.stop());
        }
        match attempts.fall_back(next).and_then(|()| attempts.connect()) {
            Ok(made) => {
                *lock(&self.notice) = attempts.notice(&made);
                let keep = attempts.refusal.may_refuse(&made.status());
                *handle = Some(made);
                if !keep {
                    *again = None;
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "skydive: the server refused the saved history and the call could not be made again");
                *lock(&self.gave_up) = Some(ended);
                *again = None;
            }
        }
    }

    /// Appends what happened since the last poll to `out`.
    pub fn poll_events(&mut self, out: &mut Vec<Event>) {
        let now = self.status();
        if now.open && !self.last.open {
            out.push(Event::Open);
        }
        if now.thinking != self.last.thinking {
            out.push(Event::Thinking(now.thinking));
        }
        if now.actions > self.last.actions {
            out.push(Event::Actions(now.actions));
        }
        if now.ended && !self.last.ended {
            out.push(Event::Closed { reason: now.reason.clone().unwrap_or_else(|| "closed".into()) });
        }
        self.last = now;
    }

    /// What the call found about its store at the start and went on despite: the saved
    /// conversation dropped (tasks and notes kept), a fresh start, or an unreadable store kept
    /// aside. `None` without a store, or when the store was continued as it was.
    #[must_use]
    pub fn notice(&self) -> Option<StoreNotice> {
        *lock(&self.notice)
    }

    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.refresh();
        lock(&self.handle).as_ref().is_none_or(SessionHandle::is_finished)
    }

    /// Ends the call (gracefully, if it is still open) and reports how it went.
    #[must_use]
    pub fn end(mut self) -> Report {
        let taken = self.handle.get_mut().unwrap_or_else(PoisonError::into_inner).take();
        let Some(handle) = taken else {
            let gave_up = self.gave_up.get_mut().unwrap_or_else(PoisonError::into_inner).take().unwrap_or_default();
            return Report {
                reason: gave_up.reason,
                actions: gave_up.actions,
                clicks: gave_up.clicks,
                frames_sent: gave_up.frames_sent,
                frames_dropped: gave_up.frames_dropped,
                connect: self.connect,
            };
        };
        let before = status(&handle.status());
        let report = handle.stop();
        Report {
            reason: report.close_reason.map(|r| label(r).to_owned()).or(before.reason),
            actions: before.actions,
            clicks: before.clicks,
            frames_sent: report.media.frames_sent,
            frames_dropped: report.media.frames_dropped,
            connect: self.connect,
        }
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.get_mut().unwrap_or_else(PoisonError::into_inner).take() {
            drop(handle.stop());
        }
    }
}

fn status(s: &SessionStatus) -> Status {
    Status {
        open: s.opened && !s.ended && matches!(s.phase, Phase::Open | Phase::Closing),
        thinking: s.thinking,
        actions: s.perf.actions,
        clicks: s.perf.clicks,
        frames_sent: s.media.frames_sent,
        frames_dropped: s.media.frames_dropped,
        ended: s.ended,
        reason: s.reason.map(|r| label(r).to_owned()),
        timing: timing(s),
        stages: stages(s),
    }
}

fn stages(s: &SessionStatus) -> Vec<StageTime> {
    s.latency
        .stages
        .iter()
        .filter(|(_, p)| p.count > 0)
        .map(|(stage, p)| StageTime {
            name: serde_json::to_value(stage).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default(),
            count: p.count,
            p50_us: p.p50_us,
            p90_us: p.p90_us,
            p99_us: p.p99_us,
            max_us: p.max_us,
        })
        .collect()
}

fn timing(s: &SessionStatus) -> Timing {
    let reaction = s.perf.reaction;
    let network_ms = s.latency.stages.get(&Stage::IceRtt).filter(|p| p.count > 0).map(|p| p.p50_us.div_ceil(1000));
    let agent_ms = reaction.map(|r| r.agent_ms);
    Timing {
        reaction_ms: reaction.map(|r| r.ms),
        agent_ms,
        action_ms: reaction.map(|r| r.us_ms),
        network_ms,
        model_ms: agent_ms.map(|a| a.saturating_sub(network_ms.unwrap_or(0))),
        samples: reaction.map_or(0, |r| r.samples),
        clicks_per_min: s.perf.clicks_per_min,
    }
}

/// A close reason's stable name.
fn label(reason: CloseReason) -> &'static str {
    match reason {
        CloseReason::UserStop => "user_stop",
        CloseReason::Hangup => "hangup",
        CloseReason::ProtocolError => "protocol_error",
        CloseReason::ClientOverloaded(_) => "client_overloaded",
        CloseReason::StoreUnreadable => "store_unreadable",
        CloseReason::ConnectionLost => "connection_lost",
        CloseReason::TransportOverflow(_) => "transport_overflow",
        CloseReason::HandshakeTimeout(_) => "handshake_timeout",
        // The server said what this side did wrong, or could not go on with the state it had.
        CloseReason::Server(Some(said)) if said.as_str() == "protocol_error" || FATAL_ERRORS.contains(&said.as_str()) => "protocol_error",
        CloseReason::Server(said) => server_label(said),
    }
}

/// What a call is made of, kept so that a refused attempt can be made again.
struct Parts {
    surface: crate::surface::Surface,
    input: crate::config::MakeInput,
    credentials: crate::credentials::Credentials,
    endpoint: Option<String>,
    address: Option<std::net::IpAddr>,
    connect_timeout: Option<Duration>,
    sent: Option<Arc<Mutex<SentTap>>>,
    /// The offscreen surface the model's ink goes to; every attempt draws on the same one.
    overlay: FakeOverlay,
    store: Option<Store>,
    /// The host's pushed samples: each attempt reads them through a source of its own.
    audio: Option<crate::audio::Samples>,
    effort: Option<crate::config::Effort>,
    frame_rate: u32,
}

impl Parts {
    fn new(config: Config) -> Self {
        Self {
            surface: config.surface,
            input: config.input,
            credentials: config.credentials,
            endpoint: config.endpoint,
            address: config.address,
            connect_timeout: config.connect_timeout,
            sent: config.sent.map(|tap| Arc::new(Mutex::new(tap))),
            overlay: config.labels.map_or_else(FakeOverlay::default, |tap| FakeOverlay::with_labels(Arc::new(Mutex::new(tap)))),
            store: config.store,
            audio: config.audio,
            effort: config.effort,
            frame_rate: config.frame_rate,
        }
    }

    fn store_dir(&self) -> Option<&std::path::Path> {
        self.store.as_ref().map(Store::dir)
    }

    /// The engine's deps for an attempt: the surface's pictures as the video, the host's sink as
    /// the executor, the host's pushed samples as the audio up (no down lane: the model has no
    /// voice), the store (or memory), no hooks, no desktop watch, no recording. Also the saved
    /// items the attempt offers.
    ///
    /// Each attempt gets a fresh source over the one queue the host pushes into, so a call made
    /// again after a refused history still hears the same [`crate::AudioIn`].
    fn deps(&mut self, step: Option<Fallback>) -> Result<(SessionDeps, u64), Error> {
        let Size { width, height } = self.surface.picture_size();
        let mut profile = Profile::macos_recorded().map_err(|e| Error::new(ErrorKind::Internal, format!("the request profile: {e}")))?;
        profile.screen = portos_skydive_transport::profile::Size { width, height };
        if let Some(effort) = self.effort {
            profile.set_reasoning_effort(effort);
        }
        if let Some(endpoint) = &self.endpoint {
            endpoint.clone_into(&mut profile.endpoint);
        }
        let mut transport = Str0mConfig::from_profile(&profile);
        transport.host = self.address;
        if let Some(timeout) = self.connect_timeout {
            transport.connect_timeout = timeout;
        }
        let input = (self.input)(self.surface.size())?;
        let credentials = self.credentials.source()?;
        let mut pictures = SurfacePictures::new(self.surface.shared.clone(), self.frame_rate);
        pictures.tap = self
            .sent
            .clone()
            .map(|tap| Box::new(move |unit: &[u8], key: bool| (tap.lock().unwrap_or_else(PoisonError::into_inner))(unit, key)) as SentTap);
        let (init, mut store) = match &mut self.store {
            Some(saved) => saved.for_call(&profile)?,
            None => (profile.first_run_init(1), portos_skydive_session::edge::StoreStart::memory()),
        };
        if step.is_some() {
            store.notice = store.notice.or(Some(portos_skydive_session::edge::store::StoreNotice::HistoryRefused));
        }
        let offered = init.history.remaining_items;
        let deps = SessionDeps {
            overlay: Some(Box::new(self.overlay.clone())),
            init,
            store,
            media: Box::new(PicturesLane::new(profile.screen, Box::new(pictures)).with_frame_rate(self.frame_rate)),
            transport,
            profile,
            credentials,
            quiet: QuietPeriods::default(),
            slow_action_threshold_ms: portos_skydive_session::latency::DEFAULT_SLOW_ACTION_MS,
            input,
            hooks: Box::new(portos_skydive_session::edge::hooks::NoHooks),
            desktop: Box::new(portos_skydive_session::edge::desktop::NoDesktop),
            audio: self.audio.as_ref().map(|samples| Box::new(SourceAudio(Box::new(samples.0.again()))) as Box<dyn AudioStart>),
            output: OutputOptions::default(),
        };
        Ok((deps, offered))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_clones_keep_the_first_stop_time() {
        let stop = Stop::new();
        let other = stop.clone();
        assert_eq!(stop.stopped_at(), None);
        assert!(!other.is_stopped());

        let before = Instant::now();
        other.stop();
        let after = Instant::now();
        assert!(stop.is_stopped());
        let first = stop.stopped_at().unwrap();
        assert!((before..=after).contains(&first));

        let late = stop.clone();
        stop.stop();
        assert_eq!(other.stopped_at(), Some(first));
        assert_eq!(late.stopped_at(), Some(first));
    }
}
