//! Context (C4): the A/B/C input context and the capture-mark ring (spec 5.1, 6.2).

use crate::check::Violation;
use crate::fresh::InputContext;
use crate::ids::Epoch;
use crate::input::views::ContextView;
use crate::input::{CaptureMark, DisplayEpoch, MarkRing};
use crate::time::{MonoTime, Now};

/// Marks held: 2.1 s at 30 fps.
pub const MARKS: usize = 64;

/// What Context owns in phase A.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextInput {
    Mark(CaptureMark),
    Display(DisplayEpoch),
}

/// Context sends nothing to other systems; the struct exists so its shape matches the others.
#[derive(Debug, Default)]
pub struct ContextPorts;

/// Context receives nothing from other systems.
#[derive(Debug, Default)]
pub struct ContextInbox;

pub struct Context {
    ctx: InputContext,
    marks: MarkRing<MARKS>,
    epoch: Epoch,
}

// Spec 5.1: about 1.6 KiB of marks plus the context; budget 2 KiB.
const _: () = assert!(core::mem::size_of::<Context>() <= 2048);

impl Context {
    /// Unarmed, id 1, for the granted display's `epoch`.
    #[must_use]
    pub const fn new(epoch: Epoch) -> Self {
        Self { ctx: InputContext::new(), marks: MarkRing::new(), epoch }
    }

    pub fn on_input(&mut self, _now: Now, input: ContextInput, _ports: &mut ContextPorts) {
        match input {
            ContextInput::Mark(m) => self.mark(m),
            ContextInput::Display(d) => self.display(d),
        }
    }

    fn mark(&mut self, m: CaptureMark) {
        if m.epoch != self.epoch {
            return; // a mark from another epoch is dropped
        }
        self.marks.push(m);
        self.ctx.b = Some(m.ntp);
        if self.ctx.a.is_none() {
            self.ctx.a = Some(m.ntp);
            self.ctx.invalid = false;
        }
    }

    fn display(&mut self, d: DisplayEpoch) {
        if d.0 == self.epoch {
            return; // unchanged
        }
        self.epoch = d.0;
        self.ctx.id = self.ctx.id.saturating_add(1);
        self.ctx.invalid = true;
        self.ctx.c = self.ctx.b;
        self.ctx.a = None;
        self.ctx.b = None;
    }

    /// Phase B: nothing to do, marks and epochs are applied in phase A. Context takes no `Views`:
    /// it runs first and publishes the view the others read.
    pub fn update(&mut self, _now: Now, _inbox: ContextInbox, _ports: &mut ContextPorts) {}

    /// Published after phase B; Guard, Commands and Inspect read it in the same tick.
    #[must_use]
    pub fn view(&self) -> ContextView<'_> {
        ContextView { ctx: self.ctx, newest: self.marks.newest().map(|m| m.seq), epoch: self.epoch, marks: &self.marks }
    }

    /// Context has no timers.
    #[must_use]
    pub const fn deadline(&self) -> Option<MonoTime> {
        None
    }

    /// # Errors
    /// A [`Violation`] when the id is 0 or an invalid context still holds A or B, or a valid one lacks them.
    pub fn check(&self) -> Result<(), Violation> {
        if self.ctx.id == 0 {
            return Err(Violation::new("context", "id-never-zero"));
        }
        let armed = self.ctx.a.is_some() && self.ctx.b.is_some();
        if self.ctx.invalid == armed {
            return Err(Violation::new("context", "armed-iff-valid"));
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::fresh::fresh;
    use crate::ids::FrameSeq;
    use crate::time::NtpMs;

    const E1: Epoch = Epoch(1);
    const E2: Epoch = Epoch(2);

    fn now() -> Now {
        Now { mono: MonoTime(0), ntp: NtpMs(0) }
    }
    fn mark(seq: u64, ntp: u64, epoch: Epoch) -> CaptureMark {
        CaptureMark { seq: FrameSeq(seq), ntp: NtpMs(ntp), mono: MonoTime(ntp * 1_000_000), epoch, inspect: false }
    }
    fn feed(c: &mut Context, i: ContextInput) {
        c.on_input(now(), i, &mut ContextPorts);
        assert_eq!(c.check(), Ok(()));
    }

    #[test]
    fn row_unarmed_mark_in_current_epoch_arms_with_a_equal_b_equal_mark() {
        let mut c = Context::new(E1);
        assert!(c.view().ctx.invalid);
        feed(&mut c, ContextInput::Mark(mark(1, 1_000, E1)));
        let v = c.view().ctx;
        assert_eq!((v.id, v.invalid, v.a, v.b, v.c), (1, false, Some(NtpMs(1_000)), Some(NtpMs(1_000)), None));
    }

    #[test]
    fn row_unarmed_keeps_c_when_arming() {
        let mut c = Context::new(E1);
        feed(&mut c, ContextInput::Mark(mark(1, 1_000, E1)));
        feed(&mut c, ContextInput::Display(DisplayEpoch(E2)));
        feed(&mut c, ContextInput::Mark(mark(2, 5_000, E2)));
        let v = c.view().ctx;
        assert_eq!((v.id, v.a, v.b, v.c), (2, Some(NtpMs(5_000)), Some(NtpMs(5_000)), Some(NtpMs(1_000))));
    }

    #[test]
    fn row_armed_mark_in_current_epoch_moves_only_b() {
        let mut c = Context::new(E1);
        feed(&mut c, ContextInput::Mark(mark(1, 1_000, E1)));
        feed(&mut c, ContextInput::Mark(mark(2, 1_033, E1)));
        let v = c.view().ctx;
        assert_eq!((v.a, v.b, v.invalid), (Some(NtpMs(1_000)), Some(NtpMs(1_033)), false));
        assert_eq!(c.view().newest, Some(FrameSeq(2)));
    }

    #[test]
    fn row_any_display_epoch_changed_unarms_bumps_id_and_sets_c_to_old_b() {
        let mut c = Context::new(E1);
        feed(&mut c, ContextInput::Mark(mark(1, 1_000, E1)));
        feed(&mut c, ContextInput::Mark(mark(2, 1_033, E1)));
        feed(&mut c, ContextInput::Display(DisplayEpoch(E2)));
        let v = c.view().ctx;
        assert_eq!((v.id, v.invalid, v.a, v.b, v.c), (2, true, None, None, Some(NtpMs(1_033))));
        assert_eq!(c.view().epoch, E2);
        assert!(!fresh(&v, Some(NtpMs(1_033))));
    }

    #[test]
    fn row_any_display_epoch_changed_from_unarmed_also_bumps_id() {
        let mut c = Context::new(E1);
        feed(&mut c, ContextInput::Display(DisplayEpoch(E2)));
        let v = c.view().ctx;
        assert_eq!((v.id, v.invalid, v.c), (2, true, None));
    }

    #[test]
    fn display_epoch_equal_to_current_changes_nothing() {
        let mut c = Context::new(E1);
        feed(&mut c, ContextInput::Mark(mark(1, 1_000, E1)));
        let before = c.view().ctx;
        feed(&mut c, ContextInput::Display(DisplayEpoch(E1)));
        assert_eq!(c.view().ctx, before);
    }

    #[test]
    fn row_any_mark_from_an_old_epoch_is_dropped() {
        let mut c = Context::new(E1);
        feed(&mut c, ContextInput::Mark(mark(1, 1_000, E1)));
        feed(&mut c, ContextInput::Display(DisplayEpoch(E2)));
        let before = c.view().ctx;
        feed(&mut c, ContextInput::Mark(mark(2, 9_000, E1)));
        assert_eq!(c.view().ctx, before);
        assert_eq!(c.view().marks.len(), 1);
        assert_eq!(c.view().newest, Some(FrameSeq(1)));
    }

    #[test]
    fn two_seconds_of_30_fps_marks_fit_the_ring_without_loss() {
        let mut c = Context::new(E1);
        for n in 0..60u64 {
            feed(&mut c, ContextInput::Mark(mark(n + 1, 1_000 + n * 33, E1)));
        }
        let v = c.view();
        assert_eq!(v.marks.len(), 60);
        assert_eq!(v.marks.iter().next().map(|m| m.seq.0), Some(1));
    }

    #[test]
    fn three_seconds_of_30_fps_marks_wrap_the_ring_and_keep_the_newest_64() {
        let mut c = Context::new(E1);
        for n in 0..90u64 {
            feed(&mut c, ContextInput::Mark(mark(n + 1, 1_000 + n * 33, E1)));
        }
        let v = c.view();
        assert_eq!(v.marks.len(), MARKS);
        assert_eq!(v.marks.iter().next().map(|m| m.seq.0), Some(27));
        assert_eq!(v.newest, Some(FrameSeq(90)));
        assert_eq!((v.ctx.a, v.ctx.b), (Some(NtpMs(1_000)), Some(NtpMs(1_000 + 89 * 33))));
    }
}
