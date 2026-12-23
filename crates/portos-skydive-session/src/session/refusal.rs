//! Whether the server refused the saved history a call offered ([`RefusalWatch`]). The live server
//! refuses a continuation it does not accept about 50 to 100 ms after the client's history frames:
//! `session.closed` with `protocol_error` ([`crate::edge::store::fallback`] has the store's side).
//! A host that starts calls (the Wifedive worker's retry, the `skydive` library) waits while a
//! refusal may still come, and once the call has ended asks whether it was one and which fallback
//! is left.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;

use super::SessionStatus;
use crate::edge::store::fallback::Fallback;

/// How long after its history frames went out a call may still be refused: the server's refusal
/// came 50 to 100 ms after them.
const REFUSAL_WAIT: Duration = Duration::from_millis(300);
/// How long an open call that offered history waits for the server to ask for it: it asks at once.
const REQUEST_WAIT: Duration = Duration::from_secs(1);
/// How soon after the call opened a `protocol_error` after the history frames is a refusal of
/// them: live, the server asked for the history within a second and refused it within 100 ms; a
/// fallback drops the saved items, so a protocol error later in a call is not read as one.
const REFUSED_WITHIN: Duration = Duration::from_secs(5);
/// The server's close code for a refused history.
const PROTOCOL_ERROR: &str = "protocol_error";

/// Whether the server refused the saved history a call offered, for a host that starts calls
/// (the Wifedive worker, the `skydive` facade): make one just before the call starts,
/// wait while [`RefusalWatch::pending`], and once the call has ended ask [`RefusalWatch::refused`].
pub struct RefusalWatch {
    /// The fallback this attempt already is; `None` for the first.
    step: Option<Fallback>,
    /// The call keeps a store (a refusal can be fallen back from).
    stored: bool,
    /// The saved items the call offered (`remaining_items`).
    items: u64,
    started: Instant,
    /// When a waiter first saw the history frames out.
    frames_at: OnceLock<Instant>,
}

impl RefusalWatch {
    /// For an attempt about to start: `step` is the fallback it already is (`None` for the first),
    /// `stored` whether it keeps a store, `items` the saved items it offers.
    #[must_use]
    pub fn new(step: Option<Fallback>, stored: bool, items: u64) -> Self {
        RefusalWatch { step, stored, items, started: Instant::now(), frames_at: OnceLock::new() }
    }

    /// The fallback a refusal of this call leads to, if one is left.
    #[must_use]
    pub fn next(&self) -> Option<Fallback> {
        if !self.stored {
            return None;
        }
        match self.step {
            None => (self.items > 0).then_some(Fallback::WithoutItems),
            Some(Fallback::WithoutItems) => Some(Fallback::Fresh),
            Some(Fallback::Fresh) => None,
        }
    }

    /// The fallback, when the server ended the call as it refuses a saved history: `protocol_error`
    /// after the history frames went out, within [`REFUSED_WITHIN`] of the call opening. The live
    /// server sends memory updates, and may send a command, before it asks for the history and
    /// refuses it, so those do not rule a refusal out. Until the call has ended its status lacks
    /// the server's code; `strict` refuses a server close then: pass `true` for the status of an
    /// ended call.
    #[must_use]
    pub fn refused(&self, s: &SessionStatus, strict: bool) -> Option<Fallback> {
        let Some(CloseReason::Server(code)) = s.reason else { return None };
        let protocol = code.map_or(!strict, |c| c.as_str() == PROTOCOL_ERROR);
        let soon = s.timings.session_created.is_some_and(|opened| Instant::now() < self.started + opened + REFUSED_WITHIN);
        (protocol && soon && s.transport.frames_sent > 0).then(|| self.next()).flatten()
    }

    /// Whether a refusal of this call can still come: a fallback is left and the call opened less
    /// than [`REFUSED_WITHIN`] ago (or has not opened yet). Past that, a close is never a refusal.
    #[must_use]
    pub fn may_refuse(&self, s: &SessionStatus) -> bool {
        self.next().is_some() && s.timings.session_created.is_none_or(|opened| Instant::now() < self.started + opened + REFUSED_WITHIN)
    }

    /// The call is open, but the server may still refuse its history: until [`REFUSAL_WAIT`] after
    /// the history frames went out, or [`REQUEST_WAIT`] after the call opened if they never did.
    #[must_use]
    pub fn pending(&self, s: &SessionStatus) -> bool {
        let t = &s.transport;
        // Memory updates and commands come before the server asks for the history, so they end
        // no wait.
        if s.phase != Phase::Open || self.next().is_none() {
            return false;
        }
        let now = Instant::now();
        if t.frames_sent > 0 {
            return now < *self.frames_at.get_or_init(|| now) + REFUSAL_WAIT;
        }
        let opened = s.timings.session_created.map_or(now, |d| self.started + d);
        now < opened + REQUEST_WAIT
    }
}
