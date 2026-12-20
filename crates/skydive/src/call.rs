//! Starting a call, talking to it, watching it and ending it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use portos_skydive::edge::PicturesLane;
use portos_skydive::edge::store::fallback::{self, Fallback};
use portos_skydive::session::{OutputOptions, Session, SessionDeps, SessionHandle, SessionStatus};
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::latency::Stage;
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_core::wire::types::TextSource;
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
/// How long after its history frames went out a call may still be refused: the live server's
/// refusal came 50 to 100 ms after them (as the engine's worker waits).
const REFUSAL_WAIT: Duration = Duration::from_millis(300);
/// How long an open call that offered history waits for the server to ask for it: it asks at once.
const REQUEST_WAIT: Duration = Duration::from_secs(1);
/// How often a refusal wait looks again (history frames are no status change).
const LOOK: Duration = Duration::from_millis(20);
/// How long a refused attempt may take to end and let its store go.
const STOP_WAIT: Duration = Duration::from_secs(5);
/// The server's close code for a refused history.
const PROTOCOL_ERROR: &str = "protocol_error";

/// Ends a [`run`] from another thread.
#[derive(Debug, Clone, Default)]
pub struct Stop(Arc<AtomicBool>);

impl Stop {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stop(&self) {
        self.0.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.0.load(Ordering::Acquire)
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
    /// Why it ended, once it has: `user_stop`, `hangup`, `connection_lost`, `server`, ...
    pub reason: Option<String>,
    /// Where the time of an action goes, once the call has some.
    pub timing: Timing,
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
pub struct Call {
    handle: Option<SessionHandle>,
    last: Status,
    connect: Option<Duration>,
    notice: Option<StoreNotice>,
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
/// have reached the server), `Transport`, `StoreInUse` (another run took the store).
pub fn start(config: Config) -> Result<Call, Error> {
    let started = Instant::now();
    let instructions = config.instructions.clone();
    let open_timeout = config.connect_timeout.unwrap_or(OPEN_TIMEOUT);
    let mut parts = Parts::new(config);
    let mut step: Option<Fallback> = None;
    loop {
        let (deps, offered) = parts.deps(step)?;
        let handle = Session::start(deps)?;
        if let Err(e) = open(&handle, open_timeout) {
            drop(handle.stop());
            return Err(e);
        }
        let next = parts.store.as_ref().and_then(|_| next_step(step, offered));
        if let Some(next) = next {
            let ended = await_refusal(&handle);
            if refused(&ended) {
                drop(handle.stop());
                fall_back(parts.store_dir(), next)?;
                tracing::warn!(step = ?next, "skydive: the server refused the saved history; the call starts again");
                step = Some(next);
                continue;
            }
        }
        if let Some(text) = instructions.filter(|t| !t.trim().is_empty()) {
            handle.say(text, TextSource::Typed)?;
        }
        let notice = match step {
            Some(Fallback::WithoutItems) => Some(StoreNotice::HistoryDropped),
            Some(Fallback::Fresh) => Some(StoreNotice::StartedFresh),
            None => handle.status().notice.map(|_| StoreNotice::Unreadable),
        };
        return Ok(Call { handle: Some(handle), last: Status::default(), connect: Some(started.elapsed()), notice });
    }
}

/// Waits for the call to open.
fn open(handle: &SessionHandle, open_timeout: Duration) -> Result<(), Error> {
    let deadline = Instant::now() + open_timeout;
    let mut seen = 0;
    loop {
        let s = handle.status();
        if s.phase == Phase::Open {
            return Ok(());
        }
        if s.ended || s.phase == Phase::Closed {
            let reason = s.reason.map_or("closed", label);
            return Err(Error::new(ErrorKind::Transport, format!("the call ended before it opened ({reason})")));
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(Error::new(ErrorKind::Unavailable, "the call did not open in time"));
        }
        seen = handle.watch().wait_change(seen, deadline - now);
    }
}

/// The fallback a refusal of this attempt would lead to, if one is left: the saved items go
/// first (only when some were offered), then everything.
fn next_step(step: Option<Fallback>, offered_items: u64) -> Option<Fallback> {
    match step {
        None => (offered_items > 0).then_some(Fallback::WithoutItems),
        Some(Fallback::WithoutItems) => Some(Fallback::Fresh),
        Some(Fallback::Fresh) => None,
    }
}

/// Waits while the server may still refuse the offered history: until [`REFUSAL_WAIT`] after the
/// history frames went out, or [`REQUEST_WAIT`] after the call opened if it never asked for them,
/// or the call ended. Returns the status then.
fn await_refusal(handle: &SessionHandle) -> SessionStatus {
    let opened = Instant::now();
    let mut frames_at = None;
    let watch = handle.watch();
    let mut seen = 0;
    loop {
        let s = handle.status();
        let now = Instant::now();
        if s.ended || s.phase != Phase::Open {
            // Wait for the close to finish, so its reason (the server's code) is in.
            let deadline = now + STOP_WAIT;
            let mut s = s;
            while !s.ended && Instant::now() < deadline {
                seen = watch.wait_change(seen, LOOK);
                s = handle.status();
            }
            return s;
        }
        let until = if s.transport.frames_sent > 0 { *frames_at.get_or_insert(now) + REFUSAL_WAIT } else { opened + REQUEST_WAIT };
        if now >= until {
            return s;
        }
        seen = watch.wait_change(seen, LOOK.min(until - now));
    }
}

/// The server ended the call as it refuses a saved history: `protocol_error` after the history
/// frames went out.
fn refused(s: &SessionStatus) -> bool {
    let Some(CloseReason::Server(code)) = s.reason else { return false };
    code.is_none_or(|c| c.as_str() == PROTOCOL_ERROR) && s.transport.frames_sent > 0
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
                return Err(Error::new(
                    ErrorKind::Transport,
                    format!("the server refused the saved history and the store could not be changed ({:?})", e.kind()),
                ));
            }
        }
    }
}

/// Runs a call until the server ends it or `stop` is set, then ends it.
///
/// # Errors
/// As [`start`].
pub fn run(stop: &Stop, config: Config) -> Result<Report, Error> {
    let call = start(config)?;
    while !stop.is_stopped() && !call.is_finished() {
        std::thread::sleep(WATCH); // a poll interval on the host's stop flag
    }
    Ok(call.end())
}

impl Call {
    /// Says `text` to the model, as typed.
    ///
    /// # Errors
    /// `Ended` once the call is over; `Unavailable` when the call is too busy to take it now.
    pub fn say(&self, text: &str) -> Result<(), Error> {
        let handle = self.handle.as_ref().ok_or_else(|| Error::new(ErrorKind::Ended, "the call has ended"))?;
        handle.say(text.to_owned(), TextSource::Typed).map_err(Error::from)
    }

    #[must_use]
    pub fn status(&self) -> Status {
        self.handle.as_ref().map_or_else(|| Status { ended: true, ..self.last.clone() }, |h| status(&h.status()))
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
        self.notice
    }

    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.handle.as_ref().is_none_or(SessionHandle::is_finished)
    }

    /// Ends the call (gracefully, if it is still open) and reports how it went.
    #[must_use]
    pub fn end(mut self) -> Report {
        let Some(handle) = self.handle.take() else { return Report::default() };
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
        if let Some(handle) = self.handle.take() {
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
    }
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
        CloseReason::Server(_) => "server",
    }
}

/// What a call is made of, kept so that a refused attempt can be made again.
struct Parts {
    surface: crate::surface::Surface,
    input: crate::config::MakeInput,
    credentials: crate::credentials::Credentials,
    endpoint: Option<String>,
    loopback: bool,
    connect_timeout: Option<Duration>,
    sent: Option<Arc<Mutex<SentTap>>>,
    store: Option<Store>,
}

impl Parts {
    fn new(config: Config) -> Self {
        Self {
            surface: config.surface,
            input: config.input,
            credentials: config.credentials,
            endpoint: config.endpoint,
            loopback: config.loopback,
            connect_timeout: config.connect_timeout,
            sent: config.sent.map(|tap| Arc::new(Mutex::new(tap))),
            store: config.store,
        }
    }

    fn store_dir(&self) -> Option<&std::path::Path> {
        self.store.as_ref().map(Store::dir)
    }

    /// The engine's deps for an attempt: the surface's pictures as the video, the host's sink as
    /// the executor, the store (or memory), no hooks, no desktop watch, no audio, no recording.
    /// Also the saved items the attempt offers.
    fn deps(&mut self, step: Option<Fallback>) -> Result<(SessionDeps, u64), Error> {
        let Size { width, height } = self.surface.picture_size();
        let mut profile = Profile::macos_recorded().map_err(|e| Error::new(ErrorKind::Internal, format!("the request profile: {e}")))?;
        profile.screen = portos_skydive_transport::profile::Size { width, height };
        if let Some(endpoint) = &self.endpoint {
            endpoint.clone_into(&mut profile.endpoint);
        }
        let mut transport = Str0mConfig::from_profile(&profile);
        if self.loopback {
            transport.host = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        }
        if let Some(timeout) = self.connect_timeout {
            transport.connect_timeout = timeout;
        }
        let input = (self.input)(self.surface.size())?;
        let credentials = self.credentials.source()?;
        let mut pictures = SurfacePictures::new(self.surface.shared.clone());
        pictures.tap = self
            .sent
            .clone()
            .map(|tap| Box::new(move |unit: &[u8], key: bool| (tap.lock().unwrap_or_else(PoisonError::into_inner))(unit, key)) as SentTap);
        let (init, mut store) = match &mut self.store {
            Some(saved) => saved.for_call(&profile)?,
            None => (profile.first_run_init(1), portos_skydive::edge::StoreStart::memory()),
        };
        if step.is_some() {
            store.notice = store.notice.or(Some(portos_skydive::edge::store::StoreNotice::HistoryRefused));
        }
        let offered = init.history.remaining_items;
        let deps = SessionDeps {
            overlay: Some(Box::<portos_skydive::deps::FakeOverlay>::default()),
            init,
            store,
            media: Box::new(PicturesLane::new(profile.screen, Box::new(pictures))),
            transport,
            profile,
            credentials,
            quiet: QuietPeriods::default(),
            slow_action_threshold_ms: portos_skydive::latency::DEFAULT_SLOW_ACTION_MS,
            input,
            hooks: Box::new(portos_skydive::edge::hooks::NoHooks),
            desktop: Box::new(portos_skydive::edge::desktop::NoDesktop),
            audio: None,
            output: OutputOptions::default(),
        };
        Ok((deps, offered))
    }
}
