//! Inspect (C7): one inspect at a time, from `ArmInspect` to a settled frame or a timeout (spec 5.5,
//! 6.3).

use crate::bounded::Ring;
use crate::check::Violation;
use crate::effects::{Effect, Outbox};
use crate::ids::SlotIdx;
use crate::input::InspectSent;
use crate::input::bus::{ARM_INSPECT_CAP, ArmInspect, COMPLETED_CAP, Completed, Outcome};
use crate::input::views::{Phase, Views};
use crate::metrics::Histogram;
use crate::time::{MonoTime, Now, NtpMs};
use crate::wire::types::{ResultCode, ResultStatus};

/// How long after the inspect IDR left the inspect is settled (spec 3.3).
pub const SETTLE_NS: u64 = 350_000_000;

/// How far before the command's capture an `inspect.started` may be (the reference's context
/// window, `window_ms`).
const START_BEFORE_MS: u64 = 50;
/// How far after it (the reference's `MAX_INSPECT_FUTURE_MS`).
const START_AFTER_MS: u64 = 60_000;

/// What Inspect owns in phase A.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectInput {
    /// `computer.inspect.started`.
    Started {
        capture: Option<NtpMs>,
    },
    /// `telemetry.frame`.
    Frame {
        frame_id: Option<u64>,
        capture: Option<NtpMs>,
    },
    Sent(InspectSent),
}

/// The senders Inspect may use. `completed` is the next-tick lane back to Commands.
pub struct InspectPorts<'a> {
    pub completed: &'a mut Ring<Completed, COMPLETED_CAP>,
    pub outbox: &'a mut Outbox,
}

/// What Inspect receives on the forward lane.
pub struct InspectInbox<'a> {
    pub arm: &'a mut Ring<ArmInspect, ARM_INSPECT_CAP>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    Pending { slot: SlotIdx, command: NtpMs, timeout: MonoTime },
    Written { slot: SlotIdx, command: NtpMs, done: MonoTime, timeout: MonoTime },
    Settling { slot: SlotIdx, done: MonoTime, timeout: MonoTime },
}

/// What Inspect counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InspectCounters {
    /// A start without a matching written still.
    pub stale_starts: u32,
    /// A completion the next-tick lane had no room for.
    pub lost: u32,
}

pub struct Inspect {
    state: State,
    request: u64,
    /// When the inspect in `state` had its batch arrive.
    ready: MonoTime,
    counters: InspectCounters,
    latency: Histogram,
}

// Spec 5.5: about 48 B, plus the latency histogram (metrics, spec 3.5).
const _: () = assert!(core::mem::size_of::<Inspect>() <= 128);

impl Inspect {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: State::Idle,
            request: 0,
            ready: MonoTime(0),
            counters: InspectCounters { stale_starts: 0, lost: 0 },
            latency: Histogram::EMPTY,
        }
    }

    pub fn on_input(&mut self, now: Now, input: InspectInput, _ports: &mut InspectPorts<'_>) {
        // Write reports and peer messages share the reliable transport FIFO. A start before
        // the write cannot acknowledge this picture. Generic frame telemetry never selects it.
        match (self.state, input) {
            (State::Pending { slot, command, timeout }, InspectInput::Sent(s)) if s.request == self.request && s.at < timeout => {
                self.state = State::Written { slot, command, done: s.at.saturating_add_ns(SETTLE_NS), timeout };
            }
            (State::Written { slot, command, done, timeout }, InspectInput::Started { capture: Some(t) })
                if t.saturating_add(START_BEFORE_MS) >= command && t <= command.saturating_add(START_AFTER_MS) && now.mono < timeout =>
            {
                self.state = State::Settling { slot, done, timeout };
            }
            (State::Pending { .. } | State::Written { .. }, InspectInput::Started { .. }) => {
                self.counters.stale_starts = self.counters.stale_starts.saturating_add(1);
            }
            _ => {}
        }
    }

    pub fn update(
        &mut self,
        now: Now,
        views: &Views<'_>,
        inbox: InspectInbox<'_>,
        ports: &mut InspectPorts<'_>,
        mut settled: impl FnMut(u64),
    ) {
        if matches!(views.phase.phase, Phase::Closing | Phase::Closed) {
            self.state = State::Idle;
            while inbox.arm.pop().is_some() {}
            return;
        }
        while let Some(a) = inbox.arm.pop() {
            if self.state == State::Idle {
                self.ready = a.ready;
                self.request = self.request.wrapping_add(1);
                self.state = State::Pending { slot: a.id, command: a.t, timeout: a.deadline };
                // A skipped command must never replace the pending request in the media cell.
                let _ = ports.outbox.push(Effect::InspectCapture { id: a.command, t: a.t, request: self.request, deadline: a.deadline });
            } else {
                self.complete(ports, a.id, ResultStatus::Skipped, Some(ResultCode::InspectionPending));
            }
        }
        match self.state {
            State::Settling { slot, done, .. } if done <= now.mono => {
                settled(SETTLE_NS.saturating_add(now.mono.saturating_since(done)));
                self.latency.record_since(Some(self.ready), now.mono);
                self.complete(ports, slot, ResultStatus::Succeeded, None);
            }
            State::Pending { slot, timeout, .. } | State::Written { slot, timeout, .. } | State::Settling { slot, timeout, .. }
                if timeout <= now.mono =>
            {
                self.latency.record_since(Some(self.ready), now.mono);
                self.complete(ports, slot, ResultStatus::Failed, Some(ResultCode::InspectionTimeout));
            }
            State::Idle | State::Pending { .. } | State::Written { .. } | State::Settling { .. } => return,
        }
        self.state = State::Idle;
    }

    fn complete(&mut self, ports: &mut InspectPorts<'_>, id: SlotIdx, status: ResultStatus, code: Option<ResultCode>) {
        if ports.completed.push(Completed { id, outcome: Outcome { status, code, review: None } }).is_err() {
            self.counters.lost = self.counters.lost.saturating_add(1);
        }
    }

    /// Inspects from batch arrival to completion.
    #[must_use]
    pub const fn latency(&self) -> Histogram {
        self.latency
    }

    #[must_use]
    pub const fn counters(&self) -> InspectCounters {
        self.counters
    }

    #[must_use]
    pub fn deadline(&self) -> Option<MonoTime> {
        match self.state {
            State::Idle => None,
            State::Pending { timeout, .. } | State::Written { timeout, .. } => Some(timeout),
            State::Settling { done, timeout, .. } => Some(done.min(timeout)),
        }
    }

    /// # Errors
    /// Never: the state machine has no cross-field invariant beyond its shape.
    pub const fn check(&self) -> Result<(), Violation> {
        Ok(())
    }
}

impl Default for Inspect {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::fresh::InputContext;
    use crate::ids::Epoch;
    use crate::input::MarkRing;
    use crate::input::views::{CommandsView, ContextView, GuardView, PhaseView};

    struct Rig {
        i: Inspect,
        arm: Ring<ArmInspect, ARM_INSPECT_CAP>,
        done: Ring<Completed, COMPLETED_CAP>,
        out: Outbox,
        marks: MarkRing<64>,
    }

    fn at(ms: u64) -> Now {
        Now { mono: MonoTime::from_ms(ms), ntp: NtpMs(100_000 + ms) }
    }

    impl Rig {
        fn new() -> Self {
            Self { i: Inspect::new(), arm: Ring::new(), done: Ring::new(), out: Outbox::new(), marks: MarkRing::new() }
        }
        /// Arms slot `id` with capture `t` (NTP ms) at `ms`; it times out 3 s later.
        fn arm(&mut self, id: u16, t: u64, ms: u64) {
            self.arm
                .push(ArmInspect {
                    command: crate::ids::IdStr::new("inspect").unwrap(),
                    id: SlotIdx(id),
                    t: NtpMs(t),
                    ready: MonoTime::from_ms(ms),
                    deadline: MonoTime::from_ms(ms + 3_000),
                })
                .unwrap();
            self.tick(ms, Phase::Open);
        }
        fn tick(&mut self, ms: u64, phase: Phase) {
            self.tick_observed(ms, phase, |_| {});
        }
        fn tick_observed(&mut self, ms: u64, phase: Phase, settled: impl FnMut(u64)) {
            let views = Views {
                context: ContextView { ctx: InputContext::new(), newest: None, epoch: Epoch(1), marks: &self.marks },
                commands: CommandsView::default(),
                guard: GuardView::default(),
                phase: PhaseView { phase },
            };
            let mut p = InspectPorts { completed: &mut self.done, outbox: &mut self.out };
            self.i.update(at(ms), &views, InspectInbox { arm: &mut self.arm }, &mut p, settled);
        }
        fn put(&mut self, ms: u64, input: InspectInput) {
            let mut p = InspectPorts { completed: &mut self.done, outbox: &mut self.out };
            self.i.on_input(at(ms), input, &mut p);
        }
        fn sent(&mut self, t: u64, ms: u64) {
            self.put(ms, InspectInput::Sent(InspectSent { request: self.i.request, capture: NtpMs(t), at: MonoTime::from_ms(ms) }));
        }
        fn started(&mut self, capture: Option<u64>, ms: u64) {
            self.put(ms, InspectInput::Started { capture: capture.map(NtpMs) });
        }
        fn completed(&mut self) -> Vec<(u16, ResultStatus, Option<ResultCode>)> {
            core::iter::from_fn(|| self.done.pop()).map(|c| (c.id.0, c.outcome.status, c.outcome.code)).collect()
        }
    }

    #[test]
    fn settles_350_ms_after_the_matching_write_and_start() {
        let mut r = Rig::new();
        r.arm(1, 100_000, 0);
        r.started(Some(100_025), 25);
        r.sent(100_025, 30);
        r.started(Some(99_949), 40);
        r.started(Some(160_001), 45);
        r.started(None, 46);
        assert_eq!(r.i.deadline(), Some(MonoTime::from_ms(3_000)));
        assert_eq!(r.i.counters().stale_starts, 4);
        r.started(Some(99_950), 200); // 50 ms before the command, independent of the still
        assert_eq!(r.i.deadline(), Some(MonoTime::from_ms(380)));
        r.tick(375, Phase::Open);
        assert_eq!(r.completed().len(), 0);
        r.tick(380, Phase::Open);
        assert_eq!(r.completed(), [(1, ResultStatus::Succeeded, None)]);
        assert_eq!(r.i.deadline(), None);
    }

    #[test]
    fn inspect_settle_budget_detects_a_delayed_tick_on_the_manual_timeline() {
        use crate::time::{NS_PER_MS, TICK_NS};

        let in_budget = |ns| (SETTLE_NS..=SETTLE_NS + TICK_NS).contains(&ns);
        let tick_ms = TICK_NS / NS_PER_MS;
        for (delay_ms, expected) in [(0, true), (2 * tick_ms, false)] {
            let mut r = Rig::new();
            r.arm(1, 100_000, 0);
            r.sent(100_000, 31);
            r.started(Some(100_000), 40);
            let due = 31 + SETTLE_NS / NS_PER_MS;
            let aligned = due.div_ceil(tick_ms) * tick_ms;
            let mut measured = None;
            r.tick_observed(aligned - tick_ms, Phase::Open, |ns| measured = Some(ns));
            assert_eq!(measured, None);
            r.tick_observed(aligned + delay_ms, Phase::Open, |ns| measured = Some(ns));
            assert_eq!(measured.map(in_budget), Some(expected));
        }
    }

    #[test]
    fn even_matching_frame_telemetry_cannot_select_a_still() {
        let mut r = Rig::new();
        r.arm(1, 100_000, 0);
        r.sent(100_010, 30);
        r.put(40, InspectInput::Frame { frame_id: Some(7), capture: Some(NtpMs(100_010)) });
        r.tick(3_000, Phase::Open);
        assert_eq!(r.completed(), [(1, ResultStatus::Failed, Some(ResultCode::InspectionTimeout))]);
    }

    #[test]
    fn stale_future_or_missing_starts_and_other_inspects_idrs_do_not_count() {
        let mut r = Rig::new();
        r.arm(1, 100_000, 0);
        r.started(Some(99_949), 10);
        r.started(None, 11);
        r.started(Some(100_100), 12); // now.ntp is 100_012: 88 ms in the future
        r.put(30, InspectInput::Sent(InspectSent { request: 0, capture: NtpMs(100_025), at: MonoTime::from_ms(30) }));
        assert_eq!(r.i.counters().stale_starts, 3);
        r.started(Some(100_025), 40);
        r.tick(2_999, Phase::Open);
        assert!(r.completed().is_empty(), "no IDR for this inspect yet");
        r.tick(3_000, Phase::Open);
        assert_eq!(r.completed(), [(1, ResultStatus::Failed, Some(ResultCode::InspectionTimeout))]);
    }

    #[test]
    fn a_first_acknowledgment_at_the_deadline_is_too_late() {
        let mut r = Rig::new();
        r.arm(1, 100_000, 0);
        r.sent(100_010, 30);
        r.started(Some(100_010), 3_000);
        r.tick(3_000, Phase::Open);
        assert_eq!(r.completed(), [(1, ResultStatus::Failed, Some(ResultCode::InspectionTimeout))]);
    }

    #[test]
    fn settle_done_wins_over_a_timeout_in_the_same_tick() {
        let mut r = Rig::new();
        r.arm(1, 100_000, 0);
        r.sent(100_000, 2_700);
        r.started(Some(100_000), 2_750);
        r.tick(3_100, Phase::Open);
        assert_eq!(r.completed(), [(1, ResultStatus::Succeeded, None)]);
    }

    #[test]
    fn a_second_inspect_is_skipped_while_one_is_open() {
        let mut r = Rig::new();
        r.arm(1, 100_000, 0);
        r.arm(2, 100_005, 5);
        assert_eq!(r.out.len(), 1);
        assert_eq!(r.completed(), [(2, ResultStatus::Skipped, Some(ResultCode::InspectionPending))]);
        r.tick(3_000, Phase::Open);
        assert_eq!(r.completed(), [(1, ResultStatus::Failed, Some(ResultCode::InspectionTimeout))]);
        r.arm(3, 100_000, 4_000);
        r.put(4_010, InspectInput::Sent(InspectSent { request: 1, capture: NtpMs(104_005), at: MonoTime::from_ms(4_010) }));
        r.started(Some(104_005), 4_020);
        r.tick(4_500, Phase::Open);
        assert_eq!(r.i.deadline(), Some(MonoTime::from_ms(7_000)));
        assert!(r.completed().is_empty(), "idle again: the next one is armed");
    }

    #[test]
    fn closing_drops_the_open_inspect_silently() {
        let mut r = Rig::new();
        r.arm(1, 100_000, 0);
        r.tick(10, Phase::Closing);
        r.tick(5_000, Phase::Closing);
        assert_eq!(r.completed().len(), 0);
        assert_eq!(r.i.deadline(), None);
        assert_eq!(r.i.check(), Ok(()));
    }
}
