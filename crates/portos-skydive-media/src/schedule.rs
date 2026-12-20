//! W5's frame scheduler: which frame to take, and when. Pure: the capture
//! thread tells it each captured picture as it arrives and asks it with the
//! current time.
//!
//! - Context frames are paced by [`FramePacer`]: a changed picture goes out
//!   as it arrives once `1/max_fps` passed since the last frame, the newest
//!   one again when the steady gap passes with nothing sent (held for a while
//!   after input), slots locked just after composites.
//!   A late poll takes one frame: missed slots are not made up, so a stall
//!   never causes a burst.
//! - An inspect request is served at the next poll, ahead of the pacing, once.
//! - The first context frame, and the first one after an inspect frame or a
//!   display change, must be an IDR: the inspect IDR replaced the decoder's
//!   parameter sets with its own size. Nothing forces one periodically;
//!   [`KeyframeLatch`] asks again for one that did not come out. A steady
//!   slot that carries a forced IDR goes out as [`SendReason::Keyframe`].

use crate::clock::MonoTime;
use crate::pace::{FramePacer, PacedFrame, Pacing, Prediction, SendReason};
use crate::{FrameKind, FrameSeq};

/// One frame to capture and encode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameJob {
    pub seq: FrameSeq,
    pub kind: FrameKind,
    pub force_idr: bool,
    /// Why a context frame goes out, and the picture it carries; `None` for an inspect.
    pub send: Option<PacedFrame>,
}

#[derive(Debug, Clone)]
pub struct FrameScheduler {
    pacer: FramePacer,
    inspect: bool,
    idr_next: bool,
    seq: u64,
}

/// "Not due": no picture has arrived yet.
const NEVER: MonoTime = MonoTime(u64::MAX);

impl FrameScheduler {
    /// Context frames paced by `pacing`, from the first picture that arrives.
    #[must_use]
    pub fn new(pacing: Pacing) -> Self {
        Self { pacer: FramePacer::new(pacing), inspect: false, idr_next: true, seq: 0 }
    }

    /// A captured picture composed at `composed` arrived at `now`.
    pub fn arrived(&mut self, composed: MonoTime, now: MonoTime) {
        self.pacer.arrived(composed, now);
    }

    /// A captured picture where only the pointer changed ([`FramePacer::pointer_arrived`]).
    pub fn pointer_arrived(&mut self, composed: MonoTime, now: MonoTime) {
        self.pacer.pointer_arrived(composed, now);
    }

    /// Whether our avatar's window is on the display ([`FramePacer::classify`]).
    pub fn classify(&mut self, on: bool) {
        self.pacer.classify(on);
    }

    /// The change reading of the picture composed at `composed` ([`FramePacer::classified`]).
    pub fn classified(&mut self, composed: MonoTime, still: bool) {
        self.pacer.classified(composed, still);
    }

    /// The executor injected a click or a key press at `at`.
    pub fn input(&mut self, at: MonoTime) {
        self.pacer.input(at);
    }

    /// The executor injected another input step at `at` ([`FramePacer::input_step`]).
    pub fn input_step(&mut self, at: MonoTime) {
        self.pacer.input_step(at);
    }

    /// The executor injected a pointer move at `at` ([`FramePacer::input_move`]).
    pub fn input_move(&mut self, at: MonoTime) {
        self.pacer.input_move(at);
    }

    /// The display mode's refresh period ([`FramePacer::nominal_refresh`]).
    pub fn nominal_refresh(&mut self, period_ns: Option<u64>) {
        self.pacer.nominal_refresh(period_ns);
    }

    /// The outcome of the latest input's prediction, once.
    pub fn take_prediction(&mut self) -> Option<Prediction> {
        self.pacer.take_prediction()
    }

    /// The display's refresh period, once the composition times showed it.
    #[must_use]
    pub fn refresh_ns(&self) -> Option<u64> {
        self.pacer.refresh_ns()
    }

    /// Asks for one inspect frame. A second request before it is taken is the
    /// same request.
    pub fn request_inspect(&mut self) {
        self.inspect = true;
    }

    /// Withdraw an expired still without disturbing the context pacing or its forced IDR.
    pub fn cancel_inspect(&mut self) {
        self.inspect = false;
    }

    /// The next context frame must be an IDR (a display change, a new
    /// encoder, PLI/FIR, or an asked-for IDR that did not come out as one).
    pub fn force_idr(&mut self) {
        self.idr_next = true;
    }

    #[must_use]
    pub fn inspect_pending(&self) -> bool {
        self.inspect
    }

    /// When the next frame is due: now (`MonoTime(0)`) if an inspect is waiting, far in the
    /// future until a picture arrived.
    #[must_use]
    pub fn next_due(&self) -> MonoTime {
        if self.inspect { MonoTime(0) } else { self.pacer.next_due().unwrap_or(NEVER) }
    }

    /// The frame to take now, if any. A context frame's slot counts as used from here.
    pub fn poll(&mut self, now: MonoTime) -> Option<FrameJob> {
        if self.inspect {
            self.inspect = false;
            self.idr_next = true;
            return Some(self.job(FrameKind::Inspect, true, None));
        }
        let mut send = self.pacer.poll(now)?;
        self.pacer.sent(send, now);
        let force = std::mem::replace(&mut self.idr_next, false);
        if force && send.reason == SendReason::Steady {
            send.reason = SendReason::Keyframe;
        }
        Some(self.job(FrameKind::Context, force, Some(send)))
    }

    /// `job` was polled but not taken (no picture yet, the display just
    /// changed, or no free surface): what it carried moves to the next frame,
    /// so a forced IDR, an inspect request or a changed picture is never lost.
    pub fn put_back(&mut self, job: FrameJob) {
        match job.kind {
            FrameKind::Inspect => self.request_inspect(),
            FrameKind::Context => {
                if job.force_idr {
                    self.force_idr();
                }
                if let Some(send) = job.send {
                    self.pacer.put_back(send);
                }
            }
        }
    }

    fn job(&mut self, kind: FrameKind, force_idr: bool, send: Option<PacedFrame>) -> FrameJob {
        self.seq += 1;
        FrameJob { seq: FrameSeq(self.seq), kind, force_idr, send }
    }
}

/// How many forced keyframes in a row may come out as delta frames (or be
/// lost) before the latch gives up and counts it: the 30th miss in a row
/// gives up, after 29 asks again. One second at 30 fps: an encoder that
/// honours forced keyframes does so on the forced frame, so 30 misses in a
/// row mean it ignores them, and forcing every frame after that only hides
/// it. The next event (PLI, display change, inspect) asks afresh.
pub const KEYFRAME_MISSES: u32 = 30;

/// Keyframes are asked for only on events (the first frame, an inspect, a
/// display change, a new encoder, PLI/FIR): there is no periodic IDR. An
/// asked-for IDR stays asked for until one is confirmed out of the encoder:
/// if the forced frame comes out as a delta frame (or is lost), the latch
/// says to ask again, until [`KEYFRAME_MISSES`] misses in a row.
#[derive(Debug, Clone, Copy, Default)]
pub struct KeyframeLatch {
    /// The sample time of the latest frame given to the encoder with a forced IDR.
    forced_at: Option<i64>,
    /// Forced keyframes in a row that did not come out as one.
    misses: u32,
    /// Times it gave up after `KEYFRAME_MISSES` misses.
    gave_up: u32,
}

impl KeyframeLatch {
    /// A frame went into the encoder at `sample_time`.
    pub fn submitted(&mut self, sample_time: i64, force_idr: bool) {
        if force_idr {
            self.forced_at = Some(sample_time);
        }
    }

    /// The frame of `sample_time` came out: `idr` if it went out as an IDR
    /// (false if it was a delta frame or was dropped). Returns whether the
    /// IDR must be asked for again.
    ///
    /// Only the forced frame (or a later one) settles it: an IDR from before
    /// it (an earlier forced one) leaves it pending.
    pub fn came_out(&mut self, sample_time: i64, idr: bool) -> bool {
        let Some(forced) = self.forced_at else { return false };
        if sample_time < forced {
            return false;
        }
        self.forced_at = None;
        if idr {
            self.misses = 0;
            return false;
        }
        self.misses += 1;
        if self.misses >= KEYFRAME_MISSES {
            self.misses = 0;
            self.gave_up += 1;
            return false;
        }
        true
    }

    /// How many times it gave up asking (the encoder ignored
    /// [`KEYFRAME_MISSES`] forced keyframes in a row).
    #[must_use]
    pub fn gave_up(&self) -> u32 {
        self.gave_up
    }

    /// An IDR is asked for and not yet out.
    #[must_use]
    pub fn pending(&self) -> bool {
        self.forced_at.is_some()
    }

    /// The encoder was replaced or drained: its frames will not come out.
    /// Returns whether an IDR was still pending (ask for it again).
    pub fn reset(&mut self) -> bool {
        self.forced_at.take().is_some()
    }
}

/// What is known about frames handed to an encoder and not yet out of it,
/// keyed by the sample time given to the encoder. Fixed size: a new entry
/// takes a free slot; only when none is free is the oldest forgotten (its
/// frame was lost in the encoder).
#[derive(Debug, Clone)]
pub struct InflightMarks<T: Copy, const N: usize> {
    /// (order pushed, sample time, value)
    slots: [Option<(u64, i64, T)>; N],
    pushed: u64,
}

impl<T: Copy, const N: usize> Default for InflightMarks<T, N> {
    fn default() -> Self {
        Self { slots: [None; N], pushed: 0 }
    }
}

impl<T: Copy, const N: usize> InflightMarks<T, N> {
    /// Records what goes with the frame given to the encoder at
    /// `sample_time`. Returns the entry forgotten to make room, if any.
    pub fn push(&mut self, sample_time: i64, value: T) -> Option<T> {
        if N == 0 {
            return None;
        }
        let order = self.pushed;
        self.pushed += 1;
        let index = match self.slots.iter().position(Option::is_none) {
            Some(free) => free,
            None => self.oldest(|_| true)?,
        };
        let evicted = self.slots[index].map(|(_, _, value)| value);
        self.slots[index] = Some((order, sample_time, value));
        evicted
    }

    /// Takes what goes with the frame the encoder just gave back: the
    /// oldest entry with that sample time.
    pub fn take(&mut self, sample_time: i64) -> Option<T> {
        let index = self.oldest(|t| t == sample_time)?;
        self.slots[index].take().map(|(_, _, value)| value)
    }

    /// Updates the oldest entry with that sample time, if it is still outstanding.
    #[cfg_attr(not(windows), allow(dead_code))] // the encoder sink is Windows-only
    pub(crate) fn get_mut(&mut self, sample_time: i64) -> Option<&mut T> {
        let index = self.oldest(|t| t == sample_time)?;
        self.slots.get_mut(index)?.as_mut().map(|(_, _, value)| value)
    }

    /// Forgets every entry (the encoder was drained or replaced).
    pub fn clear(&mut self) {
        self.slots = [None; N];
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.iter().filter(|s| s.is_some()).count()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn oldest(&self, matches: impl Fn(i64) -> bool) -> Option<usize> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.filter(|&(_, t, _)| matches(t)).map(|(order, _, _)| (order, i)))
            .min()
            .map(|(_, i)| i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::NtpMs;
    use crate::{CaptureMark, Epoch};

    const MS: u64 = 1_000_000;

    /// A scheduler with one picture composed at 0 that arrived at `at`.
    fn started(at: u64) -> FrameScheduler {
        let mut s = FrameScheduler::new(Pacing::default());
        s.arrived(MonoTime(0), MonoTime(at));
        s
    }

    const GAP: u64 = 33_333_333;

    #[test]
    fn nothing_is_due_before_a_picture_and_the_first_frame_is_an_idr() {
        let mut s = FrameScheduler::new(Pacing::default());
        assert_eq!(s.next_due(), NEVER);
        assert_eq!(s.poll(MonoTime(5 * MS)), None);
        s.arrived(MonoTime(4 * MS), MonoTime(5 * MS));
        let first = s.poll(MonoTime(5 * MS)).unwrap();
        assert_eq!((first.seq, first.kind, first.force_idr), (FrameSeq(1), FrameKind::Context, true));
        assert_eq!(first.send.map(|x| (x.reason, x.source)), Some((SendReason::Change, MonoTime(4 * MS))));
        assert_eq!(s.next_due(), MonoTime(5 * MS + GAP));
        assert_eq!(s.poll(MonoTime(20 * MS)), None);
        let second = s.poll(MonoTime(5 * MS + GAP)).unwrap();
        assert_eq!((second.seq, second.force_idr), (FrameSeq(2), false));
        assert_eq!(second.send.map(|x| x.reason), Some(SendReason::Steady));
    }

    #[test]
    fn a_late_poll_takes_one_frame_and_skips_the_missed_ones() {
        let mut s = started(0);
        s.poll(MonoTime(0)).unwrap();
        // 250 ms late: one frame, then a full gap from it.
        assert!(s.poll(MonoTime(283 * MS)).is_some());
        assert_eq!(s.poll(MonoTime(283 * MS)), None);
        assert_eq!(s.next_due(), MonoTime(283 * MS + GAP));
    }

    #[test]
    fn inspect_goes_first_once_and_the_next_context_frame_is_an_idr() {
        let mut s = started(0);
        s.poll(MonoTime(0)).unwrap();
        s.request_inspect();
        s.request_inspect();
        assert_eq!(s.next_due(), MonoTime(0));
        let inspect = s.poll(MonoTime(5 * MS)).unwrap();
        assert_eq!(inspect, FrameJob { seq: FrameSeq(2), kind: FrameKind::Inspect, force_idr: true, send: None });
        assert!(!s.inspect_pending());
        // The pacing is unchanged by the inspect frame.
        assert_eq!(s.poll(MonoTime(6 * MS)), None);
        let next = s.poll(MonoTime(34 * MS)).unwrap();
        assert_eq!((next.seq, next.kind, next.force_idr), (FrameSeq(3), FrameKind::Context, true));
        let after = s.poll(MonoTime(68 * MS)).unwrap();
        assert!(!after.force_idr);
        s.force_idr();
        assert!(s.poll(MonoTime(102 * MS)).unwrap().force_idr);
    }

    #[test]
    fn cancelling_a_deferred_still_restores_the_context_pacing() {
        let mut s = started(0);
        s.poll(MonoTime(0)).unwrap();
        let due = s.next_due();
        s.request_inspect();
        let job = s.poll(MonoTime(5 * MS)).unwrap();
        s.put_back(job);
        s.cancel_inspect();
        assert_eq!(s.next_due(), due);
        let context = s.poll(due).unwrap();
        assert_eq!((context.kind, context.force_idr), (FrameKind::Context, true));
    }

    #[test]
    fn a_changed_picture_put_back_goes_out_at_the_next_slot() {
        let mut s = started(0);
        s.poll(MonoTime(0)).unwrap();
        s.arrived(MonoTime(40 * MS), MonoTime(41 * MS));
        let job = s.poll(MonoTime(41 * MS)).unwrap();
        assert_eq!(job.send.map(|x| x.reason), Some(SendReason::Change));
        // No free surface: the slot is used up, the change stays held.
        s.put_back(job);
        assert_eq!(s.poll(MonoTime(42 * MS)), None);
        let again = s.poll(MonoTime(41 * MS + GAP)).unwrap();
        assert_eq!(again.send.map(|x| (x.reason, x.source)), Some((SendReason::Change, MonoTime(40 * MS))));
    }

    #[test]
    fn a_forced_idr_is_asked_again_until_one_comes_out() {
        let mut latch = KeyframeLatch::default();
        assert!(!latch.came_out(10, false), "nothing asked");
        latch.submitted(10, true);
        latch.submitted(20, false);
        assert!(latch.pending());
        // An earlier frame coming out says nothing about the forced one.
        assert!(!latch.came_out(5, false));
        // The forced frame came out as a delta: ask again.
        assert!(latch.came_out(10, false));
        assert!(!latch.pending());
        latch.submitted(30, true);
        // A later delta (the forced frame was lost) also asks again.
        assert!(latch.came_out(40, false));
        latch.submitted(50, true);
        assert!(!latch.came_out(50, true), "confirmed");
        assert!(!latch.pending());
        assert!(!latch.came_out(60, false));
        // A newer forced frame supersedes an older one.
        latch.submitted(70, true);
        latch.submitted(80, true);
        assert!(!latch.came_out(70, false));
        assert!(latch.came_out(80, false));
        latch.submitted(90, true);
        assert!(latch.reset(), "a replaced encoder leaves the IDR to ask again");
        assert!(!latch.reset());
    }

    #[test]
    fn an_idr_from_before_the_forced_frame_does_not_settle_it() {
        let mut latch = KeyframeLatch::default();
        latch.submitted(10, true);
        latch.submitted(20, true);
        // The IDR of 10 came out; 20 is still inside the encoder.
        assert!(!latch.came_out(10, true));
        assert!(latch.pending(), "the forced frame at 20 is not confirmed yet");
        assert!(latch.came_out(20, false), "it came out as a delta: ask again");
    }

    #[test]
    fn the_latch_gives_up_after_its_retry_bound_and_counts_it() {
        let mut latch = KeyframeLatch::default();
        let mut asked = 0;
        for t in 0..i64::from(KEYFRAME_MISSES) + 5 {
            latch.submitted(t, true);
            if latch.came_out(t, false) {
                asked += 1;
            } else {
                break;
            }
        }
        // 30 misses in a row: the first 29 ask again, the 30th gives up.
        assert_eq!(asked, KEYFRAME_MISSES - 1);
        assert_eq!(latch.gave_up(), 1);
        assert!(!latch.pending());
        // The next event asks afresh, and a confirmed IDR clears the count.
        latch.submitted(100, true);
        assert!(latch.came_out(100, false));
        latch.submitted(101, true);
        assert!(!latch.came_out(101, true));
        assert_eq!(latch.gave_up(), 1);
    }

    #[test]
    fn a_job_that_is_not_taken_keeps_its_forced_idr_and_its_inspect() {
        let mut s = started(0);
        let first = s.poll(MonoTime(0)).unwrap();
        assert!(first.force_idr);
        // No picture (the display just changed): the job is put back.
        s.put_back(first);
        assert!(s.poll(MonoTime(34 * MS)).unwrap().force_idr, "the forced IDR moved to the next frame");
        // Without put_back the force would be gone.
        s.force_idr();
        let lost = s.poll(MonoTime(68 * MS)).unwrap();
        assert!(lost.force_idr && !s.poll(MonoTime(102 * MS)).unwrap().force_idr);
        // A steady frame puts nothing back; an inspect is asked again.
        let plain = s.poll(MonoTime(136 * MS)).unwrap();
        s.put_back(plain);
        assert!(!s.poll(MonoTime(170 * MS)).unwrap().force_idr);
        s.request_inspect();
        let inspect = s.poll(MonoTime(171 * MS)).unwrap();
        s.put_back(inspect);
        assert!(s.inspect_pending());
    }

    #[test]
    fn a_steady_slot_with_a_forced_idr_goes_out_as_a_keyframe_and_a_change_keeps_its_reason() {
        let mut s = started(0);
        // The first frame carries the first picture: a change, forced.
        let first = s.poll(MonoTime(0)).unwrap();
        assert_eq!((first.force_idr, first.send.map(|x| x.reason)), (true, Some(SendReason::Change)));
        s.force_idr();
        let idr = s.poll(MonoTime(GAP)).unwrap();
        assert_eq!((idr.force_idr, idr.send.map(|x| x.reason.as_str())), (true, Some("keyframe")));
        // Put back, the keyframe's slot is used up and its IDR moves on, as for a steady frame.
        s.put_back(idr);
        let again = s.poll(MonoTime(2 * GAP)).unwrap();
        assert_eq!((again.force_idr, again.send.map(|x| x.reason)), (true, Some(SendReason::Keyframe)));
        let plain = s.poll(MonoTime(3 * GAP)).unwrap();
        assert_eq!(plain.send.map(|x| x.reason), Some(SendReason::Steady));
        s.force_idr();
        s.arrived(MonoTime(3 * GAP + MS), MonoTime(3 * GAP + 2 * MS));
        let change = s.poll(MonoTime(4 * GAP)).unwrap();
        assert_eq!((change.force_idr, change.send.map(|x| x.reason)), (true, Some(SendReason::Change)));
    }

    #[test]
    fn nothing_forces_a_periodic_idr() {
        // 20 minutes of 30 fps context frames: only the first is forced.
        let mut s = started(0);
        let forced = (0..36_000u64).filter_map(|k| s.poll(MonoTime(k * 33_333_334))).filter(|j| j.force_idr).count();
        assert_eq!(forced, 1);
    }

    fn mark(seq: u64) -> (CaptureMark, MonoTime) {
        (
            CaptureMark { seq: FrameSeq(seq), ntp_ms: NtpMs(seq), mono: MonoTime(seq), display_epoch: Epoch(1), inspect: false },
            MonoTime(seq),
        )
    }

    #[test]
    fn inflight_marks_use_free_slots_first_and_evict_the_oldest() {
        let mut m = InflightMarks::<(CaptureMark, MonoTime), 3>::default();
        assert!(m.is_empty());
        assert_eq!(m.push(10, mark(1)), None);
        assert_eq!(m.push(20, mark(2)), None);
        assert_eq!(m.take(20).map(|(k, _)| k.seq), Some(FrameSeq(2)));
        assert_eq!(m.take(20), None);
        // A free slot is used while there is one: 10 stays live.
        assert_eq!(m.push(30, mark(3)), None);
        assert_eq!(m.push(40, mark(4)), None);
        assert_eq!(m.len(), 3);
        // Full: the oldest (10) is evicted, not whichever slot comes next.
        assert_eq!(m.push(50, mark(5)).map(|(k, _)| k.seq), Some(FrameSeq(1)));
        assert_eq!(m.take(10), None);
        assert_eq!(m.take(30).map(|(k, s)| (k.seq, s)), Some((FrameSeq(3), MonoTime(3))));
        // Then 40, the oldest left.
        m.push(60, mark(6));
        assert_eq!(m.push(70, mark(7)).map(|(k, _)| k.seq), Some(FrameSeq(4)));
        m.clear();
        assert!(m.is_empty());
    }

    #[test]
    fn inflight_marks_take_the_oldest_of_equal_sample_times() {
        let mut m = InflightMarks::<(CaptureMark, MonoTime), 4>::default();
        m.push(10, mark(1));
        m.push(10, mark(2));
        // Slot order differs from push order after a take and a reuse.
        assert_eq!(m.take(10).map(|(k, _)| k.seq), Some(FrameSeq(1)));
        m.push(10, mark(3));
        assert_eq!(m.take(10).map(|(k, _)| k.seq), Some(FrameSeq(2)));
        assert_eq!(m.take(10).map(|(k, _)| k.seq), Some(FrameSeq(3)));
    }
}
