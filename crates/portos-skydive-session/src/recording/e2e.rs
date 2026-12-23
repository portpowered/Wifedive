//! Index-only diagnostics never enter `Recording::play`. Verify the saved
//! measurements by reconstructing them from observations in producer order.
mod legacy;

use super::Recording;
use crate::latency::e2e::{Data, Engine, Event};
use portos_skydive_core::latency::e2e::{Measurement, Summary};
use std::io;

#[derive(Default)]
pub struct Analysis {
    pub summary: Summary,
    pub actions: Vec<(u64, Measurement)>,
    pub incomplete: bool,
    pub mismatches: usize,
    pub legacy_estimate: bool,
    pub changed_frames: u64,
}

impl Recording {
    pub fn e2e_latency(&mut self) -> io::Result<Analysis> {
        if !self.rows().any(|r| r["signal"] == "diagnostic") {
            return legacy::estimate(self);
        }
        let mut analysis = Analysis::default();
        let mut engine = Engine::default();
        let mut expected = Vec::new();
        let (mut now, mut sequence, mut origin, mut finish) = (0, 0, false, false);
        for r in self.rows().filter(|r| r["signal"] == "diagnostic") {
            let Ok(event) = serde_json::from_value::<Event>(r["data"].clone()) else {
                analysis.incomplete = true;
                continue;
            };
            if event.version != 1 {
                analysis.incomplete = true;
                continue;
            }
            analysis.incomplete |= event.sequence != sequence + 1;
            sequence = event.sequence;
            now = now.max(event.at_ns);
            match event.data {
                Data::ActionComplete { action, measurement, .. } => expected.push((action, measurement)),
                Data::VisibleChange { .. } | Data::ActionUnmeasured { .. } | Data::VisualEvidence { .. } => {}
                data => {
                    origin |= matches!(data, Data::ClockOrigin { .. });
                    if let Data::Finish { recording_dropped, dropped_observations } = data {
                        finish = true;
                        analysis.incomplete |= recording_dropped > 0 || dropped_observations > 0;
                    }
                    engine.observe(event.at_ns, data);
                    analysis.actions.extend(engine.completions());
                }
            }
        }
        engine.evaluate(now, true);
        analysis.actions.extend(engine.completions());
        analysis.mismatches =
            analysis.actions.len().abs_diff(expected.len()) + analysis.actions.iter().zip(expected).filter(|(a, b)| **a != *b).count();
        analysis.incomplete |= !origin || !finish || analysis.mismatches > 0;
        analysis.summary = engine.summary();
        Ok(analysis)
    }
}
