//! Phase C's output to the sinks (core spec 4.3), and each ring's rule when it is full (spec 7).

use portos_skydive_core::effects::Effect;
use portos_skydive_core::input::{ExecReport, FullRing, Input, InputKind};
use portos_skydive_core::overflow::{Overflow, OverflowSource};
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::time::MonoTime;
use portos_skydive_core::wire::types::{HeldKeys, ResultStatus};

use super::stats::RouteCounts;
use crate::edge::{Refused, Sinks};
use crate::rings::Rings;

/// Where an effect goes; the discriminant indexes `TickWork::effects`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lane {
    Transport = 0,
    Executor = 1,
    Capture = 2,
    Overlay = 3,
    Store = 4,
    Job = 5,
    Ui = 6,
}

/// How many lanes there are.
pub const LANES: usize = 7;

pub(super) const fn lane(e: &Emitted<'_>) -> Lane {
    let effect = match e {
        Emitted::Wire { .. } => return Lane::Transport,
        Emitted::Body { effect, .. } | Emitted::Effect { effect, .. } => effect,
    };
    match effect {
        Effect::Wire(_) | Effect::WireHistory(_) => Lane::Transport,
        Effect::Execute { cmd, .. } if cmd.is_annotation() => Lane::Overlay,
        Effect::Execute { .. } | Effect::ReleaseAll | Effect::CancelSpotlight => Lane::Executor,
        Effect::InspectCapture { .. } => Lane::Capture,
        Effect::Draw(..) | Effect::ClearAnnotations | Effect::ShowReview { .. } | Effect::HideReview => Lane::Overlay,
        Effect::StorePut { .. } | Effect::Snapshot { .. } | Effect::StoreSession => Lane::Store,
        Effect::ChunkPut { .. } | Effect::ChunkDrop { .. } | Effect::ChunkRelease { .. } => Lane::Job,
        Effect::UiState(_) => Lane::Ui,
    }
}

/// Failed command reports the loop owes the next tick. One more refusal is `RingFull(Executor)`.
pub(crate) const OWED_CAP: usize = 8;
/// Room for them and for one `RingFull` report, which therefore can never be lost.
pub(super) const OWED_SLOTS: usize = OWED_CAP + 1;

/// What one tick's routing leaves for the next.
#[derive(Debug, Default)]
pub(super) struct Owed {
    /// Failed command reports and a `RingFull` for the next tick.
    pub inputs: Vec<Input>,
    /// The core has heard (or will hear next tick) that the transport is lost: from the pump's
    /// `Closed`, a refused wire message or a pump gone without a word. It is fed once.
    pub transport_lost: bool,
    /// An outbound failure takes its own slot so a refused command cannot hide it.
    pub transport_failure: Option<Input>,
    /// A `RingFull` was owed; the session closes on it, so it is owed once.
    ring_full: bool,
}

impl Owed {
    pub fn new() -> Self {
        Self { inputs: Vec::with_capacity(OWED_SLOTS), transport_lost: false, transport_failure: None, ring_full: false }
    }

    /// Whether this tick's answers are not used up yet. Checked before a seq is taken, so the
    /// ring's seqs have no gaps.
    fn room(&self) -> bool {
        self.inputs.len() < OWED_CAP
    }
}

/// Routes one tick's output. Never blocks: every sink is `try_send` or a latest-value cell.
pub(super) struct Router<'a> {
    pub sinks: &'a mut Sinks,
    pub rings: &'a Rings,
    pub owed: &'a mut Owed,
    pub counts: &'a mut RouteCounts,
    pub now: MonoTime,
    /// This tick's effects by lane, handed over or not.
    pub routed: [u32; LANES],
}

impl Router<'_> {
    pub fn route(&mut self, e: Emitted<'_>) -> bool {
        if matches!(e, Emitted::Wire { out: portos_skydive_core::wire::types::Out::SessionClose, .. }) {
            self.sinks.overlay.end_overlay();
        }
        let lane = lane(&e);
        if let Some(n) = self.routed.get_mut(lane as usize) {
            *n = n.saturating_add(1);
        }
        let sent = match lane {
            Lane::Transport => self.sinks.transport.send(e),
            Lane::Executor => self.sinks.executor.send(e),
            Lane::Capture => self.sinks.capture.send(e),
            Lane::Overlay => self.sinks.overlay.send(e),
            Lane::Store => self.sinks.store.send(e),
            Lane::Job => self.sinks.job.send(e),
            Lane::Ui => self.sinks.ui.send(e),
        };
        if let Err(refused) = sent {
            self.refused(lane, &e, refused);
        }
        sent.is_ok()
    }

    /// The tick's routing is done: the transport sink finishes what earlier ticks left (frames
    /// behind a busy pool). Only the transport has such work, so only its sink is flushed; a
    /// refusal there is the transport's, as in [`Self::route`].
    pub fn flush(&mut self) {
        self.counts.overlay_points_dropped = self.sinks.overlay.outside_points();
        if let Err(refusal) = self.sinks.transport.flush() {
            self.transport_refused(refusal);
        }
    }

    /// The transport refused a message: the core hears the typed cause once, on the next tick.
    fn transport_refused(&mut self, refusal: Refused) {
        let c = &mut *self.counts;
        c.transport_refused = c.transport_refused.saturating_add(1);
        if !core::mem::replace(&mut self.owed.transport_lost, true) {
            let kind = match refusal {
                Refused::Overflow(overflow) => InputKind::TransportOverflow(overflow),
                Refused::Unavailable => InputKind::TransportLost,
            };
            self.owed.transport_failure = Some(Input::new(self.now, self.rings.transport.next_seq(), kind));
        }
    }

    /// The ring's rule when full (core spec 7).
    fn refused(&mut self, lane: Lane, e: &Emitted<'_>, refusal: Refused) {
        let c = &mut *self.counts;
        match lane {
            Lane::Transport => self.transport_refused(refusal),
            Lane::Executor => {
                if let Emitted::Effect { effect: Effect::Execute { id, .. }, .. } = e {
                    c.execute_refused = c.execute_refused.saturating_add(1);
                    self.refuse_command(*id, false);
                } else {
                    c.release_refused = c.release_refused.saturating_add(1);
                }
            }
            Lane::Capture => c.capture_refused = c.capture_refused.saturating_add(1),
            Lane::Overlay => {
                c.overlay_dropped = c.overlay_dropped.saturating_add(1);
                if let Emitted::Effect { effect: Effect::Execute { id, .. }, .. } = e {
                    self.refuse_command(*id, true);
                }
            }
            Lane::Ui => c.ui_refused = c.ui_refused.saturating_add(1),
            Lane::Store => self.failed(FullRing::Store, refusal),
            Lane::Job => self.failed(FullRing::Job, refusal),
        }
    }

    fn refuse_command(&mut self, id: portos_skydive_core::ids::IdStr, overlay: bool) {
        if self.owed.room() {
            let report = ExecReport { id, status: ResultStatus::Failed, code: None, held: HeldKeys::new(), at: self.now };
            let kind = if overlay { InputKind::OverlayRefused(report) } else { InputKind::ExecReport(report) };
            self.owed.inputs.push(Input::new(self.now, self.rings.executor.next_seq(), kind));
        } else {
            self.owed_full();
        }
    }

    /// A ring that must not fill did, or a refusal the loop cannot answer: the core hears it as
    /// `RingFull` on that ring's source next tick and closes `CLIENT_OVERLOADED`. Every such
    /// refusal is counted; only the first is reported (a seq is taken only for it).
    fn owed_full(&mut self) {
        self.failed(FullRing::Executor, Refused::Overflow(Overflow::full(OverflowSource::OwedReports, OWED_CAP)));
    }

    fn failed(&mut self, ring: FullRing, refusal: Refused) {
        let kind = match refusal {
            Refused::Overflow(overflow) => {
                self.counts.overloads = self.counts.overloads.saturating_add(1);
                InputKind::RingFull(ring, overflow)
            }
            Refused::Unavailable => InputKind::LaneFailed(ring),
        };
        if self.owed.ring_full {
            return;
        }
        let seq = match ring {
            FullRing::Store => self.rings.store.next_seq(),
            FullRing::Job => self.rings.job.next_seq(),
            FullRing::Executor => self.rings.executor.next_seq(),
            FullRing::Hooks => self.rings.hooks.next_seq(),
            FullRing::Capture => self.rings.capture.next_seq(),
        };
        self.owed.ring_full = true;
        self.owed.inputs.push(Input::new(self.now, seq, kind));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use portos_skydive_core::bounded::BumpArena;
    use portos_skydive_core::effects::{FrameRef, JobRef};
    use portos_skydive_core::ids::{Epoch, IdStr, Revision};
    use portos_skydive_core::input::Source;
    use portos_skydive_core::input::bus::CloseReason;
    use portos_skydive_core::schedule::{Schedule, SessionConfig};
    use portos_skydive_core::systems::guard::QuietPeriods;
    use portos_skydive_core::systems::lifecycle::{LifecycleConfig, SessionExpect};
    use portos_skydive_core::time::{ClockMap, Now, NtpMs};
    use portos_skydive_core::wire::types::{Command, Out};

    use super::*;
    use crate::edge::{EffectSink, LoopClock, ManualClock, Refused};

    /// An executor ring that is always full.
    struct Full;
    impl EffectSink for Full {
        fn send(&mut self, _: Emitted<'_>) -> Result<(), Refused> {
            Err(Refused::Unavailable)
        }
    }

    /// The core keeps one command in flight, so a live session refuses at most one `Execute` a
    /// tick; this drives the router directly to fill the owed slots in one tick.
    #[test]
    fn more_refused_commands_than_owed_slots_are_failed_then_ring_full() {
        let at = MonoTime(1_000_000_000);
        let map = ClockMap { mono0: at, ntp0: NtpMs(4_006_385_000_000) };
        let clock: Arc<dyn LoopClock> = Arc::new(ManualClock::new(at, map));
        let (_tx, rings) = Rings::new(&clock);
        let mut sinks = Sinks::discard();
        sinks.executor = Box::new(Full);
        let (mut owed, mut counts) = (Owed::new(), RouteCounts::default());
        let mut router = Router { sinks: &mut sinks, rings: &rings, owed: &mut owed, counts: &mut counts, now: at, routed: [0; LANES] };
        let store = BumpArena::<16>::new();
        let refused = OWED_CAP + 2;
        for n in 0..refused {
            let id = IdStr::new(&format!("c{n}")).unwrap();
            router.route(Emitted::Effect { effect: Effect::Execute { id, cmd: Command::Stop, epoch: Epoch(1) }, arena: store.read() });
        }
        assert_eq!((counts.execute_refused, counts.overloads), (u32::try_from(refused).unwrap(), 2), "the two not answered");
        let failed: Vec<String> = owed
            .inputs
            .iter()
            .filter_map(|i| match i.kind {
                InputKind::ExecReport(r) if r.status == ResultStatus::Failed => Some(r.id.as_str().to_owned()),
                _ => None,
            })
            .collect();
        let first: Vec<String> = (0..OWED_CAP).map(|n| format!("c{n}")).collect();
        assert_eq!(failed, first, "the first ones are answered Failed");
        assert_eq!(owed.inputs.len(), OWED_SLOTS);
        let overflow = Overflow::full(OverflowSource::OwedReports, OWED_CAP);
        assert_eq!(
            owed.inputs.last().map(|i| i.kind),
            Some(InputKind::RingFull(FullRing::Executor, overflow)),
            "then RingFull, in its slot"
        );

        let lifecycle = LifecycleConfig {
            t_offer: at,
            t_answer: at,
            expect: SessionExpect { ids: None, window_index: 0, revision: Some(Revision(1)), history_number: Some(1), history: None },
        };
        let mut s = Schedule::new(SessionConfig { seed: 1, epoch: Epoch(1), lifecycle, quiet: QuietPeriods::default() });
        s.tick(Now { mono: at, ntp: map.ntp_at(at) }, owed.inputs.drain(..), |_| ());
        let applied: Vec<(Source, u32)> = s.applied().map(|k| (k.source, k.seq)).collect();
        let want: Vec<(Source, u32)> = (0..=u32::try_from(OWED_CAP).unwrap()).map(|n| (Source::Executor, n)).collect();
        assert_eq!(applied, want, "the reports, then RingFull on the executor ring's next seq");
        assert_eq!(s.close_reason(), Some(CloseReason::ClientOverloaded(overflow)));
    }

    #[test]
    fn full_overlay_counts_the_dropped_draw_but_always_admits_clear_and_hide() {
        let now = MonoTime(0);
        let clock: Arc<dyn LoopClock> = Arc::new(ManualClock::new(now, ClockMap { mono0: now, ntp0: NtpMs(0) }));
        let (tx, rings) = Rings::new(&clock);
        let mut sinks = Sinks::discard();
        let (sink, verify) = crate::edge::overlay::paused(tx.executor, clock).unwrap();
        sinks.overlay = sink;
        let (mut owed, mut counts) = (Owed::new(), RouteCounts::default());
        let mut router = Router { sinks: &mut sinks, rings: &rings, owed: &mut owed, counts: &mut counts, now, routed: [0; LANES] };
        let arena = BumpArena::<16>::new();
        let mut send = |effect| router.route(Emitted::Effect { effect, arena: arena.read() });
        send(Effect::ShowReview { generation: 1, epoch: Epoch(0), at: None, action: None, until: MonoTime::from_ms(500) });
        for _ in 0..64 {
            send(Effect::Draw(Command::Angle { degrees: 45.0 }, Epoch(0)));
        }
        send(Effect::ClearAnnotations);
        send(Effect::HideReview);
        send(Effect::Execute { id: IdStr::new("clear").unwrap(), cmd: Command::AnnotationsClear, epoch: Epoch(0) });
        assert_eq!(counts.overlay_dropped, 1);
        assert_eq!(owed.inputs.len(), 0);
        verify();
    }

    #[test]
    fn each_effect_has_its_lane() {
        let id = IdStr::new("c").unwrap();
        let store = BumpArena::<16>::new();
        let arena = store.read();
        let cases = [
            (Effect::Wire(Out::SessionClose), Lane::Transport),
            (Effect::WireHistory(FrameRef { index: 0 }), Lane::Transport),
            (Effect::Execute { id, cmd: Command::Stop, epoch: Epoch(0) }, Lane::Executor),
            (Effect::ReleaseAll, Lane::Executor),
            (Effect::InspectCapture { request: 1, id, t: NtpMs(0), deadline: MonoTime(1) }, Lane::Capture),
            (Effect::ClearAnnotations, Lane::Overlay),
            (Effect::HideReview, Lane::Overlay),
            (Effect::Snapshot { origin_revision: Revision(1), page: 0, legacy: false }, Lane::Store),
            (Effect::StorePut { revision: Revision(1), update: JobRef::Assembly(0) }, Lane::Store),
            (Effect::ChunkDrop { assembly: 0 }, Lane::Job),
            (Effect::ChunkRelease { slot: 0 }, Lane::Job),
        ];
        for (effect, want) in cases {
            assert_eq!(lane(&Emitted::Effect { effect, arena }), want, "{effect:?}");
        }
    }
}
