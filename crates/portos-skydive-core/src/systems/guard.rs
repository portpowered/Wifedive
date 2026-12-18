//! Guard (C10): notices the user's own input, interrupts Commands and NACKs the model (spec 5.2, F7,
//! F11).
//!
//! Three scopes, by the class of the physical event (the reference, 2026-12-16): `pointer` (mouse
//! movement), `keyboard` (keys and modifier changes) and `all` (mouse buttons, drags, the wheel,
//! gestures). A scope has **pending** real input from its first real event until a captured frame
//! passes with no new real event in that scope and nothing of that scope still held down. There is
//! no fixed "user active" window. Each pending scope sends its own NACK per newer frame.

use crate::check::Violation;
use crate::effects::{Effect, Outbox};
use crate::ids::FrameSeq;
use crate::input::bus::{Interrupt, InterruptLane};
use crate::input::views::{GuardView, Views};
use crate::input::{PhysicalInput, PhysicalKind, Scope};
use crate::metrics::GuardMetrics;
use crate::time::{MonoTime, NS_PER_MS, Now};
use crate::wire::types::{InputNack, NackScope, Out};

/// How long desktop commands wait after real input stops (the reference's
/// `skydive.*QuietPeriodMilliseconds`; plugin config `pointer_quiet_period_ms`,
/// `keyboard_quiet_period_ms`, `click_quiet_period_ms`). Each defaults to 0: commands resume at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct QuietPeriods {
    pub pointer_ms: u32,
    pub keyboard_ms: u32,
    /// Used instead of `pointer_ms`, when longer, if the last pointer event was a button press.
    pub click_ms: u32,
}

impl QuietPeriods {
    /// The quiet period after `scope` stops being pending: the keyboard's, or for the mouse scopes
    /// the pointer's, or the click's when longer and the last pointer event was a button press.
    const fn after(self, scope: Scope, clicked: bool) -> u32 {
        match scope {
            Scope::Keyboard => self.keyboard_ms,
            Scope::Pointer | Scope::All if clicked && self.click_ms > self.pointer_ms => self.click_ms,
            Scope::Pointer | Scope::All => self.pointer_ms,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ScopeState {
    pending: bool,
    /// First real event of the pending stretch (meaningful while `pending`).
    since: MonoTime,
    latest: MonoTime,
    /// Keys or buttons of this scope the user holds down now.
    held_down: u8,
    /// A real event arrived since the last frame the guard looked at.
    fresh: bool,
}

impl ScopeState {
    const IDLE: Self = Self { pending: false, since: MonoTime(0), latest: MonoTime(0), held_down: 0, fresh: false };
}

const fn nack_scope(scope: Scope) -> NackScope {
    match scope {
        Scope::Pointer => NackScope::Pointer,
        Scope::Keyboard => NackScope::Keyboard,
        Scope::All => NackScope::All,
    }
}

/// The senders Guard may use.
pub struct GuardPorts<'a> {
    pub interrupts: &'a mut InterruptLane,
    pub outbox: &'a mut Outbox,
}

/// Guard receives nothing from other systems.
#[derive(Debug, Default)]
pub struct GuardInbox;

pub struct Guard {
    /// By [`Scope::index`]: pointer, keyboard, all.
    scopes: [ScopeState; Scope::ALL.len()],
    /// The last pointer event was a button press: a press since the last movement, drag step or
    /// wheel (a release does not change it).
    clicked: bool,
    last_nack_frame: FrameSeq,
    quiet: QuietPeriods,
    resume_at: Option<MonoTime>,
    metrics: GuardMetrics,
}

// Spec 5.2 says about 64 bytes per two scopes; three scopes and the quiet periods fit 128.
const _: () = assert!(core::mem::size_of::<Guard>() <= 128);

impl Guard {
    #[must_use]
    pub const fn new(quiet: QuietPeriods) -> Self {
        Self {
            scopes: [ScopeState::IDLE; Scope::ALL.len()],
            clicked: false,
            last_nack_frame: FrameSeq(0),
            quiet,
            resume_at: None,
            metrics: GuardMetrics { interrupts: 0 },
        }
    }

    fn pending(&self, scope: Scope) -> bool {
        self.scopes.get(scope.index()).is_some_and(|s| s.pending)
    }

    /// A real input. Returns true when it sends the first `Interrupt` of a scope's pending stretch.
    pub fn on_input(&mut self, _now: Now, input: PhysicalInput, ports: &mut GuardPorts<'_>) -> bool {
        self.clicked = match (input.scope, input.kind) {
            (Scope::All, PhysicalKind::Down) => true,
            (Scope::Pointer | Scope::All, PhysicalKind::Motion) => false,
            (Scope::Keyboard, _) | (Scope::Pointer | Scope::All, PhysicalKind::Up | PhysicalKind::Down) => self.clicked,
        };
        let Some(s) = self.scopes.get_mut(input.scope.index()) else { return false };
        match input.kind {
            PhysicalKind::Down => s.held_down = s.held_down.saturating_add(1),
            PhysicalKind::Up => s.held_down = s.held_down.saturating_sub(1),
            PhysicalKind::Motion => {}
        }
        s.fresh = true;
        if s.pending {
            s.latest = s.latest.max(input.at);
            false
        } else {
            (s.pending, s.since, s.latest) = (true, input.at, input.at);
            ports.interrupts.push(Interrupt::from(input));
            self.metrics.interrupts = self.metrics.interrupts.saturating_add(1);
            true
        }
    }

    /// Phase B: on each newer frame, end the scopes the frame passed quietly, then NACK each one
    /// still pending, in the order pointer, keyboard, all. `views.commands` is the previous tick's
    /// (Commands runs later); its held keys change only on executor reports.
    pub fn update(&mut self, now: Now, views: &Views<'_>, _inbox: GuardInbox, ports: &mut GuardPorts<'_>) {
        if self.resume_at.is_some_and(|r| r <= now.mono) {
            self.resume_at = None;
        }
        let Some(newest) = views.context.newest else { return };
        if newest <= self.last_nack_frame {
            return;
        }
        self.last_nack_frame = newest;
        let (quiet, clicked) = (self.quiet, self.clicked);
        let mut resume = self.resume_at;
        for (s, scope) in self.scopes.iter_mut().zip(Scope::ALL) {
            if s.pending && !s.fresh && s.held_down == 0 {
                s.pending = false;
                let ms = quiet.after(scope, clicked);
                let until = now.mono.saturating_add_ns(u64::from(ms).saturating_mul(NS_PER_MS));
                if until > now.mono {
                    resume = Some(resume.map_or(until, |r| r.max(until)));
                }
            }
            s.fresh = false;
        }
        self.resume_at = resume;
        let held = views.commands.held_modifiers;
        for (s, scope) in self.scopes.iter().zip(Scope::ALL).filter(|(s, _)| s.pending) {
            let nack = InputNack { scope: nack_scope(scope), since: s.since, latest: s.latest, held };
            // A full outbox is recorded by the outbox itself and reported by the schedule.
            let _ = ports.outbox.push(Effect::Wire(Out::InputNack(nack)));
        }
    }

    #[must_use]
    pub const fn metrics(&self) -> GuardMetrics {
        self.metrics
    }

    /// Which scopes are pending, and the end of the quiet period, as of the last `update`.
    #[must_use]
    pub fn view(&self) -> GuardView {
        GuardView {
            pointer: self.pending(Scope::Pointer),
            keyboard: self.pending(Scope::Keyboard),
            all: self.pending(Scope::All),
            resume_at: self.resume_at,
        }
    }

    /// The end of the quiet period. Pending input ends on a frame, not on a timer.
    #[must_use]
    pub const fn deadline(&self) -> Option<MonoTime> {
        self.resume_at
    }

    /// # Errors
    /// A [`Violation`] when a pending scope's latest input precedes its first.
    pub fn check(&self) -> Result<(), Violation> {
        if self.scopes.iter().any(|s| s.pending && s.latest < s.since) {
            return Err(Violation::new("guard", "latest-not-before-since"));
        }
        Ok(())
    }
}

impl Default for Guard {
    fn default() -> Self {
        Self::new(QuietPeriods::default())
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::fresh::InputContext;
    use crate::ids::Epoch;
    use crate::input::MarkRing;
    use crate::input::views::{CommandsView, ContextView, PhaseView};
    use crate::time::NtpMs;
    use crate::wire::types::{HeldKey, HeldKeys};

    struct Rig {
        g: Guard,
        lane: InterruptLane,
        out: Outbox,
        marks: MarkRing<64>,
    }

    fn ms(n: u64) -> MonoTime {
        MonoTime::from_ms(n)
    }
    fn now(n: u64) -> Now {
        Now { mono: ms(n), ntp: NtpMs(0) }
    }
    fn held(keys: &[&str]) -> HeldKeys {
        let mut h = HeldKeys::new();
        for k in keys {
            h.push(HeldKey::from_name(k).unwrap()).unwrap();
        }
        h
    }

    impl Rig {
        fn new() -> Self {
            Self::with(QuietPeriods::default())
        }
        fn with(q: QuietPeriods) -> Self {
            Self { g: Guard::new(q), lane: InterruptLane::new(), out: Outbox::new(), marks: MarkRing::new() }
        }
        fn event(&mut self, scope: Scope, kind: PhysicalKind, at_ms: u64) {
            let mut p = GuardPorts { interrupts: &mut self.lane, outbox: &mut self.out };
            self.g.on_input(now(at_ms), PhysicalInput { scope, kind, at: ms(at_ms) }, &mut p);
            assert_eq!(self.g.check(), Ok(()));
        }
        fn input(&mut self, scope: Scope, at_ms: u64) {
            self.event(scope, PhysicalKind::Motion, at_ms);
        }
        fn update(&mut self, at_ms: u64, newest: Option<u64>, keys: &[&str]) {
            let views = Views {
                context: ContextView { ctx: InputContext::new(), newest: newest.map(FrameSeq), epoch: Epoch(1), marks: &self.marks },
                commands: CommandsView { held_modifiers: held(keys), ..CommandsView::default() },
                guard: GuardView::default(),
                phase: PhaseView::default(),
            };
            let mut p = GuardPorts { interrupts: &mut self.lane, outbox: &mut self.out };
            self.g.update(now(at_ms), &views, GuardInbox, &mut p);
            assert_eq!(self.g.check(), Ok(()));
        }
        fn nacks(&mut self) -> Vec<InputNack> {
            let mut v = Vec::new();
            while let Some(e) = self.out.pop() {
                let Effect::Wire(Out::InputNack(n)) = e else { panic!("unexpected effect {e:?}") };
                v.push(n);
            }
            v
        }
        fn interrupts(&mut self) -> Vec<Interrupt> {
            let mut v = Vec::new();
            while let Some(i) = self.lane.pop() {
                v.push(i);
            }
            v
        }
    }

    #[test]
    fn the_first_event_of_a_pending_stretch_interrupts_once() {
        let mut r = Rig::new();
        r.input(Scope::Pointer, 1_000);
        r.input(Scope::Pointer, 1_100);
        r.input(Scope::Pointer, 1_250);
        assert_eq!(r.interrupts(), [Interrupt { scope: Scope::Pointer, at: ms(1_000) }]);
        assert_eq!(r.g.view(), GuardView { pointer: true, keyboard: false, all: false, resume_at: None });
        assert_eq!(r.g.deadline(), None, "no timer: pending ends on a frame");
    }

    #[test]
    fn pending_lasts_until_a_frame_passes_with_no_new_event_then_nacks_stop() {
        let mut r = Rig::new();
        r.input(Scope::Pointer, 1_000);
        r.update(1_005, None, &[]);
        assert!(r.g.view().pointer, "no frame yet: still pending, no NACK");
        assert_eq!(r.nacks().len(), 0);
        r.update(1_030, Some(1), &[]);
        assert_eq!(r.nacks().len(), 1, "a frame after an event: NACK");
        // Ten seconds without a frame: still pending (no 300 ms window).
        r.update(11_000, None, &[]);
        assert!(r.g.view().pointer);
        r.update(11_030, Some(2), &[]);
        assert!(r.nacks().is_empty(), "the frame passed quietly: no NACK");
        assert!(!r.g.view().pointer);
        r.update(11_060, Some(3), &[]);
        assert!(r.nacks().is_empty(), "nothing pending, nothing sent");
    }

    #[test]
    fn one_nack_per_newer_frame_with_the_same_since_and_the_newest_latest() {
        let mut r = Rig::new();
        for f in 1..=10u64 {
            r.input(Scope::Pointer, 1_000 + f * 33);
            r.update(1_001 + f * 33, Some(f), &[]);
            // The same frame again sends nothing more.
            r.update(1_006 + f * 33, Some(f), &[]);
        }
        let n = r.nacks();
        assert_eq!(n.len(), 10);
        assert!(n.iter().all(|x| x.since == ms(1_033) && x.scope == NackScope::Pointer));
        assert_eq!(n.iter().map(|x| x.latest).collect::<Vec<_>>(), (1..=10).map(|f| ms(1_000 + f * 33)).collect::<Vec<_>>());
        assert_eq!(r.interrupts().len(), 1);
    }

    #[test]
    fn a_key_held_down_keeps_the_scope_pending_until_it_is_released() {
        let mut r = Rig::new();
        r.event(Scope::Keyboard, PhysicalKind::Down, 1_000);
        for f in 1..=5u64 {
            r.update(1_000 + f * 33, Some(f), &[]);
        }
        assert_eq!(r.nacks().len(), 5, "held down: one NACK per frame without new events");
        r.event(Scope::Keyboard, PhysicalKind::Up, 1_200);
        r.update(1_201, Some(6), &[]);
        assert_eq!(r.nacks().len(), 1, "the frame that saw the release");
        r.update(1_234, Some(7), &[]);
        assert_eq!(r.nacks().len(), 0);
        assert!(!r.g.view().keyboard);
    }

    #[test]
    fn each_pending_scope_sends_its_own_nack_per_frame_in_scope_order() {
        let mut r = Rig::new();
        r.input(Scope::All, 1_000);
        r.input(Scope::Keyboard, 1_010);
        r.input(Scope::Pointer, 1_050);
        r.input(Scope::Keyboard, 1_060);
        r.update(1_065, Some(1), &["shift"]);
        let nack = |scope, since, latest, keys: &[&str]| InputNack { scope, since: ms(since), latest: ms(latest), held: held(keys) };
        assert_eq!(
            r.nacks(),
            [
                nack(NackScope::Pointer, 1_050, 1_050, &["shift"]),
                nack(NackScope::Keyboard, 1_010, 1_060, &["shift"]),
                nack(NackScope::All, 1_000, 1_000, &["shift"]),
            ],
            "both pending is not `all`: each scope NACKs with its own since and latest"
        );
        assert_eq!(r.interrupts().len(), 3, "one interrupt per scope's stretch");
        // Only the pointer moves on: the others pass quietly, the next NACK is pointer only.
        r.input(Scope::Pointer, 1_080);
        r.update(1_098, Some(2), &[]);
        assert_eq!(r.nacks(), [nack(NackScope::Pointer, 1_050, 1_080, &[])]);
        assert_eq!(r.g.view(), GuardView { pointer: true, keyboard: false, all: false, resume_at: None });
    }

    #[test]
    fn a_button_held_down_keeps_scope_all_pending_through_a_drag_until_it_is_released() {
        let mut r = Rig::new();
        r.event(Scope::All, PhysicalKind::Down, 1_000);
        r.input(Scope::All, 1_010); // a drag step
        for f in 1..=3u64 {
            r.update(1_000 + f * 33, Some(f), &[]);
        }
        assert_eq!(r.nacks().iter().map(|n| n.scope).collect::<Vec<_>>(), [NackScope::All; 3]);
        assert!(r.g.view().all && !r.g.view().pointer, "a drag is `all`, not pointer");
        r.event(Scope::All, PhysicalKind::Up, 1_200);
        r.update(1_201, Some(4), &[]);
        assert_eq!(r.nacks().len(), 1, "the frame that saw the release");
        r.update(1_234, Some(5), &[]);
        assert!(r.nacks().is_empty() && !r.g.view().any());
    }

    #[test]
    fn quiet_periods_set_resume_at_to_the_later_of_the_scopes_that_end() {
        let mut r = Rig::with(QuietPeriods { pointer_ms: 100, keyboard_ms: 250, click_ms: 400 });
        r.input(Scope::Pointer, 1_000);
        r.update(1_015, Some(1), &[]);
        assert_eq!(r.g.view().resume_at, None, "still pending");
        r.update(1_050, Some(2), &[]);
        assert_eq!(r.g.view().resume_at, Some(ms(1_150)));
        assert_eq!(r.g.deadline(), Some(ms(1_150)));
        r.input(Scope::Keyboard, 1_070);
        r.input(Scope::Pointer, 1_070);
        r.update(1_080, Some(3), &[]);
        let scopes: Vec<NackScope> = r.nacks().iter().map(|n| n.scope).collect();
        assert_eq!(scopes, [NackScope::Pointer, NackScope::Pointer, NackScope::Keyboard]);
        r.update(1_100, Some(4), &[]);
        assert_eq!(r.g.view().resume_at, Some(ms(1_350)), "pointer 1 200, keyboard 1 350: the later");
        r.update(1_349, None, &[]);
        assert!(r.g.view().resume_at.is_some());
        r.update(1_350, None, &[]);
        assert_eq!((r.g.view().resume_at, r.g.deadline()), (None, None));
    }

    #[test]
    fn a_click_uses_the_click_quiet_period_and_a_later_move_does_not() {
        let mut r = Rig::with(QuietPeriods { pointer_ms: 100, keyboard_ms: 0, click_ms: 400 });
        r.event(Scope::All, PhysicalKind::Down, 1_000);
        r.event(Scope::All, PhysicalKind::Up, 1_001);
        r.update(1_010, Some(1), &[]);
        r.update(1_043, Some(2), &[]);
        assert_eq!(r.g.view().resume_at, Some(ms(1_443)));
        r.event(Scope::All, PhysicalKind::Down, 2_000);
        r.event(Scope::All, PhysicalKind::Up, 2_001);
        r.input(Scope::Pointer, 2_002);
        r.update(2_010, Some(3), &[]);
        r.update(2_043, Some(4), &[]);
        assert_eq!(r.g.view().resume_at, Some(ms(2_143)));
    }

    #[test]
    fn with_zero_quiet_periods_commands_resume_at_once() {
        let mut r = Rig::new();
        r.input(Scope::Keyboard, 1_000);
        r.update(1_010, Some(1), &[]);
        r.update(1_043, Some(2), &[]);
        assert_eq!(r.g.view(), GuardView::default());
        assert_eq!(r.g.deadline(), None);
    }

    #[test]
    fn a_new_stretch_after_the_scope_went_quiet_interrupts_again() {
        let mut r = Rig::new();
        r.input(Scope::Keyboard, 1_000);
        r.update(1_010, Some(1), &[]);
        r.update(1_043, Some(2), &[]);
        assert_eq!(r.interrupts().len(), 1);
        r.input(Scope::Keyboard, 2_000);
        assert_eq!(r.interrupts(), [Interrupt { scope: Scope::Keyboard, at: ms(2_000) }]);
    }

    #[test]
    fn a_full_outbox_is_recorded_not_a_panic() {
        let mut r = Rig::new();
        r.event(Scope::All, PhysicalKind::Down, 100);
        for f in 1..=300u64 {
            r.update(110, Some(f), &[]);
        }
        assert!(r.out.overflowed());
        assert_eq!(r.out.len(), crate::effects::OUTBOX_CAP);
    }
}
