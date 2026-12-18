//! Keeping access units that leave an encoder late safe. Hardware encoders
//! may hold a few frames: the NV12 surface (and its input sample) of a frame
//! still inside an encoder must not be rewritten, and a delta frame that
//! comes out after the other lane's IDR went out must not be sent (the
//! decoder's reference is now the other lane's picture).
//!
//! Both lanes' access units go out on one video stream, so the rule is: a
//! delta frame is sent only if the last IDR sent was its own lane's.

use crate::FrameKind;

/// Opens and binds a replacement. Either part of a failed hardware attempt triggers software
/// fallback. The hardware instance is dropped before the software attempt starts.
///
/// # Errors
/// The software encoder could not open or bind.
pub fn reopen_encoder<T, E>(try_hardware: bool, mut open_and_bind: impl FnMut(bool) -> Result<T, E>) -> Result<T, E> {
    if try_hardware && let Ok(encoder) = open_and_bind(true) {
        return Ok(encoder);
    }
    open_and_bind(false)
}

/// How many frames in a row a lane skips because the encoder holds every
/// surface before it drains the encoder (which empties it and restarts the
/// stream with an IDR).
pub const MAX_SKIPS: u32 = 3;

/// What to do when no surface is free (after collecting queued output).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Full {
    /// Skip this frame; output may yet come.
    Skip,
    /// Skipped `MAX_SKIPS` in a row: drain the encoder, then use a surface.
    Drain,
}

/// Which of a lane's `N` surfaces are still inside its encoder, by the
/// sample time they went in at.
#[derive(Debug, Clone)]
pub struct SurfaceRing<const N: usize> {
    busy: [Option<i64>; N],
    next: usize,
    skipped: u32,
}

impl<const N: usize> Default for SurfaceRing<N> {
    fn default() -> Self {
        Self { busy: [None; N], next: 0, skipped: 0 }
    }
}

impl<const N: usize> SurfaceRing<N> {
    /// A surface no frame inside the encoder uses (round robin), or `None`
    /// if all are in use: the frame is then skipped.
    pub fn acquire(&mut self) -> Option<usize> {
        let index = (0..N).map(|k| (self.next + k) % N).find(|&i| self.busy[i].is_none())?;
        self.next = (index + 1) % N;
        self.skipped = 0;
        Some(index)
    }

    /// No surface is free even after collecting output: skip, or drain once
    /// `MAX_SKIPS` frames in a row were skipped.
    pub fn full(&mut self) -> Full {
        if self.skipped >= MAX_SKIPS {
            self.skipped = 0;
            Full::Drain
        } else {
            self.skipped += 1;
            Full::Skip
        }
    }

    /// Surface `index` went into the encoder at `sample_time`.
    pub fn submit(&mut self, index: usize, sample_time: i64) {
        if let Some(slot) = self.busy.get_mut(index) {
            *slot = Some(sample_time);
        }
    }

    /// The encoder gave back the frame of `sample_time`. Output is in input
    /// order (no B-frames), so it and every earlier frame have left it.
    pub fn returned(&mut self, sample_time: i64) {
        for slot in &mut self.busy {
            if slot.is_some_and(|t| t <= sample_time) {
                *slot = None;
            }
        }
    }

    /// The encoder holds nothing any more (drained or replaced).
    pub fn release_all(&mut self) {
        self.busy = [None; N];
    }

    #[must_use]
    pub fn in_encoder(&self) -> usize {
        self.busy.iter().filter(|s| s.is_some()).count()
    }
}

/// What to do with an access unit that came out of an encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admit {
    Send,
    /// A delta frame after the other lane's IDR: drop it. If `force_idr`,
    /// ask its lane for an IDR (none is on the way already).
    Drop {
        force_idr: bool,
    },
}

/// The order rule of the one outgoing stream.
#[derive(Debug, Clone, Default)]
pub struct StreamGate {
    /// The lane whose IDR began what the decoder now holds.
    current: Option<FrameKind>,
    /// Per lane (context, inspect): sample time of a forced IDR inside the encoder.
    idr_coming: [Option<i64>; 2],
}

const fn lane(kind: FrameKind) -> usize {
    match kind {
        FrameKind::Context => 0,
        FrameKind::Inspect => 1,
    }
}

impl StreamGate {
    /// A frame of `kind` went into its encoder at `sample_time`.
    pub fn submitted(&mut self, kind: FrameKind, sample_time: i64, force_idr: bool) {
        if force_idr {
            self.idr_coming[lane(kind)] = Some(sample_time);
        }
    }

    /// Decides on an access unit of `kind` from `sample_time`.
    pub fn admit(&mut self, kind: FrameKind, idr: bool, sample_time: i64) -> Admit {
        let coming = &mut self.idr_coming[lane(kind)];
        if idr {
            self.current = Some(kind);
            if coming.is_some_and(|t| t <= sample_time) {
                *coming = None;
            }
            return Admit::Send;
        }
        if self.current == Some(kind) {
            return Admit::Send;
        }
        // An IDR still to come (after this frame) restarts the lane; else
        // (none asked, or the asked one came out as a delta) ask for one.
        let force_idr = !coming.is_some_and(|t| t > sample_time);
        if force_idr {
            *coming = None;
        }
        Admit::Drop { force_idr }
    }

    /// A replacement stream requires its own IDR, even if this lane sent the last picture.
    pub fn replace_lane(&mut self, kind: FrameKind) {
        self.reset_lane(kind);
        if self.current == Some(kind) {
            self.current = None;
        }
    }

    /// Forgets a lane's pending IDR (its encoder was drained or replaced).
    pub fn reset_lane(&mut self, kind: FrameKind) {
        self.idr_coming[lane(kind)] = None;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;
    use crate::clock::MonoTime;
    use crate::schedule::{FrameJob, FrameScheduler, InflightMarks};

    #[test]
    fn a_replacement_lane_waits_for_its_own_idr() {
        let mut gate = StreamGate::default();
        assert_eq!(gate.admit(FrameKind::Context, true, 10), Admit::Send);
        gate.replace_lane(FrameKind::Inspect);
        assert_eq!(gate.admit(FrameKind::Context, false, 11), Admit::Send);
        gate.replace_lane(FrameKind::Context);
        assert_eq!(gate.admit(FrameKind::Context, false, 12), Admit::Drop { force_idr: true });
        assert_eq!(gate.admit(FrameKind::Context, true, 13), Admit::Send);
    }

    /// A fake encoder. It gives frames back in order, keeping `depth`
    /// frames, and gives nothing back during `stall` ticks (a GPU stall):
    /// what becomes ready then comes out only when the pipeline next calls
    /// it, as with queued output events.
    struct FakeEncoder {
        depth: usize,
        stall: std::ops::Range<u64>,
        held: VecDeque<(i64, usize, bool)>,
        started: bool,
    }

    impl FakeEncoder {
        fn new(depth: usize, stall: std::ops::Range<u64>) -> Self {
            Self { depth, stall, held: VecDeque::new(), started: false }
        }

        fn holds(&self, surface: usize) -> bool {
            self.held.iter().any(|&(_, s, _)| s == surface)
        }

        fn ready(&mut self, tick: u64, out: &mut Vec<(i64, bool)>) {
            while self.held.len() > self.depth && !self.stall.contains(&tick) {
                let (t, _, idr) = self.held.pop_front().unwrap();
                out.push((t, idr));
            }
        }

        fn encode(&mut self, tick: u64, surface: usize, time: i64, force_idr: bool, out: &mut Vec<(i64, bool)>) {
            assert!(!self.holds(surface), "surface {surface} rewritten while the encoder holds it");
            self.held.push_back((time, surface, force_idr || !self.started));
            self.started = true;
            self.ready(tick, out);
        }

        /// Everything out; the stream restarts, so the next frame is an IDR.
        fn drain(&mut self, out: &mut Vec<(i64, bool)>) {
            out.extend(self.held.drain(..).map(|(t, _, idr)| (t, idr)));
            self.started = false;
        }
    }

    struct Lane {
        kind: FrameKind,
        encoder: FakeEncoder,
        ring: SurfaceRing<4>,
        inflight: InflightMarks<u64, 16>,
    }

    #[derive(Debug, Default)]
    struct Run {
        sent: Vec<(FrameKind, bool, u64)>,
        dropped: usize,
        skipped: usize,
        drains: usize,
    }

    impl Run {
        fn context(&self) -> usize {
            self.sent.iter().filter(|s| s.0 == FrameKind::Context).count()
        }
    }

    fn deliver(run: &mut Run, gate: &mut StreamGate, scheduler: &mut FrameScheduler, lane: &mut Lane, out: Vec<(i64, bool)>) {
        for (t, idr) in out {
            lane.ring.returned(t);
            let seq = lane.inflight.take(t).unwrap();
            match gate.admit(lane.kind, idr, t) {
                Admit::Send => run.sent.push((lane.kind, idr, seq)),
                Admit::Drop { force_idr } => {
                    run.dropped += 1;
                    if force_idr && lane.kind == FrameKind::Context {
                        scheduler.force_idr();
                    }
                }
            }
        }
    }

    /// A free surface for `job` and whether its frame is an IDR: collect what is ready, then, if the
    /// ring is still full, skip the frame or drain the encoder as the pipeline does. `None`: skipped.
    fn acquire(
        tick: u64,
        job: FrameJob,
        lane: &mut Lane,
        run: &mut Run,
        gate: &mut StreamGate,
        scheduler: &mut FrameScheduler,
    ) -> Option<(usize, bool)> {
        if let Some(i) = lane.ring.acquire() {
            return Some((i, job.force_idr));
        }
        // Collect what is ready, without waiting.
        let mut out = Vec::new();
        lane.encoder.ready(tick, &mut out);
        deliver(run, gate, scheduler, lane, out);
        if let Some(i) = lane.ring.acquire() {
            return Some((i, job.force_idr));
        }
        match lane.ring.full() {
            Full::Skip => {
                match job.kind {
                    FrameKind::Inspect => scheduler.request_inspect(),
                    FrameKind::Context if job.force_idr => scheduler.force_idr(),
                    FrameKind::Context => {}
                }
                run.skipped += 1;
                None
            }
            Full::Drain => {
                let mut out = Vec::new();
                lane.encoder.drain(&mut out);
                deliver(run, gate, scheduler, lane, out);
                lane.ring.release_all();
                lane.inflight.clear();
                gate.reset_lane(lane.kind);
                run.drains += 1;
                Some((lane.ring.acquire().expect("a drained encoder holds no surface"), true))
            }
        }
    }

    /// Runs the pipeline's bookkeeping for 200 ticks against fake encoders.
    fn simulate(context: FakeEncoder, inspect: FakeEncoder, inspect_at: &[u64]) -> Run {
        const PERIOD: u64 = 33_333_333;
        // A still screen: one picture, then steady frames every tick.
        let mut scheduler = FrameScheduler::new(crate::pace::Pacing::default());
        scheduler.arrived(MonoTime(0), MonoTime(0));
        let mut gate = StreamGate::default();
        let mut lanes = [
            Lane { kind: FrameKind::Context, encoder: context, ring: SurfaceRing::default(), inflight: InflightMarks::default() },
            Lane { kind: FrameKind::Inspect, encoder: inspect, ring: SurfaceRing::default(), inflight: InflightMarks::default() },
        ];
        let mut run = Run::default();
        let mut last_time = 0i64;
        for tick in 0..200u64 {
            if inspect_at.contains(&tick) {
                scheduler.request_inspect();
            }
            let now = MonoTime(tick * PERIOD);
            while let Some(job) = scheduler.poll(now) {
                let lane = &mut lanes[lane(job.kind)];
                let Some((surface, force_idr)) = acquire(tick, job, lane, &mut run, &mut gate, &mut scheduler) else { continue };
                // Strictly rising sample times, at least 1 ms apart.
                let time = (now.as_100ns()).max(last_time + 10_000);
                last_time = time;
                lane.ring.submit(surface, time);
                gate.submitted(lane.kind, time, force_idr);
                lane.inflight.push(time, job.seq.0);
                let mut out = Vec::new();
                lane.encoder.encode(tick, surface, time, force_idr, &mut out);
                let drained = job.kind == FrameKind::Inspect;
                if drained {
                    lane.encoder.drain(&mut out);
                }
                let own = out.iter().any(|&(t, _)| t == time);
                deliver(&mut run, &mut gate, &mut scheduler, lane, out);
                if drained {
                    assert!(own, "the drained inspect frame came out");
                    lane.ring.release_all();
                    lane.inflight.clear();
                    gate.reset_lane(lane.kind);
                }
            }
        }
        run
    }

    fn check_stream(sent: &[(FrameKind, bool, u64)]) {
        assert!(sent.first().is_some_and(|&(_, idr, _)| idr), "the stream starts with an IDR");
        let mut current = None;
        let mut last_seq = [0u64; 2];
        for &(kind, idr, seq) in sent {
            if idr {
                current = Some(kind);
            } else {
                assert_eq!(current, Some(kind), "delta frame {seq} of {kind:?} after the other lane's IDR");
            }
            assert!(seq > last_seq[lane(kind)], "frames of a lane go out in order");
            last_seq[lane(kind)] = seq;
        }
    }

    const INSPECTS: [u64; 5] = [20, 50, 51, 90, 150];

    fn check_inspects(run: &Run) {
        let inspect_sent = run.sent.iter().filter(|s| s.0 == FrameKind::Inspect).count();
        // Back-to-back requests (50, 51) may merge into one.
        assert!(inspect_sent >= INSPECTS.len() - 1, "{inspect_sent} inspect frames");
        assert!(run.sent.iter().all(|s| s.0 == FrameKind::Context || s.1), "inspect frames are IDR");
    }

    #[test]
    fn late_output_never_reuses_a_held_surface_or_crosses_an_idr() {
        for depth in 1..=3 {
            for inspect_depth in [0, 2] {
                let run = simulate(FakeEncoder::new(depth, 0..0), FakeEncoder::new(inspect_depth, 0..0), &INSPECTS);
                check_stream(&run.sent);
                check_inspects(&run);
                // Late context frames were in flight at each inspect and were dropped.
                assert!(run.dropped >= depth, "depth {depth}: only {} dropped", run.dropped);
                // Below 4 frames deep there is always a free surface.
                assert_eq!((run.skipped, run.drains), (0, 0), "depth {depth}");
                assert!(run.sent.last().is_some_and(|s| s.0 == FrameKind::Context));
                assert!(run.context() > 150, "depth {depth}: only {} context frames sent", run.context());
            }
        }
    }

    #[test]
    fn an_encoder_deeper_than_the_ring_is_drained_not_starved() {
        for depth in [4, 5, 8] {
            let run = simulate(FakeEncoder::new(depth, 0..0), FakeEncoder::new(0, 0..0), &INSPECTS);
            check_stream(&run.sent);
            check_inspects(&run);
            assert!(run.drains > 0, "depth {depth}");
            // Each cycle: 4 frames in, MAX_SKIPS skipped, then a drain; never stuck.
            let cycle = 4 + MAX_SKIPS as usize;
            assert!(run.skipped <= 200 * MAX_SKIPS as usize / cycle + 1, "depth {depth}: {} skipped", run.skipped);
            // 4 of every 7 frames are encoded (the 3 skipped are the cost of
            // such an encoder); before this rule it stopped after 4.
            assert!(run.context() > 100, "depth {depth}: only {} context frames sent", run.context());
            assert!(run.sent.last().is_some_and(|s| s.0 == FrameKind::Context));
        }
    }

    #[test]
    fn output_that_comes_after_its_step_is_collected_before_skipping() {
        // A short stall (output arrives later, outside the step that gave the
        // frame): collected when the ring is full, no drain.
        let run = simulate(FakeEncoder::new(1, 60..65), FakeEncoder::new(0, 0..0), &INSPECTS);
        check_stream(&run.sent);
        check_inspects(&run);
        assert!(run.skipped <= 2, "{} skipped", run.skipped);
        assert_eq!(run.drains, 0);
        assert!(run.context() > 150, "only {} context frames sent", run.context());
        // A long stall (400 ms): skips, then a drain, then the stream goes on.
        let run = simulate(FakeEncoder::new(1, 60..72), FakeEncoder::new(0, 0..0), &INSPECTS);
        check_stream(&run.sent);
        check_inspects(&run);
        // 12 ticks: 3 frames fill the ring, MAX_SKIPS skips, a drain, the
        // ring fills again, and at most a few more skips until output resumes.
        assert!(run.skipped <= 2 * MAX_SKIPS as usize, "{} skipped", run.skipped);
        assert!((1..=2).contains(&run.drains), "{} drains", run.drains);
        assert!(run.context() > 150, "only {} context frames sent", run.context());
        // The stall during an inspect: the inspect is drained regardless.
        let run = simulate(FakeEncoder::new(2, 85..100), FakeEncoder::new(0, 85..100), &INSPECTS);
        check_stream(&run.sent);
        check_inspects(&run);
        assert!(run.context() > 140, "only {} context frames sent", run.context());
    }

    #[test]
    fn without_lag_nothing_is_dropped() {
        let run = simulate(FakeEncoder::new(0, 0..0), FakeEncoder::new(0, 0..0), &[20, 90]);
        check_stream(&run.sent);
        assert_eq!((run.dropped, run.skipped, run.drains), (0, 0, 0));
        // One IDR to start, then an inspect IDR and a context IDR per inspect.
        assert_eq!(run.sent.iter().filter(|s| s.1).count(), 5);
    }

    #[test]
    fn the_ring_skips_when_every_surface_is_held() {
        let mut ring = SurfaceRing::<2>::default();
        let a = ring.acquire().unwrap();
        ring.submit(a, 10);
        let b = ring.acquire().unwrap();
        ring.submit(b, 20);
        assert_ne!(a, b);
        assert_eq!(ring.acquire(), None);
        assert_eq!(ring.in_encoder(), 2);
        assert_eq!([ring.full(), ring.full(), ring.full(), ring.full()], [Full::Skip, Full::Skip, Full::Skip, Full::Drain]);
        assert_eq!(ring.full(), Full::Skip, "the count starts again after a drain");
        // Output of 20 means 10 is out too.
        ring.returned(20);
        assert_eq!(ring.in_encoder(), 0);
        let c = ring.acquire().unwrap();
        ring.submit(c, 30);
        ring.release_all();
        assert_eq!(ring.in_encoder(), 0);
    }

    #[test]
    fn the_gate_asks_for_an_idr_only_when_none_is_coming() {
        let mut gate = StreamGate::default();
        gate.submitted(FrameKind::Context, 10, true);
        assert_eq!(gate.admit(FrameKind::Context, true, 10), Admit::Send);
        assert_eq!(gate.admit(FrameKind::Context, false, 20), Admit::Send);
        gate.submitted(FrameKind::Inspect, 30, true);
        gate.submitted(FrameKind::Context, 40, true);
        assert_eq!(gate.admit(FrameKind::Inspect, true, 30), Admit::Send);
        // A late context delta from before the inspect: dropped, the IDR at 40 is coming.
        assert_eq!(gate.admit(FrameKind::Context, false, 25), Admit::Drop { force_idr: false });
        // The encoder ignored the forced IDR at 40: ask again.
        assert_eq!(gate.admit(FrameKind::Context, false, 40), Admit::Drop { force_idr: true });
        assert_eq!(gate.admit(FrameKind::Context, false, 50), Admit::Drop { force_idr: true });
        assert_eq!(gate.admit(FrameKind::Context, true, 60), Admit::Send);
        assert_eq!(gate.admit(FrameKind::Context, false, 70), Admit::Send);
    }
}
