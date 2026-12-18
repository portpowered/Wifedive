//! `SkydiveInspect.tla`: one inspect pending at a time, resolved once, by a fresh start or a timeout.
//!
//! - `SuccessOnlyAfterCaptureArmed`, `StaleStartedDoesNotResolvePending`: `succeeded` only for an
//!   inspect whose IDR was asked for, after a `computer.inspect.started` fresh relative
//!   to the command and at least 30 + 350 ms after it was armed.
//! - `PendingClearedOnResult`, `StatusQueueConsistent`: the non-skipped inspects' pending intervals
//!   (armed to result) never overlap; `skipped/inspection_pending` only while another is pending.
//! - `AllPendingResolvedByMaxTime`: while open, every armed inspect has its result by its batch's
//!   arrival + 3 s (or its arming, if later) plus three ticks; `failed/inspection_timeout` not before.
//! - Not in the model: an inspect whose batch arrives behind a full command queue (128 owed) may
//!   end `failed/execution_failed` unarmed (Commands' queue-full refusal); nothing else may.
//! - `NoDuplicateResultPerInspection`, `TelemetryOnlyOnSuccess`, `NoResultSentAfterClose`: in
//!   [`super::common`].

use std::collections::BTreeMap;

use portos_skydive_core::effects::Effect;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::sim::Sent;
use portos_skydive_core::systems::commands::SLOTS;
use portos_skydive_core::wire::types::{Out, ResultCode, ResultStatus};

use super::msg::{self, Cmd};
use super::session::Session;
use super::{Act, Model, Stats, TICK, Tick, Walk, effect_of};

/// The reference's window around the command's capture time: 50 ms before, 60 s after.
const BEFORE: u64 = 50;
const AFTER: u64 = 60_000;
/// The fake capture's IDR (30 ms) and the settle time (350 ms).
const SETTLED: u64 = 380;
const TIMEOUT: u64 = 3_000;

#[derive(Debug, Clone, Copy, Default)]
struct Insp {
    /// When its batch arrived.
    ready: u64,
    /// The walk owed at least a full queue of results when its batch arrived (commands `SLOTS`),
    /// so Commands may refuse it with `failed/execution_failed` (queue full).
    may_refuse: bool,
    /// The tick its IDR was asked for, and the command timestamp.
    armed: Option<(u64, u64)>,
    result: Option<(u64, ResultStatus, Option<ResultCode>)>,
}

impl Insp {
    fn skipped(&self) -> bool {
        matches!(self.result, Some((_, ResultStatus::Skipped, _)))
    }
}

#[derive(Debug, Default)]
pub struct Inspect {
    cmds: BTreeMap<String, Insp>,
    /// Inspect starts the walk sent: when, and their capture time.
    starts: Vec<(u64, Option<u64>)>,
}

impl Inspect {
    /// Marks the inspects of this tick's batches that arrived behind a full command queue. `owed_before`
    /// counts the results still owed when the tick began; answers in the tick only make room.
    fn mark_refusable(&mut self, k: &Tick<'_>) {
        let mut depth = k.owed_before;
        for a in k.acts {
            let Act::Batch { cmds, .. } = a else { continue };
            for (id, _) in cmds {
                if let Some(x) = self.cmds.get_mut(id) {
                    x.may_refuse = depth >= SLOTS;
                }
                depth += 1;
            }
        }
    }

    /// The capture time of the newest armed inspect without a result.
    fn pending_t(&self) -> Option<u64> {
        self.cmds.values().filter(|i| i.result.is_none()).filter_map(|i| i.armed).max_by_key(|a| a.0).map(|a| a.1)
    }

    fn ready(&mut self, w: &mut Walk, at: u64) -> Act {
        let mut cmds = Vec::new();
        if w.rng.chance(25) {
            cmds.push((format!("c{}", w.fresh()), Cmd::Sleep(w.rng.below(3_500))));
        }
        for _ in 0..if w.rng.chance(25) { 2 } else { 1 } {
            let id = format!("i{}", w.fresh());
            self.cmds.insert(id.clone(), Insp { ready: at, ..Insp::default() });
            cmds.push((id, Cmd::Inspect));
        }
        let ago = if w.rng.chance(90) { 20 } else { 3_000 };
        Session::valid_batch(w, at, cmds, ago)
    }

    fn started(&mut self, w: &mut Walk, at: u64) -> Act {
        let t = self.pending_t().unwrap_or_else(|| msg::capture(at, 20));
        let capture = match w.rng.pick(&[6, 1, 1, 1]) {
            0 => Some(t),
            1 => Some(t.saturating_sub(BEFORE + w.rng.range(1, 400))),
            2 => Some(t + AFTER + w.rng.range(1, 400)),
            _ => None,
        };
        if let Some(c) = capture
            && w.rng.chance(20)
        {
            let n = w.fresh();
            w.text(at, &msg::frame(n, c));
            return Act::Frame(c);
        }
        w.text(at, &msg::started(capture));
        Act::Started(capture)
    }

    fn on_result(&mut self, id: &str, k: &Tick<'_>, status: ResultStatus, code: Option<ResultCode>) -> Result<(), String> {
        let Some(me) = self.cmds.get(id).copied() else { return Ok(()) };
        let armed = me.armed;
        match (status, code, armed) {
            (ResultStatus::Succeeded, None, Some((a, t))) => {
                let started = self.starts.iter().any(|(s, c)| {
                    *s >= a + 30 && *s <= k.t && c.is_some_and(|stamp| stamp.saturating_add(BEFORE) >= t && stamp <= t + AFTER)
                });
                if !started || k.t < a + SETTLED {
                    return Err(format!(
                        "SuccessOnlyAfterCaptureArmed: {id} armed at {a} (t {t}) succeeded at {} (fresh start: {started})",
                        k.t
                    ));
                }
            }
            (ResultStatus::Failed, Some(ResultCode::InspectionTimeout), Some(_)) if k.t >= me.ready + TIMEOUT => {}
            // Skipped by Inspect, or by Commands when more inspects start in one tick than the arm
            // lane holds (`ARM_INSPECT_CAP`): either way while another is pending.
            (ResultStatus::Skipped, Some(ResultCode::InspectionPending), _) => {
                let a = armed.map_or(k.t, |(a, _)| a);
                let other = self.cmds.iter().any(|(o, x)| {
                    o != id && !x.skipped() && x.armed.is_some_and(|(ax, _)| ax <= a) && x.result.is_none_or(|(r, _, _)| r >= a)
                });
                if !other {
                    return Err(format!("PendingClearedOnResult: {id} skipped inspection_pending at {} with none pending", k.t));
                }
            }
            (ResultStatus::Skipped, Some(ResultCode::StaleContext), None) => {}
            (ResultStatus::Failed, Some(ResultCode::ExecutionFailed), None) if me.may_refuse => {}
            _ => return Err(format!("inspect {id}: {status:?}/{code:?} at {} (armed {armed:?}, ready {})", k.t, me.ready)),
        }
        self.cmds.insert(id.to_owned(), Insp { result: Some((k.t, status, code)), ..me });
        if status == ResultStatus::Skipped { Ok(()) } else { self.no_overlap(id) }
    }

    /// Two inspects never pend at once.
    fn no_overlap(&self, id: &str) -> Result<(), String> {
        let span = |x: &Insp| (!x.skipped()).then_some((x.armed?.0, x.result?.0));
        let Some((a, r)) = self.cmds.get(id).and_then(span) else { return Ok(()) };
        for (o, x) in &self.cmds {
            if let Some((ax, rx)) = span(x)
                && o != id
                && ax < r
                && a < rx
            {
                return Err(format!("at most one pending: {id} [{a}, {r}) and {o} [{ax}, {rx})"));
            }
        }
        Ok(())
    }

    fn check_deadlines(&self, k: &Tick<'_>) -> Result<(), String> {
        if k.before != Phase::Open || k.after() != Phase::Open {
            return Ok(());
        }
        for (id, x) in &self.cmds {
            if let (Some((a, _)), None) = (x.armed, x.result)
                && k.t > k.fired((x.ready + TIMEOUT).max(a)) + 3 * TICK
            {
                return Err(format!("AllPendingResolvedByMaxTime: {id} (ready {}, armed {a}) unresolved at {}", x.ready, k.t));
            }
        }
        Ok(())
    }
}

impl Model for Inspect {
    fn act(&mut self, w: &mut Walk, at: u64) -> Act {
        if w.is_open() && (self.cmds.values().all(|i| i.result.is_some()) || w.rng.chance(8)) {
            return self.ready(w, at);
        }
        self.started(w, at)
    }

    fn check(&mut self, k: &Tick<'_>, stats: &mut Stats) -> Result<(), String> {
        self.mark_refusable(k);
        for a in k.acts {
            if let Act::Started(c) = a {
                self.starts.push((k.t, *c));
            }
        }
        for (_, s) in k.new {
            if let Some(Effect::InspectCapture { id, t, .. }) = effect_of(s)
                && let Some(x) = self.cmds.get_mut(id.as_str())
            {
                if x.armed.is_some() {
                    return Err(format!("{id:?} armed twice"));
                }
                x.armed = Some((k.t, t.0));
            }
            if let Sent::Wire { out: Out::CommandResult(r), .. } = s {
                self.on_result(r.command_id.as_str(), k, r.status, r.code)?;
                if r.command_id.as_str().starts_with('i') {
                    stats.bump(match (r.status, r.code) {
                        (ResultStatus::Succeeded, _) => "inspect succeeded",
                        (ResultStatus::Failed, Some(ResultCode::ExecutionFailed)) => "inspect refused, queue full",
                        (ResultStatus::Failed, _) => "inspect timed out",
                        (_, Some(ResultCode::InspectionPending)) => "inspect skipped pending",
                        _ => "inspect skipped stale",
                    });
                }
            }
        }
        self.check_deadlines(k)
    }

    fn finish(&mut self, w: &Walk, _stats: &mut Stats) -> Result<(), String> {
        if w.phase() != Phase::Open {
            return Ok(());
        }
        match self.cmds.iter().find(|(_, x)| x.result.is_none()) {
            Some((id, x)) => Err(format!("AllPendingResolvedByMaxTime: {id} {x:?} never answered in an open session")),
            None => Ok(()),
        }
    }
}
