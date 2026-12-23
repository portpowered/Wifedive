//! Single diagnostics-lane state machine, also used by offline analysis.
mod actions;
pub(crate) mod bridge;
mod summary;
mod turns;
mod visual;

use actions::Action;
pub use portos_skydive_core::latency::event::{Data, Event};
use portos_skydive_core::latency::{
    CommandKind,
    e2e::{Measurement, Outcome, Quality, Reason, Source, Summary},
};
use std::collections::VecDeque;
use turns::Turn;
use visual::Frame;

type Resolution = (Option<Reason>, Option<(Frame, Quality)>);
const WINDOW: u64 = 30_000_000_000;
const CAP: usize = 256;
const FRAMES: usize = 2048;

#[derive(Default)]
pub struct Engine {
    turns: VecDeque<Turn>,
    actions: VecDeque<Action>,
    frames: VecDeque<Frame>,
    totals: summary::Totals,
    drops: u64,
    sequence: u64,
    tap: Option<crate::trace::Tap>,
    completed: VecDeque<(u64, Measurement)>,
    /// The performance panel's numbers (`crate::perf`), fed from these rows.
    perf: crate::perf::Perf,
}

impl Engine {
    #[allow(clippy::large_types_passed_by_value)] // `e2e.action_stages` makes rows large; there is one per action
    fn emit(&mut self, at_ns: u64, data: Data) {
        self.perf.observe(at_ns, data);
        self.sequence += 1;
        if let Some(tap) = &self.tap {
            tap.diagnostic(Event { version: 1, sequence: self.sequence, at_ns, data });
        }
    }

    fn start(&mut self, turn: Turn) {
        for t in self.turns.iter_mut().filter(|t| !t.closed) {
            if t.decision.is_some() || turn.start.saturating_sub(t.start) >= WINDOW {
                t.closed = true;
            }
        }
        if self.turns.len() == CAP {
            self.turns.pop_front();
            self.drops += 1;
        }
        self.turns.push_back(turn);
    }

    fn turn(&mut self, id: u64) -> Option<&mut Turn> {
        self.turns.iter_mut().find(|t| t.id == id)
    }

    fn action(&mut self, id: u64) -> Option<&mut Action> {
        self.actions.iter_mut().find(|a| a.id == id)
    }

    fn stop(&mut self, at: u64, reason: Reason) {
        let all = reason == Reason::Interrupted;
        for t in &mut self.turns {
            if t.start <= at && (all || (t.source == Source::Voice && t.end.is_none())) {
                t.closed = true;
            }
        }
        for a in &mut self.actions {
            let during_speech = self.turns.iter().any(|t| Some(t.id) == a.turn && t.source == Source::Voice && t.end.is_none());
            if a.ready <= at && (all || during_speech) {
                if all {
                    // Physical input is observed in phase A. The authoritative
                    // result may still be queued for phase C of the same tick.
                    a.cutoff.get_or_insert(at);
                } else {
                    a.reason.get_or_insert(reason);
                }
            }
        }
    }

    fn ready(&mut self, at: u64, turn: Option<u64>, batch: u64, action: u64, kind: CommandKind) {
        let mut entry = Action::new(action, turn, batch, kind, at);
        if self.contested(at) && (turn.is_none() || self.active(at) != turn) {
            entry.turn = None;
            entry.reason = Some(Reason::AmbiguousTurn);
        } else if let Some(id) = turn
            && entry.actionable()
        {
            self.bind(id, at, action);
        }
        if self.actions.len() >= CAP {
            self.overlaps();
            if let Some(old) = self.actions.pop_front() {
                self.drops += 1;
                let t = old.turn.and_then(|id| self.turn(id).copied());
                self.complete(old, t, at, false, (Some(Reason::Dropped), None));
            }
        }
        self.actions.push_back(entry);
    }

    fn input(&mut self, at: u64, action: u64, epoch: u32, region: u64) {
        let Some(b) = self.action(action).filter(|b| at >= b.ready) else { return };
        let first = b.input.is_none();
        b.input.get_or_insert(at);
        b.epoch = epoch;
        b.region = region;
        let b = *b;
        if !first || !b.visual() {
            return;
        }
        // Completed actions leave the queue, so bound pending earlier ones now.
        for a in self.actions.iter_mut().filter(|a| a.visual() && a.input.is_some_and(|i| i < at)) {
            a.marker_until = Some(a.marker_until.map_or(at, |u| u.min(at)));
            if visual::contends(a, &b) {
                a.until = Some(a.until.map_or(at, |u| u.min(at)));
            }
        }
    }

    pub fn observe(&mut self, at: u64, data: Data) {
        self.emit(at, data);
        match data {
            Data::TextSent { turn } => self.start(Turn::new(turn, Source::Typed, at)),
            Data::SpeechStart { turn, .. } => self.start(Turn::new(turn, Source::Voice, at)),
            Data::SpeechEnd { turn, .. } => {
                if let Some(t) = self.turn(turn) {
                    t.end = Some(at);
                }
            }
            Data::InputAccepted { turn } | Data::SpokenSummary { turn: Some(turn) } => {
                if let Some(t) = self.turn(turn) {
                    t.evidence.get_or_insert(at);
                }
            }
            Data::BatchReceived { turn: Some(id), .. } => {
                if let Some(t) = self.turn(id) {
                    t.first_batch.get_or_insert(at);
                }
            }
            Data::CommandReady { turn, batch, action, kind } => self.ready(at, turn, batch, action, kind),
            Data::InputFirst { action, epoch, region } => self.input(at, action, epoch, region),
            Data::InputLast { action, accepted } => {
                if let Some(a) = self.action(action)
                    && accepted > 0
                {
                    a.last = Some(at);
                }
            }
            Data::Result { action, outcome } => {
                if let Some(a) = self.action(action) {
                    a.result = Some((at, outcome));
                }
            }
            Data::FrameSample { frame, epoch, fresh: true, baseline, tiles, marker, .. } => {
                self.frame(Frame { at, ordinal: frame, epoch, baseline, tiles, marker, gap: false });
            }
            Data::FrameGap { frame, epoch } => {
                self.frame(Frame { at, ordinal: frame, epoch, baseline: false, tiles: 0, marker: false, gap: true });
            }
            Data::Discontinuity { .. } => self.stop(at, Reason::ClockDiscontinuity),
            Data::Interrupted => self.stop(at, Reason::Interrupted),
            Data::Checkpoint { closing } => self.evaluate(at, closing),
            Data::Finish { dropped_observations, .. } => self.drops = dropped_observations,
            _ => {}
        }
    }

    fn frame(&mut self, frame: Frame) {
        if self.frames.back().is_some_and(|f| (!frame.gap && !f.gap && f.epoch > frame.epoch) || f.at >= frame.at) {
            return;
        }
        if self.frames.len() == FRAMES {
            self.frames.pop_front();
        }
        self.frames.push_back(frame);
    }

    fn overlaps(&mut self) {
        // Search each action's bounded frame history once, independent of
        // the number of other actions that might explain the same pixels.
        let mut candidates = [None; CAP];
        for (slot, a) in candidates.iter_mut().zip(&self.actions) {
            if a.visual() && a.outcome() == Outcome::Succeeded {
                *slot = visual::find(a, &self.frames).ok().flatten().map(|(f, _)| f);
            }
        }
        for i in 0..self.actions.len() {
            let Some(&a) = self.actions.get(i) else { continue };
            let Some(&Some(f)) = candidates.get(i) else { continue };
            let mut shared = false;
            for (b, other) in self.actions.iter_mut().zip(&candidates).skip(i + 1) {
                if other.is_some_and(|g| g.ordinal == f.ordinal)
                    && (a.kind == CommandKind::Scroll || b.kind == CommandKind::Scroll || a.region & b.region & f.tiles != 0 || f.marker)
                {
                    b.reason.get_or_insert(Reason::AmbiguousChange);
                    shared = true;
                }
            }
            if shared && let Some(a) = self.actions.get_mut(i) {
                a.reason.get_or_insert(Reason::AmbiguousChange);
            }
        }
    }

    fn resolve(&self, a: Action, t: Option<Turn>, finalize: bool) -> Option<Resolution> {
        let reason = a.unavailable(t);
        if a.reason == Some(Reason::ClockDiscontinuity) {
            return Some((reason, None));
        }
        // Even an interrupted result can precede confirmation of the speech endpoint.
        if !finalize && (t.is_some_and(|t| t.end.is_none()) || a.result.is_none()) {
            return None;
        }
        if reason.is_some_and(|r| r != Reason::InsufficientEvidence) {
            return Some((reason, None));
        }
        if a.result.is_none() || a.input.is_none() || a.last.is_none() {
            return finalize.then_some((Some(Reason::InsufficientEvidence), None));
        }
        // Passing the cutoff rules out more frames, but a pending result
        // can still make an earlier frame ambiguous.
        let capture_closed = finalize || a.cutoff.is_some_and(|at| self.frames.back().is_some_and(|f| f.at >= at));
        match visual::find(&a, &self.frames) {
            Ok(Some(v)) => {
                // An earlier receipt may still be executing a paced command.
                if !finalize
                    && self.actions.iter().any(|b| {
                        b.id != a.id && b.visual() && b.ready < v.0.at && b.result.is_none() && b.cutoff.is_none_or(|at| v.0.at < at)
                    })
                {
                    return None;
                }
                Some((t.is_none_or(|t| t.end.is_none()).then_some(Reason::InsufficientEvidence), Some(v)))
            }
            // Frames after a later action's input can no longer change the answer.
            Err(Reason::Superseded) => Some((Some(Reason::Superseded), None)),
            // GPU observations retire in source order. A later pre-input
            // baseline can still replace a gap or a retired display epoch.
            Err(r @ (Reason::EpochChange | Reason::Dropped)) => {
                let past_input = self.frames.back().zip(a.input).is_some_and(|(f, input)| f.at > input);
                (capture_closed || past_input).then_some((Some(r), None))
            }
            other => capture_closed.then_some((Some(other.err().unwrap_or(Reason::NoVisualChange)), None)),
        }
    }

    /// A checkpoint records when the live lane had enough information to
    /// finalize. Replay uses the same barriers, including late native reports.
    pub fn evaluate(&mut self, now: u64, closing: bool) {
        self.perf.tick(now);
        if self.actions.len() > 1 {
            self.overlaps();
        }
        let mut checkpoint = false;
        let mut i = 0;
        while let Some(mut a) = self.actions.get(i).copied() {
            let t = a.turn.and_then(|id| self.turn(id).copied());
            let expired = now.saturating_sub(a.ready) >= WINDOW;
            if (closing || expired) && a.result.is_none() {
                a.result = a.cutoff.map(|at| (at, Outcome::Interrupted));
            }
            let Some((mut reason, visible)) = self.resolve(a, t, closing || expired) else {
                i += 1;
                continue;
            };
            if !checkpoint {
                self.emit(now, Data::Checkpoint { closing });
                checkpoint = true;
            }
            self.actions.remove(i);
            if expired && reason == Some(Reason::InsufficientEvidence) {
                reason = Some(Reason::Expired);
            }
            self.complete(a, t, now, expired, (reason, visible));
        }
        // The 2,048-slot ring also bounds idle calls. Retain the last pre-input
        // frame until the observation expires, even on a static desktop.
        self.turns.retain(|t| now.saturating_sub(t.end.unwrap_or(t.start)) <= WINDOW || self.actions.iter().any(|a| a.turn == Some(t.id)));
    }

    fn complete(&mut self, a: Action, t: Option<Turn>, now: u64, expired: bool, (reason, visible): Resolution) {
        let (turn, batch, action) = (a.turn, a.batch, a.id);
        let measurement = a.measure(t, visible, reason);
        self.totals.record(measurement, t.is_some_and(|t| t.first_action == Some(action)), expired);
        if let Some((f, _)) = visible {
            self.emit(f.at, Data::VisibleChange { turn, batch, action, epoch: f.epoch, frame: f.ordinal });
        }
        if a.visual()
            && let Some(evidence) = visual::evidence(&a, &self.frames, now)
        {
            self.emit(now, evidence);
        }
        if let Some(reason) = reason {
            self.emit(now, Data::ActionUnmeasured { turn, batch, action, reason });
        }
        self.emit(now, Data::ActionComplete { turn, batch, action, measurement });
        if self.completed.len() == CAP {
            self.completed.pop_front();
        }
        self.completed.push_back((action, measurement));
    }

    pub fn completions(&mut self) -> impl Iterator<Item = (u64, Measurement)> + '_ {
        self.completed.drain(..)
    }

    /// The performance numbers this engine feeds, shared.
    #[must_use]
    pub fn perf(&self) -> crate::perf::Perf {
        self.perf.clone()
    }

    #[must_use]
    pub fn summary(&self) -> Summary {
        self.totals.summary(self.drops)
    }
}
