//! Starting a call, talking to it, watching it and ending it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use portos_skydive::edge::PicturesLane;
use portos_skydive::edge::audio::{AudioStart, SourceAudio};
use portos_skydive::session::{OutputOptions, Session, SessionDeps, SessionHandle, SessionStatus};
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::latency::Stage;
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_transport::Profile;
use portos_skydive_transport::str0m_transport::Str0mConfig;

use crate::config::Config;
use crate::encode::SurfacePictures;
use crate::error::{Error, ErrorKind};
use crate::surface::Size;

/// How long [`start`] waits for the call to open after the connection is set up, by default.
const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
/// How long [`run`] sleeps between looks at its stop flag.
const WATCH: Duration = Duration::from_millis(50);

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
}

/// Connects a call, waits for it to open and sends the instructions as its first message.
///
/// It blocks: call it from a thread of your own (or `spawn_blocking`).
///
/// # Errors
/// `InvalidConfig`, `NotSignedIn`, `Unavailable` (safe to retry), `OutcomeUnknown` (the offer may
/// have reached the server), `Transport`.
pub fn start(config: Config) -> Result<Call, Error> {
    let started = Instant::now();
    let instructions = config.instructions.clone();
    let open_timeout = config.connect_timeout.unwrap_or(OPEN_TIMEOUT);
    let deps = deps(config)?;
    let handle = Session::start(deps)?;
    let deadline = Instant::now() + open_timeout;
    let mut seen = 0;
    loop {
        let s = handle.status();
        if s.phase == Phase::Open {
            break;
        }
        if s.ended || s.phase == Phase::Closed {
            let reason = s.reason.map_or("closed", label);
            drop(handle.stop());
            return Err(Error::new(ErrorKind::Transport, format!("the call ended before it opened ({reason})")));
        }
        let now = Instant::now();
        if now >= deadline {
            drop(handle.stop());
            return Err(Error::new(ErrorKind::Unavailable, "the call did not open in time"));
        }
        seen = handle.watch().wait_change(seen, deadline - now);
    }
    if let Some(text) = instructions.filter(|t| !t.trim().is_empty()) {
        handle.say(text, TextSource::Typed)?;
    }
    Ok(Call { handle: Some(handle), last: Status::default(), connect: Some(started.elapsed()) })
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

/// The engine's deps for `config`: the surface's pictures as the video, the host's sink as the
/// executor, the host's pushed samples as the audio up (no down lane: the model has no voice),
/// memory only, no hooks, no desktop watch, no recording.
fn deps(config: Config) -> Result<SessionDeps, Error> {
    let Size { width, height } = config.surface.picture_size();
    let mut profile = Profile::macos_recorded().map_err(|e| Error::new(ErrorKind::Internal, format!("the request profile: {e}")))?;
    profile.screen = portos_skydive_transport::profile::Size { width, height };
    if let Some(endpoint) = config.endpoint {
        profile.endpoint = endpoint;
    }
    let mut transport = Str0mConfig::from_profile(&profile);
    if config.loopback {
        transport.host = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    }
    if let Some(timeout) = config.connect_timeout {
        transport.connect_timeout = timeout;
    }
    let input = (config.input)(config.surface.size())?;
    let credentials = config.credentials.source()?;
    let mut pictures = SurfacePictures::new(config.surface.shared.clone());
    pictures.tap = config.sent;
    Ok(SessionDeps {
        overlay: Some(Box::<portos_skydive::deps::FakeOverlay>::default()),
        init: profile.first_run_init(1),
        store: portos_skydive::edge::StoreStart::memory(),
        media: Box::new(PicturesLane::new(profile.screen, Box::new(pictures))),
        transport,
        profile,
        credentials,
        quiet: QuietPeriods::default(),
        slow_action_threshold_ms: portos_skydive::latency::DEFAULT_SLOW_ACTION_MS,
        input,
        hooks: Box::new(portos_skydive::edge::hooks::NoHooks),
        desktop: Box::new(portos_skydive::edge::desktop::NoDesktop),
        audio: config.audio.map(|samples| Box::new(SourceAudio(Box::new(samples.0))) as Box<dyn AudioStart>),
        output: OutputOptions::default(),
    })
}
