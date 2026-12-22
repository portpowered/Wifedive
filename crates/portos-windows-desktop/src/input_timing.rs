//! Times each step sent to Windows while [`measure`] runs, into the shared [`StepTimes`].

use std::time::Instant;

pub use portos_desktop_contract::input_timing::{STEP_BUCKETS, StepTimes};

thread_local! {
    static ACTIVE: std::cell::RefCell<Option<StepTimes>> = const { std::cell::RefCell::new(None) };
}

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

pub(crate) fn start() -> Option<Instant> {
    ACTIVE.with(|a| a.borrow().as_ref().map(|_| Instant::now()))
}

pub(crate) fn sent(start: Option<Instant>, requested: u32, accepted: u32) {
    if let Some(start) = start {
        ACTIVE.with(|a| {
            if let Some(t) = a.borrow_mut().as_mut() {
                t.attempt(start, Instant::now(), requested, accepted);
            }
        });
    }
}

pub(crate) fn paced(start: Option<Instant>) {
    if let Some(start) = start {
        ACTIVE.with(|a| {
            if let Some(t) = a.borrow_mut().as_mut() {
                t.pacing += start.elapsed();
            }
        });
    }
}
