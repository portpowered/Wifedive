//! Physical takeover (computer-use contract §4, "the person can interrupt"): when the person uses
//! their own keyboard or mouse, the agent's live input stops at once, lets go of what it holds,
//! and stays refused until the person has been still for a moment.
//!
//! The policy is here, beside the [display grant](crate::grant), not in a backend: a backend's
//! activity monitor only reports physical input (never injected input, ours or another
//! program's), and the host asks [`Takeover::check`] before each step. Pure: no OS calls and no
//! clock of its own (the caller passes `now`).

use std::time::{Duration, Instant};

use portos_jsonrpc::{RpcError, error_codes};

use crate::fail;

/// How long the person must be still before the agent may act again.
pub const DEFAULT_QUIET: Duration = Duration::from_millis(1500);

/// The person's hands, as the agent's input sees them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Takeover {
    quiet: Duration,
    last: Option<Instant>,
    interruptions: u64,
}

impl Default for Takeover {
    fn default() -> Self {
        Self::new(DEFAULT_QUIET)
    }
}

/// A step refused because the person is using the computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserActive {
    /// How long until the agent may try again, if the person stays still.
    pub wait: Duration,
}

impl UserActive {
    /// The `data.reason` this refusal carries.
    pub const REASON: &'static str = "USER_ACTIVE";

    /// The typed JSON-RPC error: `CONFLICT`, reason `USER_ACTIVE`.
    #[must_use]
    pub fn to_rpc_error(self) -> RpcError {
        fail(
            error_codes::CONFLICT,
            "USER_ACTIVE",
            format!(
                "the person is using the keyboard or mouse; nothing was sent. Try again once they have been still for {} ms",
                self.wait.as_millis()
            ),
        )
    }
}

impl From<UserActive> for RpcError {
    fn from(r: UserActive) -> Self {
        r.to_rpc_error()
    }
}

impl Takeover {
    /// A takeover that refuses the agent until the person has been still for `quiet`.
    #[must_use]
    pub fn new(quiet: Duration) -> Self {
        Self { quiet, last: None, interruptions: 0 }
    }

    /// The person used the keyboard or mouse at `now`. Returns `true` when this interrupts the
    /// agent (it was free to act until now): the host then lets go of everything the agent holds.
    pub fn physical(&mut self, now: Instant) -> bool {
        let interrupts = self.check(now).is_ok();
        self.last = Some(self.last.map_or(now, |l| l.max(now)));
        if interrupts {
            self.interruptions += 1;
        }
        interrupts
    }

    /// Whether the agent may act at `now`.
    pub fn check(&self, now: Instant) -> Result<(), UserActive> {
        match self.last {
            Some(last) if now.saturating_duration_since(last) < self.quiet => {
                Err(UserActive { wait: self.quiet.saturating_sub(now.saturating_duration_since(last)) })
            }
            _ => Ok(()),
        }
    }

    /// How many times the person has interrupted the agent.
    #[must_use]
    pub fn interruptions(&self) -> u64 {
        self.interruptions
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn physical_input_refuses_the_agent_until_the_person_is_still() {
        let t0 = Instant::now();
        let mut t = Takeover::new(Duration::from_millis(1000));
        assert_eq!(t.check(t0), Ok(()));
        assert!(t.physical(t0), "the first touch interrupts");
        assert!(!t.physical(t0 + Duration::from_millis(400)), "more input while refused is the same interruption");
        assert_eq!(t.check(t0 + Duration::from_millis(1000)), Err(UserActive { wait: Duration::from_millis(400) }));
        assert_eq!(t.check(t0 + Duration::from_millis(1400)), Ok(()));
        assert!(t.physical(t0 + Duration::from_millis(2000)), "a touch after the quiet is a new interruption");
        assert_eq!(t.interruptions(), 2);
    }

    #[test]
    fn the_refusal_is_typed() {
        let e = UserActive { wait: Duration::from_millis(250) }.to_rpc_error();
        assert_eq!(e.code, error_codes::CONFLICT);
        assert_eq!(e.data.as_ref().and_then(|d| d["reason"].as_str()), Some(UserActive::REASON));
        assert!(e.message.contains("250 ms"), "{}", e.message);
    }
}
