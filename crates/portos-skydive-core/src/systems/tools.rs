//! Tools (C14): Skydive declares no tools, so every `tool.call` fails (spec 5.9).

use crate::bounded::ArenaRef;
use crate::check::Violation;
use crate::effects::{Effect, Outbox};
use crate::ids::IdStr;
use crate::input::views::Views;
use crate::time::{MonoTime, Now};
use crate::wire::types::{Out, ToolStatus};

/// The output of every tool result (the reference's text).
pub const UNDECLARED: &str = "Tool not declared by Skydive.";

/// What Tools owns in phase A: a `tool.call`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolCall {
    pub call_id: IdStr,
    pub name: Option<ArenaRef>,
}

/// The senders Tools may use.
pub struct ToolsPorts<'a> {
    pub outbox: &'a mut Outbox,
}

/// Tools receives nothing from other systems.
#[derive(Debug, Default)]
pub struct ToolsInbox;

pub struct Tools {
    /// Calls answered.
    answered: u32,
    /// Calls not answered: the outbox arena or queue was full.
    unanswered: u32,
}

const _: () = assert!(core::mem::size_of::<Tools>() <= 8);

impl Tools {
    #[must_use]
    pub const fn new() -> Self {
        Self { answered: 0, unanswered: 0 }
    }

    /// Answers the call `failed` with [`UNDECLARED`].
    pub fn on_input(&mut self, _now: Now, input: ToolCall, ports: &mut ToolsPorts<'_>) {
        let sent = ports.outbox.alloc_str(UNDECLARED).is_ok_and(|output| {
            ports.outbox.push(Effect::Wire(Out::ToolResult { call_id: input.call_id, status: ToolStatus::Failed, output })).is_ok()
        });
        if sent {
            self.answered = self.answered.saturating_add(1);
        } else {
            self.unanswered = self.unanswered.saturating_add(1);
        }
    }

    pub const fn update(&mut self, _now: Now, _views: &Views<'_>, _inbox: ToolsInbox, _ports: &mut ToolsPorts<'_>) {}

    /// Calls answered and calls dropped for lack of room.
    #[must_use]
    pub const fn counts(&self) -> (u32, u32) {
        (self.answered, self.unanswered)
    }

    #[must_use]
    pub const fn deadline(&self) -> Option<MonoTime> {
        None
    }

    /// # Errors
    /// Never: Tools keeps no state that can break.
    pub const fn check(&self) -> Result<(), Violation> {
        Ok(())
    }
}

impl Default for Tools {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::NtpMs;

    #[test]
    fn every_call_fails_as_undeclared() {
        let mut t = Tools::new();
        let mut out = Outbox::new();
        let call_id = IdStr::new("call_1").unwrap();
        let name = out.alloc_str("anything").ok();
        t.on_input(Now { mono: MonoTime(0), ntp: NtpMs(0) }, ToolCall { call_id, name }, &mut ToolsPorts { outbox: &mut out });
        let Some(Effect::Wire(Out::ToolResult { call_id: c, status, output })) = out.pop() else { panic!("no tool result") };
        assert_eq!((c, status, out.arena().get(output)), (call_id, ToolStatus::Failed, UNDECLARED.as_bytes()));
        assert_eq!(t.counts(), (1, 0));
        assert_eq!(t.check(), Ok(()));
    }
}
