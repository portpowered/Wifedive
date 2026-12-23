//! W7: one Skydive session, end to end (wire plan "Startup and shutdown"). [`Session::start`] makes
//! the offer, POSTs it on `skydive-signal`, starts the transport, then the input lane, the pump,
//! the media lane and the loop; a failure unwinds what already started. Real input reaches the
//! executor's epoch and the core's Guard through the hooks lane, started beside the input lane.
//! The [`SessionHandle`] says things, reads the status and ends the call gracefully: `UserStop`
//! through the UI ring, then the stop flag.
//!
//! Nothing here logs an id, a token, a header or SDP: the one connect line has times only, the end
//! line labels and counts only (I13).

mod handle;
mod refusal;
mod release;
mod run;
mod threads;

use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::sync_channel;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use portos_jsonrpc::{ErrorCode, RpcError, error_codes};
use portos_skydive_core::ids::Epoch;
use portos_skydive_core::input::InputKind;
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::schedule::{Schedule, SessionConfig};
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_transport::SkydiveError;
use portos_skydive_transport::connect::ConnectTimings;
use portos_skydive_transport::credentials::CredentialSource;
use portos_skydive_transport::profile::{Profile, SessionInit};
use portos_skydive_transport::signalling::{Answer, PostStamps, SignallingClient};
use portos_skydive_transport::str0m_transport::{Str0mConfig, Str0mTransport};
use portos_skydive_transport::transport::{Link, LinkStats, Transport};
use serde_json::json;

use crate::clock::SessionClock;
use crate::edge::JoinError;
use crate::edge::audio::{AudioCtx, AudioEdge, AudioInbox, AudioStart, AudioView};
use crate::edge::desktop::{DesktopCtx, DesktopLane, DesktopStart};
use crate::edge::hooks::{HookLane, HookStart};
use crate::edge::input::{InputLane, InputStart, InstantMap};
use crate::edge::job::SLOTS;
use crate::edge::overlay::{self, OverlayThread};
use crate::edge::transport::{Counts, Pump, Timeline, TransportSink, lifecycle};
use crate::edge::ui::{UiCell, UiSink};
use crate::edge::{
    Assemblies, FramePool, InspectCell, InspectSink, JobDeps, JobLane, JobSink, LoopClock, MediaCounts, MediaCtx, MediaSignals, MediaStart,
    OsClock, Sinks, Store, StoreDeps, StoreLane, StoreSink, StoreStart, UiIn,
};
use crate::rings::InRing;
use crate::rings::{Rings, Senders, TransportTx};
use crate::run_loop::Loop;
use crate::trace::Output;
use run::Run;

pub use crate::trace::Options as OutputOptions;
pub use handle::{SessionHandle, SessionReport, SessionStatus, Watch};
pub use refusal::RefusalWatch;
pub use threads::unjoined_threads;
pub(crate) use threads::{Count, Counted, Worker};

/// The thread the offer is sent on.
pub const SIGNAL_THREAD: &str = "skydive-signal";
/// How long a graceful stop waits for the core to close before it stops the loop.
pub const STOP_GRACE: Duration = Duration::from_secs(2);
/// How often a stop retries a full UI ring.
const RETRY: Duration = Duration::from_millis(5);
/// How long the session waits for the job and store threads once the loop has ended: they end as
/// soon as their queues are empty, so only a stuck one waits this long.
const LANE_JOIN: Duration = Duration::from_secs(5);

/// What a session needs.
pub struct SessionDeps {
    /// The granted desktop overlay or a recording offscreen surface.
    pub overlay: Option<Box<dyn overlay::OverlayStart>>,
    /// The recorded request shape and the endpoint.
    pub profile: Profile,
    pub credentials: Arc<dyn CredentialSource>,
    /// The transport's shape and connect budget (`Str0mConfig::from_profile`).
    pub transport: Str0mConfig,
    /// What this session sends, including any saved state. Its context's first line gets the
    /// media lane's picture sizes.
    pub init: SessionInit,
    /// Where the session's memory updates are kept (plan W14), and
    /// the notice opening it gave; `StoreStart::memory()` for a call that keeps nothing.
    pub store: StoreStart,
    pub quiet: QuietPeriods,
    pub slow_action_threshold_ms: u32,
    /// The video lane that will run (`MediaLane::synthetic` in M2).
    pub media: Box<dyn MediaStart>,
    /// The executor the model's commands run on (`edge::input::SinkLane`).
    pub input: Box<dyn InputStart>,
    /// The source of the user's real input (the desktop's `desktop_edges::WindowsHooks`); it bumps the executor's
    /// epoch.
    pub hooks: Box<dyn HookStart>,
    /// The session watch (the desktop's `desktop_edges::OsDesktop`: lock, logoff, secure desktop), or none
    /// (`NoDesktop`) for a call whose input goes to a fake desktop.
    pub desktop: Box<dyn DesktopStart>,
    /// The microphone and speaker (`skydive-windows`' `audio::SystemAudio`); `None`: a call without audio.
    pub audio: Option<Box<dyn AudioStart>>,
    /// Local recording and diagnostic outputs for this call.
    pub output: OutputOptions,
}

fn recording_credentials(
    output: Option<&Output>,
    init: &SessionInit,
    offer: &str,
    credentials: Arc<dyn CredentialSource>,
) -> Arc<dyn CredentialSource> {
    if let Some(output) = output {
        output.session_init(init);
        output.sdp(offer);
        output.credentials(credentials)
    } else {
        credentials
    }
}

fn record_answer(output: Option<&Output>, answer: &Answer, transport: &mut Str0mTransport) {
    #[cfg(feature = "test-util")]
    crate::edge::transport::tap::attach_wire(transport);
    if let Some(output) = output {
        output.session_id(&answer.session_id);
        output.sdp(&answer.sdp);
        if let Some(tap) = output.tap() {
            transport.observe(move |event| crate::edge::transport::tap::observe_wire(&tap, event));
        }
    }
}

/// Starts sessions.
pub struct Session;

/// A one-use offer and answer, including the time the response body arrived.
pub struct Reservation<F> {
    #[cfg(feature = "test-util")]
    pub answer_body: Option<Instant>,
    pub activate: F,
}

impl Session {
    /// Connects a session and starts its threads. Returns once the transport is starting: the data
    /// channel and `session.created` follow, in [`SessionHandle::status`].
    ///
    /// **It blocks** for the POST (its own thread, joined here) and the thread starts. From async
    /// code, call it inside `tokio::task::spawn_blocking(move || Session::start(deps))`: the deps and
    /// the result are `Send + 'static` for that.
    ///
    /// # Errors
    /// `SkydiveError`'s, typed: before the POST they are retry-safe; a POST that may have reached
    /// the server and got no usable answer is `OFFER_OUTCOME_UNKNOWN`; after the answer, `TRANSPORT`.
    pub fn start(deps: SessionDeps) -> Result<SessionHandle, RpcError> {
        Self::start_with_timings(deps, &mut ConnectTimings::default(), None)
    }

    /// [`Self::start`], recording where the connect's time went in `timings`; `checkpoint` hears
    /// each of the call's checkpoints (the host's call-history entry).
    ///
    /// # Errors
    /// As [`Self::start`].
    pub fn start_with_timings(
        deps: SessionDeps,
        timings: &mut ConnectTimings,
        checkpoint: Option<std::sync::mpsc::SyncSender<()>>,
    ) -> Result<SessionHandle, RpcError> {
        (Self::prepare(deps, timings, checkpoint)?.activate)()
    }

    /// M5 probe only. Keep the answer together with its pending offer, ICE socket
    /// and store lock. Consuming the reservation once performs no more signalling.
    #[cfg(feature = "test-util")]
    pub fn reserve(deps: SessionDeps) -> Result<Reservation<impl FnOnce() -> Result<SessionHandle, RpcError>>, RpcError> {
        Self::prepare(deps, &mut ConnectTimings::default(), None)
    }

    fn prepare(
        deps: SessionDeps,
        timings: &mut ConnectTimings,
        checkpoint: Option<std::sync::mpsc::SyncSender<()>>,
    ) -> Result<Reservation<impl FnOnce() -> Result<SessionHandle, RpcError> + use<>>, RpcError> {
        let overlay = deps.overlay.map(|o| o.start(deps.profile.screen)).transpose().map_err(|_| OVERLAY_UNAVAILABLE.to_rpc_error())?;
        let origin = Instant::now();
        let clock = SessionClock::sample();
        let loop_clock: Arc<dyn LoopClock> = Arc::new(OsClock::new(clock));
        let (screen, inspect) = deps.media.sizes();
        let init = deps.profile.with_sizes(deps.init, screen, inspect);
        let budget = deps.transport.connect_timeout;
        let rpc = |e: SkydiveError| e.to_rpc_error();
        let mut transport = Str0mTransport::new(deps.transport).map_err(rpc)?;
        let offer = transport.offer().map_err(rpc)?;
        let offered = Instant::now();
        timings.offer_built = Some(offered.duration_since(origin));
        let t_offer = loop_clock.now();
        let body = deps.profile.request_body(&init, &offer).map_err(rpc)?;
        let output = Output::start(deps.output, origin)?;
        let credentials = recording_credentials(output.as_ref(), &init, &offer, deps.credentials);
        let (result, post) = signal(deps.profile, credentials, body);
        if let Some(tap) = output.as_ref().and_then(Output::tap) {
            tap.signal(offered, post);
        }
        let timeline = Arc::new(Timeline::new(origin, offered, post, budget));
        *timings = timeline.timings();
        let answer = result.map_err(|e| {
            timeline.log(); // where a failed POST's time went
            e.to_rpc_error()
        })?;
        record_answer(output.as_ref(), &answer, &mut transport);
        let lifecycle = lifecycle(t_offer, loop_clock.now(), &init, &answer.session_id);
        let activate = move || {
            let link = Box::new(transport).start(&answer.sdp).map_err(rpc)?;
            let mut schedule = Schedule::new(SessionConfig { seed: seed(), epoch: Epoch(0), lifecycle, quiet: deps.quiet });
            schedule.require_overlay_ack();
            timeline.note_session_id(&answer.session_id);
            launch(Launch {
                link,
                schedule,
                clock,
                loop_clock,
                timeline,
                media: deps.media,
                input: deps.input,
                hooks: deps.hooks,
                audio: deps.audio,
                slow_action_threshold_ms: deps.slow_action_threshold_ms,
                desktop: deps.desktop,
                overlay,
                output,
                store: deps.store,
                checkpoint,
            })
        };
        Ok(Reservation {
            #[cfg(feature = "test-util")]
            answer_body: post.answer_body,
            activate,
        })
    }
}

// `Session::start` runs on a blocking thread and its handle is kept by an async caller.
const _: () = {
    const fn is_send<T: Send + 'static>() {}
    is_send::<SessionDeps>();
    is_send::<Result<SessionHandle, RpcError>>();
};

/// The event-id seed: the core has no randomness of its own.
fn seed() -> u128 {
    let s = RandomState::new();
    (u128::from(s.hash_one(1u8)) << u64::BITS) | u128::from(s.hash_one(2u8))
}

/// POSTs the offer on its own thread with a current-thread runtime (`start` may be called from a
/// runtime's thread, where blocking on another would panic). The stamps come back either way.
fn signal(profile: Profile, credentials: Arc<dyn CredentialSource>, body: Vec<u8>) -> (Result<Answer, SkydiveError>, PostStamps) {
    let post = move || {
        let mut stamps = PostStamps::default();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
        let result = match runtime {
            Err(e) => Err(SkydiveError::Setup(format!("the signalling runtime: {e}"))),
            Ok(runtime) => match SignallingClient::new(profile) {
                Err(e) => Err(e),
                Ok(client) => runtime.block_on(client.post_offer_stamped(credentials.as_ref(), body, &mut stamps)),
            },
        };
        (result, stamps)
    };
    let thread = match thread::Builder::new().name(SIGNAL_THREAD.into()).spawn(post) {
        Ok(thread) => thread,
        Err(e) => return (Err(SkydiveError::Setup(format!("the signalling thread: {e}"))), PostStamps::default()),
    };
    match Counted::new(thread).finish(JoinHandle::join) {
        Ok(stamped) => stamped,
        // It may have sent the offer: the server may hold a session.
        Err(_) => (Err(SkydiveError::OutcomeUnknown("the signalling thread failed".into(), Some("POST"))), PostStamps::default()),
    }
}

/// The job and store threads (`skydive-job`, `skydive-store`), counted as one group in
/// [`unjoined_threads`]. Each ends once the loop's sink for it is dropped; dropped unjoined (an
/// unwound start), they are joined then. A job past [`LANE_JOIN`] stays counted. A writer past
/// that deadline still owns its store and holds the group count until it exits.
struct Lanes {
    job: Option<JobLane>,
    store: Option<StoreLane<Box<dyn Store>>>,
    count: Option<Arc<Count>>,
}

impl Lanes {
    /// Starts both threads; the loop's sinks for them come back with them. A failure names the
    /// thread that did not start.
    fn spawn(
        job_ring: InRing<InputKind>,
        store_ring: InRing<InputKind>,
        pool: FramePool,
        store: Box<dyn Store>,
    ) -> Result<(Self, JobSink, StoreSink), (&'static str, std::io::Error)> {
        let assemblies = Assemblies::new();
        let (job, job_sink) = JobLane::spawn(JobDeps { job_ring, assemblies: assemblies.clone(), slots: SLOTS }).map_err(|e| ("job", e))?;
        let count = Arc::new(Count::new());
        let mut lanes = Self { job: Some(job), store: None, count: Some(count.clone()) };
        match StoreLane::spawn_with_guard(StoreDeps { store_ring, assemblies, pool }, store, count) {
            Ok((store, store_sink)) => {
                lanes.store = Some(store);
                Ok((lanes, job_sink, store_sink))
            }
            Err(e) => {
                drop(job_sink); // then `lanes` joins the job thread
                Err(("store", e))
            }
        }
    }

    /// `transport`, decoding chunks into the job's slots as the pump sends them.
    fn chunks(&self, transport: TransportTx) -> TransportTx {
        match &self.job {
            Some(job) => transport.with_chunks(job.decoder()),
            None => transport,
        }
    }

    /// Joins both threads; their sinks must be gone. Logs a thread that did not end.
    fn finish(mut self) {
        self.join();
    }

    fn join(&mut self) {
        let job = self.job.take().map(|j| j.join(LANE_JOIN));
        let store = self.store.take().map(|s| s.join(LANE_JOIN).map(drop));
        for (name, result) in [("job", job), ("store", store)] {
            if let Some(Err(e)) = result {
                tracing::warn!("skydive session: the {name} thread did not end: {e:?}");
            }
        }
        if job == Some(Err(JoinError::Timeout)) {
            std::mem::forget(self.count.take()); // no completion guard on the job thread
        }
    }
}

impl Drop for Lanes {
    fn drop(&mut self) {
        self.join();
    }
}

/// Everything the threads need once the answer is in.
struct Launch {
    link: Link,
    schedule: Box<Schedule>,
    clock: SessionClock,
    loop_clock: Arc<dyn LoopClock>,
    timeline: Arc<Timeline>,
    media: Box<dyn MediaStart>,
    input: Box<dyn InputStart>,
    hooks: Box<dyn HookStart>,
    desktop: Box<dyn DesktopStart>,
    overlay: Option<OverlayThread>,
    audio: Option<Box<dyn AudioStart>>,
    slow_action_threshold_ms: u32,
    output: Option<Output>,
    store: StoreStart,
    checkpoint: Option<std::sync::mpsc::SyncSender<()>>,
}

/// The audio lane's thread and what it shows, when the session has one.
type AudioRun = (Worker<()>, Arc<AudioView>);

/// Starts the audio lane (wire Task 24b), if the session has one: before the pump, which hands it
/// the server's packets through the returned inbox. Its thread opens the devices itself.
fn start_audio(audio: Option<Box<dyn AudioStart>>, ctx: AudioCtx) -> Result<(Option<AudioRun>, Option<AudioInbox>), RpcError> {
    let Some(audio) = audio else { return Ok((None, None)) };
    let stop = ctx.stop.clone();
    let edge = AudioEdge::spawn(audio, ctx).map_err(|e| not_started("audio", &e))?;
    Ok((Some((Worker::new(edge.thread, stop), edge.view)), Some(edge.inbox)))
}

/// After the answer a session may exist: a thread that will not start is `TRANSPORT`, not retry-safe.
fn not_started(what: &str, e: &std::io::Error) -> RpcError {
    SkydiveError::Transport(format!("the {what} thread did not start: {e}")).to_rpc_error()
}

/// Each low-rate diagnostics lane can have a small burst outstanding without delaying the call.
const DIAGNOSTIC_QUEUE: usize = 256;

/// Starts the input lane, the hooks, the session watch, the audio lane, the job and store lanes,
/// the pump (which decodes chunks into the job's slots), the media lane and the loop, in that order; a failure stops what started (the input lane last: it is
/// dropped after the others).
fn launch(l: Launch) -> Result<SessionHandle, RpcError> {
    let rings = Rings::new(&l.loop_clock);
    launch_with_rings(l, rings)
}

fn launch_with_rings(mut l: Launch, (senders, rings): (Senders, Rings)) -> Result<SessionHandle, RpcError> {
    let Senders { transport, transport_failure, capture, ui, executor, job, store, hooks } = senders;
    let origin = InstantMap::sample(l.loop_clock.as_ref());
    let overlay_sink = overlay::sink(l.overlay.as_mut(), executor.clone(), l.loop_clock.clone());
    // First: the executor releases anything held before a command can reach it.
    let mut lane = l.input.start(executor, origin).map_err(|e| not_started("input", &e))?;
    if let Some(overlay) = &l.overlay {
        lane.connect_spotlight(overlay).map_err(|e| not_started("input", &e))?;
    }
    let output = l.output.as_ref().and_then(Output::tap);
    let (observer, latency, (latency_cell, perf), speech_tx, media_counts) =
        start_latency(&mut l.link, &mut lane, &l.loop_clock, origin, l.slow_action_threshold_ms, l.clock, output)?;
    let input = Counted::new(lane);
    let hooks = start_hooks(l.hooks, &input, hooks, origin, l.overlay.as_ref())?;
    let desktop = start_desktop(l.desktop, &input, &ui, overlay::revocation(l.overlay.as_ref()))?;
    let (counts, signals) = (Arc::new(Counts::default()), MediaSignals::default());
    let (link_tx, link_counts) = (l.link.sender(), l.link.stats_handle());
    let mut audio_ctx = AudioCtx::new(link_tx.clone(), l.clock, l.loop_clock.clone(), signals.clone()).with_speech(speech_tx);
    audio_ctx.recording = l.output.as_ref().and_then(Output::tap);
    let (audio, inbox) = start_audio(l.audio, audio_ctx)?;
    // The store builds history frames into the pool; the transport sink sends them from it.
    let pool = FramePool::new();
    // Bindings drop in reverse: on a later failure the sinks go before `lanes` joins its threads.
    let (lanes, job_sink, store_sink) = Lanes::spawn(job, store, pool.clone(), l.store.store).map_err(|(lane, e)| not_started(lane, &e))?;
    let transport = lanes.chunks(transport);
    let pump = start_pump(l.link, (transport, transport_failure), origin, l.timeline.clone(), signals.clone(), counts.clone(), inbox)?;
    let inspect = Arc::new(InspectCell::default());
    let ctx = MediaCtx {
        link: link_tx.clone(),
        marks: capture,
        clock: l.clock,
        time: l.loop_clock.clone(),
        signals,
        inspect: inspect.clone(),
        counts: media_counts.clone(),
        stop: Arc::new(AtomicBool::new(false)),
        release: input.release_handle(),
    };
    let media = start_media(l.media, ctx)?;
    let cell = Arc::new(UiCell::default());
    let transport = TransportSink::new(link_tx, counts.clone(), pool).with_timing();
    let ui_sink = UiSink::new(cell.clone(), l.timeline.clone(), l.checkpoint.clone());
    let sinks = loop_sinks(transport, &input, inspect, job_sink, store_sink, ui_sink, overlay_sink);
    let lp = Loop::new(l.schedule, l.loop_clock, rings, sinks).with_latency(observer, origin).with_checkpoint(l.checkpoint);
    let watch = Watch {
        cell,
        timeline: l.timeline,
        stats: lp.stats(),
        counts,
        link_counts,
        flags: desktop.flags(),
        ink_drawn: l.overlay.as_ref().map(|overlay| overlay.ink_drawn.clone()),
        audio: audio.as_ref().map(|a| a.1.clone()),
        media: media_counts,
        hooks: hooks.stats_reader(),
        notice: l.store.notice,
        latency: latency_cell,
        perf,
        output: l.output.as_ref().map(Output::view),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (done_tx, done) = sync_channel::<()>(1);
    let run = Run { lp, lanes, stop, done: done_tx, overlay: l.overlay, media, audio, pump, watch, output: l.output, latency };
    run.start(ui, done, input, hooks, desktop)
}

fn loop_sinks(
    transport: TransportSink,
    input: &InputLane,
    inspect: Arc<InspectCell>,
    job: JobSink,
    store: StoreSink,
    ui: UiSink,
    overlay: Box<dyn crate::edge::EffectSink>,
) -> Sinks {
    Sinks {
        transport: Box::new(transport),
        executor: Box::new(input.sink()),
        capture: Box::new(InspectSink::new(inspect)),
        overlay,
        store: Box::new(store),
        job: Box::new(job),
        ui: Box::new(ui),
    }
}

type Diagnostics = (
    crate::latency::Observer,
    Worker<crate::latency::LatencySummary>,
    (crate::latency::Cell, crate::perf::Perf),
    portos_skydive_transport::timing::ObservationSender<crate::latency::speech::Audio>,
    Arc<MediaCounts>,
);

fn start_latency(
    link: &mut Link,
    lane: &mut InputLane,
    clock: &Arc<dyn LoopClock>,
    origin: InstantMap,
    threshold: u32,
    clock_map: SessionClock,
    tap: Option<crate::trace::Tap>,
) -> Result<Diagnostics, RpcError> {
    let (speech_tx, speech) = portos_skydive_transport::timing::observations(DIAGNOSTIC_QUEUE);
    let mut latency = crate::latency::Collector::new(origin, link.take_timing(), lane.take_timing(), Some(speech), threshold);
    let (tx, rx) = portos_skydive_transport::timing::observations(DIAGNOSTIC_QUEUE);
    let (predictions_tx, predictions) = portos_skydive_transport::timing::observations(DIAGNOSTIC_QUEUE);
    let mut counts = MediaCounts::default();
    counts.changes.0 = Some(tx);
    counts.predictions.0 = Some(predictions_tx);
    latency.e2e.connect(clock_map, origin, tap, rx);
    latency.e2e.connect_predictions(predictions);
    let cells = (latency.cell.clone(), latency.e2e.perf());
    let (observer, latency) = crate::latency::start(latency, clock.clone())
        .map_err(|_| SkydiveError::OutcomeUnknown("the local latency thread did not start".into(), None).to_rpc_error())?;
    Ok((observer, latency, cells, speech_tx, Arc::new(counts)))
}

/// Starts the session watch (wire Task 19) on the executor's release handle and the UI ring: a
/// lock releases held input from its thread at once, then ends the call through the ring.
fn start_desktop(
    start: Box<dyn DesktopStart>,
    input: &InputLane,
    ui: &InRing<UiIn>,
    overlay: Option<overlay::Revocation>,
) -> Result<Counted<DesktopLane>, RpcError> {
    let ctx = DesktopCtx { release: input.release_handle(), ui: ui.clone(), overlay };
    start.start(ctx).map(Counted::new).map_err(|e| SkydiveError::Transport(format!("the session watch did not start: {e}")).to_rpc_error())
}

/// Starts the pump: the link's reports to the loop's transport ring, its audio to the audio lane.
fn start_pump(
    link: Link,
    rings: (TransportTx, InRing<portos_skydive_core::overflow::Overflow>),
    origin: InstantMap,
    timeline: Arc<Timeline>,
    signals: MediaSignals,
    counts: Arc<Counts>,
    audio: Option<AudioInbox>,
) -> Result<Worker<LinkStats>, RpcError> {
    let stop = Arc::new(AtomicBool::new(false));
    let (ring, failure) = rings;
    let pump = Pump { link, ring, failure, origin, timeline, signals, counts, stop: stop.clone(), audio };
    pump.spawn().map(|thread| Worker::new(thread, stop)).map_err(|e| not_started("pump", &e))
}

/// Starts the video lane. Its context holds the executor's release handle: a display change
/// releases held input before the loop hears of the new display (wire Task 18).
fn start_media(start: Box<dyn MediaStart>, ctx: MediaCtx) -> Result<Worker<()>, RpcError> {
    let stop = ctx.stop.clone();
    start.start(ctx).map(|thread| Worker::new(thread, stop)).map_err(|e| not_started("media", &e))
}

/// Starts the source of real input on the executor's epoch (wire Task 17): it stops a command at
/// its next step without the loop. The hooks ring routes review controls to Review and other input to Guard. Like
/// the input lane, it is joined off the loop thread, after the loop.
fn start_hooks(
    start: Box<dyn HookStart>,
    input: &InputLane,
    ring: InRing<InputKind>,
    origin: InstantMap,
    overlay: Option<&OverlayThread>,
) -> Result<Counted<HookLane>, RpcError> {
    let painted = overlay.map_or_default(|o| o.painted_review.clone());
    HookLane::with_review(start, input.epoch(), ring, origin, painted)
        .map(Counted::new)
        .map_err(|e| SkydiveError::Transport(format!("input hooks could not be installed: {e}")).to_rpc_error())
}

/// A close reason's label for a log line: the server's reason id stays out.
const fn reason_label(r: CloseReason) -> &'static str {
    match r {
        CloseReason::UserStop => "user stop",
        CloseReason::Hangup => "hangup",
        CloseReason::ProtocolError => "protocol error",
        CloseReason::ClientOverloaded(_) => "client overloaded",
        CloseReason::StoreUnreadable => "store unreadable",
        CloseReason::ConnectionLost | CloseReason::TransportOverflow(_) => "connection lost",
        CloseReason::HandshakeTimeout(_) => "handshake timeout",
        CloseReason::Server(_) => "server",
    }
}

/// The call's overlay could not start (`SessionDeps::overlay`, or the desktop's native window), so
/// the call is not started.
pub const OVERLAY_UNAVAILABLE: Refusal = Refusal {
    code: error_codes::UNAVAILABLE,
    reason: "OVERLAY_UNAVAILABLE",
    message: "the call was not started: the ink overlay could not be created",
};

/// A refusal, typed (`data.type`, `data.reason`). Its reasons are listed in
/// `docs/reference/errors.md` (the docs test reads the reason literals in this crate's top-level files).
pub struct Refusal {
    pub code: ErrorCode,
    pub reason: &'static str,
    pub message: &'static str,
}

impl Refusal {
    /// The refusal as a JSON-RPC error, with `data.reason` (and `data.type` for `INVALID_PARAMS`).
    #[must_use]
    pub fn to_rpc_error(&self) -> RpcError {
        let e = RpcError::new(self.code, self.message);
        // `RpcError::new` types the Port OS codes; the JSON-RPC one is typed here.
        let e = if self.code == error_codes::INVALID_PARAMS { e.with_data("type", json!("INVALID_PARAMS")) } else { e };
        e.with_data("reason", json!(self.reason))
    }
}

/// The UI ring is full: the loop is behind. Nothing was sent; retry in a moment.
pub(crate) const BUSY: Refusal =
    Refusal { code: error_codes::OVERLOADED, reason: "SKYDIVE_BUSY", message: "the call is busy; try again in a moment" };
/// The loop has ended: there is no call to speak into.
pub const CALL_ENDED: Refusal = Refusal { code: error_codes::UNAVAILABLE, reason: "SKYDIVE_CALL_ENDED", message: "the call has ended" };
/// A secure desktop (a UAC prompt, the sign-in screen) stayed up for `edge::desktop::SECURE_WAIT`:
/// the call ended (CX C5).
pub const SECURE_DESKTOP: Refusal = Refusal {
    code: error_codes::UNAVAILABLE,
    reason: "SECURE_DESKTOP",
    message: "the call ended: a secure desktop (an administrator prompt or the sign-in screen) stayed up for 30 seconds",
};

/// The granted display went away during the call: the call ended; the droid shows Choose a screen.
pub const DISPLAY_LOST: Refusal = Refusal {
    code: error_codes::DENIED,
    reason: "DISPLAY_GRANT_REQUIRED",
    message: "the call ended: the display it acts on was disconnected; choose a screen",
};

/// The computer went to sleep during the call: held input was let go and the call ended, as a lock
/// ends it. No card: the user did it. Nothing reconnects on resume.
pub const SUSPENDED: Refusal = Refusal {
    code: error_codes::UNAVAILABLE,
    reason: "SKYDIVE_SUSPENDED",
    message: "the call ended: the computer went to sleep; start a new call",
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_are_typed() {
        let busy = BUSY.to_rpc_error();
        assert_eq!((busy.code, busy.kind()), (error_codes::OVERLOADED, Some("OVERLOADED")));
        assert_eq!(busy.data.as_ref().and_then(|d| d["reason"].as_str()), Some("SKYDIVE_BUSY"));
        let ended = CALL_ENDED.to_rpc_error();
        assert_eq!((ended.code, ended.kind()), (error_codes::UNAVAILABLE, Some("UNAVAILABLE")));
        assert_eq!(ended.data.as_ref().and_then(|d| d["reason"].as_str()), Some("SKYDIVE_CALL_ENDED"));
    }

    /// The refusals for the session watch's own end reasons carry those reasons.
    #[test]
    fn the_watch_refusals_match_its_end_reasons() {
        use crate::edge::desktop::{DISPLAY_LOST_END, SECURE_DESKTOP_END, SUSPENDED_END};
        assert_eq!([SECURE_DESKTOP.reason, DISPLAY_LOST.reason, SUSPENDED.reason], [SECURE_DESKTOP_END, DISPLAY_LOST_END, SUSPENDED_END]);
        let e = SUSPENDED.to_rpc_error();
        assert_eq!((e.code, e.kind()), (error_codes::UNAVAILABLE, Some("UNAVAILABLE")));
    }

    #[test]
    fn a_counted_value_is_counted_until_dropped() {
        // Other tests in this binary start sessions too: only this one's own count is checked.
        let c = Counted::new(());
        assert!(c.finish(|()| unjoined_threads()) >= 1, "counted while it is being finished");
    }
}

#[cfg(test)]
#[path = "session/overflow/tests.rs"]
pub(crate) mod session_tests;
