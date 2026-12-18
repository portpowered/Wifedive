use super::{Executor, InputSink, Instant, SinkError};
use crate::timing::InputTimes;

impl<S: InputSink> Executor<S> {
    pub(super) fn inject(&mut self, run: impl FnOnce(&mut S) -> Result<(), SinkError>) -> Result<(), SinkError> {
        let (result, step) = self.measure(run);
        self.timing.effect.record(&step);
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
        #[cfg(windows)]
        if self.sink.native_timing() {
            return portos_windows_desktop::input_timing::measure(|| run(&mut self.sink));
        }
        let start = Instant::now();
        let result = run(&mut self.sink);
        let mut timing = InputTimes::default();
        timing.attempt(start, Instant::now(), 1, u32::from(result.is_ok()));
        (result, timing)
    }
}
