//! Phase B: every system's `update` in `ORDER`, then the UI state.

use super::{ORDER, Schedule, SystemId};
use crate::check::Violation;
use crate::effects::{Effect, UiState};
use crate::input::views::{Phase, Views};
use crate::systems::batches::{BatchesInbox, BatchesPorts};
use crate::systems::commands::{CommandsInbox, CommandsPorts};
use crate::systems::context::{ContextInbox, ContextPorts};
use crate::systems::guard::{GuardInbox, GuardPorts};
use crate::systems::history::{HistoryInbox, HistoryPorts};
use crate::systems::inspect::{InspectInbox, InspectPorts};
use crate::systems::lifecycle::{LifecycleInbox, LifecyclePorts};
use crate::systems::memory::{MemoryInbox, MemoryPorts};
use crate::systems::review::{ReviewInbox, ReviewPorts};
use crate::systems::safety::{SafetyInbox, SafetyPorts};
use crate::systems::text_input::{TextInputInbox, TextInputPorts};
use crate::systems::tools::{ToolsInbox, ToolsPorts};
use crate::time::{MonoTime, Now};

impl Schedule {
    pub(super) fn phase_b(&mut self, now: Now, decode: &mut impl FnMut(crate::latency::Decode) -> MonoTime) {
        while self.ran.pop().is_some() {}
        for id in ORDER {
            if cfg!(debug_assertions) {
                let _ = self.ran.push(id);
            }
            self.update(id, now, decode);
            if cfg!(debug_assertions) {
                self.check_system(id);
            }
        }
        #[cfg(any(test, feature = "sim"))]
        if let Some(e) = self.after_lifecycle.take() {
            let _ = self.outbox.push(e);
        }
        if cfg!(debug_assertions)
            && let Err(v) = self.lanes_empty()
        {
            self.record(v);
        }
    }

    pub(super) fn update(&mut self, id: SystemId, now: Now, observe: &mut impl FnMut(crate::latency::Decode) -> MonoTime) {
        let views = views!(self);
        let outbox = &mut self.outbox;
        let bus = &mut self.bus;
        match id {
            SystemId::Context => self.context.update(now, ContextInbox, &mut ContextPorts),
            SystemId::Guard => {
                self.guard.update(now, &views, GuardInbox, &mut GuardPorts { interrupts: &mut bus.interrupts, outbox });
                self.published.guard = self.guard.view();
            }
            SystemId::Batches => {
                let mut ports = BatchesPorts { batches: &mut bus.batches, close: &mut bus.close, outbox, wire: self.wire_arena.read() };
                self.batches.update(now, &views, BatchesInbox, &mut ports);
            }
            SystemId::Commands => {
                let inbox = CommandsInbox {
                    interrupts: &mut bus.interrupts,
                    batches: &mut bus.batches,
                    completed: &mut self.next_tick.delivered,
                    wire: self.wire_arena.read(),
                };
                let mut ports = CommandsPorts {
                    arm_inspect: &mut bus.arm_inspect,
                    arm_review: &mut bus.arm_review,
                    cancel_review: &mut bus.cancel_review,
                    close: &mut bus.close,
                    outbox,
                };
                self.commands.update(now, &views, inbox, &mut ports, observe);
                self.published.commands = self.commands.view();
            }
            SystemId::Inspect => {
                let mut ports = InspectPorts { completed: &mut self.next_tick.staged, outbox };
                self.inspect.update(now, &views, InspectInbox { arm: &mut bus.arm_inspect }, &mut ports, |elapsed_ns| {
                    observe(crate::latency::Decode::InspectSettled { elapsed_ns });
                });
            }
            SystemId::Review => {
                let mut ports = ReviewPorts { completed: &mut self.next_tick.staged, outbox };
                self.review.update(now, &views, ReviewInbox { arm: &mut bus.arm_review, cancel: &mut bus.cancel_review }, &mut ports);
            }
            SystemId::Memory => {
                self.memory.update(now, &views, MemoryInbox, &mut MemoryPorts { close: &mut bus.close, outbox, tasks: None });
            }
            SystemId::History => self.history.update(now, &views, HistoryInbox, &mut HistoryPorts { close: &mut bus.close, outbox }),
            SystemId::Safety => self.safety.update(now, &views, SafetyInbox, &mut SafetyPorts { outbox }),
            SystemId::Tools => self.tools.update(now, &views, ToolsInbox, &mut ToolsPorts { outbox }),
            SystemId::TextInput => {
                self.text_input.update(now, &views, TextInputInbox, &mut TextInputPorts { close: &mut bus.close, outbox });
            }
            SystemId::Lifecycle => {
                self.lifecycle.update(
                    now,
                    &views,
                    LifecycleInbox { close: &mut bus.close, acks_pending: self.memory.acks_pending() },
                    &mut LifecyclePorts { outbox },
                );
                self.published.phase = self.lifecycle.view();
            }
        }
    }

    /// Every forward lane, and the next-tick lane's delivered side, is empty after phase B.
    pub(super) fn lanes_empty(&self) -> Result<(), Violation> {
        self.bus.check_empty()?;
        if self.next_tick.delivered.is_empty() { Ok(()) } else { Err(Violation::new("schedule", "completed-delivered-not-drained")) }
    }

    /// `UiState` whenever what the droid shows changes (spec 4.3).
    pub(super) fn publish_ui(&mut self) {
        let ui = UiState {
            phase: self.lifecycle.phase(),
            reason: self.lifecycle.close_reason(),
            paused: self.published.guard.any(),
            busy: self.published.commands.busy,
            thinking: self.lifecycle.phase() == Phase::Open && self.text_input.thinking(),
        };
        if self.last_ui != Some(ui) && self.outbox.push(Effect::UiState(ui)).is_ok() {
            self.last_ui = Some(ui);
        }
    }
}
