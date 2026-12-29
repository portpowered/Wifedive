//! Lifecycle (C3): the session phase, the handshake and close deadlines, startup telemetry and
//! `session.close` (spec 5.10, 6.1).
//!
//! Lifecycle runs last in `ORDER`. A close asked for in phase A (`UserStop`, `Hangup`, a mismatched
//! `session.created`, an unknown event type) or on the `Close` lane in phase B moves the phase to
//! `Closing` at once, and `update` emits `session.close`, so it is the last wire message of the
//! tick (I1).

use crate::check::Violation;
use crate::effects::{Effect, Outbox};
use crate::ids::{IdStr, Revision};
use crate::input::bus::{CloseLane, CloseReason, HandshakeStage};
use crate::input::views::{Phase, PhaseView, Views};
use crate::input::{Overflow, Rejection};
use crate::telemetry;
use crate::time::{MonoTime, NS_PER_MS, Now};
pub use crate::wire::types::HistoryEcho;
use crate::wire::types::{Out, RejectReason, SessionCreated};

/// From the answer to the data channel opening (F14: the reference's 8 s budget).
pub const CONNECT_TIMEOUT_NS: u64 = skydive_protocol::webrtc::TIMING_CHANNEL_OPEN_TIMEOUT_MS * NS_PER_MS;
/// From the data channel opening to `session.created` (F14: the reference's 1.553 s budget).
pub const CREATED_TIMEOUT_NS: u64 = skydive_protocol::webrtc::TIMING_SESSION_CREATED_TIMEOUT_MS * NS_PER_MS;
/// From `session.close` to `session.closed` (spec 6.1: the closed deadline, 2 s).
pub const CLOSE_TIMEOUT_NS: u64 = 2_000_000_000;
/// How long `session.close` waits for the store to commit an applied update, so that update is
/// acknowledged before the close (follow-up Q7) and the store never holds a revision the server did
/// not see acknowledged.
pub const CLOSE_ACK_WAIT_NS: u64 = 1_000_000_000;

/// The server `error` codes that end the session loop (the service cannot go on with the session's
/// memory after them); the person is told the memory needs a resync.
pub const FATAL_ERRORS: [&str; 5] =
    ["state_resync_required", "history_unavailable", "history_writer_fenced", "history_checkpoint_failed", "history_store_unavailable"];

/// What the session request asked for; `session.created` must match it (spec 6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionExpect {
    /// Absent in replays with no signalling exchange.
    pub ids: Option<HandshakeIds>,
    pub window_index: u32,
    /// The state revision sent, when the request carried a snapshot.
    pub revision: Option<Revision>,
    /// The history number sent, when the request continued a history.
    pub history_number: Option<u64>,
    /// The rest of the request's `history` object; `session.created` must echo it exactly. Absent in
    /// replays and tests that do not ask for it.
    pub history: Option<HistoryEcho>,
}

/// Keep both identifiers inline and out of diagnostics. An overlong expectation cannot
/// match a wire id, even if the first 64 bytes agree.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct HandshakeIds(Option<IdStr>, Option<IdStr>);

impl HandshakeIds {
    #[must_use]
    pub fn new(answer: &str, history: &str) -> Self {
        Self(IdStr::new(answer).ok(), IdStr::new(history).ok())
    }
}

impl core::fmt::Debug for HandshakeIds {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("HandshakeIds(<redacted>)")
    }
}

impl SessionExpect {
    /// Same window, and the same revision and history number when those were asked for.
    #[must_use]
    pub fn matches(&self, c: &SessionCreated) -> bool {
        self.ids.is_none_or(|ids| ids.0 == Some(c.session_id) && ids.1.is_some() && ids.1 == c.history_id)
            && c.window_index == Some(self.window_index)
            && self.revision.is_none_or(|r| c.state_revision == Some(r))
            && self.history_number.is_none_or(|n| c.history_number == Some(n))
            && self.history.is_none_or(|h| c.history == Some(h))
    }
}

/// The session the server created.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SessionInfo {
    pub session_id: IdStr,
    pub revision: Option<Revision>,
    pub history_number: Option<u64>,
    pub window_index: u32,
}
impl core::fmt::Debug for SessionInfo {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SessionInfo").field("window_index", &self.window_index).finish_non_exhaustive()
    }
}

/// Fixed at session start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LifecycleConfig {
    /// When the offer was sent.
    pub t_offer: MonoTime,
    /// When the answer arrived (signalling succeeded); the connect deadline counts from here.
    pub t_answer: MonoTime,
    pub expect: SessionExpect,
}

/// What Lifecycle owns in phase A (spec 2.3), plus closes the schedule itself asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleInput {
    DcOpen {
        at: MonoTime,
    },
    TransportLost,
    TransportOverflow(Overflow),
    UserStop,
    Hangup,
    /// `session.created`, with the stamp it arrived at.
    Created {
        at: MonoTime,
        created: SessionCreated,
    },
    /// A server `error` event: the codes in [`FATAL_ERRORS`] end the session; any other is only
    /// counted by the router.
    Error {
        code: Option<IdStr>,
    },
    /// `session.closed`.
    Closed {
        reason: Option<IdStr>,
    },
    Rejected(Rejection),
    /// A close the schedule asks for (a full outbox or input buffer).
    Close(CloseReason),
}

/// The senders Lifecycle may use.
pub struct LifecyclePorts<'a> {
    pub outbox: &'a mut Outbox,
}

/// What Lifecycle receives on the forward lane.
pub struct LifecycleInbox<'a> {
    pub close: &'a mut CloseLane,
    /// An applied update is waiting for its commit, hence its acknowledgement.
    pub acks_pending: bool,
}

// The expectation is consumed on open. Reuse its space for the confirmed session.
enum Handshake {
    Waiting(SessionExpect),
    Resolved(Option<SessionInfo>, Option<CloseReason>),
}

pub struct Lifecycle {
    phase: Phase,
    handshake: Handshake,
    deadline: Option<MonoTime>,
    t_offer: MonoTime,
    t_dc_open: Option<MonoTime>,
    /// `session.close` is owed: emitted by the next `update`.
    send_close: bool,
    /// The codec rejection a protocol-error close came from (it has the reference's text);
    /// `None` for other causes.
    codec_close: Option<RejectReason>,
}

// Spec 5.10: about 200 bytes, 300 with the request's history echo.
const _: () = assert!(core::mem::size_of::<Lifecycle>() <= 320);

impl Lifecycle {
    /// `Connecting`, with the connect deadline 8 s after the answer.
    #[must_use]
    pub const fn new(cfg: LifecycleConfig) -> Self {
        Self {
            phase: Phase::Connecting,
            handshake: Handshake::Waiting(cfg.expect),
            deadline: Some(cfg.t_answer.saturating_add_ns(CONNECT_TIMEOUT_NS)),
            t_offer: cfg.t_offer,
            t_dc_open: None,
            send_close: false,
            codec_close: None,
        }
    }

    pub fn on_input(&mut self, now: Now, input: LifecycleInput, ports: &mut LifecyclePorts<'_>) {
        match input {
            LifecycleInput::DcOpen { at } => {
                if self.phase == Phase::Connecting {
                    self.phase = Phase::AwaitingCreated;
                    self.t_dc_open = Some(at);
                    self.deadline = Some(at.saturating_add_ns(CREATED_TIMEOUT_NS));
                }
            }
            LifecycleInput::TransportLost => self.transport_ended(CloseReason::ConnectionLost),
            LifecycleInput::TransportOverflow(overflow) => self.transport_ended(CloseReason::TransportOverflow(overflow)),
            LifecycleInput::UserStop => self.request_close(now, CloseReason::UserStop),
            LifecycleInput::Hangup => self.request_close(now, CloseReason::Hangup),
            LifecycleInput::Close(reason) => self.request_close(now, reason),
            LifecycleInput::Created { at, created } => self.created(now, at, &created, ports),
            LifecycleInput::Error { code: Some(code) } if FATAL_ERRORS.contains(&code.as_str()) => {
                self.request_close(now, CloseReason::Server(Some(code)));
            }
            LifecycleInput::Error { .. } => {}
            LifecycleInput::Closed { reason } => match self.phase {
                Phase::Closed => {}
                // The local reason stays; a duplicate does not overwrite it.
                Phase::Closing => self.end(None),
                Phase::Connecting | Phase::AwaitingCreated | Phase::Open => self.end(Some(CloseReason::Server(reason))),
            },
            // O-S6, F13: invalid JSON, an event without a `type` (the Mac reference closes on both; the
            // Python client's `gap_invalid_json_keeps_session_open` is a gap), an unknown event type, a command batch with an unknown or missing `op` or
            // that cannot be read in full, a known event without a field the reference requires
            // (plan 8.5, M8), or an event over 65,536 bytes closes the session, as the reference's
            // closed decoder does; the reference's text is kept for status.
            LifecycleInput::Rejected(Rejection::Codec(
                r @ (RejectReason::InvalidJson
                | RejectReason::MissingField("type")
                | RejectReason::UnknownType
                | RejectReason::UnknownOp
                | RejectReason::BadBatch(_)
                | RejectReason::BadEvent(_)
                | RejectReason::Oversized),
            )) => {
                let first = self.close_reason().is_none();
                self.request_close(now, CloseReason::ProtocolError);
                if first && self.close_reason().is_some() {
                    self.codec_close = Some(if r == RejectReason::MissingField("type") { RejectReason::UnknownType } else { r });
                }
            }
            LifecycleInput::Rejected(Rejection::Codec(_) | Rejection::PreHandshake) => {}
        }
    }

    fn transport_ended(&mut self, reason: CloseReason) {
        match self.phase {
            Phase::Closed => {}
            Phase::Closing => self.end(None),
            Phase::Connecting | Phase::AwaitingCreated | Phase::Open => self.end(Some(reason)),
        }
    }

    fn created(&mut self, now: Now, at: MonoTime, created: &SessionCreated, ports: &mut LifecyclePorts<'_>) {
        match self.phase {
            Phase::Connecting | Phase::AwaitingCreated => {}
            // A duplicate or late `session.created` is ignored, as the reference does.
            Phase::Open | Phase::Closing | Phase::Closed => return,
        }
        let Handshake::Waiting(expect) = self.handshake else { return };
        if !expect.matches(created) {
            self.request_close(now, CloseReason::ProtocolError);
            return;
        }
        self.phase = Phase::Open;
        self.deadline = None;
        self.handshake = Handshake::Resolved(
            Some(SessionInfo {
                session_id: created.session_id,
                revision: created.state_revision,
                history_number: created.history_number,
                window_index: expect.window_index,
            }),
            None,
        );
        let dc_open = self.t_dc_open.unwrap_or(at);
        // O1: emitted in phase A, before anything else is routable.
        let _ = ports.outbox.push(Effect::Wire(Out::Telemetry(telemetry::startup(now.ntp, self.t_offer, dc_open, at))));
        let _ = ports.outbox.push(Effect::StoreSession);
    }

    /// The first close wins. Before the data channel there is nothing to send `session.close` on.
    fn request_close(&mut self, now: Now, reason: CloseReason) {
        match self.phase {
            Phase::Connecting => self.end(Some(reason)),
            Phase::AwaitingCreated | Phase::Open => {
                self.phase = Phase::Closing;
                self.handshake = Handshake::Resolved(self.session(), Some(reason));
                self.send_close = true;
                self.deadline = Some(now.mono.saturating_add_ns(CLOSE_ACK_WAIT_NS));
            }
            Phase::Closing | Phase::Closed => {}
        }
    }

    /// `reason` is kept only when no reason was recorded before.
    fn end(&mut self, reason: Option<CloseReason>) {
        self.phase = Phase::Closed;
        self.deadline = None;
        self.send_close = false;
        if self.close_reason().is_none() {
            self.handshake = Handshake::Resolved(self.session(), reason);
        }
    }

    /// Phase B, last in `ORDER`: take a close from the lane, emit `session.close`, fire deadlines.
    pub fn update(&mut self, now: Now, _views: &Views<'_>, inbox: LifecycleInbox<'_>, ports: &mut LifecyclePorts<'_>) {
        if let Some(reason) = inbox.close.take() {
            self.request_close(now, reason);
        }
        // A full outbox keeps it owed; the schedule closes with CLIENT_OVERLOADED next tick anyway.
        // Acknowledgements of updates applied before the close go first; the wait is bounded.
        // An overload closes at once: the queue that filled is the one the commits wait in.
        let overload = matches!(self.close_reason(), Some(CloseReason::ClientOverloaded(_) | CloseReason::TransportOverflow(_)));
        let waiting = inbox.acks_pending && !overload && self.deadline.is_some_and(|d| now.mono < d);
        if self.send_close && !waiting && ports.outbox.push(Effect::Wire(Out::SessionClose)).is_ok() {
            self.send_close = false;
            self.deadline = Some(now.mono.saturating_add_ns(CLOSE_TIMEOUT_NS));
        }
        if self.deadline.is_some_and(|d| d <= now.mono) {
            match self.phase {
                Phase::Connecting => self.end(Some(CloseReason::HandshakeTimeout(HandshakeStage::DataChannel))),
                Phase::AwaitingCreated => self.end(Some(CloseReason::HandshakeTimeout(HandshakeStage::SessionCreated))),
                Phase::Closing => self.end(None),
                Phase::Open | Phase::Closed => self.deadline = None,
            }
        }
    }

    #[must_use]
    pub const fn phase(&self) -> Phase {
        self.phase
    }

    #[must_use]
    pub const fn view(&self) -> PhaseView {
        PhaseView { phase: self.phase }
    }

    #[must_use]
    pub const fn close_reason(&self) -> Option<CloseReason> {
        match self.handshake {
            Handshake::Resolved(_, reason) => reason,
            Handshake::Waiting(_) => None,
        }
    }

    /// The reference's text for why the session closed, where it has one: a handshake stage's, or
    /// a codec rejection's ("Skydive event exceeds 65,536 bytes.").
    #[must_use]
    pub const fn close_detail(&self) -> Option<&'static str> {
        match self.close_reason() {
            Some(CloseReason::HandshakeTimeout(stage)) => stage.detail(),
            Some(CloseReason::ProtocolError) => match self.codec_close {
                Some(r) => r.message(),
                None => None,
            },
            _ => None,
        }
    }

    #[must_use]
    pub const fn session(&self) -> Option<SessionInfo> {
        match self.handshake {
            Handshake::Resolved(info, _) => info,
            Handshake::Waiting(_) => None,
        }
    }

    #[must_use]
    pub const fn deadline(&self) -> Option<MonoTime> {
        self.deadline
    }

    /// # Errors
    /// A [`Violation`] when the phase and the rest of the state disagree.
    pub fn check(&self) -> Result<(), Violation> {
        let timed = matches!(self.phase, Phase::Connecting | Phase::AwaitingCreated | Phase::Closing);
        if timed != self.deadline.is_some() {
            return Err(Violation::new("lifecycle", "deadline-iff-waiting"));
        }
        if self.phase == Phase::Open && self.session().is_none() {
            return Err(Violation::new("lifecycle", "open-has-session"));
        }
        if self.phase == Phase::Closing && self.close_reason().is_none() {
            return Err(Violation::new("lifecycle", "closing-has-reason"));
        }
        if self.send_close && self.phase != Phase::Closing {
            return Err(Violation::new("lifecycle", "close-owed-only-while-closing"));
        }
        if self.phase == Phase::AwaitingCreated && self.t_dc_open.is_none() {
            return Err(Violation::new("lifecycle", "awaiting-created-after-dc-open"));
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::fresh::InputContext;
    use crate::ids::Epoch;
    use crate::input::MarkRing;
    use crate::input::views::{CommandsView, ContextView, GuardView};
    use crate::time::NtpMs;
    use crate::wire::types::TelemetryRecord;

    fn ms(n: u64) -> MonoTime {
        MonoTime::from_ms(n)
    }
    fn now(n: u64) -> Now {
        Now { mono: ms(n), ntp: NtpMs(4_000_000_000_000 + n) }
    }
    fn expect() -> SessionExpect {
        SessionExpect { ids: None, window_index: 0, revision: Some(Revision(11_144)), history_number: Some(91), history: None }
    }
    fn created(window: Option<u32>, revision: Option<u64>, history: Option<u64>) -> SessionCreated {
        SessionCreated {
            session_id: IdStr::new("sess_1").unwrap(),
            state_revision: revision.map(Revision),
            window_index: window,
            history_id: None,
            history_number: history,
            history: None,
            tools_count: 0,
        }
    }
    fn good() -> SessionCreated {
        created(Some(0), Some(11_144), Some(91))
    }

    struct Rig {
        l: Lifecycle,
        out: Outbox,
        lane: CloseLane,
        marks: MarkRing<64>,
    }

    impl Rig {
        /// Offer at 1 000 ms, answer at 1 050 ms.
        fn new() -> Self {
            let cfg = LifecycleConfig { t_offer: ms(1_000), t_answer: ms(1_050), expect: expect() };
            Self { l: Lifecycle::new(cfg), out: Outbox::new(), lane: CloseLane::new(), marks: MarkRing::new() }
        }
        fn input(&mut self, at: u64, i: LifecycleInput) {
            self.l.on_input(now(at), i, &mut LifecyclePorts { outbox: &mut self.out });
            assert_eq!(self.l.check(), Ok(()));
        }
        fn update(&mut self, at: u64) {
            let views = Views {
                context: ContextView { ctx: InputContext::new(), newest: None, epoch: Epoch(1), marks: &self.marks },
                commands: CommandsView::default(),
                guard: GuardView::default(),
                phase: self.l.view(),
            };
            self.l.update(
                now(at),
                &views,
                LifecycleInbox { close: &mut self.lane, acks_pending: false },
                &mut LifecyclePorts { outbox: &mut self.out },
            );
            assert_eq!(self.l.check(), Ok(()));
        }
        fn effects(&mut self) -> Vec<Effect> {
            let mut v = Vec::new();
            while let Some(e) = self.out.pop() {
                v.push(e);
            }
            v
        }
        fn open(&mut self) {
            self.input(1_131, LifecycleInput::DcOpen { at: ms(1_131) });
            self.input(1_200, LifecycleInput::Created { at: ms(1_200), created: good() });
            self.update(1_200);
            assert_eq!(self.l.phase(), Phase::Open);
            self.effects();
        }
    }

    #[test]
    fn starts_connecting_with_the_connect_deadline_8_s_after_the_answer() {
        let r = Rig::new();
        assert_eq!((r.l.phase(), r.l.deadline()), (Phase::Connecting, Some(ms(9_050))));
        assert_eq!(r.l.check(), Ok(()));
    }

    #[test]
    fn row_connecting_dc_open_awaits_created_and_arms_1553_ms() {
        let mut r = Rig::new();
        r.input(1_131, LifecycleInput::DcOpen { at: ms(1_131) });
        assert_eq!((r.l.phase(), r.l.deadline()), (Phase::AwaitingCreated, Some(ms(2_684))));
        r.update(1_135);
        assert_eq!(r.effects(), Vec::<Effect>::new());
    }

    #[test]
    fn row_connecting_deadline_closes_naming_the_data_channel_stage() {
        let mut r = Rig::new();
        r.update(9_049);
        assert_eq!(r.l.phase(), Phase::Connecting);
        r.update(9_050);
        let reason = CloseReason::HandshakeTimeout(HandshakeStage::DataChannel);
        assert_eq!((r.l.phase(), r.l.close_reason(), r.l.deadline()), (Phase::Closed, Some(reason), None));
        assert_eq!(HandshakeStage::DataChannel.label(), "DATA_CHANNEL_TIMEOUT");
        assert_eq!(r.effects(), Vec::<Effect>::new(), "nothing to send on before the data channel");
    }

    #[test]
    fn row_awaiting_created_valid_opens_and_emits_startup_telemetry_in_on_input() {
        let mut r = Rig::new();
        r.input(1_131, LifecycleInput::DcOpen { at: ms(1_131) });
        r.input(1_140, LifecycleInput::Created { at: ms(1_140), created: good() });
        assert_eq!((r.l.phase(), r.l.deadline()), (Phase::Open, None));
        assert_eq!(
            r.effects(),
            [
                Effect::Wire(Out::Telemetry(TelemetryRecord::Startup {
                    observed_at: now(1_140).ntp,
                    offer_to_data_channel_open_ms: 131,
                    data_channel_open_to_session_created_ms: 9,
                })),
                Effect::StoreSession
            ]
        );
        let s = r.l.session().unwrap();
        assert!(s.session_id.as_str() == "sess_1", "the accepted session must be retained");
        assert_eq!((s.revision, s.history_number, s.window_index), (Some(Revision(11_144)), Some(91), 0));
    }

    #[test]
    fn row_awaiting_created_mismatch_closes_with_protocol_error_and_no_startup() {
        for bad in [
            created(Some(1), Some(11_144), Some(91)),
            created(None, Some(11_144), Some(91)),
            created(Some(0), Some(11_143), Some(91)),
            created(Some(0), None, Some(91)),
            created(Some(0), Some(11_144), Some(90)),
        ] {
            let mut r = Rig::new();
            r.input(1_131, LifecycleInput::DcOpen { at: ms(1_131) });
            r.input(1_140, LifecycleInput::Created { at: ms(1_140), created: bad });
            assert_eq!((r.l.phase(), r.l.close_reason()), (Phase::Closing, Some(CloseReason::ProtocolError)), "{bad:?}");
            assert_eq!(r.effects(), Vec::<Effect>::new(), "session.close waits for update, so it is last");
            r.update(1_140);
            assert_eq!(r.effects(), [Effect::Wire(Out::SessionClose)]);
            assert_eq!(r.l.deadline(), Some(ms(3_140)));
        }
    }

    #[test]
    fn only_the_answer_and_requested_history_can_open_the_session() {
        let ids = HandshakeIds::new("answer-marker", "history-marker");
        let expect = SessionExpect { ids: Some(ids), ..expect() };
        let valid = SessionCreated {
            session_id: IdStr::new("answer-marker").unwrap(),
            history_id: Some(IdStr::new("history-marker").unwrap()),
            ..good()
        };
        assert!(expect.matches(&valid));
        for bad in [
            SessionCreated { session_id: good().session_id, ..valid },
            SessionCreated { history_id: None, ..valid },
            SessionCreated { history_id: Some(good().session_id), ..valid },
        ] {
            let mut r = Rig::new();
            r.l.handshake = Handshake::Waiting(expect);
            r.input(1_131, LifecycleInput::DcOpen { at: ms(1_131) });
            r.input(1_140, LifecycleInput::Created { at: ms(1_140), created: bad });
            assert_eq!(r.l.close_reason(), Some(CloseReason::ProtocolError));
            assert!(r.effects().is_empty(), "a mismatched handshake must emit no startup effects");
        }
        let info = SessionInfo { session_id: valid.session_id, revision: None, history_number: None, window_index: 0 };
        assert!(!format!("{expect:?}{valid:?}{info:?}").contains("-marker"));
    }

    #[test]
    fn unasked_revision_and_history_are_not_checked() {
        let mut r = Rig::new();
        r.l.handshake =
            Handshake::Waiting(SessionExpect { ids: None, window_index: 2, revision: None, history_number: None, history: None });
        r.input(1_131, LifecycleInput::DcOpen { at: ms(1_131) });
        r.input(1_140, LifecycleInput::Created { at: ms(1_140), created: created(Some(2), Some(5), None) });
        assert_eq!(r.l.phase(), Phase::Open);
    }

    #[test]
    fn row_awaiting_created_deadline_closes_naming_the_session_created_stage() {
        let mut r = Rig::new();
        r.input(1_131, LifecycleInput::DcOpen { at: ms(1_131) });
        r.update(2_683);
        assert_eq!(r.l.phase(), Phase::AwaitingCreated);
        r.update(2_684);
        let reason = CloseReason::HandshakeTimeout(HandshakeStage::SessionCreated);
        assert_eq!((r.l.phase(), r.l.close_reason()), (Phase::Closed, Some(reason)));
        assert_eq!(HandshakeStage::SessionCreated.label(), "SESSION_CREATED_TIMEOUT");
        assert_eq!(HandshakeStage::SessionCreated.detail(), Some("Timed out waiting for Skydive session.created."));
        assert_eq!(r.effects(), Vec::<Effect>::new());
    }

    #[test]
    fn row_open_close_user_stop_and_hangup_go_closing_with_session_close_and_2_s() {
        type Ask = fn(&mut Rig);
        let cases: [(Ask, CloseReason); 3] = [
            (|r: &mut Rig| r.lane.push(CloseReason::StoreUnreadable), CloseReason::StoreUnreadable),
            (|r: &mut Rig| r.input(1_300, LifecycleInput::UserStop), CloseReason::UserStop),
            (|r: &mut Rig| r.input(1_300, LifecycleInput::Hangup), CloseReason::Hangup),
        ];
        for (ask, reason) in cases {
            let mut r = Rig::new();
            r.open();
            ask(&mut r);
            r.update(1_300);
            assert_eq!((r.l.phase(), r.l.close_reason(), r.l.deadline()), (Phase::Closing, Some(reason), Some(ms(3_300))));
            assert_eq!(r.effects(), [Effect::Wire(Out::SessionClose)]);
            // Asking again sends nothing more and keeps the first reason.
            r.input(1_305, LifecycleInput::UserStop);
            r.lane.push(CloseReason::ProtocolError);
            r.update(1_305);
            assert_eq!(r.effects(), Vec::<Effect>::new());
            assert_eq!(r.l.close_reason(), Some(reason));
        }
    }

    #[test]
    fn row_open_session_closed_closes_with_the_server_reason() {
        let mut r = Rig::new();
        r.open();
        let reason = Some(IdStr::new("idle_timeout").unwrap());
        r.input(1_300, LifecycleInput::Closed { reason });
        assert_eq!((r.l.phase(), r.l.close_reason()), (Phase::Closed, Some(CloseReason::Server(reason))));
        r.update(1_300);
        assert_eq!(r.effects(), Vec::<Effect>::new());
    }

    #[test]
    fn row_open_error_stays_open() {
        let mut r = Rig::new();
        r.open();
        r.input(1_300, LifecycleInput::Error { code: None });
        r.update(1_300);
        assert_eq!(r.l.phase(), Phase::Open);
        assert_eq!(r.effects(), Vec::<Effect>::new());
    }

    #[test]
    fn row_closing_session_closed_keeps_the_local_reason_and_a_duplicate_changes_nothing() {
        let mut r = Rig::new();
        r.open();
        r.input(1_300, LifecycleInput::UserStop);
        r.update(1_300);
        r.input(1_400, LifecycleInput::Closed { reason: Some(IdStr::new("client_closed").unwrap()) });
        assert_eq!((r.l.phase(), r.l.close_reason()), (Phase::Closed, Some(CloseReason::UserStop)));
        r.input(1_401, LifecycleInput::Closed { reason: Some(IdStr::new("other").unwrap()) });
        assert_eq!(r.l.close_reason(), Some(CloseReason::UserStop));
    }

    #[test]
    fn row_closing_deadline_closes() {
        let mut r = Rig::new();
        r.open();
        r.input(1_300, LifecycleInput::UserStop);
        r.update(1_300);
        r.effects();
        r.update(3_299);
        assert_eq!(r.l.phase(), Phase::Closing);
        r.update(3_300);
        assert_eq!((r.l.phase(), r.l.close_reason()), (Phase::Closed, Some(CloseReason::UserStop)));
        assert_eq!(r.effects(), Vec::<Effect>::new());
    }

    #[test]
    fn row_any_transport_lost_closes_with_connection_lost_unless_already_closing() {
        let mut r = Rig::new();
        r.input(1_100, LifecycleInput::TransportLost);
        assert_eq!((r.l.phase(), r.l.close_reason()), (Phase::Closed, Some(CloseReason::ConnectionLost)));

        let mut r = Rig::new();
        r.input(1_131, LifecycleInput::DcOpen { at: ms(1_131) });
        r.input(1_140, LifecycleInput::TransportLost);
        assert_eq!((r.l.phase(), r.l.close_reason()), (Phase::Closed, Some(CloseReason::ConnectionLost)));

        let mut r = Rig::new();
        r.open();
        r.input(1_300, LifecycleInput::TransportLost);
        assert_eq!((r.l.phase(), r.l.close_reason()), (Phase::Closed, Some(CloseReason::ConnectionLost)));

        let mut r = Rig::new();
        r.open();
        r.input(1_300, LifecycleInput::Hangup);
        r.update(1_300);
        r.input(1_310, LifecycleInput::TransportLost);
        assert_eq!((r.l.phase(), r.l.close_reason()), (Phase::Closed, Some(CloseReason::Hangup)));
        r.input(1_320, LifecycleInput::TransportLost);
        assert_eq!(r.l.phase(), Phase::Closed);
    }

    #[test]
    fn transport_overflow_retains_its_cause_unless_already_closing() {
        use crate::input::OverflowSource;
        let overflow = Overflow::full(OverflowSource::TransportOutput, 256);
        let mut r = Rig::new();
        r.open();
        r.input(1_300, LifecycleInput::TransportOverflow(overflow));
        assert_eq!((r.l.phase(), r.l.close_reason()), (Phase::Closed, Some(CloseReason::TransportOverflow(overflow))));

        let mut r = Rig::new();
        r.open();
        r.input(1_300, LifecycleInput::UserStop);
        r.input(1_310, LifecycleInput::TransportOverflow(overflow));
        assert_eq!((r.l.phase(), r.l.close_reason()), (Phase::Closed, Some(CloseReason::UserStop)));
    }

    #[test]
    fn unknown_event_type_closes_with_protocol_error_other_rejections_do_not() {
        let mut r = Rig::new();
        r.open();
        r.input(1_300, LifecycleInput::Rejected(Rejection::PreHandshake));
        r.input(1_300, LifecycleInput::Rejected(Rejection::Codec(RejectReason::MissingField("event_id"))));
        r.input(1_300, LifecycleInput::Rejected(Rejection::Codec(RejectReason::IdTooLong)));
        assert_eq!(r.l.phase(), Phase::Open);
        r.input(1_300, LifecycleInput::Rejected(Rejection::Codec(RejectReason::UnknownType)));
        r.update(1_300);
        assert_eq!((r.l.phase(), r.l.close_reason()), (Phase::Closing, Some(CloseReason::ProtocolError)));
        assert_eq!(r.effects(), [Effect::Wire(Out::SessionClose)]);
    }

    #[test]
    fn an_event_missing_a_required_field_closes_with_protocol_error() {
        let mut r = Rig::new();
        r.open();
        r.input(1_300, LifecycleInput::Rejected(Rejection::Codec(RejectReason::BadEvent("label_id"))));
        r.update(1_300);
        assert_eq!((r.l.phase(), r.l.close_reason()), (Phase::Closing, Some(CloseReason::ProtocolError)));
        assert_eq!(r.effects(), [Effect::Wire(Out::SessionClose)]);
    }

    #[test]
    fn codec_closes_keep_the_reference_text_of_the_first() {
        for (r, text) in [
            (RejectReason::Oversized, "Skydive event exceeds 65,536 bytes."),
            (RejectReason::InvalidJson, "Skydive event contains invalid JSON."),
            (RejectReason::MissingField("type"), "Skydive event does not match the v1 protocol."),
            (RejectReason::BadBatch("batch_seq"), "Skydive event does not match the v1 protocol."),
            (RejectReason::UnknownOp, "Skydive event does not match the v1 protocol."),
            (RejectReason::BadEvent("label_id"), "Skydive event does not match the v1 protocol."),
        ] {
            let mut r2 = Rig::new();
            r2.open();
            r2.input(1_300, LifecycleInput::Rejected(Rejection::Codec(r)));
            r2.input(1_301, LifecycleInput::Rejected(Rejection::Codec(RejectReason::UnknownType)));
            r2.update(1_301);
            assert_eq!((r2.l.close_reason(), r2.l.close_detail()), (Some(CloseReason::ProtocolError), Some(text)), "{r:?}");
        }
    }

    #[test]
    fn a_full_decode_arena_closes_with_client_overloaded() {
        let mut r = Rig::new();
        r.open();
        let close = CloseReason::ClientOverloaded(crate::input::Overflow::full(crate::input::OverflowSource::WireArena, 65_536));
        r.input(1_300, LifecycleInput::Close(close));
        r.update(1_300);
        assert_eq!((r.l.phase(), r.l.close_reason()), (Phase::Closing, Some(close)));
        assert_eq!(r.effects(), [Effect::Wire(Out::SessionClose)]);
    }

    #[test]
    fn duplicate_session_created_is_ignored() {
        let mut r = Rig::new();
        r.open();
        r.input(1_300, LifecycleInput::Created { at: ms(1_300), created: created(Some(5), None, None) });
        assert_eq!(r.l.phase(), Phase::Open);
        assert_eq!(r.effects(), Vec::<Effect>::new(), "no second startup record and no close");
    }

    #[test]
    fn user_stop_before_the_data_channel_closes_without_sending() {
        let mut r = Rig::new();
        r.input(1_100, LifecycleInput::UserStop);
        r.update(1_100);
        assert_eq!((r.l.phase(), r.l.close_reason()), (Phase::Closed, Some(CloseReason::UserStop)));
        assert_eq!(r.effects(), Vec::<Effect>::new());
    }

    #[test]
    fn a_full_outbox_keeps_session_close_owed() {
        let mut r = Rig::new();
        r.open();
        for _ in 0..crate::effects::OUTBOX_CAP {
            r.out.push(Effect::HideReview).unwrap();
        }
        r.input(1_300, LifecycleInput::UserStop);
        r.update(1_300);
        assert!(r.l.send_close);
        r.out.clear();
        r.update(1_305);
        assert_eq!(r.effects(), [Effect::Wire(Out::SessionClose)]);
    }
}
