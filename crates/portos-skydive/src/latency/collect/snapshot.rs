use std::sync::{Arc, Mutex};

use portos_skydive_core::latency::VideoSummary;
use portos_skydive_core::latency::e2e::Summary;

use super::{LatencySummary, SLOWEST, SlowSample, Stage};
use crate::latency::histogram::Histogram;

#[derive(Clone)]
pub(super) struct Snapshot {
    pub(super) e2e: Option<Summary>,
    pub(super) histograms: Box<[Histogram]>,
    pub(super) slowest: Vec<SlowSample>,
    pub(super) last_inspect_size: Option<[u32; 2]>,
    pub(super) freshness_refusals: u64,
    pub(super) omitted_actions: u64,
    pub(super) suppressed_slow_logs: u64,
    pub(super) dropped_observations: u64,
    pub(super) video: VideoSummary,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            e2e: None,
            histograms: vec![Histogram::default(); Stage::ALL.len()].into_boxed_slice(),
            slowest: Vec::with_capacity(SLOWEST),
            last_inspect_size: None,
            freshness_refusals: 0,
            omitted_actions: 0,
            suppressed_slow_logs: 0,
            dropped_observations: 0,
            video: VideoSummary::default(),
        }
    }
}

impl Snapshot {
    pub(super) fn record(&mut self, stage: Stage, value: u64) {
        if let Some(hist) = self.histograms.get_mut(stage as usize) {
            hist.record(value);
        }
    }

    pub(super) fn finish(&mut self, action: SlowSample) {
        for (stage, value) in Stage::ALL.into_iter().zip(action.timings) {
            if let Some(value) = value {
                self.record(stage, value);
            }
        }
        let i = self.slowest.partition_point(|a| a.score() >= action.score());
        if i < SLOWEST {
            if self.slowest.len() == SLOWEST {
                self.slowest.pop();
            }
            self.slowest.insert(i, action);
        }
    }

    pub(super) fn copy_from(&mut self, other: &Self) {
        self.e2e.clone_from(&other.e2e);
        self.histograms.clone_from_slice(&other.histograms);
        self.slowest.clone_from(&other.slowest);
        self.last_inspect_size = other.last_inspect_size;
        self.freshness_refusals = other.freshness_refusals;
        self.omitted_actions = other.omitted_actions;
        self.suppressed_slow_logs = other.suppressed_slow_logs;
        self.dropped_observations = other.dropped_observations;
        self.video = other.video;
    }

    pub(super) fn summary(&self) -> LatencySummary {
        LatencySummary {
            e2e: self.e2e.clone(),
            stages: Stage::ALL.into_iter().zip(self.histograms.iter().map(Histogram::summary)).filter(|(_, h)| h.count > 0).collect(),
            last_inspect_size: self.last_inspect_size,
            slowest: self.slowest.iter().map(SlowSample::breakdown).collect(),
            freshness_refusals: self.freshness_refusals,
            omitted_actions: self.omitted_actions,
            suppressed_slow_logs: self.suppressed_slow_logs,
            dropped_observations: self.dropped_observations,
            video: (self.video != VideoSummary::default()).then_some(self.video),
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Cell(pub(super) Arc<Mutex<Snapshot>>);

impl Cell {
    pub(crate) fn summary(&self) -> LatencySummary {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).summary()
    }
}
