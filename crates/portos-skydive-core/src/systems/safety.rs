//! Safety (C13): times the server's safety checks and reports the client's wait as a guardian
//! record (spec 5.9).

use crate::check::Violation;
use crate::effects::{Effect, Outbox};
use crate::ids::IdStr;
use crate::input::views::Views;
use crate::telemetry;
use crate::time::{MonoTime, Now};
use crate::wire::types::Out;

/// What Safety owns in phase A.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafetyInput {
    Started { check_id: IdStr },
    Finished { check_id: IdStr, outcome: Option<IdStr> },
}

/// The senders Safety may use.
pub struct SafetyPorts<'a> {
    pub outbox: &'a mut Outbox,
}

/// Safety receives nothing from other systems.
#[derive(Debug, Default)]
pub struct SafetyInbox;

/// What Safety counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SafetyCounters {
    pub reported: u32,
    /// A `started` for a new check while another was open: the open one was replaced.
    pub replaced: u32,
    /// A `finished` that matches no open check: nothing is sent.
    pub unmatched: u32,
}

pub struct Safety {
    /// The open check and when its `started` arrived.
    slot: Option<(IdStr, MonoTime)>,
    counters: SafetyCounters,
}

const _: () = assert!(core::mem::size_of::<Safety>() <= 128);

impl Safety {
    #[must_use]
    pub const fn new() -> Self {
        Self { slot: None, counters: SafetyCounters { reported: 0, replaced: 0, unmatched: 0 } }
    }

    pub fn on_input(&mut self, now: Now, input: SafetyInput, ports: &mut SafetyPorts<'_>) {
        match input {
            // A duplicate `started` does not restart the wait.
            SafetyInput::Started { check_id } if self.slot.is_some_and(|(id, _)| id == check_id) => {}
            SafetyInput::Started { check_id } => {
                if self.slot.replace((check_id, now.mono)).is_some() {
                    self.counters.replaced = self.counters.replaced.saturating_add(1);
                }
            }
            SafetyInput::Finished { check_id, .. } => match self.slot {
                Some((id, started)) if id == check_id => {
                    self.slot = None;
                    let record = telemetry::guardian(now.ntp, check_id, started, now.mono);
                    // A full outbox is recorded by the outbox itself and reported by the schedule.
                    let _ = ports.outbox.push(Effect::Wire(Out::Telemetry(record)));
                    self.counters.reported = self.counters.reported.saturating_add(1);
                }
                Some(_) | None => self.counters.unmatched = self.counters.unmatched.saturating_add(1),
            },
        }
    }

    pub const fn update(&mut self, _now: Now, _views: &Views<'_>, _inbox: SafetyInbox, _ports: &mut SafetyPorts<'_>) {}

    #[must_use]
    pub const fn counters(&self) -> SafetyCounters {
        self.counters
    }

    /// A check waits as long as the server takes.
    #[must_use]
    pub const fn deadline(&self) -> Option<MonoTime> {
        None
    }

    /// # Errors
    /// Never: one slot cannot disagree with itself.
    pub const fn check(&self) -> Result<(), Violation> {
        Ok(())
    }
}

impl Default for Safety {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::time::NtpMs;
    use crate::wire::types::TelemetryRecord;

    fn id(s: &str) -> IdStr {
        IdStr::new(s).unwrap()
    }
    fn at(ms: u64) -> Now {
        Now { mono: MonoTime::from_ms(ms), ntp: NtpMs(5_000 + ms) }
    }
    fn put(s: &mut Safety, out: &mut Outbox, now: Now, input: SafetyInput) {
        s.on_input(now, input, &mut SafetyPorts { outbox: out });
        assert_eq!(s.check(), Ok(()));
    }

    #[test]
    fn finished_reports_the_wait_since_the_first_started() {
        let (mut s, mut out) = (Safety::new(), Outbox::new());
        put(&mut s, &mut out, at(100), SafetyInput::Started { check_id: id("chk") });
        put(&mut s, &mut out, at(200), SafetyInput::Started { check_id: id("chk") });
        put(&mut s, &mut out, at(350), SafetyInput::Finished { check_id: id("chk"), outcome: None });
        let want = TelemetryRecord::Guardian { observed_at: NtpMs(5_350), check_id: id("chk"), client_wait_ms: 250 };
        assert_eq!(out.pop(), Some(Effect::Wire(Out::Telemetry(want))));
        assert_eq!(s.counters().reported, 1);
    }

    #[test]
    fn an_unmatched_finished_sends_nothing() {
        let (mut s, mut out) = (Safety::new(), Outbox::new());
        put(&mut s, &mut out, at(0), SafetyInput::Finished { check_id: id("chk"), outcome: None });
        put(&mut s, &mut out, at(10), SafetyInput::Started { check_id: id("a") });
        put(&mut s, &mut out, at(20), SafetyInput::Finished { check_id: id("b"), outcome: None });
        assert_eq!(out.len(), 0);
        assert_eq!(s.counters().unmatched, 2);
        put(&mut s, &mut out, at(30), SafetyInput::Started { check_id: id("c") });
        assert_eq!(s.counters().replaced, 1);
        put(&mut s, &mut out, at(40), SafetyInput::Finished { check_id: id("a"), outcome: None });
        assert_eq!(out.len(), 0, "the replaced check is gone");
    }
}
