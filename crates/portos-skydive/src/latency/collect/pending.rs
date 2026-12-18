use std::collections::VecDeque;

use portos_skydive_core::ids::IdStr;
use portos_skydive_core::time::MonoTime;
use portos_skydive_transport::timing::VideoTiming;

use super::action::{executor_stages, matching_frame, snapshot_time};
use super::{ExecTiming, Key, Routes, SlowSample, Stage, get, put, us};

pub(super) struct Pending {
    pub(super) id: IdStr,
    pub(super) forwarded: MonoTime,
    pub(super) received: MonoTime,
    pub(super) staged: MonoTime,
    pub(super) selected: Option<MonoTime>,
    pub(super) warned: bool,
    pub(super) sample: SlowSample,
    pub(super) stamps: super::stamps::Stamps,
}

impl Pending {
    /// The completion trace follows the result. Use the observations so far even when the
    /// core has finished executing and is still holding its answer for outbox space.
    pub(super) fn update(
        &mut self,
        routes: &Routes,
        inputs: &VecDeque<ExecTiming>,
        writes: &VecDeque<(Key, MonoTime, MonoTime)>,
        frames: &VecDeque<(VideoTiming, MonoTime)>,
    ) {
        let mut finished = None;
        let dispatched = routes.dispatches.iter().find(|(id, ..)| *id == self.id).copied();
        let mut needs_frame = dispatched.is_some();
        let mut input_done = None;
        if let Some((_, dispatch, inspect)) = dispatched {
            if let Some(selected) = self.selected {
                put(&mut self.sample.timings, Stage::SelectedToDispatch, us(selected, dispatch));
            }
            if inspect.is_none()
                && let Some(t) = inputs.iter().find(|t| t.id == self.id && t.started >= dispatch)
            {
                let stage = if let Some(timing) = &t.timing {
                    executor_stages(&mut self.sample.timings, dispatch, t, timing);
                    self.sample.steps = timing.input.steps;
                    input_done = timing.input.last_accepted.filter(|_| timing.input.rejected_steps == 0).map(|at| snapshot_time(t, at));
                    needs_frame = input_done.is_some();
                    Stage::ExecutorToResult
                } else {
                    needs_frame = false;
                    Stage::DecisionToResult
                };
                finished = Some((stage, t.finished));
                self.sample.outstanding = Some(stage);
            }
        }
        if let Some(&(_, key, routed)) = routes.results.iter().find(|(id, ..)| *id == self.id) {
            let written = writes.iter().find(|(id, ..)| *id == key);
            if let Some((stage, done)) = finished {
                let enqueued = written.map_or(routed, |(_, enqueued, _)| *enqueued);
                put(&mut self.sample.timings, stage, us(done, enqueued));
            }
            self.sample.outstanding = Some(Stage::ResultToStr0m);
            if let Some(&(_, enqueued, at)) = written {
                put(&mut self.sample.timings, Stage::ResultToStr0m, us(enqueued, at));
                put(&mut self.sample.timings, Stage::EndToEnd, us(self.received, at));
                let (dispatch, inspect) = dispatched.map_or((None, None), |(_, at, inspect)| (Some(at), inspect));
                if get(&self.sample.timings, Stage::VisualEndToEnd).is_none()
                    && let Some((_, at)) = matching_frame(frames, dispatch, inspect, input_done)
                {
                    put(&mut self.sample.timings, Stage::VisualEndToEnd, us(self.received, at));
                }
                let frame_done = get(&self.sample.timings, Stage::VisualEndToEnd).is_some();
                self.sample.outstanding = (needs_frame && !frame_done).then_some(Stage::VisualEndToEnd);
            }
        }
    }
}
