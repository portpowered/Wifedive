//! Per-call local latency. The serializable summary is also the call history and recording hook.

mod collect;
pub mod e2e;
mod histogram;
mod lane;
pub mod speech;

pub use portos_skydive_core::latency::{LatencySummary, Percentiles, SlowAction, Stage};

pub(crate) use collect::{Cell, Collector, ExecTiming, event_key};
pub(crate) use lane::{Observer, start};
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) use speech::Speech;

pub const DEFAULT_SLOW_ACTION_MS: u32 = 250;
const SLOWEST: usize = 10;

#[derive(Debug, Default)]
pub(crate) struct Stalls(std::sync::Mutex<histogram::Histogram>);

impl Stalls {
    pub(crate) fn observe(&self, ns: u64) {
        if let Ok(mut histogram) = self.0.lock() {
            histogram.record(ns / portos_skydive_core::time::NS_PER_US);
        }
    }

    pub(crate) fn summary(&self) -> Percentiles {
        self.0.lock().map_or_else(|_| Percentiles::default(), |histogram| histogram.summary())
    }
}

#[cfg(test)]
mod tests;
