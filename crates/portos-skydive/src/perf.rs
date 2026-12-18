//! The live performance numbers of a call (`perf` in `get-status`, and the route attribute the
//! droid's performance panel shows while `performance_stats` is on): how many desktop inputs
//! landed and how many were clicks, their rates, and how quickly the agent reacts to the screen.
//!
//! It reads the e2e latency engine's own rows ([`crate::latency::e2e::Engine`]) on the
//! diagnostics lane, in the engine's call-relative nanoseconds:
//!
//! - `CommandReady`: the command was received (its batch arrived), with its kind;
//! - `InputFirst`: its first input step landed: one desktop action executed (a click when its
//!   kind is `Click`);
//! - `VisibleChange`: a screen change an earlier action caused became visible (its frame's
//!   source time).
//!
//! An action's reaction is the time from the latest screen change visible after the previous
//! action's input landed and no later than this action's command was received, to this action's
//! input landing: `us` is the part from command received to input landed, `agent` the rest. An
//! action with no such change has no reaction. The engine settles (or gives up on) every visible
//! change within its 30 s window, so a sample is final once its command is [`SETTLE_NS`] old; until
//! then it is recomputed on every read.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use portos_skydive_core::latency::CommandKind;
use portos_skydive_core::latency::event::Data;
use portos_skydive_core::time::{NS_PER_MS, NS_PER_S, NS_PER_US};
use serde_json::{Value, json};

/// The rolling window of `clicksPerMin` and `actionsPerMin`.
pub const RATE_WINDOW_NS: u64 = 60 * NS_PER_S;
/// The rolling median's window, in actions that had a reaction.
pub const REACTION_WINDOW: usize = 20;
/// A reaction sample is final once its command is this old (the engine's window and some).
pub const SETTLE_NS: u64 = 35 * NS_PER_S;
/// `clicksPerSec` is rounded to two decimals: hundredths.
const PER_SEC_SCALE: f64 = 100.0;
/// Seconds in a minute, for the whole call's `clicksPerMin`.
const SECONDS_PER_MIN: f64 = 60.0;
/// Actions and visible changes held at most before they settle (about a minute of a fast call).
const HELD: usize = 2048;
/// Landed inputs kept for the rolling rates.
const LANDED: usize = 8192;

/// One action, from its command's receipt.
#[derive(Clone, Copy, Debug)]
struct Act {
    id: u64,
    click: bool,
    ready: u64,
    input: Option<u64>,
}

/// One reaction, in microseconds: `total = agent + us`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sample {
    pub total_us: u64,
    pub agent_us: u64,
    pub us_us: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct Sums {
    count: u64,
    total: u64,
    agent: u64,
    us: u64,
}

impl Sums {
    fn add(&mut self, s: Sample) {
        self.count += 1;
        self.total = self.total.saturating_add(s.total_us);
        self.agent = self.agent.saturating_add(s.agent_us);
        self.us = self.us.saturating_add(s.us_us);
    }

    fn mean(self) -> Option<Sample> {
        (self.count > 0).then(|| Sample {
            total_us: self.total / self.count,
            agent_us: self.agent / self.count,
            us_us: self.us / self.count,
        })
    }
}

/// A reaction as the panel and `get-status` show it, in whole milliseconds: `agent + us = ms`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reaction {
    pub ms: u64,
    pub agent_ms: u64,
    pub us_ms: u64,
    /// The samples it is the median or mean of.
    pub samples: u64,
}

impl Reaction {
    fn of(s: Sample, samples: u64) -> Self {
        let round = |us: u64| (us + NS_PER_MS / NS_PER_US / 2) / (NS_PER_MS / NS_PER_US);
        let (ms, us_ms) = (round(s.total_us), round(s.us_us));
        Self { ms, agent_ms: ms.saturating_sub(us_ms), us_ms: us_ms.min(ms), samples }
    }
}

/// The numbers at one moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    /// Since the call's clock started.
    pub elapsed_ms: u64,
    pub clicks: u64,
    pub actions: u64,
    /// Landed in the last [`RATE_WINDOW_NS`]; `None` before the first action.
    pub clicks_per_min: Option<u64>,
    pub actions_per_min: Option<u64>,
    /// The median of the last [`REACTION_WINDOW`] reactions.
    pub reaction: Option<Reaction>,
    /// Whole call: clicks a second (two decimals) and that times 60; `None` before the first action.
    pub call_clicks_per_sec: Option<f64>,
    pub call_clicks_per_min: Option<u64>,
    /// Whole call: the mean reaction.
    pub call_reaction: Option<Reaction>,
}

impl Snapshot {
    /// `perf` in `get-status` and the route attribute.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let reaction = |r: Option<Reaction>, key: &str| {
            r.map_or(Value::Null, |r| json!({ key: r.ms, "agent": r.agent_ms, "us": r.us_ms, "samples": r.samples }))
        };
        json!({
            "elapsedMs": self.elapsed_ms,
            "clicks": self.clicks,
            "actions": self.actions,
            "clicksPerMin": self.clicks_per_min,
            "actionsPerMin": self.actions_per_min,
            "reactionMs": reaction(self.reaction, "median"),
            "call": {
                "clicksPerSec": self.call_clicks_per_sec,
                "clicksPerMin": self.call_clicks_per_min,
                "reactionMs": reaction(self.call_reaction, "mean"),
            },
            "windows": { "rateSeconds": RATE_WINDOW_NS / NS_PER_S, "reactionActions": REACTION_WINDOW },
        })
    }
}

/// The counting itself, on explicit times (tests drive it with a fake clock).
#[derive(Debug, Default)]
pub struct Tracker {
    now: u64,
    clicks: u64,
    actions: u64,
    /// In order of receipt, until they settle.
    held: VecDeque<Act>,
    /// Visible changes not yet older than every held action's predecessor, in time order.
    visible: VecDeque<u64>,
    /// Landed inputs (time, click) of the last [`RATE_WINDOW_NS`].
    landed: VecDeque<(u64, bool)>,
    /// The input time of the last settled action that landed.
    floor: Option<u64>,
    settled: Sums,
    /// The last settled samples, for the rolling median.
    recent: VecDeque<Sample>,
}

/// The reaction of `act` given the previous landed input `after` and the visible changes.
fn sample(visible: &VecDeque<u64>, after: Option<u64>, act: &Act) -> Option<Sample> {
    let input = act.input?;
    let seen = visible.iter().rev().find(|&&v| v <= act.ready && after.is_none_or(|a| v > a)).copied()?;
    Some(Sample { total_us: (input - seen) / NS_PER_US, agent_us: (act.ready - seen) / NS_PER_US, us_us: (input - act.ready) / NS_PER_US })
}

/// Whether an input that landed at `at` is in the rolling window ending `now`.
fn in_window(now: u64, at: u64) -> bool {
    now.checked_sub(RATE_WINDOW_NS).is_none_or(|since| at > since)
}

fn median(mut samples: Vec<Sample>) -> Option<Sample> {
    samples.sort_by_key(|s| s.total_us);
    let n = samples.len();
    let mid = *samples.get(n / 2)?;
    if n % 2 == 1 {
        return Some(mid);
    }
    let low = samples.get(n / 2 - 1).copied().unwrap_or(mid);
    let avg = u64::midpoint;
    Some(Sample { total_us: avg(low.total_us, mid.total_us), agent_us: avg(low.agent_us, mid.agent_us), us_us: avg(low.us_us, mid.us_us) })
}

impl Tracker {
    /// One of the engine's rows, at `at` (call-relative ns).
    pub fn observe(&mut self, at: u64, data: Data) {
        match data {
            Data::CommandReady { action, kind, .. } => {
                if self.held.len() == HELD {
                    self.settle_front();
                }
                let act = Act { id: action, click: kind == CommandKind::Click, ready: at, input: None };
                let i = self.held.iter().rposition(|a| a.ready <= at).map_or(0, |i| i + 1);
                self.held.insert(i, act);
            }
            Data::InputFirst { action, .. } => {
                let Some(act) = self.held.iter_mut().find(|a| a.id == action && a.input.is_none() && at >= a.ready) else { return };
                act.input = Some(at);
                self.actions += 1;
                self.clicks += u64::from(act.click);
                if self.landed.len() == LANDED {
                    self.landed.pop_front();
                }
                self.landed.push_back((at, act.click));
            }
            Data::VisibleChange { .. } => {
                if self.visible.len() == HELD {
                    self.visible.pop_front();
                }
                let i = self.visible.iter().rposition(|&v| v <= at).map_or(0, |i| i + 1);
                self.visible.insert(i, at);
            }
            _ => {}
        }
    }

    /// The engine's clock moved to `now`: settles what can no longer change.
    pub fn tick(&mut self, now: u64) {
        self.now = self.now.max(now);
        while self.held.front().is_some_and(|a| self.now.saturating_sub(a.ready) > SETTLE_NS) {
            self.settle_front();
        }
        while self.landed.front().is_some_and(|&(at, _)| !in_window(self.now, at)) {
            self.landed.pop_front();
        }
    }

    fn settle_front(&mut self) {
        let Some(act) = self.held.pop_front() else { return };
        if act.input.is_none() {
            return;
        }
        if let Some(s) = sample(&self.visible, self.floor, &act) {
            self.settled.add(s);
            if self.recent.len() == REACTION_WINDOW {
                self.recent.pop_front();
            }
            self.recent.push_back(s);
        }
        self.floor = act.input;
        let floor = self.floor.unwrap_or(0);
        while self.visible.front().is_some_and(|&v| v <= floor) {
            self.visible.pop_front();
        }
    }

    /// The numbers now.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        let mut live = Vec::new();
        let mut after = self.floor;
        for act in &self.held {
            if act.input.is_none() {
                continue;
            }
            live.extend(sample(&self.visible, after, act));
            after = act.input;
        }
        let mut sums = self.settled;
        for s in &live {
            sums.add(*s);
        }
        let mut last: Vec<Sample> = self.recent.iter().copied().chain(live).collect();
        last.drain(..last.len().saturating_sub(REACTION_WINDOW));
        let window = last.len() as u64;
        let recent = || self.landed.iter().filter(|&&(at, _)| in_window(self.now, at));
        let any = self.actions > 0;
        #[allow(clippy::cast_precision_loss)] // counts and seconds of one call
        let per_sec =
            (any && self.now > 0).then(|| (self.clicks as f64 * NS_PER_S as f64 / self.now as f64 * PER_SEC_SCALE).round() / PER_SEC_SCALE);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)] // non-negative, small
        let per_min =
            (any && self.now > 0).then(|| (self.clicks as f64 * SECONDS_PER_MIN * NS_PER_S as f64 / self.now as f64).round() as u64);
        Snapshot {
            elapsed_ms: self.now / NS_PER_MS,
            clicks: self.clicks,
            actions: self.actions,
            clicks_per_min: any.then(|| recent().filter(|(_, click)| *click).count() as u64),
            actions_per_min: any.then(|| recent().count() as u64),
            reaction: median(last).map(|s| Reaction::of(s, window)),
            call_clicks_per_sec: per_sec,
            call_clicks_per_min: per_min,
            call_reaction: sums.mean().map(|s| Reaction::of(s, sums.count)),
        }
    }
}

/// The tracker shared by the diagnostics lane (which feeds it) and the status (which reads it).
#[derive(Clone, Debug, Default)]
pub struct Perf(Arc<Mutex<Tracker>>);

impl Perf {
    fn lock(&self) -> std::sync::MutexGuard<'_, Tracker> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// An engine row; only the three it counts take the lock.
    pub fn observe(&self, at: u64, data: Data) {
        if matches!(data, Data::CommandReady { .. } | Data::InputFirst { .. } | Data::VisibleChange { .. }) {
            self.lock().observe(at, data);
        }
    }

    pub fn tick(&self, now: u64) {
        self.lock().tick(now);
    }

    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        self.lock().snapshot()
    }
}

pub(crate) mod publish;
#[cfg(test)]
mod tests;
