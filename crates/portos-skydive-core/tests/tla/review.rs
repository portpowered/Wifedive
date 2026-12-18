//! The review card (`computer.confirm`), in the client walk. No reference TLA model covers reviews,
//! so these invariants come from the core spec (5.6, 6.4, F12):
//!
//! - One card at a time: `HideReview` only while a card is up; a newer `ShowReview` may replace it.
//! - The card's countdown: while open, a card is gone (hidden or replaced) by its `until`, counted
//!   from the first tick at or after it, plus two ticks.
//! - The card goes with the session (I9): no card is up after a tick whose phase A closed the session
//!   (Review reads this tick's phase), nor after any tick that starts Closing or Closed (a close
//!   Commands asks for in phase B lands after Review ran).
//! - A confirm succeeds only as a typed review result (`output: {"review": ...}`, F12), never a plain
//!   result. It ends `elapsed` only once its `ms` ran from its batch; `continued` only after a Tab
//!   hid a card; `interrupted/review_cancelled` only after a later `computer.confirm.cancel` or a
//!   newer `computer.confirm` arrived (the reference's answer to O-S3).
//!
//! `ShowReview` carries the card's action text only in the outbox arena, which the sim does not
//! keep, so the card is not matched to its confirm id; the checks above need no id.

use std::collections::BTreeMap;

use portos_skydive_core::effects::Effect;
use portos_skydive_core::input::InputKind;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::sim::Sent;
use portos_skydive_core::wire::types::{CommandResult, Out, ResultCode, ResultStatus, ReviewOutcome};

use super::msg::Cmd;
use super::session::Session;
use super::{Act, Model, Stats, TICK, Tick, Walk, closing, effect_of, to_ms};

#[derive(Debug, Default)]
pub struct Review {
    /// Confirms sent: id to (batch tick, ms).
    confirms: BTreeMap<String, (u64, u64)>,
    /// `computer.confirm.cancel` ids and their batch ticks. Commands run in arrival order, so a cancel
    /// can end a confirm sent before it, never one sent after.
    cancels: Vec<(String, u64)>,
    /// The card up, by its `until` (ms).
    card: Option<u64>,
    generation: u64,
    /// Ticks in which a Tab hid a card, not yet matched to a `continued` result.
    tab_hides: u32,
}

impl Review {
    fn confirm(&mut self, w: &mut Walk, at: u64) -> Act {
        let mut cmds = Vec::new();
        if w.rng.chance(30) {
            cmds.push((format!("c{}", w.fresh()), Cmd::Sleep(w.rng.below(400))));
        }
        let (id, ms) = (format!("r{}", w.fresh()), w.rng.range(100, 2_500));
        self.confirms.insert(id.clone(), (at, ms));
        cmds.push((id, Cmd::Confirm(ms)));
        Session::valid_batch(w, at, cmds, 20)
    }

    fn cancel(&mut self, w: &mut Walk, at: u64) -> Act {
        let id = format!("k{}", w.fresh());
        self.cancels.push((id.clone(), at));
        Session::valid_batch(w, at, vec![(id, Cmd::ConfirmCancel)], 20)
    }

    /// The overlay effects of one tick.
    fn card(&mut self, k: &Tick<'_>, e: &Effect, stats: &mut Stats) -> Result<(), String> {
        match *e {
            Effect::ShowReview { generation, until, .. } => {
                self.generation = generation;
                if self.card.is_some() {
                    stats.bump("review replaced by a newer confirm");
                }
                self.card = Some(to_ms(until));
                stats.bump("review cards shown");
            }
            Effect::HideReview => {
                if self.card.take().is_none() {
                    return Err("one card: HideReview with no card up".into());
                }
                if k.did(|a| *a == Act::ReviewTab) {
                    self.tab_hides += 1;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// A result for one of the walk's confirms.
    fn result(&mut self, k: &Tick<'_>, r: &CommandResult, review: Option<ReviewOutcome>, stats: &mut Stats) -> Result<(), String> {
        let id = r.command_id.as_str();
        let Some(&(sent, ms)) = self.confirms.get(id) else { return Ok(()) };
        let newer = self.confirms.iter().any(|(o, (s, _))| o != id && *s >= sent && *s <= k.t);
        let why = match (r.status, r.code, review) {
            (ResultStatus::Succeeded, None, Some(ReviewOutcome::Elapsed)) if k.t >= sent + ms => "review elapsed",
            (ResultStatus::Succeeded, None, Some(ReviewOutcome::Continued)) if self.tab_hides > 0 => {
                self.tab_hides -= 1;
                "review continued"
            }
            (ResultStatus::Interrupted, Some(ResultCode::ReviewCancelled), None)
                if self.cancels.iter().any(|(_, c)| *c >= sent && *c <= k.t) =>
            {
                "review cancelled"
            }
            (ResultStatus::Interrupted, Some(ResultCode::ReviewCancelled), None) if newer => "review replaced by a newer confirm",
            (ResultStatus::Skipped, Some(ResultCode::StaleContext), None) => "review skipped stale",
            _ => return Err(format!("confirm {id} (sent {sent}, {ms} ms): {:?}/{:?} output {review:?} at {}", r.status, r.code, k.t)),
        };
        stats.bump(why);
        Ok(())
    }
}

impl Model for Review {
    fn weight(&self) -> u32 {
        40
    }

    fn act(&mut self, w: &mut Walk, at: u64) -> Act {
        match w.rng.pick(&[5, 2, 2]) {
            0 if w.is_open() => self.confirm(w, at),
            2 if w.is_open() => self.cancel(w, at),
            _ => {
                w.input(at, InputKind::ReviewContinue(self.generation));
                Act::ReviewTab
            }
        }
    }

    fn check(&mut self, k: &Tick<'_>, stats: &mut Stats) -> Result<(), String> {
        for (_, s) in k.new {
            if let Some(e) = effect_of(s) {
                self.card(k, e, stats)?;
            }
            match s {
                Sent::Wire { out: Out::ReviewResult { result, review }, .. } => self.result(k, result, Some(*review), stats)?,
                Sent::Wire { out: Out::CommandResult(r), .. } => {
                    if r.status == ResultStatus::Succeeded && self.confirms.contains_key(r.command_id.as_str()) {
                        return Err(format!("F12: confirm {:?} succeeded without its review output", r.command_id));
                    }
                    self.result(k, r, None, stats)?;
                }
                _ => {}
            }
        }
        if (closing(k.before) || k.closed_in_a()) && self.card.is_some() {
            return Err(format!("I9: the review card is still up after the session closed ({:?} to {:?})", k.before, k.after()));
        }
        if let Some(until) = self.card
            && k.before == Phase::Open
            && k.after() == Phase::Open
            && k.t > k.fired(until) + 2 * TICK
        {
            return Err(format!("the card due at {until} is still up at {}", k.t));
        }
        Ok(())
    }

    fn finish(&mut self, w: &Walk, _stats: &mut Stats) -> Result<(), String> {
        if w.phase() == Phase::Open && self.card.is_some() {
            return Err("a review card is up at the end of an open walk".into());
        }
        Ok(())
    }
}
