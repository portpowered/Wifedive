//! Review (C8): the review card of `computer.confirm`, from `ArmReview` to Tab, the countdown, a
//! cancel or a newer review (spec 5.6, 6.4).

use crate::bounded::Ring;
use crate::check::Violation;
use crate::effects::{Effect, Outbox, REVIEW_EFFECTS_MAX};
use crate::ids::SlotIdx;
use crate::input::bus::{ARM_REVIEW_CAP, ArmReview, COMPLETED_CAP, CancelReviewLane, Completed, Outcome};
use crate::input::views::{Phase, Views};
use crate::time::{MonoTime, Now};
use crate::wire::types::ReviewOutcome;

/// What Review owns in phase A.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewInput {
    /// Tab on the painted generation of the review card.
    Continue(u64),
}

/// The senders Review may use. `completed` is the next-tick lane back to Commands.
pub struct ReviewPorts<'a> {
    pub completed: &'a mut Ring<Completed, COMPLETED_CAP>,
    pub outbox: &'a mut Outbox,
}

/// What Review receives on the forward lane.
pub struct ReviewInbox<'a> {
    pub arm: &'a mut Ring<ArmReview, ARM_REVIEW_CAP>,
    pub cancel: &'a mut CancelReviewLane,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    Showing { slot: SlotIdx, until: MonoTime },
}

const fn ended(review: ReviewOutcome) -> Outcome {
    Outcome::reviewed(review)
}

pub struct Review {
    state: State,
    /// Session-local. Zero means no painted card. Command slots can be reused.
    generation: u64,
    /// A Tab without a matching review, or a completion the next-tick lane had no room for.
    ignored: u32,
}

// Spec 5.6: up to 32 B including the generation.
const _: () = assert!(core::mem::size_of::<Review>() <= 32);
// The outbox reserve covers a tick's worst case: a cancel's hide, a show per arm, the deadline's hide.
const _: () = assert!(ARM_REVIEW_CAP + 2 <= REVIEW_EFFECTS_MAX);

impl Review {
    #[must_use]
    pub const fn new() -> Self {
        Self { state: State::Idle, generation: 0, ignored: 0 }
    }

    /// Tab continues the review showing.
    pub fn on_input(&mut self, _now: Now, input: ReviewInput, ports: &mut ReviewPorts<'_>) {
        let ReviewInput::Continue(painted) = input;
        if let State::Showing { slot, .. } = self.state
            && painted == self.generation
        {
            self.hide(ports, slot, ended(ReviewOutcome::Continued));
        } else {
            self.ignored = self.ignored.saturating_add(1);
        }
    }

    /// A cancel first, then new reviews (each replaces the one showing), then the countdown.
    pub fn update(&mut self, now: Now, views: &Views<'_>, inbox: ReviewInbox<'_>, ports: &mut ReviewPorts<'_>) {
        if matches!(views.phase.phase, Phase::Closing | Phase::Closed) {
            // The card goes away with the session; its command is abandoned, not answered.
            if core::mem::replace(&mut self.state, State::Idle) != State::Idle {
                let _ = ports.outbox.push(Effect::HideReview);
            }
            while inbox.arm.pop().is_some() {}
            let _ = inbox.cancel.take();
            return;
        }
        if inbox.cancel.take()
            && let State::Showing { slot, .. } = self.state
        {
            self.hide(ports, slot, Outcome::REVIEW_CANCELLED);
        }
        while let Some(a) = inbox.arm.pop() {
            // A newer confirm cancels the one showing (the reference's answer, spec 6.4).
            if let State::Showing { slot, .. } = self.state {
                self.complete(ports, slot, Outcome::REVIEW_CANCELLED);
            }
            self.generation = self.generation.wrapping_add(1).max(1);
            self.state = State::Showing { slot: a.id, until: a.until };
            let _ = ports.outbox.push(Effect::ShowReview {
                generation: self.generation,
                epoch: views.context.epoch,
                at: a.at,
                action: a.action,
                until: a.until,
            });
        }
        if let State::Showing { slot, until } = self.state
            && until <= now.mono
        {
            self.hide(ports, slot, ended(ReviewOutcome::Elapsed));
        }
    }

    fn hide(&mut self, ports: &mut ReviewPorts<'_>, slot: SlotIdx, outcome: Outcome) {
        self.state = State::Idle;
        let _ = ports.outbox.push(Effect::HideReview);
        self.complete(ports, slot, outcome);
    }

    fn complete(&mut self, ports: &mut ReviewPorts<'_>, id: SlotIdx, outcome: Outcome) {
        if ports.completed.push(Completed { id, outcome }).is_err() {
            self.ignored = self.ignored.saturating_add(1);
        }
    }

    #[must_use]
    pub const fn deadline(&self) -> Option<MonoTime> {
        match self.state {
            State::Idle => None,
            State::Showing { until, .. } => Some(until),
        }
    }

    /// # Errors
    /// Never: one slot cannot disagree with itself.
    pub const fn check(&self) -> Result<(), Violation> {
        Ok(())
    }
}

impl Default for Review {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fresh::InputContext;
    use crate::ids::Epoch;
    use crate::input::MarkRing;
    use crate::input::views::{CommandsView, ContextView, GuardView, PhaseView};
    use crate::time::NtpMs;
    use crate::wire::types::{ResultCode, ResultStatus};

    struct Rig {
        r: Review,
        arm: Ring<ArmReview, ARM_REVIEW_CAP>,
        cancel: CancelReviewLane,
        done: Ring<Completed, COMPLETED_CAP>,
        out: Outbox,
        marks: MarkRing<64>,
    }

    type Done = (u16, ResultStatus, Option<ResultCode>, Option<ReviewOutcome>);

    impl Rig {
        fn new() -> Self {
            let (arm, cancel, done, out, marks) = (Ring::new(), CancelReviewLane::default(), Ring::new(), Outbox::new(), MarkRing::new());
            Self { r: Review::new(), arm, cancel, done, out, marks }
        }
        fn arm(&mut self, id: u16, until_ms: u64) {
            self.arm.push(ArmReview { id: SlotIdx(id), until: MonoTime::from_ms(until_ms), at: None, action: None }).unwrap();
        }
        fn tick(&mut self, ms: u64, phase: Phase) {
            let views = Views {
                context: ContextView { ctx: InputContext::new(), newest: None, epoch: Epoch(1), marks: &self.marks },
                commands: CommandsView::default(),
                guard: GuardView::default(),
                phase: PhaseView { phase },
            };
            let now = Now { mono: MonoTime::from_ms(ms), ntp: NtpMs(ms) };
            let mut p = ReviewPorts { completed: &mut self.done, outbox: &mut self.out };
            self.r.update(now, &views, ReviewInbox { arm: &mut self.arm, cancel: &mut self.cancel }, &mut p);
            assert_eq!(self.r.check(), Ok(()));
        }
        fn tab(&mut self, painted: u64) {
            let now = Now { mono: MonoTime(0), ntp: NtpMs(0) };
            self.r.on_input(now, ReviewInput::Continue(painted), &mut ReviewPorts { completed: &mut self.done, outbox: &mut self.out });
        }
        fn completed(&mut self) -> Vec<Done> {
            core::iter::from_fn(|| self.done.pop()).map(|c| (c.id.0, c.outcome.status, c.outcome.code, c.outcome.review)).collect()
        }
        fn effects(&mut self) -> Vec<Effect> {
            core::iter::from_fn(|| self.out.pop()).collect()
        }
    }

    const SHOW: fn(u64, u64) -> Effect =
        |generation, until| Effect::ShowReview { generation, epoch: Epoch(1), at: None, action: None, until: MonoTime::from_ms(until) };

    #[test]
    fn tab_continues_and_the_countdown_elapses() {
        let mut r = Rig::new();
        r.arm(1, 400);
        r.tick(0, Phase::Open);
        assert_eq!(r.effects(), [SHOW(1, 400)]);
        assert_eq!(r.r.deadline(), Some(MonoTime::from_ms(400)));
        r.tab(1);
        assert_eq!(r.effects(), [Effect::HideReview]);
        assert_eq!(r.completed(), [(1, ResultStatus::Succeeded, None, Some(ReviewOutcome::Continued))]);
        r.tab(1);
        assert!(r.completed().is_empty(), "no review showing");
        r.arm(2, 900);
        r.tick(500, Phase::Open);
        r.tick(895, Phase::Open);
        assert_eq!(r.completed().len(), 0);
        r.tick(900, Phase::Open);
        assert_eq!(r.completed(), [(2, ResultStatus::Succeeded, None, Some(ReviewOutcome::Elapsed))]);
        assert_eq!(r.effects(), [SHOW(2, 900), Effect::HideReview]);
    }

    #[test]
    fn tab_during_replacement_paint_cannot_continue_either_review() {
        let mut r = Rig::new();
        r.arm(1, 5000);
        r.tick(0, Phase::Open);
        let [Effect::ShowReview { generation: painted, .. }] = r.effects()[..] else { unreachable!() };
        r.arm(2, 5000);
        r.tick(5, Phase::Open);
        // The second ShowReview is still in the outbox. The hook can only see the first card.
        r.tab(painted);
        assert_eq!(r.completed(), [(1, ResultStatus::Interrupted, Some(ResultCode::ReviewCancelled), None)]);
        let [Effect::ShowReview { generation: next, .. }] = r.effects()[..] else { unreachable!() };
        assert_ne!(next, painted);
        r.tab(painted); // An old press queued until after the new card was painted.
        assert!(r.completed().is_empty() && r.effects().is_empty());
        r.tab(next);
        assert_eq!(r.completed(), [(2, ResultStatus::Succeeded, None, Some(ReviewOutcome::Continued))]);
        assert_eq!(r.effects(), [Effect::HideReview]);
    }

    #[test]
    fn a_cancel_or_a_newer_review_ends_the_open_one_review_cancelled_without_output() {
        let mut r = Rig::new();
        r.arm(1, 5_000);
        r.arm(2, 6_000);
        r.tick(0, Phase::Open);
        assert_eq!(r.completed(), [(1, ResultStatus::Interrupted, Some(ResultCode::ReviewCancelled), None)], "replaced: cancelled");
        assert_eq!(r.effects(), [SHOW(1, 5_000), SHOW(2, 6_000)]);
        r.cancel.push();
        r.tick(10, Phase::Open);
        assert_eq!(r.completed(), [(2, ResultStatus::Interrupted, Some(ResultCode::ReviewCancelled), None)]);
        assert_eq!(r.effects(), [Effect::HideReview]);
        r.cancel.push();
        r.tick(20, Phase::Open);
        assert!(r.completed().is_empty() && r.effects().is_empty(), "nothing to cancel");
    }

    #[test]
    fn closing_hides_the_card_and_answers_nothing() {
        let mut r = Rig::new();
        r.arm(1, 400);
        r.tick(0, Phase::Open);
        let _ = r.effects();
        r.tick(500, Phase::Closing);
        assert_eq!(r.completed().len(), 0);
        assert_eq!(r.effects(), [Effect::HideReview]);
        assert_eq!(r.r.deadline(), None);
        r.tick(505, Phase::Closing);
        assert!(r.effects().is_empty(), "hidden once");
    }
}
