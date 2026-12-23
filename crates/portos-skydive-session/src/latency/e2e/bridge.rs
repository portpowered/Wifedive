//! Translate transient protocol keys to call-local ordinals before publication.
use super::{CAP, Data, Engine};
use crate::clock::{Origin, SessionClock};
use crate::edge::input::InstantMap;
use crate::latency::{ExecTiming, speech::Audio};
use portos_skydive_core::ids::{BatchSeq, IdStr};
use portos_skydive_core::latency::{
    Decode,
    e2e::{Measurement, Outcome, Quality, Source, Summary},
};
use portos_skydive_core::time::{MonoTime, NS_PER_S, NS_PER_US};
const OVERLAY_WINDOW_NS: u64 = 100_000_000;
use portos_skydive_media::change::Change;
use portos_skydive_media::pace::Prediction;
use portos_skydive_transport::timing::{ObservationInbox, RESULT_KEY_BYTES};
use std::collections::VecDeque;

type ReceivedBatch = ((BatchSeq, MonoTime), u64, u64, Option<u64>);
type Key = [u8; RESULT_KEY_BYTES];

#[derive(Default)]
pub(crate) struct Bridge {
    engine: Engine,
    origin: Origin,
    changes: Option<ObservationInbox<(u64, Change)>>,
    predictions: Option<ObservationInbox<Prediction>>,
    /// Inputs whose first change landed on the predicted composite, and those that did not.
    hits: u64,
    misses: u64,
    batches: VecDeque<ReceivedBatch>,
    submissions: VecDeque<(Key, u64)>,
    actions: VecDeque<(IdStr, u64)>,
    overlays: VecDeque<u64>,
    voice: Option<u64>,
    turn: u64,
    batch: u64,
    action: u64,
    frame: u64,
    lost: u64,
}

fn remember<T>(q: &mut VecDeque<T>, v: T) {
    if q.len() == CAP {
        q.pop_front();
    }
    q.push_back(v);
}

impl Bridge {
    pub(crate) fn connect(
        &mut self,
        clock: SessionClock,
        map: InstantMap,
        tap: Option<crate::trace::Tap>,
        rx: ObservationInbox<(u64, Change)>,
    ) {
        self.origin = Origin::new(clock, map, tap.as_ref().map(crate::trace::Tap::origin));
        self.changes = Some(rx);
        self.engine.tap = tap;
        self.engine.observe(
            0,
            Data::ClockOrigin {
                mono_ns: self.origin.mono_ns,
                rec_ns: self.origin.rec_ns,
                instant_mono_ns: map.anchor().1.0,
                ns_per_second: NS_PER_S,
            },
        );
    }

    /// Where the capture lane sends each input's prediction outcome.
    pub(crate) fn connect_predictions(&mut self, rx: ObservationInbox<Prediction>) {
        self.predictions = Some(rx);
    }

    pub fn typed(&mut self, key: Key, at: MonoTime) {
        self.turn += 1;
        remember(&mut self.submissions, (key, self.turn));
        self.engine.observe(self.origin.relative(at.0), Data::TextSent { turn: self.turn });
    }

    pub fn audio(&mut self, event: Audio) {
        let (at, data) = match event {
            Audio::Anchor { at, index, stamp } => (
                at,
                Data::AudioAnchor {
                    sample_index: index,
                    position: stamp.position,
                    rate: stamp.rate,
                    qpc: stamp.qpc_ns.is_some(),
                    restart: stamp.restart,
                    synthetic: stamp.synthetic,
                    dropped: stamp.dropped,
                },
            ),
            Audio::Start { at, index } => {
                self.turn += 1;
                self.voice = Some(self.turn);
                (at, Data::SpeechStart { turn: self.turn, sample_index: index, vad_version: 1 })
            }
            Audio::End { at, index, detected } => {
                let Some(turn) = self.voice.take() else { return };
                (
                    at,
                    Data::SpeechEnd {
                        turn,
                        sample_index: index,
                        detected_ns: self.origin.relative(detected),
                        vad_version: 1,
                        quality: Quality::VadEstimate,
                    },
                )
            }
            Audio::Gap { at, index } => {
                self.voice = None;
                (at, Data::Discontinuity { sample_index: index })
            }
        };
        self.engine.observe(self.origin.relative(at), data);
    }

    pub fn mark(&mut self, m: Decode, decoded: Option<(MonoTime, bool)>) {
        match m {
            Decode::End { batch: Some(key), ready } => {
                let Some((received, _)) = decoded else {
                    self.lost += 1;
                    return;
                };
                let at = self.origin.relative(received.0);
                let turn = self.engine.active(at);
                self.batch += 1;
                self.engine.observe(at, Data::BatchReceived { turn, batch: self.batch, ready });
                if ready {
                    remember(&mut self.batches, (key, self.batch, at, turn));
                }
            }
            Decode::Admit { id, kind, batch, forwarded } => {
                let Some(&(_, batch, at, turn)) = self.batches.iter().rev().find(|(k, ..)| *k == (batch, forwarded)) else {
                    self.lost += 1;
                    return;
                };
                // Phase A can decode several batches before phase B admits the
                // first. Earlier admissions can disambiguate a later receipt.
                let turn = turn.or_else(|| self.engine.active(at));
                self.action += 1;
                remember(&mut self.actions, (id, self.action));
                self.engine.observe(at, Data::CommandReady { turn, batch, action: self.action, kind });
            }
            Decode::InputAccepted { received, event } => {
                if let Some(&(_, turn)) = self.submissions.iter().find(|(key, _)| key.as_slice() == event.as_str().as_bytes()) {
                    self.engine.observe(self.origin.relative(received.0), Data::InputAccepted { turn });
                }
            }
            Decode::SpokenSummary { received } => {
                let at = self.origin.relative(received.0);
                let turn = self
                    .engine
                    .turns
                    .iter()
                    .find(|t| t.source == Source::Voice && t.evidence.is_none() && t.start <= at && !t.closed)
                    .map(|t| t.id);
                self.engine.observe(at, Data::SpokenSummary { turn });
            }
            Decode::Interrupted { at } => self.engine.observe(self.origin.relative(at.0), Data::Interrupted),
            _ => {}
        }
    }

    fn id(&self, key: IdStr) -> Option<u64> {
        self.actions.iter().rev().find(|(k, _)| *k == key).map(|(_, a)| *a)
    }

    /// The call-local action ordinal the other `e2e.*` rows use.
    pub fn ordinal(&self, key: IdStr) -> Option<u64> {
        self.id(key)
    }

    pub fn relative(&self, at: MonoTime) -> u64 {
        self.origin.relative(at.0)
    }

    /// A row that only reports; the measurement engine does not read it.
    #[allow(clippy::large_types_passed_by_value)] // `e2e.action_stages` makes rows large; there is one per action
    pub fn diagnostic(&mut self, at: MonoTime, data: Data) {
        self.engine.emit(self.origin.relative(at.0), data);
    }

    pub fn result(&mut self, key: IdStr, outcome: Outcome, at: MonoTime) {
        if let Some(action) = self.id(key) {
            self.engine.observe(self.origin.relative(at.0), Data::Result { action, outcome });
        }
    }

    pub fn input(&mut self, t: &ExecTiming, map: InstantMap) {
        let Some(timing) = &t.timing else { return };
        let Some(action) = self.id(t.id) else { return };
        let steps = &timing.effect;
        let (Some(first), Some(last)) = (steps.first_accepted, steps.last_accepted) else { return };
        if steps.rejected_steps > 0 {
            return;
        }
        let epoch = u32::try_from(timing.epoch).unwrap_or(u32::MAX);
        let region = timing.target.map_or(0, |tile| 1u64.checked_shl(tile.into()).unwrap_or(0));
        self.engine.observe(self.origin.relative(map.at(first).0), Data::InputFirst { action, epoch, region });
        self.engine.observe(self.origin.relative(map.at(last).0), Data::InputLast { action, accepted: steps.accepted });
    }

    pub fn overlay(&mut self, at: MonoTime) {
        remember(&mut self.overlays, at.0);
    }

    pub fn poll(&mut self, now: MonoTime, closing: bool, dropped: u64) {
        let now = self.origin.relative(now.0);
        if let Some(rx) = &self.changes {
            for (sequence, c) in rx.try_iter().take(CAP) {
                // A full diagnostics queue also breaks continuity. Without
                // a source stamp for the loss, exclude the next comparison.
                let gap = sequence != self.frame + 1 || c.dropped > 0;
                self.frame = sequence;
                self.lost += c.dropped;
                if gap {
                    self.engine.observe(self.origin.relative(c.source_ns), Data::FrameGap { frame: sequence, epoch: c.epoch });
                    continue;
                }
                // Disregard ordinary movement for three context frames after
                // local ink/review effects. The fixture transition remains exact.
                let overlay = self.overlays.iter().rev().any(|&at| (at..=at.saturating_add(OVERLAY_WINDOW_NS)).contains(&c.source_ns));
                self.engine.observe(
                    self.origin.relative(c.source_ns),
                    Data::FrameSample {
                        frame: self.frame,
                        epoch: c.epoch,
                        fresh: c.fresh,
                        baseline: c.baseline,
                        tiles: if overlay { 0 } else { c.tiles },
                        marker: c.marker,
                        masked: c.masked,
                    },
                );
            }
        }
        if let Some(rx) = &self.predictions {
            for p in rx.try_iter().take(CAP) {
                if p.hit {
                    self.hits += 1;
                } else {
                    self.misses += 1;
                }
                let data = Data::Prediction {
                    hit: p.hit,
                    offset_us: p.offset_ns.map(|ns| ns / i64::try_from(NS_PER_US).unwrap_or(i64::MAX)),
                    postponed: p.postponed,
                    predicted_ns: self.origin.relative(p.composite.0),
                };
                self.engine.emit(self.origin.relative(p.input.0), data);
            }
        }
        self.engine.evaluate(now, closing);
        if closing {
            let recording_dropped = self.engine.tap.as_ref().map_or(0, crate::trace::Tap::dropped);
            self.engine.emit(now, Data::Finish { dropped_observations: self.summary(dropped).dropped_observations, recording_dropped });
        }
    }

    /// The performance numbers the engine feeds (`crate::perf`).
    pub(crate) fn perf(&self) -> crate::perf::Perf {
        self.engine.perf()
    }

    /// Inputs whose prediction hit, and those that missed, so far.
    pub fn predictions(&self) -> (u64, u64) {
        (self.hits, self.misses)
    }

    pub fn summary(&self, dropped: u64) -> Summary {
        self.engine.totals.summary(self.engine.drops + self.lost + dropped + self.changes.as_ref().map_or(0, ObservationInbox::dropped))
    }

    pub fn breakdown(&self, id: IdStr) -> Option<Measurement> {
        let action = self.id(id)?;
        self.engine.completed.iter().rev().find(|(a, _)| *a == action).map(|(_, m)| *m)
    }
}
