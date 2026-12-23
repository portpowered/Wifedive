use super::{CAP, Effect, Emitted, IdStr, Key, MonoTime, Out, VecDeque, event_key, push};
use portos_skydive_core::latency::e2e::Outcome;
use portos_skydive_core::wire::types::{ResultCode, ResultStatus};
pub(super) struct Routes {
    pub(super) dispatches: VecDeque<(IdStr, MonoTime, Option<u64>)>,
    pub(super) results: VecDeque<(IdStr, Key, MonoTime)>,
    /// Drawings handed to the overlay, until it presents them.
    pub(super) drawings: VecDeque<(IdStr, MonoTime)>,
}

impl Routes {
    pub(super) fn new() -> Self {
        Self { dispatches: VecDeque::with_capacity(CAP), results: VecDeque::with_capacity(CAP), drawings: VecDeque::with_capacity(CAP) }
    }

    pub(super) fn routed(&mut self, event: Route, now: MonoTime) {
        match event {
            Route::Dispatch(id, inspect) => push(&mut self.dispatches, (id, now, inspect)),
            Route::Result(id, event, true, _) => push(&mut self.results, (id, event, now)),
            Route::Drawing(id) => push(&mut self.drawings, (id, now)),
            Route::Result(..) | Route::Overlay | Route::MemoryAck(..) => {}
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Route {
    Overlay,
    /// A drawing handed to the overlay, which reports when it is presented.
    Drawing(IdStr),
    Dispatch(IdStr, Option<u64>),
    Result(IdStr, Key, bool, Outcome),
    /// A `memory.updated` handed to the transport: its update id, revision and event key.
    MemoryAck(IdStr, u64, Key),
}

impl Route {
    pub(crate) fn from_emitted(e: Emitted<'_>, delivered: bool) -> Option<Self> {
        match e {
            Emitted::Effect {
                effect: Effect::Draw(..) | Effect::ClearAnnotations | Effect::ShowReview { .. } | Effect::HideReview,
                ..
            } if delivered => Some(Self::Overlay),
            Emitted::Effect { effect: Effect::Execute { id, cmd, .. }, .. } if delivered && cmd.needs_desktop() => {
                Some(Self::Dispatch(id, None))
            }
            Emitted::Effect { effect: Effect::Execute { id, cmd, .. }, .. } if delivered && cmd.is_annotation() => Some(Self::Drawing(id)),
            Emitted::Effect { effect: Effect::InspectCapture { id, request, .. }, .. } if delivered => {
                Some(Self::Dispatch(id, Some(request)))
            }
            Emitted::Wire { out: Out::CommandResult(r) | Out::ReviewResult { result: r, .. }, event_id, .. } => {
                let outcome = match (r.status, r.code) {
                    (_, Some(ResultCode::ReviewCancelled)) => Outcome::Declined,
                    (ResultStatus::Succeeded, _) => Outcome::Succeeded,
                    (ResultStatus::Interrupted, _) => Outcome::Interrupted,
                    (ResultStatus::Skipped, _) => Outcome::Skipped,
                    (ResultStatus::Failed, _) => Outcome::Failed,
                };
                Some(Self::Result(r.command_id, event_key(event_id), delivered, outcome))
            }
            Emitted::Wire { out: Out::MemoryUpdated(m), event_id, .. } if delivered => {
                Some(Self::MemoryAck(m.update_id, m.revision.map_or(0, |r| r.0), event_key(event_id)))
            }
            _ => None,
        }
    }
}

impl Routes {
    pub(super) fn take_dispatch(&mut self, id: IdStr) -> Option<(MonoTime, Option<u64>)> {
        let pos = self.dispatches.iter().position(|(key, ..)| *key == id)?;
        self.dispatches.remove(pos).map(|(_, at, t)| (at, t))
    }

    /// When the drawing `id` was handed to the overlay.
    pub(super) fn take_drawing(&mut self, id: IdStr) -> Option<MonoTime> {
        let pos = self.drawings.iter().position(|(key, _)| *key == id)?;
        self.drawings.remove(pos).map(|(_, at)| at)
    }

    pub(super) fn take_result(&mut self, id: IdStr) -> Option<(Key, MonoTime)> {
        let pos = self.results.iter().position(|(key, ..)| *key == id)?;
        self.results.remove(pos).map(|(_, key, at)| (key, at))
    }
}
