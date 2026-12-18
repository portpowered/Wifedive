//! Receive and decode markers from the tick, correlated off the loop.

use std::collections::VecDeque;

use portos_skydive_core::ids::BatchSeq;
use portos_skydive_core::latency::Decode;
use portos_skydive_core::time::MonoTime;

use super::{CAP, Sample, Stage, push, put, us};

#[derive(Clone, Copy)]
struct DecodeTimes {
    received: MonoTime,
    tick: MonoTime,
    start: MonoTime,
    end: MonoTime,
}

pub(super) struct Wire {
    active: Option<DecodeTimes>,
    batches: VecDeque<((BatchSeq, MonoTime), DecodeTimes)>,
}

impl Wire {
    pub(super) fn new() -> Self {
        Self { active: None, batches: VecDeque::with_capacity(CAP) }
    }

    pub(super) fn mark(&mut self, marker: Decode, now: MonoTime) -> Option<(MonoTime, bool)> {
        match marker {
            Decode::Start { received, tick } => self.active = Some(DecodeTimes { received, tick, start: now, end: now }),
            Decode::End { batch, ready } => {
                let mut times = self.active.take()?;
                if let Some(key) = batch.filter(|_| ready) {
                    times.end = now;
                    push(&mut self.batches, (key, times));
                }
                return Some((times.received, ready));
            }
            Decode::InputAccepted { .. }
            | Decode::SpokenSummary { .. }
            | Decode::Interrupted { .. }
            | Decode::Admit { .. }
            | Decode::Selected { .. }
            | Decode::Stamp
            | Decode::InspectSettled { .. }
            | Decode::MemoryApplied { .. }
            | Decode::MemoryCommitted { .. }
            | Decode::Presented { .. } => {}
        }
        None
    }

    /// When the batch's decode ended.
    pub(super) fn decoded(&self, key: (BatchSeq, MonoTime)) -> Option<MonoTime> {
        self.batches.iter().rev().find(|(batch, _)| *batch == key).map(|(_, t)| t.end)
    }

    pub(super) fn batch(&self, key: (BatchSeq, MonoTime), staged: MonoTime, timing: &mut Sample) -> Option<MonoTime> {
        let (_, t) = self.batches.iter().rev().find(|(batch, _)| *batch == key)?;
        put(timing, Stage::ReceiveToTick, us(t.received, t.tick));
        put(timing, Stage::TickToDecode, us(t.tick, t.start));
        put(timing, Stage::Decode, us(t.start, t.end));
        put(timing, Stage::DecodeToStaged, us(t.end, staged));
        Some(t.received)
    }
}
