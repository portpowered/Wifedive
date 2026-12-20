//! Correlates each action with its executor report, result write, and visual feedback.

use portos_skydive_core::latency::WaitReason;

use std::collections::VecDeque;

use portos_skydive_core::latency::CommandTrace;
use portos_skydive_core::latency::event::{InputStep, InputStepKind, InputSteps};
use portos_skydive_core::time::{MonoTime, NS_PER_US};
use portos_skydive_input::timing::{StepKind, StepLog, StepTimes};
use portos_skydive_transport::timing::VideoTiming;

use super::{ExecTiming, Key, Sample, SlowSample, Snapshot, Stage, duration, get, put, us};

use portos_skydive_media::pace::SendReason;

#[derive(Clone)]
pub(super) struct Action {
    pub(super) trace: CommandTrace,
    pub(super) received: MonoTime,
    pub(super) warned: bool,
    pub(super) timings: Sample,
    pub(super) input_steps: u64,
    pub(super) dispatch: Option<MonoTime>,
    pub(super) result: MonoTime,
    pub(super) inspect: Option<u64>,
    pub(super) inspect_size: Option<[u32; 2]>,
    pub(super) input_done: Option<MonoTime>,
    pub(super) executor_done: Option<MonoTime>,
    pub(super) written: bool,
    pub(super) key: Key,
    pub(super) stamps: super::stamps::Stamps,
}

impl Action {
    pub(super) fn sample(&self) -> SlowSample {
        SlowSample {
            outstanding: None,
            inspect_size: self.inspect_size,
            kind: self.trace.kind,
            ticks: self.trace.ticks_waited,
            steps: self.input_steps,
            timings: self.timings,
        }
    }

    pub(super) fn outstanding(&self) -> Stage {
        if self.written { Stage::VisualEndToEnd } else { Stage::ResultToStr0m }
    }

    fn frame(&mut self, tag: VideoTiming, at: MonoTime) {
        let captured = MonoTime(tag.captured);
        let submitted = MonoTime(tag.submitted);
        let encoded = MonoTime(tag.encoded);
        if let Some(input_done) = self.input_done {
            put(&mut self.timings, Stage::InputToCapture, us(input_done, captured));
        }
        if self.inspect.is_some()
            && let (Some(dispatch), Some(selected)) = (self.dispatch, tag.inspect_selected)
        {
            self.inspect_size = tag.inspect_size;
            put(&mut self.timings, Stage::InspectToCapture, us(dispatch, MonoTime(selected)));
        }
        let preparation_started = tag.inspect_selected.map_or(captured, MonoTime);
        put(&mut self.timings, Stage::CaptureToEncoder, us(preparation_started, submitted));
        put(&mut self.timings, Stage::EncoderQueueAndWork, us(submitted, encoded));
        if let Some(accepted) = tag.accepted.map(MonoTime) {
            put(&mut self.timings, Stage::EncoderQueue, us(submitted, accepted));
            put(&mut self.timings, Stage::EncoderWorkEstimate, us(accepted, encoded));
        }
        put(&mut self.timings, Stage::EncodedToStr0m, us(encoded, at));
        put(&mut self.timings, Stage::FrameAgeAtSend, us(captured, at));
        self.stamps.frame = Some(super::stamps::FrameStamps {
            seq: tag.seq,
            composed: captured,
            captured: MonoTime(tag.marked),
            arrived: MonoTime(tag.arrived),
            encode_start: submitted,
            encoded,
            sent: at,
        });
        put(&mut self.timings, Stage::VisualEndToEnd, us(self.received, at));
        if self.inspect.is_some() && self.trace.decided >= at {
            put(&mut self.timings, Stage::InspectWriteToCompletion, us(at, self.trace.decided));
        }
    }
}

pub(super) fn command_stages(t: &mut Sample, trace: &CommandTrace, dispatch: Option<MonoTime>, result: MonoTime, inspect: bool) {
    if let Some(selected) = trace.selected {
        let elapsed = selected.saturating_since(trace.staged);
        put(t, Stage::StagedToSelected, elapsed / NS_PER_US);

        let mut all_waits = 0u64;
        for (reason, ns) in WaitReason::ALL.into_iter().zip(trace.waits_ns) {
            let stage = match reason {
                WaitReason::Outbox => Stage::OutboxWait,
                WaitReason::InFlight => Stage::InFlightWait,
                WaitReason::Quiet => Stage::QuietPeriod,
                WaitReason::Sleep => Stage::SleepGate,
            };
            if ns > 0 {
                all_waits = all_waits.saturating_add(ns);
                put(t, stage, ns / NS_PER_US);
            }
        }
        put(t, Stage::BatchGate, elapsed.saturating_sub(all_waits) / NS_PER_US);
        if let Some(dispatch) = dispatch {
            put(t, Stage::SelectedToDispatch, us(selected, dispatch));
        }
        if trace.review {
            put(t, Stage::ReviewGate, us(selected, trace.decided));
        } else if inspect {
            put(t, Stage::InspectToCompletion, us(dispatch.unwrap_or(selected), trace.decided));
        } else if dispatch.is_none() {
            put(t, Stage::CoreWait, us(selected, trace.decided));
        }
    }
    if dispatch.is_none() || inspect {
        put(t, Stage::DecisionToResult, us(trace.decided, result));
    }
}

pub(super) fn match_action(
    a: &mut Action,
    snap: &mut Snapshot,
    inputs: &mut VecDeque<ExecTiming>,
    writes: &mut VecDeque<(Key, MonoTime, MonoTime)>,
    frames: &VecDeque<(VideoTiming, MonoTime)>,
) {
    if !a.written
        && let Some(i) = writes.iter().position(|(key, ..)| *key == a.key)
        && let Some((_, enqueued, at)) = writes.remove(i)
    {
        a.written = true;
        a.result = enqueued;
        a.stamps.sent = Some(at);
        if let Some(done) = a.executor_done {
            put(&mut a.timings, Stage::ExecutorToResult, us(done, enqueued));
        } else if a.dispatch.is_none() || a.inspect.is_some() {
            put(&mut a.timings, Stage::DecisionToResult, us(a.trace.decided, enqueued));
        }
        put(&mut a.timings, Stage::ResultToStr0m, us(enqueued, at));
        put(&mut a.timings, Stage::EndToEnd, us(a.received, at));
    }
    if let Some(dispatch) = a.dispatch.filter(|_| a.inspect.is_none())
        && a.executor_done.is_none()
        && let Some(i) = inputs.iter().position(|t| t.id == a.trace.id && t.started >= dispatch)
        && let Some(t) = inputs.remove(i)
    {
        executor(a, snap, dispatch, &t);
    }
    if get(&a.timings, Stage::FrameAgeAtSend).is_none()
        && let Some((tag, at)) = matching_frame(frames, a.dispatch, a.inspect, a.input_done)
    {
        a.frame(tag, at);
    }
}

pub(super) fn matching_frame(
    frames: &VecDeque<(VideoTiming, MonoTime)>,
    dispatch: Option<MonoTime>,
    inspect: Option<u64>,
    input_done: Option<MonoTime>,
) -> Option<(VideoTiming, MonoTime)> {
    frames.iter().copied().find(|(tag, _)| {
        if let Some(inspect) = inspect {
            tag.inspect_for == Some(inspect) && dispatch.is_some_and(|d| tag.submitted >= d.0)
        } else {
            // A fresh steady (or keyframe) frame carries a picture in which only our own avatar redrew.
            let steady = tag.reason.and_then(SendReason::parse).is_some_and(|r| !r.carries_change());
            tag.fresh && !steady && input_done.is_some_and(|done| tag.captured > done.0)
        }
    })
}

fn executor(a: &mut Action, snapshot: &mut Snapshot, dispatch: MonoTime, t: &ExecTiming) {
    let Some(timing) = &t.timing else {
        a.dispatch = None;
        a.trace.decided = t.finished;
        put(&mut a.timings, Stage::DecisionToResult, us(t.finished, a.result));
        return;
    };
    a.input_steps = timing.input.steps;
    a.executor_done = Some(t.finished);
    a.stamps.input = (timing.input.first.map(|at| snapshot_time(t, at)), timing.input.last.map(|at| snapshot_time(t, at)));
    (a.stamps.steps, a.stamps.steps_omitted) = (logged_steps(t, &timing.log), timing.log.omitted);
    a.input_done = timing.input.last_accepted.filter(|_| timing.input.rejected_steps == 0).map(|at| snapshot_time(t, at));
    executor_stages(&mut a.timings, dispatch, t, timing);
    put(&mut a.timings, Stage::ExecutorToResult, us(t.finished, a.result));
    if timing.input.steps > 0
        && let Some(h) = snapshot.histograms.get_mut(Stage::SendInputStep as usize)
    {
        h.merge_steps(&timing.input);
    }
}

pub(super) fn executor_stages(sample: &mut Sample, dispatch: MonoTime, t: &ExecTiming, timing: &StepTimes) {
    put(sample, Stage::ExecutorQueue, us(dispatch, t.started));
    put(sample, Stage::ExecutorWork, us(t.started, t.finished));
    put(sample, Stage::HeldLedger, duration(timing.ledger));
    let step = &timing.input;
    if step.steps == 0 {
        return;
    }
    put(sample, Stage::SendInput, duration(step.work));
    put(sample, Stage::InputPacing, duration(step.pacing));
    put(sample, Stage::InputPacingRequested, duration(timing.pacing_requested));
    if let Some(first) = step.first {
        let first = snapshot_time(t, first);
        put(sample, Stage::ExecutorSetup, us(t.started, first));
        put(sample, Stage::DispatchToFirstInput, us(dispatch, first));
        if let Some(last) = step.last {
            put(sample, Stage::InputSpan, us(first, snapshot_time(t, last)));
        }
    }
}

/// The executor's logged steps on the session clock (absolute: the row makes them relative).
fn logged_steps(t: &ExecTiming, log: &StepLog) -> InputSteps {
    let mut steps = InputSteps::default();
    for s in log.iter() {
        let at = |i| snapshot_time(t, i).0;
        let kind = match s.kind {
            StepKind::Move => InputStepKind::Move,
            StepKind::ButtonDown => InputStepKind::ButtonDown,
            StepKind::ButtonUp => InputStepKind::ButtonUp,
            StepKind::Wheel => InputStepKind::Wheel,
            StepKind::KeyDown => InputStepKind::KeyDown,
            StepKind::KeyUp => InputStepKind::KeyUp,
            StepKind::KeyTap => InputStepKind::KeyTap,
            StepKind::Text => InputStepKind::Text,
            StepKind::Release => InputStepKind::Release,
        };
        let (start_ns, end_ns) = (at(s.start), at(s.end));
        let (send_start_ns, send_end_ns) = (s.first_send.map(at), s.last_send.map(at));
        let (hook_entered_ns, hook_left_ns) = (s.hook.map(|(e, _)| at(e)), s.hook.map(|(_, l)| at(l)));
        let (calls, accepted) = (s.calls, s.accepted);
        steps.push(InputStep { kind, start_ns, send_start_ns, send_end_ns, end_ns, calls, accepted, hook_entered_ns, hook_left_ns });
    }
    steps
}

pub(super) fn snapshot_time(t: &ExecTiming, step: std::time::Instant) -> MonoTime {
    // The pump mapped the start onto the session clock; preserve the relative native step stamps.
    t.started.saturating_add_ns(u64::try_from(step.saturating_duration_since(t.started_native).as_nanos()).unwrap_or(u64::MAX))
}
