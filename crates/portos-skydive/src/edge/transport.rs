//! The transport's side of the loop (wire plan, "Effects to IO, IO to inputs"): the pump that
//! feeds the link's [`Inbound`] reports into the transport ring, the sink that hands the core's
//! wire messages and history frames to the link (`transport/sink.rs`), the connect [`Timeline`] status reads, and the lifecycle's config
//! from the request. The only place in the driver that names both the core's and the transport's
//! types for these.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use portos_skydive_core::ids::Revision;
use portos_skydive_core::input::InputKind;
use portos_skydive_core::input::bus::{CloseReason as CoreClose, HandshakeStage};
use portos_skydive_core::overflow::{Overflow, OverflowSource};
use portos_skydive_core::systems::lifecycle::{
    CONNECT_TIMEOUT_NS, CREATED_TIMEOUT_NS, HandshakeIds, HistoryEcho, LifecycleConfig, SessionExpect,
};
use portos_skydive_core::time::MonoTime;
use portos_skydive_transport::SkydiveError;
use portos_skydive_transport::connect::{ConnectTimings, stuck_stage};
use portos_skydive_transport::credentials::Secret;
use portos_skydive_transport::profile::SessionInit;
use portos_skydive_transport::signalling::PostStamps;
use portos_skydive_transport::transport::{CloseReason, Inbound, Link, LinkStats, PhaseStamps};

use super::MediaSignals;
use super::audio::AudioInbox;
use super::input::InstantMap;
use crate::rings::{InRing, SendError, TransportIn, TransportTx};

mod sink;
/// Test hook: a copy of every data-channel text in and out (wire Task 21's live gate).
pub mod tap;
pub mod tools;

use sink::bump;
pub use sink::{Counts, ServerCounts, TransportCounts, TransportSink};

/// The pump thread's name.
pub const PUMP_THREAD: &str = "skydive-pump";
/// How long the pump waits for the link before it looks at its stop flag again (wire plan).
pub const PUMP_WAIT: Duration = Duration::from_millis(20);

/// What one transport report is to the loop.
// A value that lives for one call on the loop's stack; boxing would allocate per input.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, PartialEq)]
pub(crate) enum FromTransport {
    /// An input as it is.
    Input(InputKind),
    /// A data-channel text, for `Schedule::receive_text` (which also rejects one over the
    /// reference's 65,536-byte cap, core spec 3.2).
    Text(String, Option<std::time::Instant>),
    /// A `memory.update` chunk the pump decoded into a job slot, and when its text was received.
    Chunk(portos_skydive_core::input::ChunkReady, Option<std::time::Instant>),
    /// Not the loop's: media and audio go to their own lanes, `Connected` only marks a stage.
    Ignored,
}

/// What a transport ring item is to the loop.
pub(crate) fn from_transport(i: TransportIn, stamp: MonoTime) -> FromTransport {
    match i {
        TransportIn::Link(i) => from_inbound(i, stamp),
        TransportIn::Chunk { chunk, at } => FromTransport::Chunk(chunk, at),
    }
}

pub(crate) fn from_inbound(i: Inbound, stamp: MonoTime) -> FromTransport {
    match i {
        Inbound::InspectWritten { request, capture, .. } => {
            FromTransport::Input(InputKind::InspectSent(portos_skydive_core::input::InspectSent {
                request,
                capture: portos_skydive_core::time::NtpMs(capture),
                at: stamp,
            }))
        }
        Inbound::ChannelOpen { .. } => FromTransport::Input(InputKind::DcOpen),
        Inbound::Buffered { free, taken } => FromTransport::Input(InputKind::DcBuffered { free, taken }),
        Inbound::Closed(_) => FromTransport::Input(InputKind::TransportLost),
        Inbound::Text(text) => FromTransport::Text(text, None),
        Inbound::ReceivedText { text, at } => FromTransport::Text(text, Some(at)),
        Inbound::Connected { .. } | Inbound::Binary(_) | Inbound::Audio { .. } | Inbound::KeyframeRequest => FromTransport::Ignored,
    }
}

/// Whether the pump hands `i` to the loop: what [`from_inbound`] does not ignore. The rest stays
/// out of the 512-slot ring (the pump keeps what the media lane needs of it).
pub(crate) const fn for_loop(i: &Inbound) -> bool {
    matches!(
        i,
        Inbound::InspectWritten { .. }
            | Inbound::ChannelOpen { .. }
            | Inbound::Buffered { .. }
            | Inbound::Closed(_)
            | Inbound::Text(_)
            | Inbound::ReceivedText { .. }
    )
}

/// The `session.history.retention_days` every request carries (the recorded template's).
const HISTORY_RETENTION_DAYS: u64 = 30;

/// Match the answer's session and the request's history, window and snapshot revision.
fn expect_of(init: &SessionInit, answer: &str) -> SessionExpect {
    let revision = init.state_snapshot["revision"].as_u64().map(Revision);
    SessionExpect {
        ids: Some(HandshakeIds::new(answer, &init.history.id)),
        window_index: 0,
        revision,
        history_number: Some(init.history.number),
        history: Some(HistoryEcho {
            resume: init.history.resume,
            retention_days: HISTORY_RETENTION_DAYS,
            remaining_items: init.history.remaining_items,
            last_item_sequence: init.history.last_item_sequence,
        }),
    }
}

/// The lifecycle's config for a session whose offer was made at `t_offer` and answered at
/// `t_answer` (the connect deadlines count from them), expecting what `init` asked for.
pub(crate) fn lifecycle(t_offer: MonoTime, t_answer: MonoTime, init: &SessionInit, answer: &str) -> LifecycleConfig {
    LifecycleConfig { t_offer, t_answer, expect: expect_of(init, answer) }
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// When each connect stage was reached: the start path fills the POST's stamps, the pump the
/// transport's, the UI sink `session.created`. Times only: never an id, a header or SDP.
#[derive(Debug)]
pub struct Timeline {
    origin: Instant,
    offered: Instant,
    post: PostStamps,
    /// str0m's own ICE+DTLS budget (`Str0mConfig::connect_timeout`).
    connect_budget: Duration,
    phases: Mutex<PhaseStamps>,
    channel_open: OnceLock<Instant>,
    created: OnceLock<Instant>,
    /// Where the connect stopped when str0m's connect timeout fired.
    transport_stage: OnceLock<&'static str>,
    /// The answer's session id: never printed (`Secret`); in the report so a leak scan can look for it.
    session_id: OnceLock<Secret>,
}

impl Timeline {
    /// Keeps the answer's session id (once).
    pub fn note_session_id(&self, id: &str) {
        let _ = self.session_id.set(Secret::new(id));
    }

    /// The answer's session id, if the session got one.
    #[must_use]
    pub fn session_id(&self) -> Option<Secret> {
        self.session_id.get().cloned()
    }

    /// `origin`: the session started; `offered`: the offer was made; `post`: the POST's stamps.
    #[must_use]
    pub fn new(origin: Instant, offered: Instant, post: PostStamps, connect_budget: Duration) -> Self {
        Self {
            origin,
            offered,
            post,
            connect_budget,
            phases: Mutex::new(PhaseStamps::default()),
            channel_open: OnceLock::new(),
            created: OnceLock::new(),
            transport_stage: OnceLock::new(),
            session_id: OnceLock::new(),
        }
    }

    fn phases(&self) -> PhaseStamps {
        *self.phases.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_phases(&self, p: PhaseStamps) {
        *self.phases.lock().unwrap_or_else(PoisonError::into_inner) = p;
    }

    /// The session opened (`session.created` applied). Never blocks: the loop calls it.
    pub(crate) fn mark_created(&self) {
        let _ = self.created.set(Instant::now());
    }

    /// Whether the session opened.
    #[must_use]
    pub fn created(&self) -> bool {
        self.created.get().is_some()
    }

    /// Where the connect time went, each since the session started (Task 4's form).
    #[must_use]
    pub fn timings(&self) -> ConnectTimings {
        let since = |at: Option<Instant>| at.map(|at| at.saturating_duration_since(self.origin));
        let phases = self.phases();
        ConnectTimings {
            offer_built: since(Some(self.offered)),
            post_sent: since(self.post.post_sent),
            response_headers: since(self.post.response_headers),
            answer_body: since(self.post.answer_body),
            ice_connected: since(phases.ice_connected),
            dtls_connected: since(phases.dtls_connected),
            sctp_up: since(phases.sctp_up),
            channel_open: since(self.channel_open.get().copied()),
            session_created: since(self.created.get().copied()),
        }
    }

    /// The `STAGE_TIMEOUT` of a connect that ran out of time, if it did. str0m's connect timeout
    /// and the core's data-channel deadline can fire in the same tick: str0m's stage comes first;
    /// the core's close reason is the fallback, its data-channel stage refined by the transport's
    /// phases to where the connect stopped (ICE, DTLS or DC open), as M1 does.
    #[must_use]
    pub fn timeout(&self, core: Option<CoreClose>) -> Option<SkydiveError> {
        if let Some(stage) = self.transport_stage.get() {
            return Some(SkydiveError::StageTimeout { stage, budget_ms: millis(self.connect_budget) });
        }
        match core? {
            CoreClose::HandshakeTimeout(HandshakeStage::DataChannel) => Some(SkydiveError::StageTimeout {
                stage: stuck_stage(self.phases()),
                budget_ms: millis(Duration::from_nanos(CONNECT_TIMEOUT_NS)),
            }),
            CoreClose::HandshakeTimeout(HandshakeStage::SessionCreated) => {
                Some(SkydiveError::StageTimeout { stage: "session.created", budget_ms: millis(Duration::from_nanos(CREATED_TIMEOUT_NS)) })
            }
            _ => None,
        }
    }

    /// The one `skydive connect:` line: times only.
    pub(crate) fn log(&self) {
        tracing::info!("skydive connect: {}", self.timings());
    }
}

/// The pump (`skydive-pump`): owns the link, hands the loop what it needs from it, tells the media
/// lane when the transport is up and when the server wants a keyframe, hands the server's audio to
/// the audio lane, and closes the link when it stops (stop steps 4 and 5).
pub(crate) struct Pump {
    pub link: Link,
    /// Decodes `memory.update` chunks into job slots as it sends them (perf review C1).
    pub ring: TransportTx,
    pub failure: InRing<Overflow>,
    /// The session clock's origin, for the reports that say when they happened.
    pub origin: InstantMap,
    pub timeline: Arc<Timeline>,
    pub signals: MediaSignals,
    pub counts: Arc<Counts>,
    pub stop: Arc<AtomicBool>,
    /// The audio lane's inbox; `None`: the session has no audio, the server's is dropped.
    pub audio: Option<AudioInbox>,
}

impl Pump {
    /// Starts the pump; it returns the link's final counters when it ends.
    ///
    /// # Errors
    /// The OS could not start the thread; the link is closed.
    pub(crate) fn spawn(self) -> std::io::Result<JoinHandle<LinkStats>> {
        std::thread::Builder::new().name(PUMP_THREAD.into()).spawn(move || self.run())
    }

    /// Until the stop flag, the link's `Closed` or the loop going away.
    fn run(self) -> LinkStats {
        let mut logged = false;
        while !self.stop.load(Ordering::Acquire) {
            let report = self.link.recv_stamped_timeout(PUMP_WAIT);
            let last = matches!(report, Some(Inbound::Closed(_)));
            if let Some(i) = report {
                self.note(&i);
                if for_loop(&i) {
                    bump(&self.counts.forwarded);
                    if !self.forward(i) {
                        break;
                    }
                } else {
                    bump(&self.counts.kept);
                    if let (Inbound::Audio { opus, .. }, Some(audio)) = (i, &self.audio) {
                        audio.offer(opus);
                    }
                }
            }
            if !logged && self.timeline.created() {
                self.timeline.log();
                logged = true;
            }
            if last {
                break;
            }
        }
        self.timeline.set_phases(self.link.stats().phases);
        if !logged {
            self.timeline.log(); // a connect that never opened still says where its time went
        }
        self.link.close()
    }

    /// What the pump itself keeps of a report.
    fn note(&self, i: &Inbound) {
        match i {
            Inbound::Connected { .. } => {
                self.timeline.set_phases(self.link.stats().phases);
                self.signals.connected.store(true, Ordering::Release);
            }
            Inbound::ChannelOpen { at } => {
                self.timeline.set_phases(self.link.stats().phases);
                let _ = self.timeline.channel_open.set(*at);
            }
            Inbound::KeyframeRequest => self.signals.keyframe.store(true, Ordering::Release),
            Inbound::Closed(reason) => {
                let phases = self.link.stats().phases;
                self.timeline.set_phases(phases);
                if *reason == CloseReason::ConnectTimeout {
                    let _ = self.timeline.transport_stage.set(stuck_stage(phases));
                }
            }
            Inbound::Text(text) | Inbound::ReceivedText { text, .. } => {
                self.tally(text);
                #[cfg(any(test, feature = "test-util"))]
                tap::note(tap::Dir::In, text);
            }
            Inbound::InspectWritten { .. } | Inbound::Binary(_) | Inbound::Audio { .. } | Inbound::Buffered { .. } => {}
        }
    }

    /// Counts a server message by kind (the pump's thread, not the loop's: it may allocate).
    fn tally(&self, text: &str) {
        let c = &self.counts;
        match portos_skydive_transport::events::event_type_borrowed(text).as_deref() {
            Some("memory.update") => {
                bump(&c.memory_updates);
                c.tools.bump(crate::analytics::event::Tool::Memory);
                if text.contains("\"spoken_summary\"") {
                    bump(&c.spoken_updates);
                }
            }
            Some("computer.commands") => {
                bump(&c.command_batches);
                c.tools.tally_commands(text);
                if text.contains("\"computer.stop\"") {
                    bump(&c.stop_batches);
                }
            }
            _ => {}
        }
    }

    /// When `i` happened on the session clock: its own time where it carries one (the data channel
    /// opening, which starts the `session.created` deadline), else now.
    fn stamp(&self, i: &Inbound) -> Option<MonoTime> {
        match i {
            Inbound::InspectWritten { at, .. } | Inbound::ChannelOpen { at } | Inbound::Connected { at } => Some(self.origin.at(*at)),
            _ => None,
        }
    }

    /// Hands `i` to the loop, stamped with when it happened; false when the pump must stop: the
    /// ring is full (the cause is reported on the terminal channel, core spec 7) or the
    /// loop is gone.
    fn forward(&self, i: Inbound) -> bool {
        match i {
            Inbound::Closed(CloseReason::InboundBacklog { capacity, fill }) => {
                let _ = self.failure.send(Overflow::at(OverflowSource::TransportBacklog, capacity, fill));
                return false;
            }
            // Texts waiting for a data channel that stopped draining (bytes).
            Inbound::Closed(CloseReason::OutboundBacklog { capacity, fill }) => {
                let _ = self.failure.send(Overflow::at(OverflowSource::TransportOutput, capacity, fill));
                return false;
            }
            _ => {}
        }
        let sent = match self.stamp(&i) {
            Some(at) => self.ring.send_at(at, i),
            None => self.ring.send(i),
        };
        match sent {
            Ok(()) => true,
            Err(SendError::Full(_)) => {
                let _ = self.failure.send(Overflow::full(OverflowSource::TransportInput, self.ring.capacity()));
                self.counts.ring_full.store(true, Ordering::Relaxed);
                false
            }
            Err(SendError::Disconnected(_)) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{SyncSender, sync_channel};

    use portos_skydive_core::time::{ClockMap, NtpMs};
    use portos_skydive_transport::Profile;
    use portos_skydive_transport::str0m_transport::{IceLiveness, Str0mConfig};
    use portos_skydive_transport::transport::{CloseReason, LINK_CAPACITY};

    use super::*;
    use crate::edge::{LoopClock, ManualClock};
    use crate::rings::{Policy, RingRx};

    const START: MonoTime = MonoTime(1_000_000_000);

    #[test]
    fn the_expectation_comes_from_the_request() {
        let p = Profile::macos_recorded().unwrap();
        let init = p.first_run_init(91);
        let l = lifecycle(START, MonoTime(START.0 + 5), &init, "answer");
        assert_eq!((l.t_offer, l.t_answer), (START, MonoTime(START.0 + 5)));
        assert_eq!(
            l.expect,
            SessionExpect {
                ids: Some(HandshakeIds::new("answer", &init.history.id)),
                window_index: 0,
                revision: Some(Revision(portos_skydive_transport::profile::FIRST_RUN_REVISION)),
                history_number: Some(91),
                history: Some(HistoryEcho {
                    resume: init.history.resume,
                    retention_days: 30,
                    remaining_items: init.history.remaining_items,
                    last_item_sequence: init.history.last_item_sequence,
                }),
            }
        );
    }

    /// The core's data-channel deadline fires before str0m's connect timeout, so a slow connect
    /// always closes as the core's `HandshakeTimeout`; a silent peer is noticed in about 8 s.
    #[test]
    fn the_cores_connect_deadline_wins() {
        let c = Str0mConfig::from_profile(&Profile::macos_recorded().unwrap());
        assert!(c.connect_timeout > Duration::from_nanos(CONNECT_TIMEOUT_NS), "{:?}", c.connect_timeout);
        assert_eq!(c.ice_liveness, Some(IceLiveness { max_rto: Duration::from_secs(1), retransmits: 8 }));
    }

    /// A pump on a link fed by the test, into a transport ring of `cap` and a separate terminal slot
    /// on a clock that stays at [`START`].
    fn pump(cap: usize) -> (Pump, SyncSender<Inbound>, RingRx<TransportIn>, RingRx<Overflow>, Instant) {
        let clock: Arc<dyn LoopClock> = Arc::new(ManualClock::new(START, ClockMap { mono0: START, ntp0: NtpMs(0) }));
        let (ring, rx) = InRing::new(cap, 0, Policy::Fail, Arc::clone(&clock));
        let ring = TransportTx::new(ring);
        let (failure, failure_rx) = InRing::new(1, 0, Policy::Fail, clock);
        let (out_tx, _) = sync_channel(LINK_CAPACITY);
        let (in_tx, in_rx) = sync_channel(16);
        let link = Link::new(out_tx, in_rx, Arc::new(AtomicBool::new(false)), Arc::default(), std::thread::spawn(|| {}));
        let now = Instant::now();
        let counts = Arc::new(Counts::default());
        let pump = Pump {
            link,
            ring,
            failure,
            origin: InstantMap::new(now, START),
            timeline: Arc::new(Timeline::new(now, now, PostStamps::default(), Duration::from_secs(8))),
            signals: MediaSignals::default(),
            counts: Arc::clone(&counts),
            stop: Arc::new(AtomicBool::new(false)),
            audio: None,
        };
        (pump, in_tx, rx, failure_rx, now)
    }

    /// The full ingress ring reports its typed cause on the terminal channel before the pump stops.
    #[test]
    fn a_full_transport_ring_reports_the_transport_lost_and_stops_the_pump() {
        let (pump, link, mut ring, mut failure, _) = pump(1);
        let counts = Arc::clone(&pump.counts);
        for t in ["a", "b", "c"] {
            link.send(Inbound::Text(t.into())).unwrap();
        }
        let _ = pump.run();
        let got: Vec<TransportIn> = std::iter::from_fn(|| ring.try_next()).map(|s| s.item).collect();
        assert_eq!(got, [TransportIn::Link(Inbound::Text("a".into()))]);
        assert_eq!(failure.try_next().map(|item| item.item), Some(Overflow::full(OverflowSource::TransportInput, 1)));
        let c = counts.snapshot();
        assert!(c.ring_full, "{c:?}");
        assert_eq!(c.forwarded, 2, "the third report was never taken: {c:?}");
    }

    /// Texts piling up for a data channel that stopped draining end the call as a transport
    /// output overflow, in bytes.
    #[test]
    fn an_outbound_backlog_reports_the_transport_output_overflow() {
        let (pump, link, mut ring, mut failure, _) = pump(4);
        link.send(Inbound::Closed(CloseReason::OutboundBacklog { capacity: 1 << 20, fill: (1 << 20) + 7 })).unwrap();
        let _ = pump.run();
        assert!(ring.try_next().is_none());
        assert_eq!(failure.try_next().map(|item| item.item), Some(Overflow::at(OverflowSource::TransportOutput, 1 << 20, (1 << 20) + 7)));
    }

    /// The server's messages are counted by kind: spoken input and stops are what the live tests see.
    #[test]
    fn the_pump_counts_the_servers_messages_by_kind() {
        let (pump, link, mut ring, _failure, _) = pump(16);
        let counts = Arc::clone(&pump.counts);
        let messages = [
            r#"{"type":"memory.update","update":{"tasks":[{"source":"spoken_summary"}]}}"#,
            r#"{"type":"memory.update","update":{"tasks":[{"source":"typed"}]}}"#,
            r#"{"type":"computer.commands","updates":[{"command":{"type":"computer.stop"}}]}"#,
            r#"{"type":"computer.commands","updates":[]}"#,
            r#"{"ty\u0070e":"computer.comm\u0061nds","updates":[]}"#,
            r#"{"type":"memory.update","type":"computer.commands"}"#,
            r#"{"type":"computer.commands","type":false}"#,
            r#"["computer.commands"]"#,
            r#"{"type":"computer.commands"} trailing"#,
            "not json",
        ];
        for t in messages {
            link.send(Inbound::Text(t.into())).unwrap();
        }
        link.send(Inbound::Closed(CloseReason::Remote)).unwrap();
        let _ = pump.run();
        for expected in messages {
            assert_eq!(ring.try_next().unwrap().item, TransportIn::Link(Inbound::Text(expected.into())));
        }
        let s = counts.snapshot().server;
        assert_eq!((s.memory_updates, s.spoken_updates, s.command_batches, s.stop_batches), (2, 1, 4, 1), "{s:?}");
    }

    /// The data channel's opening is stamped with when it opened, not when the pump forwarded it.
    #[test]
    fn reports_carry_their_own_time() {
        let (pump, link, mut ring, _, now) = pump(8);
        let received = now.checked_sub(Duration::from_millis(10)).unwrap();
        link.send(Inbound::ChannelOpen { at: now + Duration::from_millis(3) }).unwrap();
        link.send(Inbound::ReceivedText { text: "delayed text".into(), at: received }).unwrap();
        link.send(Inbound::Closed(CloseReason::Remote)).unwrap();
        let _ = pump.run();
        let open = ring.try_next().unwrap();
        assert_eq!(open.stamp, MonoTime(START.0 + 3_000_000), "{open:?}");
        let text = ring.try_next().unwrap();
        assert_eq!(text.stamp, START);
        assert_eq!(from_transport(text.item, text.stamp), FromTransport::Text("delayed text".into(), Some(received)));
        assert_eq!(ring.try_next().map(|s| s.stamp), Some(START));
    }

    /// A job lane of `slots` chunk buffers, for its decoder.
    fn job(slots: usize) -> (crate::edge::JobLane, crate::edge::JobSink, RingRx<InputKind>) {
        let clock: Arc<dyn LoopClock> = Arc::new(ManualClock::new(START, ClockMap { mono0: START, ntp0: NtpMs(0) }));
        let (job_ring, job_rx) = InRing::new(4, 0, Policy::Fail, clock);
        let deps = crate::edge::JobDeps { job_ring, assemblies: crate::edge::Assemblies::new(), slots };
        let (lane, sink) = crate::edge::JobLane::spawn(deps).unwrap();
        (lane, sink, job_rx)
    }

    fn chunk(index: u32, data: &str) -> String {
        format!(
            r#"{{"type":"memory.update","event_id":"e{index}","chunk":{{"update_id":"upd:1","index":{index},"count":3,"data":"{data}"}}}}"#
        )
    }

    /// The pump decodes each `memory.update` chunk into a job slot and forwards a fixed-size
    /// `ChunkReady` in its place, in wire order with the other texts. A chunk it cannot take (bad
    /// base64, no slot free) goes as text, for the loop to refuse or decode as before.
    #[test]
    fn the_pump_decodes_chunks_into_job_slots_in_wire_order() {
        let (mut pump, link, mut ring, _failure, _) = pump(16);
        let (lane, sink, _job_rx) = job(2);
        let decoder = lane.decoder();
        pump.ring = pump.ring.with_chunks(decoder.clone());
        let texts = [
            chunk(0, "aGVsbG8="),
            r#"{"type":"telemetry.frame","event_id":"t"}"#.to_owned(),
            chunk(1, "not base64!"),
            chunk(1, "d29ybGQ="),
            chunk(2, "IQ=="),
            r#"{"type":"memory.update","event_id":"u","update":{}}"#.to_owned(),
        ];
        for t in &texts {
            link.send(Inbound::Text(t.clone())).unwrap();
        }
        link.send(Inbound::Closed(CloseReason::Remote)).unwrap();
        let _ = pump.run();
        let got: Vec<TransportIn> = std::iter::from_fn(|| ring.try_next()).map(|s| s.item).collect();
        let ready = |index, len, slot| TransportIn::Chunk {
            chunk: portos_skydive_core::input::ChunkReady {
                update_id: portos_skydive_core::ids::IdStr::new("upd:1").unwrap(),
                index,
                count: 3,
                len,
                slot,
            },
            at: None,
        };
        let text = |k: usize| TransportIn::Link(Inbound::Text(texts[k].clone()));
        assert_eq!(
            got,
            [ready(0, 5, 0), text(1), text(2), ready(1, 5, 1), text(4), text(5), TransportIn::Link(Inbound::Closed(CloseReason::Remote))],
            "the third chunk found no free slot"
        );
        assert_eq!(decoder.free().available(), 0);
        decoder.release(0);
        decoder.release(1);
        assert_eq!(decoder.free().available(), 2);
        drop(sink);
        lane.join(Duration::from_secs(5)).unwrap();
    }

    /// A decoded chunk the ring refuses gives its slot back.
    #[test]
    fn a_decoded_chunk_the_ring_refuses_frees_its_slot() {
        let (mut pump, link, mut ring, mut failure, _) = pump(1);
        let (lane, sink, _job_rx) = job(4);
        pump.ring = pump.ring.with_chunks(lane.decoder());
        for k in 0..2 {
            link.send(Inbound::Text(chunk(k, "aGVsbG8="))).unwrap();
        }
        let _ = pump.run();
        assert!(matches!(ring.try_next().map(|s| s.item), Some(TransportIn::Chunk { .. })));
        assert_eq!(failure.try_next().map(|f| f.item), Some(Overflow::full(OverflowSource::TransportInput, 1)));
        assert_eq!(lane.decoder().free().available(), 3, "one slot in the ring, the refused one's back");
        drop(sink);
        lane.join(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn each_report_becomes_its_input() {
        let from_inbound = |i| super::from_inbound(i, START);
        let at = Instant::now();
        assert_eq!(from_inbound(Inbound::ChannelOpen { at }), FromTransport::Input(InputKind::DcOpen));
        assert_eq!(
            from_inbound(Inbound::Buffered { free: 7, taken: 3 }),
            FromTransport::Input(InputKind::DcBuffered { free: 7, taken: 3 })
        );
        assert_eq!(from_inbound(Inbound::Closed(CloseReason::Remote)), FromTransport::Input(InputKind::TransportLost));
        assert_eq!(from_inbound(Inbound::Text("x".into())), FromTransport::Text("x".into(), None));
        assert_eq!(from_inbound(Inbound::Connected { at }), FromTransport::Ignored);
        assert_eq!(from_inbound(Inbound::KeyframeRequest), FromTransport::Ignored);
    }

    /// The pump forwards exactly what the loop does not ignore.
    #[test]
    fn the_pump_forwards_only_what_the_loop_uses() {
        let at = Instant::now();
        let all = [
            Inbound::Connected { at },
            Inbound::ChannelOpen { at },
            Inbound::Text("x".into()),
            Inbound::Binary(vec![1]),
            Inbound::Audio { opus: vec![1], rtp_time: 0 },
            Inbound::KeyframeRequest,
            Inbound::InspectWritten { request: 1, capture: 2, at },
            Inbound::Buffered { free: 1, taken: 0 },
            Inbound::Closed(CloseReason::Local),
        ];
        for i in all {
            assert_eq!(for_loop(&i), from_inbound(i.clone(), START) != FromTransport::Ignored, "{i:?}");
        }
    }

    #[test]
    fn a_timeout_names_the_transports_stage_first_then_the_cores() {
        let now = Instant::now();
        let t = Timeline::new(now, now, PostStamps::default(), Duration::from_secs(15));
        let dc = Some(CoreClose::HandshakeTimeout(HandshakeStage::DataChannel));
        let created = Some(CoreClose::HandshakeTimeout(HandshakeStage::SessionCreated));
        assert_eq!(t.timeout(Some(CoreClose::UserStop)), None);
        assert_eq!(t.timeout(dc), Some(SkydiveError::StageTimeout { stage: "ICE", budget_ms: 8_000 }));
        t.set_phases(PhaseStamps { ice_connected: Some(now), dtls_connected: Some(now), sctp_up: Some(now) });
        assert_eq!(t.timeout(dc), Some(SkydiveError::StageTimeout { stage: "DC open", budget_ms: 8_000 }));
        assert_eq!(t.timeout(created), Some(SkydiveError::StageTimeout { stage: "session.created", budget_ms: 1_553 }));
        // Both fired in one tick: str0m's stage, with its own budget.
        let _ = t.transport_stage.set("DTLS");
        assert_eq!(t.timeout(dc), Some(SkydiveError::StageTimeout { stage: "DTLS", budget_ms: 15_000 }));
        assert_eq!(t.timeout(None), Some(SkydiveError::StageTimeout { stage: "DTLS", budget_ms: 15_000 }));
    }

    #[test]
    fn timings_count_from_the_start() {
        let origin = Instant::now();
        let later = |ms| origin + Duration::from_millis(ms);
        let post = PostStamps {
            post_sent: Some(later(2)),
            response_headers: Some(later(5)),
            answer_body: Some(later(6)),
            ..PostStamps::default()
        };
        let t = Timeline::new(origin, later(1), post, Duration::from_secs(8));
        t.set_phases(PhaseStamps { ice_connected: Some(later(8)), dtls_connected: Some(later(9)), sctp_up: Some(later(9)) });
        let _ = t.channel_open.set(later(10));
        let ms = |d: Option<Duration>| d.map(|d| d.as_millis());
        let got = t.timings();
        assert_eq!((ms(got.offer_built), ms(got.response_headers), ms(got.ice_connected)), (Some(1), Some(5), Some(8)));
        assert_eq!((ms(got.channel_open), got.session_created), (Some(10), None));
        assert!(!t.created());
        t.mark_created();
        assert!(t.created() && t.timings().session_created.is_some());
    }
}
