//! Executor timing kept separately from the input itself.

use std::time::{Duration, Instant};

/// Up to this many microsecond buckets per power of two (including sub-microsecond calls).
pub const STEP_BUCKETS: usize = 32;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepTimes {
    pub first_accepted: Option<Instant>,
    pub last_accepted: Option<Instant>,
    pub accepted: u64,
    pub rejected_steps: u64,
    pub first: Option<Instant>,
    pub last: Option<Instant>,
    pub work: Duration,
    pub pacing: Duration,
    pub steps: u64,
    pub max_step_us: u64,
    pub histogram: [u64; STEP_BUCKETS],
}

impl StepTimes {
    pub fn inject(&mut self, start: Instant, end: Instant) {
        self.attempt(start, end, 1, 1);
    }

    pub fn attempt(&mut self, start: Instant, end: Instant, requested: u32, accepted: u32) {
        self.accepted += u64::from(accepted);
        if accepted == requested && requested != 0 {
            self.first_accepted.get_or_insert(end);
            self.last_accepted = Some(end);
        } else {
            self.rejected_steps += 1;
        }
        self.first.get_or_insert(start);
        self.last = Some(end);
        let elapsed = end.saturating_duration_since(start);
        self.work += elapsed;
        self.steps = self.steps.saturating_add(1);
        let us = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        self.max_step_us = self.max_step_us.max(us);
        let bucket = usize::try_from(us.checked_ilog2().map_or(0, |n| n + 1)).unwrap_or(usize::MAX);
        if let Some(count) = self.histogram.get_mut(bucket.min(STEP_BUCKETS - 1)) {
            *count = count.saturating_add(1);
        }
    }
}

impl StepTimes {
    pub fn merge(&mut self, other: &Self) {
        self.first_accepted = self.first_accepted.or(other.first_accepted);
        self.last_accepted = other.last_accepted.or(self.last_accepted);
        self.accepted += other.accepted;
        self.rejected_steps += other.rejected_steps;
        self.first = self.first.or(other.first);
        self.last = other.last.or(self.last);
        self.work += other.work;
        self.pacing += other.pacing;
        self.steps = self.steps.saturating_add(other.steps);
        self.max_step_us = self.max_step_us.max(other.max_step_us);
        for (all, step) in self.histogram.iter_mut().zip(other.histogram) {
            *all = all.saturating_add(step);
        }
    }
}

#[cfg(windows)]
thread_local! {
    static ACTIVE: std::cell::RefCell<Option<StepTimes>> = const { std::cell::RefCell::new(None) };
}

#[cfg(windows)]
pub fn measure<T>(run: impl FnOnce() -> T) -> (T, StepTimes) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            ACTIVE.with(|a| a.replace(None));
        }
    }

    ACTIVE.with(|a| a.replace(Some(StepTimes::default())));
    let reset = Reset;
    let value = run();
    let samples = ACTIVE.with(std::cell::RefCell::take).unwrap_or_default();
    drop(reset);
    (value, samples)
}

#[cfg(windows)]
pub(crate) fn start() -> Option<Instant> {
    ACTIVE.with(|a| a.borrow().as_ref().map(|_| Instant::now()))
}

#[cfg(windows)]
pub(crate) fn sent(start: Option<Instant>, requested: u32, accepted: u32) {
    if let Some(start) = start {
        ACTIVE.with(|a| {
            if let Some(t) = a.borrow_mut().as_mut() {
                t.attempt(start, Instant::now(), requested, accepted);
            }
        });
    }
}

#[cfg(windows)]
pub(crate) fn paced(start: Option<Instant>) {
    if let Some(start) = start {
        ACTIVE.with(|a| {
            if let Some(t) = a.borrow_mut().as_mut() {
                t.pacing += start.elapsed();
            }
        });
    }
}
