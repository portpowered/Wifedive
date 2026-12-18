//! `SkydiveSession.tla`: the handshake, text input and its receipts, batch sequence numbers.
//!
//! - `PendingSubsetSent`, `PendingConsistent`, `MatchedSubsetSent`: the core's receipt counters
//!   equal a mirror of its pending submissions (the event ids of the `input.text.append` messages
//!   it sent, at most four, the oldest forgotten), updated by the receipts the walk delivers.
//! - `BadDelivery` and `BadBatch` close the session `protocol_error` (the model's `input_receipt`
//!   and `protocol_error` reasons; the core has one reason for both).
//! - `NoCommandsAfterClose`: no result for a command of a refused batch, and (with [`super::common`])
//!   no `Execute` after `session.close`.
//! - A mismatched `session.created` closes `protocol_error` without startup telemetry; a duplicate
//!   is ignored.

use std::collections::VecDeque;

use portos_skydive_core::input::InputKind;
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::sim::Sent;
use portos_skydive_core::wire::types::{Out, TextSource};

use super::msg::{self, Cmd};
use super::{Act, Model, Stats, Tick, Walk};

#[derive(Debug, Default)]
pub struct Session {
    /// The core's pending submissions, mirrored, while `synced`: a receipt racing a close makes the
    /// mirror unknowable.
    pending: VecDeque<String>,
    synced: bool,
    want: Receipts,
}

/// The receipt counters the mirror expects.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Receipts {
    accepted: u32,
    mismatched: u32,
    other: u32,
    unexpected: u32,
    forgotten: u32,
}

impl Session {
    pub fn new() -> Self {
        Self { synced: true, ..Self::default() }
    }

    fn handshake(w: &mut Walk, at: u64) -> Act {
        match w.rng.pick(&[8, 1, 1]) {
            0 => {
                w.open(at);
                return Act::Open;
            }
            1 => w.input(at, InputKind::DcOpen),
            _ => {
                w.input(at, InputKind::DcOpen);
                w.text(at, msg::CREATED_OTHER);
                return Act::CreatedOther;
            }
        }
        Act::DcOpenOnly
    }

    fn receipt(&self, w: &mut Walk, at: u64) -> Act {
        let n = w.fresh();
        let len = u64::try_from(self.pending.len()).unwrap_or(0).max(1);
        let pick = usize::try_from(w.rng.below(len)).unwrap_or(0);
        let known = self.pending.get(pick).cloned();
        let (client, sub) = match (known, w.rng.pick(&[6, 2, 1, 1])) {
            (Some(id), 0) => (id.clone(), Some(id)),
            (Some(id), 1) => (id, None),
            (Some(id), 2) => (id, Some(format!("other{n}"))),
            _ => (format!("nobody{n}"), w.rng.chance(50).then(|| format!("nobody{n}"))),
        };
        w.text(at, &msg::receipt(&client, sub.as_deref(), "inference_transport"));
        Act::Receipt { client, sub }
    }

    /// The next batch, captured `ago` ms before `at`.
    pub fn valid_batch(w: &mut Walk, at: u64, cmds: Vec<(String, Cmd)>, ago: u64) -> Act {
        let seq = w.next_batch;
        w.next_batch += 1;
        let capture = msg::capture(at, ago);
        w.text(at, &msg::batch(seq, &cmds, capture));
        Act::Batch { seq, cmds, capture }
    }

    fn bad_batch(w: &mut Walk, at: u64) -> Act {
        let next = w.next_batch;
        let seq = if next > 1 && w.rng.chance(50) { next - 1 } else { next + w.rng.range(1, 3) };
        let id = format!("x{}", w.fresh());
        w.text(at, &msg::batch(seq, &[(id.clone(), Cmd::Press)], msg::capture(at, 20)));
        Act::BadBatch { seq, id }
    }

    /// The mirror after the tick: receipts first (phase A), then the texts the tick sent (phase C).
    fn mirror(&mut self, k: &Tick<'_>) {
        let racing = k.did(|a| matches!(a, Act::ServerClosed | Act::TransportLost));
        for a in k.acts {
            let Act::Receipt { client, sub } = a else { continue };
            if k.before == Phase::Closed {
                continue; // dropped
            }
            if racing {
                self.synced = false;
            }
            let at = self.pending.iter().position(|p| p == client);
            let same = sub.as_ref().is_none_or(|s| s == client);
            match (at, same, sub.is_some()) {
                (Some(i), true, _) => {
                    self.pending.remove(i);
                    self.want.accepted += 1;
                }
                (Some(_), false, _) => self.want.mismatched += 1,
                (None, _, false) => self.want.other += 1,
                (None, _, true) => self.want.unexpected += 1,
            }
        }
        for (_, s) in k.new {
            if let Sent::Wire { event_id, out: Out::InputText { .. }, .. } = s {
                if self.pending.len() == 4 {
                    self.pending.pop_front();
                    self.want.forgotten += 1;
                }
                self.pending.push_back(event_id.as_str().to_owned());
            }
        }
    }

    fn check_receipts(&self, k: &Tick<'_>) -> Result<(), String> {
        let c = k.sim.schedule().text_input();
        let got = Receipts {
            accepted: c.accepted,
            mismatched: c.mismatched,
            other: c.other_receipts,
            unexpected: c.unexpected,
            forgotten: c.forgotten,
        };
        if got != self.want {
            return Err(format!("PendingConsistent: receipts {got:?}, the model's pending set gives {:?}", self.want));
        }
        if c.accepted > c.sent {
            return Err(format!("MatchedSubsetSent: {} accepted of {} sent", c.accepted, c.sent));
        }
        Ok(())
    }

    /// A refused batch or receipt closes `protocol_error`; its commands never run.
    fn check_refusals(k: &Tick<'_>, stats: &mut Stats) -> Result<(), String> {
        let refused = k.did(|a| matches!(a, Act::BadBatch { .. } | Act::BadDelivery | Act::CreatedOther));
        let clean = k.reason_before.is_none() && k.acts.len() == 1;
        let opening = !matches!(k.before, Phase::Closing | Phase::Closed);
        if refused && clean && opening {
            let reason = k.sim.schedule().close_reason();
            if reason != Some(CloseReason::ProtocolError) {
                return Err(format!("BadBatch/BadDelivery: close reason {reason:?}, want ProtocolError"));
            }
            stats.bump("protocol_error closes");
        }
        for (_, s) in k.new {
            if let Sent::Wire { out: Out::CommandResult(r), .. } = s
                && r.command_id.as_str().starts_with('x')
            {
                return Err(format!("BatchSeqMonotonic: a result for {:?} of a refused batch", r.command_id));
            }
            if matches!(s, Sent::Wire { out: Out::Telemetry(_), .. }) && k.acts == [Act::CreatedOther] && k.before != Phase::Open {
                return Err("a mismatched session.created sent startup telemetry".into());
            }
        }
        Ok(())
    }
}

impl Model for Session {
    fn act(&mut self, w: &mut Walk, at: u64) -> Act {
        match w.phase() {
            Phase::Connecting | Phase::AwaitingCreated => return Self::handshake(w, at),
            Phase::Open | Phase::Closing | Phase::Closed => {}
        }
        match w.rng.pick(&[40, 40, 1, 50, 2, 8, 10]) {
            0 => {
                let n = w.fresh();
                w.sim.push_user_text(super::ms(at), &format!("note {n}"), TextSource::Typed);
                Act::UserText(n)
            }
            1 => self.receipt(w, at),
            2 => {
                w.text(at, &msg::receipt("evt:x", None, "server_push"));
                Act::BadDelivery
            }
            3 => {
                let n = w.rng.range(1, 3);
                let cmds = (0..n)
                    .map(|_| (format!("c{}", w.fresh()), if w.rng.chance(60) { Cmd::Press } else { Cmd::Sleep(w.rng.below(300)) }))
                    .collect();
                Self::valid_batch(w, at, cmds, 20)
            }
            4 if w.rng.chance(40) => Self::bad_batch(w, at),
            5 => {
                w.text(at, msg::CREATED);
                Act::CreatedAgain
            }
            _ => {
                let n = w.fresh();
                w.sim.push_user_text(super::ms(at), &format!("spoken {n}"), TextSource::SpokenSummary);
                Act::UserText(n)
            }
        }
    }

    fn check(&mut self, k: &Tick<'_>, stats: &mut Stats) -> Result<(), String> {
        self.mirror(k);
        if self.synced {
            self.check_receipts(k)?;
        }
        Self::check_refusals(k, stats)?;
        // Another close in the same tick (a store failure, say) is not the duplicate's.
        let refused = k.after() != Phase::Open && k.sim.schedule().close_reason() == Some(CloseReason::ProtocolError);
        if k.did(|a| *a == Act::CreatedAgain) && k.before == Phase::Open && k.acts.len() == 1 && refused {
            return Err(format!("a duplicate session.created changed the phase to {:?}", k.after()));
        }
        Ok(())
    }
}
