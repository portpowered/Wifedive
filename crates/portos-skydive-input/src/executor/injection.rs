use super::{Executor, InputSink, Instant, SinkError};
use crate::timing::{InputTimes, LoggedStep, StepKind, hook_seen};

impl<S: InputSink> Executor<S> {
    /// A command's input step: timed, counted, and logged as `kind` (the first
    /// [`crate::timing::LOGGED_STEPS`] steps one by one).
    pub(super) fn inject(&mut self, kind: StepKind, run: impl FnOnce(&mut S) -> Result<(), SinkError>) -> Result<(), SinkError> {
        let start = Instant::now();
        let (result, step) = self.measure(run);
        self.timing.effect.record(&step);
        let accepted = result.is_ok() && step.rejected_steps == 0;
        let (first_send, last_send, calls) = (step.first, step.last, step.steps);
        let hook = kind.hook_edge().and_then(|edge| hook_seen(edge, start));
        self.timing.log.push(LoggedStep { kind, start, first_send, last_send, end: Instant::now(), calls, accepted, hook });
        result
    }

    pub(super) fn cleanup(&mut self, run: impl FnOnce(&mut S) -> Result<(), SinkError>) -> Result<(), SinkError> {
        self.measure(run).0
    }

    fn measure(&mut self, run: impl FnOnce(&mut S) -> Result<(), SinkError>) -> (Result<(), SinkError>, InputTimes) {
        let (result, timing) = self.step(run);
        self.timing.input.merge(&timing);
        self.timing.ledger += self.sink.take_ledger_time();
        (result, timing)
    }

    fn step(&mut self, run: impl FnOnce(&mut S) -> Result<(), SinkError>) -> (Result<(), SinkError>, InputTimes) {
        if let Some(timer) = self.sink.step_timer() {
            let (mut run, mut result) = (Some(run), Ok(()));
            let sink = &mut self.sink;
            let timing = timer(&mut || {
                if let Some(run) = run.take() {
                    result = run(sink);
                }
            });
            return (result, timing);
        }
        let start = Instant::now();
        let result = run(&mut self.sink);
        let mut timing = InputTimes::default();
        timing.attempt(start, Instant::now(), 1, u32::from(result.is_ok()));
        (result, timing)
    }
}
