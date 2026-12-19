//! One `e2e.action_stages` row per action, from the stamps the collector already correlates.

use std::collections::VecDeque;

use portos_skydive_core::ids::IdStr;
use portos_skydive_core::latency::e2e::Outcome;
use portos_skydive_core::latency::event::{ActionStamps, Data, Waits};
use portos_skydive_core::time::MonoTime;

use super::action::Action;
use super::pending::Pending;
use super::{Bridge, Stage};

/// 2: `frame_captured_ns` is the capture mark (was the composition time, now `frame_composed_ns`),
/// `command_id` is the call-local stand-in and `capture_ntp_ms` was added.
const VERSION: u32 = 2;

/// Absolute stamps the stage durations do not keep. Everything else is already on the action.
#[derive(Clone, Copy, Default)]
pub(super) struct Stamps {
    pub(super) batch_seq: Option<u64>,
    pub(super) decoded: Option<MonoTime>,
    pub(super) outcome: Option<Outcome>,
    /// First and last input step issued by the executor.
    pub(super) input: (Option<MonoTime>, Option<MonoTime>),
    pub(super) sent: Option<MonoTime>,
    /// The first frame showing the effect.
    pub(super) frame: Option<FrameStamps>,
    /// The overlay presented the drawing.
    pub(super) presented: Option<MonoTime>,
}

/// The first frame that showed an action's effect.
#[derive(Clone, Copy)]
pub(super) struct FrameStamps {
    /// Its `capture_mark.seq`.
    pub(super) seq: u64,
    /// The compositor's present target for the picture: can be a little after `captured` and `sent`.
    pub(super) composed: MonoTime,
    /// Its `capture_mark.mono_ns`: no later than `composed`, and before it was encoded and sent.
    pub(super) captured: MonoTime,
    /// str0m took the frame.
    pub(super) sent: MonoTime,
}

/// The overlay presented drawing `id`: stamp the action, or the admitted command still awaiting its trace.
pub(super) fn presented(actions: &mut [Action], pending: &mut VecDeque<Pending>, id: IdStr, at: MonoTime) {
    if let Some(a) = actions.iter_mut().rev().find(|a| a.trace.id == id) {
        a.stamps.presented = Some(at);
    } else if let Some(p) = pending.iter_mut().rev().find(|p| p.id == id) {
        p.stamps.presented = Some(at);
    }
}

pub(super) fn action(bridge: &mut Bridge, a: &Action, waiting_for: Option<Stage>, now: MonoTime) {
    let (s, t) = (a.stamps, &a.trace);
    let at = |time: Option<MonoTime>| time.map(|time| bridge.relative(time));
    let stamps = ActionStamps {
        received_ns: at(Some(a.received)),
        decoded_ns: at(s.decoded),
        staged_ns: at(Some(t.staged)),
        selected_ns: at(t.selected),
        dispatched_ns: at(a.dispatch),
        decided_ns: at(Some(t.decided)),
        input_first_ns: at(s.input.0),
        input_last_ns: at(s.input.1),
        executed_ns: at(a.executor_done),
        result_queued_ns: at(Some(a.result)),
        result_sent_ns: at(s.sent),
        frame_composed_ns: at(s.frame.map(|f| f.composed)),
        frame_captured_ns: at(s.frame.map(|f| f.captured)),
        frame_sent_ns: at(s.frame.map(|f| f.sent)),
        presented_ns: at(s.presented),
    };
    let [outbox_ns, in_flight_ns, quiet_ns, sleep_ns] = t.waits_ns;
    let data = Data::ActionStages {
        stages_version: VERSION,
        action: bridge.ordinal(t.id),
        command_id: Some(t.id),
        capture_ntp_ms: t.capture.map(|ntp| ntp.0),
        batch_seq: s.batch_seq,
        kind: t.kind,
        outcome: s.outcome,
        ticks_waited: t.ticks_waited,
        waits: Waits { outbox_ns, in_flight_ns, quiet_ns, sleep_ns },
        waiting_for,
        frame_seq: s.frame.map(|f| f.seq),
        stamps,
    };
    bridge.diagnostic(now, data);
}

/// An admitted action that never got its completion trace.
pub(super) fn pending(bridge: &mut Bridge, p: &Pending, now: MonoTime) {
    let at = |time: Option<MonoTime>| time.map(|time| bridge.relative(time));
    let stamps = ActionStamps {
        received_ns: at(Some(p.received)),
        decoded_ns: at(p.stamps.decoded),
        staged_ns: at(Some(p.staged)),
        selected_ns: at(p.selected),
        ..ActionStamps::default()
    };
    let data = Data::ActionStages {
        stages_version: VERSION,
        action: bridge.ordinal(p.id),
        command_id: Some(p.id),
        capture_ntp_ms: None,
        batch_seq: p.stamps.batch_seq,
        kind: p.sample.kind,
        outcome: p.stamps.outcome,
        ticks_waited: p.sample.ticks,
        waits: Waits::default(),
        waiting_for: p.sample.outstanding,
        frame_seq: None,
        stamps,
    };
    bridge.diagnostic(now, data);
}
