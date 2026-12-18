//! The invariants every walk checks: the session model's close rules (`NoSendAfterClose`,
//! `NoDuplicateCloseSends`, `ClientCloseReasonPreserved`, `ServerClosedImpliesClosed`,
//! `LocalCloseInv`, `StartupAtMostOnce`), the core's own `check()` (the models' `TypeOK`), and one
//! result per command followed by its telemetry exactly on success (I3, the inspect model's
//! `TelemetryOnlyOnSuccess`).
//!
//! The close is per input (spec 2.3, 3.2; core Task 12): a `computer.commands` phase A routes after
//! a stop or close (or in a tick that began `Closing`) is dropped, so none of its commands is ever
//! executed, inspected or answered; and nothing runs in the tick a close input ends an open session,
//! because Commands reads this tick's phase.

use std::collections::BTreeSet;

use portos_skydive_core::effects::Effect;
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::sim::Sent;
use portos_skydive_core::wire::types::{Out, ResultStatus, TelemetryRecord};

use super::{Act, Model, Stats, Tick, Walk, closing, effect_of};

#[derive(Debug, Default)]
pub struct Common {
    close_sent: bool,
    wires: u64,
    startups: u32,
    results: BTreeSet<String>,
    /// The last wire message was this command's result; whether it succeeded.
    owed: Option<(String, bool)>,
    reason: Option<CloseReason>,
    /// Commands of batches routed after the close: never run, inspected or answered.
    dead: BTreeSet<String>,
}

/// Effects that clean up after the session and pass the close rule (spec 8, I9); `ChunkDrop` frees
/// the job's chunk buffers (wire Task 1).
const fn cleanup(e: &Effect) -> bool {
    matches!(e, Effect::UiState(_) | Effect::ReleaseAll | Effect::HideReview | Effect::ChunkDrop { .. })
}

impl Common {
    fn item(&mut self, k: &Tick<'_>, s: &Sent) -> Result<(), String> {
        let e = effect_of(s);
        let clean = e.is_some_and(cleanup);
        if self.close_sent && !clean {
            return Err(format!("NoSendAfterClose (I1): {s:?} after session.close"));
        }
        if k.before == Phase::Closed && !clean {
            return Err(format!("NoSendAfterClose (I1): {s:?} in a tick that started Closed"));
        }
        let Sent::Wire { out, .. } = s else { return Ok(()) };
        self.wires += 1;
        if let Some((id, ok)) = self.owed.take() {
            let telemetry = matches!(out, Out::Telemetry(TelemetryRecord::Command { command_id, .. }) if command_id.as_str() == id);
            if telemetry != ok {
                return Err(format!("I3/TelemetryOnlyOnSuccess: result for {id} (succeeded: {ok}) followed by {out:?}"));
            }
            if telemetry {
                return Ok(());
            }
        }
        self.wire(out)
    }

    fn wire(&mut self, out: &Out) -> Result<(), String> {
        match out {
            Out::SessionClose => {
                if self.close_sent {
                    return Err("NoDuplicateCloseSends: a second session.close".into());
                }
                self.close_sent = true;
            }
            Out::Telemetry(TelemetryRecord::Startup { .. }) => {
                self.startups += 1;
                if self.startups > 1 || self.wires > 1 {
                    return Err(format!("StartupAtMostOnce/O1: startup telemetry #{} as wire message #{}", self.startups, self.wires));
                }
            }
            Out::Telemetry(TelemetryRecord::Command { command_id, .. }) => {
                return Err(format!("I3: telemetry for {command_id:?} not right after its succeeded result"));
            }
            Out::CommandResult(r) | Out::ReviewResult { result: r, .. } => {
                let id = r.command_id.as_str().to_owned();
                if self.dead.contains(&id) {
                    return Err(format!("close per input: a result for {id}, routed after the close"));
                }
                if !self.results.insert(id.clone()) {
                    return Err(format!("I3: a second result for {id}"));
                }
                self.owed = Some((id, r.status == ResultStatus::Succeeded));
            }
            _ => {}
        }
        Ok(())
    }

    /// The lifecycle invariants after the tick.
    fn close_rules(&mut self, k: &Tick<'_>) -> Result<(), String> {
        let (after, reason) = (k.after(), k.sim.schedule().close_reason());
        if let Some(r) = self.reason
            && reason != Some(r)
        {
            return Err(format!("ClientCloseReasonPreserved: close reason {r:?} became {reason:?}"));
        }
        self.reason = reason;
        let lost = k.did(|a| matches!(a, Act::ServerClosed | Act::TransportLost));
        if lost && matches!(k.before, Phase::Open | Phase::Closing | Phase::AwaitingCreated) && after != Phase::Closed {
            return Err(format!("ServerClosedImpliesClosed: {after:?} after session.closed or transport loss"));
        }
        let local = k.did(|a| matches!(a, Act::UserStop | Act::Hangup | Act::UnknownType | Act::BadDelivery | Act::BadBatch { .. }));
        // The close waits (up to a second) for the commit of an update applied before it, so that
        // update is acknowledged first (`AckRevTracksState`); `tests/memory.rs` pins the bound.
        let waiting = !self.close_sent && k.sim.schedule().acks_pending();
        if local && k.before == Phase::Open && !lost && !(waiting || self.close_sent && after == Phase::Closing && reason.is_some()) {
            return Err(format!("LocalCloseInv: after a local close in Open: {after:?}, {reason:?}, close sent {}", self.close_sent));
        }
        Ok(())
    }

    /// The close per input: a batch routed after the close is dropped, and in the tick a close
    /// input ends an open session nothing is executed or inspected at all.
    fn close_per_input(&mut self, k: &Tick<'_>, stats: &mut Stats) -> Result<(), String> {
        for a in k.after_close() {
            if let Act::Batch { cmds, .. } = a {
                stats.bump(if k.closed_in_a() { "batches routed after the close, in its tick" } else { "batches routed after the close" });
                self.dead.extend(cmds.iter().map(|(id, _)| id.clone()));
            }
        }
        for (_, s) in k.new {
            let Some(Effect::Execute { id, .. } | Effect::InspectCapture { id, .. }) = effect_of(s) else { continue };
            if self.dead.contains(id.as_str()) {
                return Err(format!("close per input: {s:?} for a command routed after the close"));
            }
            if k.closed_in_a() {
                return Err(format!("close per input: {s:?} in the tick a close input ended the session"));
            }
        }
        if k.closed_in_a() {
            stats.bump("closes in phase A from Open");
            if k.did(|a| matches!(a, Act::StoreFailed)) {
                stats.bump("closes in phase A from Open, by a store failure");
            }
        }
        Ok(())
    }
}

impl Model for Common {
    fn weight(&self) -> u32 {
        0
    }

    fn act(&mut self, _w: &mut Walk, _at: u64) -> Act {
        Act::UserStop
    }

    fn check(&mut self, k: &Tick<'_>, stats: &mut Stats) -> Result<(), String> {
        k.sim.schedule().check().map_err(|v| format!("TypeOK (core check): {v:?}"))?;
        self.close_per_input(k, stats)?;
        for (_, s) in k.new {
            self.item(k, s)?;
        }
        if let Some((id, true)) = self.owed.take() {
            return Err(format!("I3: succeeded result for {id} without its telemetry"));
        }
        if closing(k.after()) && !closing(k.before) {
            stats.bump("walks closed");
        }
        self.close_rules(k)
    }
}
