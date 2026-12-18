//! The walk driver for `tla_walks.rs` (core Task 8): a seeded random walk over the sim, the reference
//! TLA+ models' invariants checked after every tick, and a failing seed printed with its steps.
//!
//! A walk is `steps` steps. A step is one action at the next tick (a server message, a user action,
//! a store or transport event) or a wait; then the sim runs every tick with work up to that time.
//! Now and then the loop runs late instead: actions over up to a second, then a single tick.
//! After each tick every model's `check` sees what the tick sent, the phase before it, and the
//! actions it applied. Nothing here is random but the [`SplitMix64`] seeded per walk, so a seed
//! replays exactly: `SKYDIVE_SEED=<n>` runs that seed alone.
#![allow(dead_code, unreachable_pub)]

pub mod client;
pub mod common;
pub mod inspect;
pub mod memory;
pub mod msg;
pub mod review;
pub mod session;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};

use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::{Epoch, Revision};
use portos_skydive_core::input::InputKind;
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::schedule::SessionConfig;
use portos_skydive_core::sim::{FakeCapture, FakeStore, Sent, Sim, SplitMix64};
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_core::systems::lifecycle::{LifecycleConfig, SessionExpect};
use portos_skydive_core::time::{MonoTime, NtpMs};
use portos_skydive_core::wire::types::Out;

pub use msg::Act;

pub const NTP0: u64 = 4_006_385_000_000;
pub const REV: u64 = 11_144;
/// The tick, in ms.
pub const TICK: u64 = 5;
/// Weight of a late tick (see `Walk::late`) against waits and actions.
pub const LATE_WEIGHT: u32 = 3;
/// How much likelier a close is inside a late tick than in a step, against each model's 100: a close
/// there shares its tick with the model's work (spec 2.3, the close per input).
pub const LATE_CLOSE_WEIGHT: u32 = 15;
/// The fake store's commit delay, in ms.
pub const STORE_DELAY: u64 = 20;

pub const fn ms(n: u64) -> MonoTime {
    MonoTime::from_ms(n)
}

pub const fn to_ms(t: MonoTime) -> u64 {
    t.as_ns() / 1_000_000
}

/// The NTP time at mono `at` ms (the sim's map: mono 1 000 ms is `NTP0`).
pub const fn ntp(at: u64) -> u64 {
    NTP0 + at - 1_000
}

/// What one tick did, for the models' checks.
pub struct Tick<'a> {
    /// The tick, in ms.
    pub t: u64,
    /// The phase and close reason before the tick.
    pub before: Phase,
    pub reason_before: Option<CloseReason>,
    /// What the tick sent, and everything sent so far (`new` is its tail).
    pub new: &'a [(MonoTime, Sent)],
    pub all: &'a [(MonoTime, Sent)],
    /// The walk's actions this tick applied, in the order they were queued, and their stamps (ms).
    pub acts: &'a [Act],
    pub stamps: &'a [u64],
    /// Commands the walk's batches sent that had no result when the tick began.
    pub owed_before: usize,
    /// Every tick run so far, in ms, this one last.
    pub times: &'a [u64],
    pub sim: &'a Sim,
}

impl Tick<'_> {
    /// The first tick at or after `deadline` (ms): where a deadline fires, also after a late tick.
    /// Liveness bounds count from it, not from the deadline.
    pub fn fired(&self, deadline: u64) -> u64 {
        self.times.get(self.times.partition_point(|x| *x < deadline)).copied().unwrap_or(self.t)
    }

    pub fn after(&self) -> Phase {
        self.sim.schedule().phase()
    }

    pub fn did(&self, f: impl Fn(&Act) -> bool) -> bool {
        self.acts.iter().any(f)
    }

    /// An open session closed in this tick's phase A: by a close input, not a phase-B request.
    pub fn closed_in_a(&self) -> bool {
        self.before == Phase::Open && closing(self.after()) && self.did(closes_in_a)
    }

    /// The actions phase A routed once the session was no longer open (spec 2.3, 3.2): all of a tick
    /// that began `Closing` or `Closed`; in a tick that closed in phase A, those after the first
    /// close in routing order (stamp, source rank, arrival).
    pub fn after_close(&self) -> Vec<&Act> {
        if closing(self.before) {
            return self.acts.iter().collect();
        }
        if !self.closed_in_a() {
            return Vec::new();
        }
        let mut order: Vec<(u64, u8, usize, &Act)> =
            self.acts.iter().zip(self.stamps).enumerate().map(|(i, (a, s))| (*s, rank(a), i, a)).collect();
        order.sort_by_key(|&(s, r, i, _)| (s, r, i));
        order.into_iter().map(|(.., a)| a).skip_while(|a| !closes_in_a(a)).skip(1).collect()
    }
}

pub const fn closing(p: Phase) -> bool {
    matches!(p, Phase::Closing | Phase::Closed)
}

/// The inputs that close an open session as phase A routes them, the store's failure included
/// (its `StoreUnreadable` is applied right after it, spec 3.2).
pub const fn closes_in_a(a: &Act) -> bool {
    matches!(
        a,
        Act::UserStop
            | Act::Hangup
            | Act::TransportLost
            | Act::ServerClosed
            | Act::UnknownType
            | Act::BadDelivery
            | Act::BadBatch { .. }
            | Act::StoreFailed
    )
}

/// An action's source rank in phase A's order (spec 3.2): the UI's inputs last, the hooks' before
/// them, everything the walk sends on the transport first.
const fn rank(a: &Act) -> u8 {
    match a {
        Act::UserStop | Act::Hangup | Act::UserText(_) => 6,
        Act::StoreFailed => 5,
        Act::ReviewTab => 3,
        _ => 0,
    }
}

/// Counts of what the walks saw, printed per model (`--nocapture`) for the report.
#[derive(Debug, Default)]
pub struct Stats(pub BTreeMap<&'static str, u64>);

impl Stats {
    pub fn add(&mut self, key: &'static str, n: u64) {
        *self.0.entry(key).or_default() += n;
    }

    pub fn bump(&mut self, key: &'static str) {
        self.add(key, 1);
    }
}

/// One reference model translated to the core: its actions and its invariants.
pub trait Model {
    /// The relative weight of this model's actions against the driver's common ones.
    fn weight(&self) -> u32 {
        100
    }
    /// Queues one of the model's actions at `at` ms (a tick) and returns it.
    fn act(&mut self, w: &mut Walk, at: u64) -> Act;
    /// The model's invariants after a tick.
    fn check(&mut self, k: &Tick<'_>, stats: &mut Stats) -> Result<(), String>;
    /// Invariants over the whole walk (liveness), after its last tick.
    fn finish(&mut self, _w: &Walk, _stats: &mut Stats) -> Result<(), String> {
        Ok(())
    }
}

/// How a walk starts and what it may do.
#[derive(Debug, Clone, Copy)]
pub struct WalkCfg {
    pub steps: u32,
    /// Fake capture at 30 fps (commands need fresh frames).
    pub capture: bool,
    /// Weight of the common close actions (user stop, hangup, transport loss, server close).
    pub close_weight: u32,
    /// Weight of waits.
    pub wait_weight: u32,
    /// Open the session normally first; otherwise the handshake is part of the walk.
    pub open_first: bool,
}

pub struct Walk {
    pub sim: Sim,
    pub rng: SplitMix64,
    /// The last tick run, in ms.
    pub t: u64,
    pub log: Vec<String>,
    queued: Vec<(u64, Act)>,
    /// Ticks since the session closed; the walk ends a while after.
    closed_ticks: u32,
    pub next_batch: u64,
    pub counter: u64,
    pub stats: Stats,
    /// Ids of commands sent in valid batches that have no result yet.
    owed: BTreeSet<String>,
    /// Every tick run, in ms.
    times: Vec<u64>,
    /// Store failures already queued as [`Act::StoreFailed`].
    failures_seen: usize,
}

pub fn cfg() -> SessionConfig {
    SessionConfig {
        seed: 3,
        epoch: Epoch(1),
        lifecycle: LifecycleConfig {
            t_offer: ms(1_000),
            t_answer: ms(1_050),
            expect: SessionExpect { ids: None, window_index: 0, revision: Some(Revision(REV)), history_number: Some(91), history: None },
        },
        quiet: QuietPeriods::default(),
    }
}

impl Walk {
    pub fn new(seed: u64, wc: &WalkCfg) -> Self {
        let mut sim = Sim::new(cfg(), ms(1_000), NtpMs(NTP0));
        sim.attach_store(FakeStore::new(STORE_DELAY));
        if wc.capture {
            sim.capture = Some(FakeCapture::new(ms(1_000), Epoch(1)));
        }
        let rng = SplitMix64::new(seed);
        Self {
            sim,
            rng,
            t: 1_000,
            log: Vec::new(),
            queued: Vec::new(),
            closed_ticks: 0,
            next_batch: 1,
            counter: 0,
            stats: Stats::default(),
            owed: BTreeSet::new(),
            times: Vec::new(),
            failures_seen: 0,
        }
    }

    /// A fresh number for ids.
    pub fn fresh(&mut self) -> u64 {
        self.counter += 1;
        self.counter
    }

    /// Pushes server text at `at`.
    pub fn text(&mut self, at: u64, text: &str) {
        self.sim.push_text(ms(at), text);
    }

    pub fn input(&mut self, at: u64, kind: InputKind) {
        self.sim.push(ms(at), kind);
    }

    /// The phase now.
    pub fn phase(&self) -> Phase {
        self.sim.schedule().phase()
    }

    pub fn is_open(&self) -> bool {
        self.phase() == Phase::Open
    }

    fn record(&mut self, at: u64, act: Act) {
        self.log.push(format!("t={at} {act:?}"));
        self.queued.push((at, act));
    }

    /// Runs every tick with work up to `to` ms, checking each.
    fn advance(&mut self, to: u64, models: &mut [&mut dyn Model]) -> Result<(), String> {
        while let Some(next) = self.sim.next_wake() {
            if next > ms(to) {
                break;
            }
            self.tick(next, models)?;
        }
        self.t = self.t.max(to);
        Ok(())
    }

    fn tick(&mut self, at: MonoTime, models: &mut [&mut dyn Model]) -> Result<(), String> {
        let t = to_ms(at);
        let (before, reason_before) = (self.phase(), self.sim.schedule().close_reason());
        let from = self.sim.sent().len();
        // Before the tick: an answer the store scheduled in an earlier tick's phase C is applied in this one.
        self.queue_store_failures();
        self.sim.tick_at(at);
        let (acts, rest): (Vec<_>, Vec<_>) = core::mem::take(&mut self.queued).into_iter().partition(|(s, _)| *s <= t);
        self.queued = rest;
        let (stamps, acts): (Vec<u64>, Vec<Act>) = acts.into_iter().unzip();
        let owed_before = self.owed.len();
        self.owe(&acts, from);
        self.times.push(t);
        let all = self.sim.sent();
        let k = Tick {
            t,
            before,
            reason_before,
            new: all.get(from..).unwrap_or_default(),
            all,
            acts: &acts,
            stamps: &stamps,
            owed_before,
            times: &self.times,
            sim: &self.sim,
        };
        for m in models.iter_mut() {
            m.check(&k, &mut self.stats).map_err(|e| format!("tick {t}: {e}"))?;
        }
        if matches!(self.phase(), Phase::Closed | Phase::Closing) {
            self.closed_ticks += 1;
        }
        Ok(())
    }

    /// Queues each `StoreFailed` answer the fake store scheduled as an action at its own stamp, so
    /// the tick that applies it sees it in routing order.
    fn queue_store_failures(&mut self) {
        let stamps: Vec<u64> = self.sim.store().map_or(&[][..], FakeStore::failures).iter().map(|t| to_ms(*t)).collect();
        for &at in stamps.get(self.failures_seen..).unwrap_or_default() {
            self.record(at, Act::StoreFailed);
        }
        self.failures_seen = stamps.len();
    }

    /// Tracks the commands owed a result: the tick's valid batches add theirs, its results remove.
    fn owe(&mut self, acts: &[Act], from: usize) {
        for a in acts {
            if let Act::Batch { cmds, .. } = a {
                self.owed.extend(cmds.iter().map(|(id, _)| id.clone()));
            }
        }
        for (_, s) in self.sim.sent().get(from..).unwrap_or_default() {
            if let Sent::Wire { out: Out::CommandResult(r) | Out::ReviewResult { result: r, .. }, .. } = s {
                self.owed.remove(r.command_id.as_str());
            }
        }
    }

    /// Runs past every deadline; while the session is open, on until every command has its result
    /// (a deep queue of sleeps can take minutes), at most ten minutes more.
    fn drain(&mut self, models: &mut [&mut dyn Model]) -> Result<(), String> {
        self.advance(self.t + 12_000, models)?;
        let cap = self.t + 600_000;
        while self.is_open() && !self.owed.is_empty() && self.t < cap {
            self.advance(self.t + 1_000, models)?;
        }
        Ok(())
    }

    /// A late loop: one to three actions stamped over the next 50 ms to 1 s, then one tick at its
    /// end and none in between (the walk skips `next_wake`), so the backlog and every deadline in the
    /// gap land in one tick. A close among them puts inputs after it in its own tick (core Task 12).
    fn late(&mut self, close_weight: u32, models: &mut [&mut dyn Model]) -> Result<(), String> {
        let (from, n) = (self.t, self.rng.range(1, 3));
        let to = from + self.rng.range(10, 200) * TICK;
        let mut stamps: Vec<u64> = (0..n).map(|_| self.rng.range(from / TICK + 1, to / TICK) * TICK).collect();
        stamps.sort_unstable();
        let weights: Vec<u32> =
            [close_weight.saturating_mul(LATE_CLOSE_WEIGHT)].into_iter().chain(models.iter().map(|m| m.weight())).collect();
        for (i, &at) in stamps.iter().enumerate() {
            let act = match self.rng.pick(&weights) {
                0 => self.common(at),
                i => models.get_mut(i - 1).ok_or("no such model")?.act(self, at),
            };
            let closes = closes_in_a(&act);
            self.record(at, act);
            if closes {
                // Before the next drawn action, so the actions keep their stamp order.
                self.after_a_close(at, stamps.get(i + 1).copied().unwrap_or(to), models)?;
            }
        }
        self.record(to, Act::Late { from });
        self.stats.bump("late ticks");
        self.tick(ms(to), models)?;
        self.t = to;
        Ok(())
    }

    /// One to three model actions routed after a close drawn at `at` in the same late tick, stamped
    /// from `at` (after it in arrival order) to `until`, so the close per input is walked with work
    /// behind it.
    fn after_a_close(&mut self, at: u64, until: u64, models: &mut [&mut dyn Model]) -> Result<(), String> {
        let weights: Vec<u32> = models.iter().map(|m| m.weight()).collect();
        let mut after: Vec<u64> = (0..self.rng.range(1, 3)).map(|_| self.rng.range(at / TICK, until / TICK) * TICK).collect();
        after.sort_unstable();
        for t in after {
            let act = models.get_mut(self.rng.pick(&weights)).ok_or("no such model")?.act(self, t);
            self.record(t, act);
        }
        Ok(())
    }

    /// A wait: mostly a few ticks, sometimes past the inspect, close or chunk deadlines.
    fn wait(&mut self) -> u64 {
        let r = self.rng.below(100);
        let ticks = match r {
            0..=79 => self.rng.range(1, 12),
            80..=95 => self.rng.range(40, 200),
            96..=98 => self.rng.range(400, 800),
            _ => 2_020,
        };
        ticks * TICK
    }

    /// The common actions: the user stops or hangs up, the transport drops, the server closes.
    fn common(&mut self, at: u64) -> Act {
        let act = match self.rng.pick(&[4, 2, 2, 3, 1]) {
            0 => Act::UserStop,
            1 => Act::Hangup,
            2 => Act::TransportLost,
            3 => Act::ServerClosed,
            _ => Act::UnknownType,
        };
        match act {
            Act::UserStop => self.input(at, InputKind::UserStop),
            Act::Hangup => self.input(at, InputKind::Hangup),
            Act::TransportLost => self.input(at, InputKind::TransportLost),
            Act::ServerClosed => self.text(at, r#"{"type":"session.closed","event_id":"e","reason":"idle_timeout"}"#),
            _ => self.text(at, r#"{"type":"computer.unheard_of","event_id":"e"}"#),
        }
        act
    }

    /// The handshake: the data channel opens and `session.created` arrives.
    pub fn open(&mut self, at: u64) {
        self.input(at, InputKind::DcOpen);
        self.text(at, msg::CREATED);
        self.record(at, Act::Open);
    }
}

/// One walk of `models` from `seed`; the walk and its log on failure.
fn walk(seed: u64, wc: &WalkCfg, models: &mut [&mut dyn Model]) -> (Walk, Result<(), String>) {
    let mut w = Walk::new(seed, wc);
    let r = catch_unwind(AssertUnwindSafe(|| run_steps(&mut w, wc, models)));
    let r = r.unwrap_or_else(|p| {
        let what = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_owned()));
        Err(format!("panicked: {}", what.unwrap_or_default()))
    });
    (w, r)
}

fn run_steps(w: &mut Walk, wc: &WalkCfg, models: &mut [&mut dyn Model]) -> Result<(), String> {
    if wc.open_first {
        w.open(1_130);
        w.advance(1_200, models)?;
    }
    let weights: Vec<u32> = [wc.wait_weight, wc.close_weight, LATE_WEIGHT].into_iter().chain(models.iter().map(|m| m.weight())).collect();
    for _ in 0..wc.steps {
        if w.closed_ticks > 60 {
            break;
        }
        w.stats.bump("steps");
        if w.is_open() {
            w.stats.bump("steps open");
        }
        let at = w.t + TICK;
        let to = match w.rng.pick(&weights) {
            0 => {
                let d = w.wait();
                w.log.push(format!("t={at} Wait({d} ms)"));
                w.t + d
            }
            1 => {
                let act = w.common(at);
                w.record(at, act);
                at
            }
            2 => {
                w.late(wc.close_weight, models)?;
                continue;
            }
            i => {
                let m = models.get_mut(i - 3).ok_or("no such model")?;
                let act = m.act(w, at);
                w.record(at, act);
                at
            }
        };
        w.advance(to, models)?;
    }
    // Let every deadline run out, then the liveness checks.
    w.drain(models)?;
    let mut stats = core::mem::take(&mut w.stats);
    let done = models.iter_mut().try_for_each(|m| m.finish(w, &mut stats));
    w.stats = stats;
    done
}

/// The seeds to walk: `SKYDIVE_SEED=<n>` alone, else `0..SKYDIVE_WALK_SEEDS` (default 200).
pub fn seeds() -> Vec<u64> {
    if let Some(s) = std::env::var("SKYDIVE_SEED").ok().and_then(|s| s.parse().ok()) {
        return vec![s];
    }
    let n = std::env::var("SKYDIVE_WALK_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(200);
    (0..n).collect()
}

/// Steps per walk: `SKYDIVE_WALK_STEPS` (default 300).
pub fn steps() -> u32 {
    std::env::var("SKYDIVE_WALK_STEPS").ok().and_then(|s| s.parse().ok()).unwrap_or(300)
}

/// Walks every seed of [`seeds`] with fresh models from `make`; panics with the first failing seed
/// and its steps.
pub fn run(test: &str, wc: WalkCfg, make: impl Fn() -> Vec<Box<dyn Model>>) {
    let mut stats = Stats::default();
    for seed in seeds() {
        let mut boxed = make();
        let mut models: Vec<&mut dyn Model> = boxed.iter_mut().map(|m| &mut **m as &mut dyn Model).collect();
        let (w, r) = walk(seed, &wc, &mut models);
        if let Err(e) = r {
            let steps = wc.steps;
            let mut out = format!(
                "{test}: seed {seed} failed: {e}\nreplay: SKYDIVE_SEED={seed} SKYDIVE_WALK_STEPS={steps} cargo test -p portos-skydive-core --test tla_walks {test}\nsteps:\n"
            );
            for line in &w.log {
                let _ = writeln!(out, "  {line}");
            }
            panic!("{out}");
        }
        for (k, v) in w.stats.0 {
            stats.add(k, v);
        }
    }
    println!("{test}: {stats:?}");
}

/// The effect a sent item carries, if it is not a wire message.
pub const fn effect_of(s: &Sent) -> Option<&Effect> {
    match s {
        Sent::Body { effect, .. } | Sent::Effect(effect) => Some(effect),
        Sent::Wire { .. } => None,
    }
}
