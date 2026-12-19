use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::IdStr;
use portos_skydive_core::latency::{CommandTrace, Decode};
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::time::{MonoTime, NS_PER_MS, NS_PER_US};
use portos_skydive_core::wire::types::Out;
use portos_skydive_input::timing::StepTimes;
use portos_skydive_transport::timing::{ObservationInbox, RESULT_KEY_BYTES, TextTiming, Timing, VideoTiming};

use crate::edge::input::InstantMap;

mod action;
mod memory;
mod observe;
mod pending;
mod stamps;
mod wire;
use action::{Action, command_stages, match_action};
use observe::observe;
use pending::Pending;
use wire::Wire;

use super::histogram::Histogram;
use super::speech::Response;
use super::{LatencySummary, SLOWEST, SlowAction, Stage};
use portos_skydive_core::latency::VideoSummary;
use portos_skydive_core::latency::event::Data;

const CAP: usize = 256;
/// Completed commands kept to name what a later one queued behind.
const RECENT: usize = 8;
const EXPIRE_NS: u64 = 30_000_000_000;
const LOG_INTERVAL_NS: u64 = 1_000_000_000;
type Key = [u8; RESULT_KEY_BYTES];
type Sample = [Option<u64>; Stage::ALL.len()];

pub(crate) fn event_key(event: portos_skydive_core::ids::EventId) -> Key {
    event.as_str().as_bytes().try_into().unwrap_or([0; RESULT_KEY_BYTES])
}

pub(super) const fn us(from: MonoTime, to: MonoTime) -> u64 {
    to.saturating_since(from) / NS_PER_US
}

fn duration(d: Duration) -> u64 {
    u64::try_from(d.as_micros()).unwrap_or(u64::MAX)
}

fn put(sample: &mut Sample, stage: Stage, value: u64) {
    if let Some(slot) = sample.get_mut(stage as usize) {
        *slot = Some(value);
    }
}

fn get(sample: &Sample, stage: Stage) -> Option<u64> {
    sample.get(stage as usize).copied().flatten()
}

fn push<T>(q: &mut VecDeque<T>, item: T) {
    if q.len() == CAP {
        q.pop_front();
    }
    q.push_back(item);
}

mod routes;
use super::e2e::bridge::Bridge;
use super::speech::Audio;
use portos_skydive_core::latency::e2e::{Measurement, Summary};
pub(super) use routes::Route;
use routes::Routes;
/// A payload-free sample for log formatting and status, assembled on the diagnostics lane.
#[derive(Clone)]
struct SlowSample {
    outstanding: Option<Stage>,
    inspect_size: Option<[u32; 2]>,
    kind: portos_skydive_core::latency::CommandKind,
    ticks: u64,
    steps: u64,
    timings: Sample,
}

impl SlowSample {
    fn breakdown(&self) -> SlowAction {
        SlowAction {
            kind: self.kind,
            ticks_waited: self.ticks,
            input_steps: self.steps,
            inspect_size: self.inspect_size,
            timings_us: Stage::ALL.into_iter().filter_map(|s| get(&self.timings, s).map(|v| (s, v))).collect(),
        }
    }

    fn score(&self) -> u64 {
        [Stage::EndToEnd, Stage::VisualEndToEnd, Stage::Outstanding]
            .into_iter()
            .filter_map(|stage| get(&self.timings, stage))
            .max()
            .unwrap_or(0)
    }
}

#[derive(Clone)]
struct Snapshot {
    e2e: Option<Summary>,
    histograms: Box<[Histogram]>,
    slowest: Vec<SlowSample>,
    last_inspect_size: Option<[u32; 2]>,
    freshness_refusals: u64,
    omitted_actions: u64,
    suppressed_slow_logs: u64,
    dropped_observations: u64,
    video: VideoSummary,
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
    fn record(&mut self, stage: Stage, value: u64) {
        if let Some(hist) = self.histograms.get_mut(stage as usize) {
            hist.record(value);
        }
    }

    fn finish(&mut self, action: SlowSample) {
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

    fn copy_from(&mut self, other: &Self) {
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

    fn summary(&self) -> LatencySummary {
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
pub(crate) struct Cell(Arc<Mutex<Snapshot>>);

impl Cell {
    pub(crate) fn summary(&self) -> LatencySummary {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).summary()
    }
}

pub(crate) struct ExecTiming {
    pub id: IdStr,
    pub started: MonoTime,
    pub started_native: std::time::Instant,
    pub finished: MonoTime,
    /// Absent when the edge rejects a command before entering the executor.
    pub timing: Option<StepTimes>,
}

pub(crate) struct Collector {
    pub(crate) e2e: Bridge,
    snapshot: Snapshot,
    pub(crate) cell: Cell,
    wire: Wire,
    routes: Routes,
    response: Response,
    origin: InstantMap,
    rtc: Option<ObservationInbox<Timing>>,
    exec: Option<ObservationInbox<ExecTiming>>,
    speech: Option<ObservationInbox<Audio>>,
    pending: VecDeque<Pending>,
    limiter: Limiter,
    inputs: VecDeque<ExecTiming>,
    frames: VecDeque<(VideoTiming, MonoTime)>,
    writes: VecDeque<(Key, MonoTime, MonoTime)>,
    actions: Vec<Action>,
    acks: memory::Acks,
    recent: VecDeque<Recent>,
}

/// A completed command that ran from `selected` to `decided`.
#[derive(Clone, Copy)]
struct Recent {
    action: Option<u64>,
    kind: portos_skydive_core::latency::CommandKind,
    selected: MonoTime,
    decided: MonoTime,
}

impl Recent {
    /// The latest command selected before `staged` that was still running then.
    fn blocking(recent: &VecDeque<Self>, staged: MonoTime) -> Option<portos_skydive_core::latency::event::WaitedFor> {
        recent.iter().rev().find(|r| r.selected <= staged && r.decided > staged).map(|r| portos_skydive_core::latency::event::WaitedFor {
            action: r.action,
            kind: r.kind,
            busy_ns: r.decided.saturating_since(r.selected),
            overlap_ns: r.decided.saturating_since(staged),
        })
    }
}

impl Collector {
    pub(crate) fn new(
        origin: InstantMap,
        rtc: Option<ObservationInbox<Timing>>,
        exec: Option<ObservationInbox<ExecTiming>>,
        speech: Option<ObservationInbox<Audio>>,
        threshold_ms: u32,
    ) -> Self {
        Self {
            e2e: Bridge::default(),
            snapshot: Snapshot::default(),
            cell: Cell::default(),
            wire: Wire::new(),
            routes: Routes::new(),
            response: Response::default(),
            origin,
            rtc,
            exec,
            speech,
            pending: VecDeque::with_capacity(CAP),
            limiter: Limiter { threshold_us: u64::from(threshold_ms) * (NS_PER_MS / NS_PER_US), after: MonoTime(0) },
            inputs: VecDeque::with_capacity(CAP),
            frames: VecDeque::with_capacity(CAP),
            writes: VecDeque::with_capacity(CAP),
            actions: Vec::with_capacity(CAP),
            acks: memory::Acks::default(),
            recent: VecDeque::with_capacity(RECENT),
        }
    }

    pub(super) fn route(&mut self, event: Route, at: MonoTime) {
        if matches!(event, Route::Overlay) {
            self.e2e.overlay(at);
        }
        if let Route::Dispatch(id, inspect) = event
            && let Some(pending) = self.pending.iter_mut().find(|pending| pending.id == id)
        {
            pending.sample.outstanding = Some(if inspect.is_some() { Stage::InspectToCapture } else { Stage::ExecutorWork });
        }
        if let Route::Result(id, _, _, outcome) = event {
            self.e2e.result(id, outcome, at);
            if let Some(pending) = self.pending.iter_mut().find(|pending| pending.id == id) {
                pending.stamps.outcome = Some(outcome);
            }
        }
        if let Route::MemoryAck(update_id, revision, key) = event {
            self.acks.queued(&mut self.e2e, update_id, revision, key, at);
        }
        self.routes.routed(event, at);
    }

    /// Markers only the `e2e.action_stages` and `e2e.memory_ack` rows use.
    fn stamp(&mut self, marker: Decode, at: MonoTime) {
        self.acks.mark(&mut self.e2e, marker, at);
        if let Decode::Presented { id, at: presented, ok: true } = marker {
            stamps::presented(&mut self.actions, &mut self.pending, id, presented);
        }
    }

    pub(super) fn mark(&mut self, marker: Decode, at: MonoTime) {
        if matches!(marker, Decode::End { batch: Some(_), .. } | Decode::InputAccepted { .. } | Decode::SpokenSummary { .. }) {
            self.requests(at);
        }
        self.stamp(marker, at);
        let decoded = self.wire.mark(marker, at);
        self.e2e.mark(marker, decoded);
        if let Some((received, command)) = decoded {
            self.response.observe(received, command);
        }
        if let Decode::InspectSettled { elapsed_ns } = marker {
            self.snapshot.record(Stage::InspectSettle, elapsed_ns / NS_PER_US);
        }
        // A drawing is answered when it is handed over; this is when it became visible.
        if let Decode::Presented { id, at: presented, ok } = marker
            && let Some(handed) = self.routes.take_drawing(id)
            && ok
        {
            self.snapshot.record(Stage::OverlayPresent, us(handed, presented));
        }
        if let Decode::Selected { id, forwarded, ticks_waited } = marker
            && let Some(pending) = self.pending.iter_mut().find(|p| (p.id, p.forwarded) == (id, forwarded))
        {
            pending.selected = Some(at);
            put(&mut pending.sample.timings, Stage::StagedToSelected, us(pending.staged, at));
            pending.sample.outstanding = Some(Stage::DecisionToResult);
            pending.sample.ticks = ticks_waited;
        }
        if let Decode::Admit { id, kind, batch, forwarded } = marker {
            let mut timings = [None; Stage::ALL.len()];
            let received = self.wire.batch((batch, forwarded), at, &mut timings).unwrap_or(forwarded);
            if let Some(t) = self.inputs.iter().find(|t| t.id == id && t.started >= received) {
                self.e2e.input(t, self.origin);
            }
            if self.pending.len() == CAP {
                self.snapshot.omitted_actions = self.snapshot.omitted_actions.saturating_add(1);
            }
            push(
                &mut self.pending,
                Pending {
                    id,
                    forwarded,
                    received,
                    staged: at,
                    selected: None,
                    warned: false,
                    stamps: stamps::Stamps {
                        batch_seq: Some(batch.0),
                        decoded: self.wire.decoded((batch, forwarded)),
                        ..Default::default()
                    },
                    sample: SlowSample {
                        inspect_size: None,
                        outstanding: Some(Stage::StagedToSelected),
                        kind,
                        ticks: 0,
                        steps: 0,
                        timings,
                    },
                },
            );
        }
    }

    /// A loop tick that took `ns` from `started`: one `e2e.slow_tick` row.
    pub(crate) fn slow_tick(&mut self, started: MonoTime, ns: u64, work: &crate::run_loop::TickWork) {
        let [transport, executor, capture, overlay, store, job, ui] = work.effects;
        let effects = portos_skydive_core::latency::event::TickEffects { transport, executor, capture, overlay, store, job, ui };
        let data = Data::SlowTick { duration_us: ns / NS_PER_US, inputs: work.inputs.into(), effects, text_bytes: work.text_bytes };
        self.e2e.diagnostic(started, data);
    }

    pub(crate) fn command(&mut self, trace: CommandTrace) {
        let waited_for = Recent::blocking(&self.recent, trace.staged);
        if let Some(selected) = trace.selected {
            let recent = Recent { action: self.e2e.ordinal(trace.id), kind: trace.kind, selected, decided: trace.decided };
            if self.recent.len() == RECENT {
                self.recent.pop_front();
            }
            self.recent.push_back(recent);
        }
        let Some((key, result)) = self.routes.take_result(trace.id) else {
            // The action can still report its observed stages while the result remains unqueued.
            self.snapshot.omitted_actions = self.snapshot.omitted_actions.saturating_add(1);
            return;
        };
        let pending =
            self.pending.iter().position(|p| (p.id, p.forwarded) == (trace.id, trace.forwarded)).and_then(|i| self.pending.remove(i));
        let mut stamps = pending.as_ref().map_or_else(stamps::Stamps::default, |p| p.stamps);
        stamps.waited_for = waited_for;
        let (received, warned, mut timings) =
            pending.map_or((trace.forwarded, false, [None; Stage::ALL.len()]), |p| (p.received, p.warned, p.sample.timings));
        if let Some(slot) = timings.get_mut(Stage::Outstanding as usize) {
            *slot = None;
        }
        self.snapshot.freshness_refusals = self.snapshot.freshness_refusals.saturating_add(u64::from(trace.stale));
        let (dispatch, inspect) = self.routes.take_dispatch(trace.id).map_or((None, None), |(at, inspect)| (Some(at), inspect));
        command_stages(&mut timings, &trace, dispatch, result, inspect.is_some());
        if self.actions.len() == CAP {
            self.snapshot.omitted_actions = self.snapshot.omitted_actions.saturating_add(1);
            self.finish(0, result, true);
        }
        self.actions.push(Action {
            trace,
            received,
            warned,
            timings,
            input_steps: 0,
            inspect_size: None,
            dispatch,
            result,
            inspect,
            input_done: None,
            executor_done: None,
            key,
            written: false,
            stamps,
        });
    }

    pub(super) fn requests(&mut self, now: MonoTime) {
        self.speech(now);
        if let Some(rx) = &self.rtc {
            for t in rx.try_iter().take(CAP) {
                if let Timing::TextWritten { tag: TextTiming::Typed { key }, at } = t {
                    self.e2e.typed(key, self.origin.at(at));
                } else if let Timing::ServerReceipt(at) = t {
                    self.response.observe(self.origin.at(at), false);
                } else if let Timing::IceRtt(rtt_us) = t {
                    self.snapshot.record(Stage::IceRtt, rtt_us);
                    self.e2e.diagnostic(now, Data::IceRtt { rtt_us });
                } else if let Timing::RemoteCandidate(addr) = t {
                    self.e2e.diagnostic(now, Data::RemoteCandidate { addr });
                } else {
                    observe(t, &self.origin, &mut self.snapshot, &mut self.writes, &mut self.frames, &mut self.acks);
                }
            }
        }
    }

    pub(crate) fn poll(&mut self, now: MonoTime, closing: bool) {
        self.requests(now);
        if let Some(rx) = &self.exec {
            for t in rx.try_iter().take(CAP) {
                self.e2e.input(&t, self.origin);
                push(&mut self.inputs, t);
            }
        }
        self.e2e.poll(now, closing, self.snapshot.dropped_observations);
        (self.snapshot.video.predictions_hit, self.snapshot.video.predictions_missed) = self.e2e.predictions();
        self.check_pending(now, closing);
        self.acks.poll(&mut self.e2e, now, closing);
        let mut i = 0;
        while let Some(a) = self.actions.get_mut(i) {
            match_action(a, &mut self.snapshot, &mut self.inputs, &mut self.writes, &self.frames);
            let frame_done = get(&a.timings, Stage::VisualEndToEnd).is_some();
            // The input pump queues the optional timings before it delivers the normal result.
            let no_frame = a.inspect.is_none() && (a.dispatch.is_none() || (a.executor_done.is_some() && a.input_done.is_none()));
            let done = a.written && (frame_done || no_frame);
            if done || closing || now.saturating_since(a.received) >= EXPIRE_NS {
                self.finish(i, now, !done);
            } else {
                let mut sample = a.sample();
                sample.outstanding = Some(a.outstanding());
                put(&mut sample.timings, Stage::Outstanding, us(a.received, now));
                if !a.warned && self.limiter.check(&mut self.snapshot, &sample, now, self.e2e.breakdown(a.trace.id)) {
                    a.warned = true;
                }
                i += 1;
            }
        }
    }

    fn speech(&mut self, now: MonoTime) {
        let mut rx = self.speech.take();
        if let Some(rx) = &mut rx {
            for audio in rx.try_iter().take(CAP) {
                self.e2e.audio(audio);
                let Audio::End { at, .. } = audio else { continue };
                self.response.start(MonoTime(at));
                let (event, command) = self.response.measure(now);
                self.record_response(event, command);
            }
        }
        self.speech = rx;
        let (event, command) = self.response.measure(now);
        self.record_response(event, command);
    }

    fn record_response(&mut self, event: Option<u64>, command: Option<u64>) {
        for (stage, sample) in [(Stage::SpeechToFirstEvent, event), (Stage::SpeechToFirstCommand, command)] {
            if let Some(us) = sample {
                self.snapshot.record(stage, us);
            }
        }
    }

    fn check_pending(&mut self, now: MonoTime, closing: bool) {
        self.pending.retain_mut(|p| {
            p.update(&self.routes, &self.inputs, &self.writes, &self.frames);
            if p.sample.outstanding.is_some() {
                put(&mut p.sample.timings, Stage::Outstanding, us(p.received, now));
            } else if let Some(slot) = p.sample.timings.get_mut(Stage::Outstanding as usize) {
                *slot = None;
            }
            if !p.warned && self.limiter.check(&mut self.snapshot, &p.sample, now, self.e2e.breakdown(p.id)) {
                p.warned = true;
            }
            let keep = !closing && now.saturating_since(p.received) < EXPIRE_NS;
            if !keep {
                self.snapshot.finish(p.sample.clone());
                stamps::pending(&mut self.e2e, p, now);
            }
            keep
        });
    }

    fn finish(&mut self, i: usize, now: MonoTime, incomplete: bool) {
        let action = self.actions.remove(i);
        let mut sample = action.sample();
        if incomplete {
            sample.outstanding = Some(action.outstanding());
            put(&mut sample.timings, Stage::Outstanding, us(action.received, now));
        }
        if !action.warned {
            self.limiter.check(&mut self.snapshot, &sample, now, self.e2e.breakdown(action.trace.id));
        }
        stamps::action(&mut self.e2e, &action, incomplete.then(|| action.outstanding()), now);
        self.snapshot.finish(sample);
    }

    pub(super) fn drops(&mut self, count: u64) {
        self.snapshot.dropped_observations = count
            .saturating_add(self.rtc.as_ref().map_or(0, ObservationInbox::dropped))
            .saturating_add(self.exec.as_ref().map_or(0, ObservationInbox::dropped))
            .saturating_add(self.speech.as_ref().map_or(0, ObservationInbox::dropped));
    }

    pub(crate) fn publish(&mut self) {
        self.snapshot.e2e = Some(self.e2e.summary(self.snapshot.dropped_observations));
        if let Ok(mut cell) = self.cell.0.try_lock() {
            cell.copy_from(&self.snapshot);
        }
    }

    pub(crate) fn finish_call(mut self, now: MonoTime) -> LatencySummary {
        self.poll(now, true);
        self.snapshot.e2e = Some(self.e2e.summary(self.snapshot.dropped_observations));
        if let Ok(mut cell) = self.cell.0.lock() {
            cell.copy_from(&self.snapshot);
        }
        self.snapshot.summary()
    }
}

struct Limiter {
    threshold_us: u64,
    after: MonoTime,
}

impl Limiter {
    /// True once the threshold was crossed, even if this warning was rate-limited.
    fn check(&mut self, snapshot: &mut Snapshot, sample: &SlowSample, now: MonoTime, e2e: Option<Measurement>) -> bool {
        if self.threshold_us == 0 || sample.score() <= self.threshold_us {
            return false;
        }
        if now < self.after {
            snapshot.suppressed_slow_logs = snapshot.suppressed_slow_logs.saturating_add(1);
        } else {
            let action = sample.breakdown();
            tracing::warn!(?e2e,kind = ?action.kind, ticks_waited = action.ticks_waited, input_steps = action.input_steps, timings_us = ?action.timings_us, waiting_for = ?sample.outstanding, "skydive slow action");
            self.after = now.saturating_add_ns(LOG_INTERVAL_NS);
        }
        true
    }
}

#[cfg(test)]
mod tests;
