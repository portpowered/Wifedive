//! Phase A: drain the input buffer in stamp order, decode raw text, route each input to its owner.

use super::route::{Dropped, Routed, route, route_dc};
use super::{Schedule, SystemId};
use crate::effects::TextAt;
use crate::ids::Revision;
use crate::input::bus::CloseReason;
use crate::input::views::Phase;
use crate::input::{Input, InputKind, Rejection};
use crate::overflow::{Overflow, OverflowSource};
use crate::systems::batches::BatchesPorts;
use crate::systems::commands::CommandsPorts;
use crate::systems::context::ContextPorts;
use crate::systems::guard::GuardPorts;
use crate::systems::history::HistoryPorts;
use crate::systems::inspect::InspectPorts;
use crate::systems::lifecycle::{LifecycleInput, LifecyclePorts};
use crate::systems::memory::{MemoryInput, MemoryPorts};
use crate::systems::review::ReviewPorts;
use crate::systems::safety::SafetyPorts;
use crate::systems::text_input::{DISPLAY_CHANGED, NOTICE_JOIN, TEXT_MAX, TextInputInput, TextInputPorts, UserBody};
use crate::systems::tools::ToolsPorts;
use crate::time::{MonoTime, Now};
use crate::wire::types::RejectReason;
use crate::wire::{decode_task_changes, decode_text};

/// What routing drops while `Closing` (spec 2.3): a command batch, and a `memory.update` or the
/// job's assembly of one. Nothing new runs or is written once a stop or close is applied; the
/// commands get no result and the update no acknowledgement.
const fn dropped_while_closing(routed: &Routed) -> bool {
    matches!(routed, Routed::Batches(_) | Routed::Memory(MemoryInput::Update { .. } | MemoryInput::Chunk(_) | MemoryInput::Assembled(_)))
}

/// The most effects one decoded chunk (`ChunkReady`) queues in phase A: its `ChunkPut` or
/// `ChunkRelease`, and a `ChunkDrop` when it breaks the open assembly. A chunk is applied only while
/// the outbox has room for them past the reserve, so a burst of chunks waits in the input buffer
/// rather than fill the outbox (spec 4.3).
pub const CHUNK_EFFECTS_MAX: usize = 2;

impl Schedule {
    pub(super) fn phase_a(&mut self, now: Now, decode: &mut impl FnMut(crate::latency::Decode) -> MonoTime) {
        if let Some(overflow) = self.overloaded.take() {
            self.dispatch(now, Routed::Lifecycle(LifecycleInput::Close(CloseReason::ClientOverloaded(overflow))));
        }
        if core::mem::take(&mut self.invalid_body) {
            self.dispatch(now, Routed::Lifecycle(LifecycleInput::Close(CloseReason::ProtocolError)));
        }
        self.inputs.sort();
        let mut hold_transport = false;
        for i in 0..self.inputs.len() {
            let Some(&input) = self.inputs.get(i) else { continue };
            if input.stamp > now.mono {
                break; // sorted by stamp: the rest are later too
            }
            // Ready batches reference this tick's arena. Hold later transport input in order
            // until Commands drains the lane, without holding back physical or executor input.
            // A decoded chunk with no room left for its effects waits the same way, and nothing
            // from the transport overtakes it.
            if input.source == crate::input::Source::Transport && !matches!(input.kind, InputKind::TransportOverflow(_)) {
                let no_room = matches!(input.kind, InputKind::ChunkReady(_)) && !self.outbox.has_room(CHUNK_EFFECTS_MAX, 0);
                hold_transport |= self.bus.batches.is_full() || no_room;
                if hold_transport {
                    continue;
                }
            }
            let _ = self.inputs.take(i);
            self.apply_observed(now, &input, decode);
        }
        self.inputs.compact();
        self.next_tick.deliver();
        // Phase B reads this tick's phase: a stop or close applied above stops everything new now.
        self.published.phase = self.lifecycle.view();
    }

    fn apply_observed(&mut self, now: Now, input: &Input, decode: &mut impl FnMut(crate::latency::Decode) -> MonoTime) {
        #[cfg(any(test, feature = "sim"))]
        {
            if self.applied.is_full() {
                let _ = self.applied.pop();
            }
            let _ = self.applied.push(input.key());
        }
        if let InputKind::OverlayReport(r) = input.kind {
            decode(crate::latency::Decode::Presented { id: r.id, at: r.at, ok: r.status == crate::wire::types::ResultStatus::Succeeded });
        }
        let text = matches!(input.kind, InputKind::DcText(_));
        if text {
            decode(crate::latency::Decode::Start { received: input.received.unwrap_or(input.stamp), tick: now.mono });
        }
        let routed = self.decode_route(input);
        if text {
            let (batch, ready) = if let Routed::Batches(batch) = &routed {
                let ready = batch.batch.updates.iter_in(self.wire_arena.read()).any(|u| u.op == crate::wire::types::UpdateOp::Ready);
                (Some((batch.batch.batch_seq, input.stamp)), ready)
            } else {
                (None, false)
            };
            decode(crate::latency::Decode::End { batch, ready });
        }
        self.count(&routed);
        // Counted once the close filter has let it by (Lifecycle's own inputs always are).
        if self.lifecycle.phase() != Phase::Closed || routed.owner() == Some(SystemId::Lifecycle) {
            self.tally.input(input.source);
        }
        let Some(owner) = routed.owner() else { return };
        // The phase is read after every input, so `session.created` makes the rest routable.
        let routed = match self.lifecycle.phase() {
            Phase::Closing if dropped_while_closing(&routed) => {
                self.counters.dropped_after_close = self.counters.dropped_after_close.saturating_add(1);
                self.release_slot(input);
                return;
            }
            Phase::Open | Phase::Closing => routed,
            _ if owner == SystemId::Lifecycle => routed,
            Phase::Connecting | Phase::AwaitingCreated => {
                self.tally.rejected(Rejection::PreHandshake);
                self.release_slot(input);
                Routed::Lifecycle(LifecycleInput::Rejected(Rejection::PreHandshake))
            }
            Phase::Closed => {
                self.counters.after_close = self.counters.after_close.saturating_add(1);
                self.release_slot(input);
                return;
            }
        };
        let opening = self.lifecycle.phase() != Phase::Open;
        self.dispatch_observed(now, input, routed, decode);
        // A close the input asked for on the lane applies at once, like a stop: nothing after it in
        // this tick is routed as if the session were open. Phase B's own requests wait for Lifecycle.
        if let Some(reason) = self.bus.close.take() {
            self.dispatch(now, Routed::Lifecycle(LifecycleInput::Close(reason)));
        }
        if opening && self.lifecycle.phase() == Phase::Open {
            // Memory counts revisions from the one the session was created at.
            let revision = self.lifecycle.session().and_then(|s| s.revision).unwrap_or(Revision(0));
            self.dispatch(now, Routed::Memory(MemoryInput::Start { revision }));
        }
    }

    fn dispatch_observed(&mut self, now: Now, input: &Input, routed: Routed, decode: &mut impl FnMut(crate::latency::Decode) -> MonoTime) {
        let before = (self.text_input.counters().accepted, self.text_input.spoken_task(), self.text_input.generation());
        let accepted =
            if let Routed::TextInput(TextInputInput::Accepted { client_event_id, .. }) = &routed { Some(*client_event_id) } else { None };
        let guard = matches!(routed, Routed::Guard(_));
        let memory = (self.memory.applied(), self.memory.committed());
        self.dispatch(now, routed);
        let received = input.received.unwrap_or(input.stamp);
        if self.memory.applied() != memory.0 {
            decode(crate::latency::Decode::MemoryApplied { received, revision: self.memory.applied().0 });
        }
        if self.memory.committed() != memory.1 && matches!(input.kind, InputKind::StoreCommitted(_)) {
            decode(crate::latency::Decode::MemoryCommitted { committed: input.stamp, revision: self.memory.committed().0 });
        }
        if self.text_input.counters().accepted != before.0
            && let Some(event) = accepted
        {
            decode(crate::latency::Decode::InputAccepted { received, event });
        }
        let spoken = self.text_input.spoken_task();
        if spoken.is_some() && spoken != before.1 {
            decode(crate::latency::Decode::SpokenSummary { received });
        }
        if guard && before.2 != self.text_input.generation() {
            decode(crate::latency::Decode::Interrupted { at: received });
        }
    }

    /// A decoded chunk that Memory will not see: its job slot goes back (spec 4.3). A full outbox
    /// closes the session itself.
    pub(super) fn release_slot(&mut self, input: &Input) {
        if let InputKind::ChunkReady(c) = input.kind {
            let _ = self.outbox.push(crate::effects::Effect::ChunkRelease { slot: c.slot });
        }
    }

    /// Raw text is decoded now, into this tick's arena; the text itself lives to the end of the
    /// tick, for spans the decoded message keeps into it.
    fn decode_route(&mut self, input: &Input) -> Routed {
        let InputKind::DcText(r) = input.kind else { return self.copy_user_text(route(input)) };
        self.texts.spend(r);
        match decode_text(self.texts.get(r), &mut self.wire_arena) {
            Ok(m) => route_dc(input.stamp, m, TextAt::Held(r)),
            Err(e) => route(&Input { kind: InputKind::DcRejected(e), ..*input }),
        }
    }

    /// The counters phase A keeps, by where an input went.
    fn count(&mut self, routed: &Routed) {
        match routed {
            Routed::Lifecycle(LifecycleInput::Error { .. }) => self.counters.server_errors = self.counters.server_errors.saturating_add(1),
            Routed::Lifecycle(LifecycleInput::Rejected(r)) => {
                self.tally.rejected(*r);
            }
            Routed::Dropped(Dropped::Label) => self.counters.labels = self.counters.labels.saturating_add(1),
            Routed::Dropped(Dropped::AudioClear) => self.counters.audio_clears = self.counters.audio_clears.saturating_add(1),
            Routed::Dropped(Dropped::Undecoded | Dropped::Presented)
            | Routed::Lifecycle(_)
            | Routed::Context(_)
            | Routed::Guard(_)
            | Routed::Batches(_)
            | Routed::Commands(..)
            | Routed::Inspect(_)
            | Routed::Review(_)
            | Routed::Memory(_)
            | Routed::History(_)
            | Routed::Safety(_)
            | Routed::Tools(_)
            | Routed::TextInput(_) => {}
        }
    }

    /// User text goes from the hold into the outbox arena, for `input.text.append` (spec 5.9).
    fn copy_user_text(&mut self, routed: Routed) -> Routed {
        let Routed::TextInput(TextInputInput::User { text: UserBody::Held(r), source, .. }) = routed else { return routed };
        self.texts.spend(r);
        let s = self.texts.get(r);
        // After a display change the next text carries the reference's sentence (spec 5.9), also
        // when the change came earlier in this tick.
        let epoch = self.context.view().epoch;
        // It joins only when the whole stays within 8192 bytes; otherwise it waits for the next text.
        let fits = s.len().saturating_add(NOTICE_JOIN.len()).saturating_add(DISPLAY_CHANGED.len()) <= TEXT_MAX;
        let notice = (fits && self.text_input.notice_due(epoch)).then_some(epoch);
        let parts: &[&str] = if notice.is_some() { &[s, NOTICE_JOIN, DISPLAY_CHANGED] } else { &[s] };
        let text = match s.len() {
            0 => UserBody::Empty,
            n if n > TEXT_MAX => UserBody::TooLong,
            _ => self.outbox.alloc_joined(parts).map_or(UserBody::NoRoom, UserBody::Text),
        };
        Routed::TextInput(TextInputInput::User { text, source, notice })
    }

    pub(super) fn dispatch(&mut self, now: Now, routed: Routed) {
        let outbox = &mut self.outbox;
        let bus = &mut self.bus;
        let owner = routed.owner();
        match routed {
            Routed::Lifecycle(LifecycleInput::Rejected(Rejection::Codec(RejectReason::ArenaFull))) => {
                let fill = self.wire_arena.failed_fill().unwrap_or(self.wire_arena.used());
                let overflow = Overflow::at(OverflowSource::WireArena, super::WIRE_ARENA, fill);
                self.lifecycle.on_input(
                    now,
                    LifecycleInput::Close(CloseReason::ClientOverloaded(overflow)),
                    &mut LifecyclePorts { outbox },
                );
            }
            Routed::Lifecycle(i) => {
                if matches!(i, LifecycleInput::Error { .. }) {
                    self.text_input.stop_thinking();
                }
                self.lifecycle.on_input(now, i, &mut LifecyclePorts { outbox });
            }
            Routed::Context(i) => self.context.on_input(now, i, &mut ContextPorts),
            Routed::Guard(i) => {
                if self.guard.on_input(now, i, &mut GuardPorts { interrupts: &mut bus.interrupts, outbox }) {
                    self.text_input.stop_thinking();
                }
            }
            Routed::Batches(i) => {
                self.text_input.stop_thinking();
                let mut ports = BatchesPorts { batches: &mut bus.batches, close: &mut bus.close, outbox, wire: self.wire_arena.read() };
                self.batches.on_input(now, i, &mut ports);
            }
            Routed::Commands(i, overlay) => self.commands.on_input(
                now,
                i,
                overlay,
                self.lifecycle.view(),
                &mut CommandsPorts {
                    arm_inspect: &mut bus.arm_inspect,
                    arm_review: &mut bus.arm_review,
                    cancel_review: &mut bus.cancel_review,
                    close: &mut bus.close,
                    outbox,
                },
            ),
            Routed::Inspect(i) => self.inspect.on_input(now, i, &mut InspectPorts { completed: &mut self.next_tick.staged, outbox }),
            Routed::Review(i) => self.review.on_input(now, i, &mut ReviewPorts { completed: &mut self.next_tick.staged, outbox }),
            Routed::Memory(i) => self.apply_memory(now, i),
            Routed::History(i) => self.history.on_input(now, i, &mut HistoryPorts { close: &mut bus.close, outbox }),
            Routed::Safety(i) => self.safety.on_input(now, i, &mut SafetyPorts { outbox }),
            Routed::Tools(i) => self.tools.on_input(now, i, &mut ToolsPorts { outbox }),
            Routed::TextInput(i) => self.text_input.on_input(now, i, &mut TextInputPorts { close: &mut bus.close, outbox }),
            Routed::Dropped(_) => {}
        }
        if cfg!(debug_assertions)
            && let Some(id) = owner
        {
            self.check_system(id);
        }
    }

    fn apply_memory(&mut self, now: Now, input: MemoryInput) {
        let before = self.memory.applied();
        let query = self.text_input.task_query();
        self.memory.on_input(now, input, &mut MemoryPorts { close: &mut self.bus.close, outbox: &mut self.outbox, tasks: Some(&query) });
        if self.memory.applied() == before {
            return;
        }
        let tasks = match input {
            MemoryInput::Update { msg, at: TextAt::Held(r) } => msg
                .update
                .and_then(|u| u.body.slice(self.texts.get(r), &self.wire_arena))
                .and_then(|body| decode_task_changes(body, &query)),
            MemoryInput::Assembled(a) => a.header.ok().map(|h| h.tasks),
            MemoryInput::Start { .. } | MemoryInput::Chunk(_) | MemoryInput::StoreCommitted(_) | MemoryInput::StoreFailed => None,
        };
        if let Some(tasks) = tasks {
            self.text_input.memory_tasks(now.mono, &tasks);
        }
    }
}
