//! The pacer against simulated displays: composites on a refresh grid (or an irregular one),
//! pictures arriving a fixed delay after their composite, and a loop that wakes exactly when a
//! picture arrives, an input is injected or the pacer says a frame is due.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::float_cmp,
    reason = "refresh periods and averages for the report, from exact test rates"
)]

use std::collections::VecDeque;
use std::fmt::Write as _;

use super::*;

const MS: u64 = NS_PER_MS;
/// Composite to arrival here.
const LAG: u64 = 1_200_000;
/// Arrival to the picture's change reading.
const READ: u64 = 2_000_000;

fn hz(rate: f64) -> u64 {
    (1e9 / rate).round() as u64
}

/// The grid alone (frames no closer than `1/max_fps`, steady frames on their slots whatever the
/// input, every held picture waiting for its reading): the pacing before the slot was held after
/// input, and what a call gets with `video_hold_steady_ms` and `video_after_action_ms` both 0.
fn pacing(max_fps: u32, predict_refreshes: u32) -> Pacing {
    Pacing { base_fps: DEFAULT_BASE_FPS, max_fps, predict_refreshes, hold_steady_ms: 0, hold_early_changes: false, after_action_ms: 0 }
}

/// The defaults, with a steady hold of `hold_ms` and an after-action window of `window_ms`.
fn actions(hold_ms: u32, window_ms: u32) -> Pacing {
    Pacing { hold_steady_ms: hold_ms, after_action_ms: window_ms, ..Pacing::default() }
}

/// splitmix64: seeded, so every run sees the same sequences.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next() % (hi - lo + 1)
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

#[derive(Debug, Clone, Copy)]
struct Sent {
    at: MonoTime,
    send: PacedFrame,
}

struct Sim {
    pacer: FramePacer,
    now: MonoTime,
    /// `(composed, arrives)`, in arrival order.
    arrivals: VecDeque<(MonoTime, MonoTime)>,
    /// `(composed, ready, still)`: change readings, in order.
    readings: VecDeque<(MonoTime, MonoTime, bool)>,
    inputs: VecDeque<MonoTime>,
    /// Pointer moves, noted with [`FramePacer::input_move`] (or, `false`, other steps that are not
    /// presses, with [`FramePacer::input_step`]).
    steps: VecDeque<(MonoTime, bool)>,
    /// Every input injected so far, presses and steps, in order.
    injected: Vec<MonoTime>,
    /// Every click or key press injected so far, in order.
    presses: Vec<MonoTime>,
    /// Every pointer move injected so far, in order, with the pacer's pointer span then.
    moves: Vec<(MonoTime, u64)>,
    /// Pictures whose readings say they were still.
    still: Vec<MonoTime>,
    /// Pictures where only the pointer changed ([`FramePacer::pointer_arrived`]).
    pointer_only: Vec<MonoTime>,
    sent: Vec<Sent>,
    /// `(composed, arrived)` of every picture delivered.
    delivered: Vec<(MonoTime, MonoTime)>,
    outcomes: Vec<Prediction>,
}

impl Sim {
    fn new(pacing: Pacing) -> Self {
        Self {
            pacer: FramePacer::new(pacing),
            now: MonoTime(0),
            arrivals: VecDeque::new(),
            readings: VecDeque::new(),
            inputs: VecDeque::new(),
            steps: VecDeque::new(),
            injected: Vec::new(),
            presses: Vec::new(),
            moves: Vec::new(),
            still: Vec::new(),
            pointer_only: Vec::new(),
            sent: Vec::new(),
            delivered: Vec::new(),
            outcomes: Vec::new(),
        }
    }

    fn change(&mut self, composed: u64) {
        self.arrivals.push_back((MonoTime(composed), MonoTime(composed + LAG)));
    }

    /// A picture whose change reading comes [`READ`] after it: still (no changed tile outside the
    /// avatar's), or not.
    fn read(&mut self, composed: u64, still: bool) {
        self.change(composed);
        self.readings.push_back((MonoTime(composed), MonoTime(composed + LAG + READ), still));
        if still {
            self.still.push(MonoTime(composed));
        }
    }

    /// A picture composed at `composed` that arrives at `arrives`, put in arrival order (its
    /// reading [`READ`] later when `still` says what it shows).
    fn deliver(&mut self, composed: u64, arrives: u64, still: Option<bool>) {
        let (composed, arrives) = (MonoTime(composed), MonoTime(arrives));
        let at = self.arrivals.partition_point(|a| a.1 <= arrives);
        self.arrivals.insert(at, (composed, arrives));
        if let Some(still) = still {
            let ready = arrives.add_ns(READ);
            let at = self.readings.partition_point(|r| r.1 <= ready);
            self.readings.insert(at, (composed, ready, still));
            if still {
                self.still.push(composed);
            }
        }
    }

    fn input(&mut self, at: u64) {
        self.inputs.push_back(MonoTime(at));
    }

    /// A pointer move injected at `at`, in order.
    fn step(&mut self, at: u64) {
        self.steps.push_back((MonoTime(at), true));
    }

    /// Another step that is not a press (a release, a wheel notch, a move onto where the pointer
    /// is), injected at `at`, in order.
    fn plain_step(&mut self, at: u64) {
        self.steps.push_back((MonoTime(at), false));
    }

    /// Wakes as the real loop would until `end`.
    fn run(&mut self, end: u64) {
        loop {
            let due = self.pacer.next_due().map(|d| d.max(self.now));
            let next = [
                self.arrivals.front().map(|a| a.1),
                self.readings.front().map(|r| r.1),
                self.inputs.front().copied(),
                self.steps.front().map(|s| s.0),
                due,
            ]
            .into_iter()
            .flatten()
            .min();
            let Some(next) = next.filter(|n| n.0 <= end) else { break };
            self.now = next;
            while self.steps.front().is_some_and(|s| s.0 <= self.now) {
                let (at, moved) = self.steps.pop_front().unwrap_or_default();
                if moved {
                    self.moves.push((at, self.pacer.pointer_span()));
                    self.pacer.input_move(at);
                } else {
                    self.pacer.input_step(at);
                }
                self.injected.push(at);
            }
            while self.inputs.front().is_some_and(|&i| i <= self.now) {
                let at = self.inputs.pop_front().unwrap_or_default();
                self.pacer.input(at);
                self.injected.push(at);
                self.presses.push(at);
            }
            while self.arrivals.front().is_some_and(|a| a.1 <= self.now) {
                let (composed, arrives) = self.arrivals.pop_front().unwrap_or_default();
                if self.pointer_only.contains(&composed) {
                    self.pacer.pointer_arrived(composed, arrives);
                } else {
                    self.pacer.arrived(composed, arrives);
                }
                self.delivered.push((composed, arrives));
            }
            while self.readings.front().is_some_and(|r| r.1 <= self.now) {
                let (composed, _, still) = self.readings.pop_front().unwrap_or_default();
                self.pacer.classified(composed, still);
            }
            if let Some(send) = self.pacer.poll(self.now) {
                assert!(send.source.0 <= self.now.0, "a picture from the future");
                self.pacer.sent(send, self.now);
                self.sent.push(Sent { at: self.now, send });
            }
            self.outcomes.extend(self.pacer.take_prediction());
        }
        self.now = MonoTime(end);
    }

    fn gaps(&self) -> impl Iterator<Item = (u64, &Sent)> {
        self.sent.windows(2).map(|w| (w[1].at.since(w[0].at), &w[1]))
    }

    /// The delivered picture composed at `composed` is an action's first: the first composed
    /// after the latest input before it arrived, arrived within the after-action window.
    fn action_picture(&self, composed: MonoTime, pacing: Pacing) -> bool {
        let window = u64::from(pacing.after_action_ms) * MS;
        let Some(&(_, arrived)) = self.delivered.iter().find(|d| d.0 == composed) else { return false };
        let Some(&input) = self.injected.iter().rev().find(|&&i| i <= arrived) else { return false };
        let first = self.delivered.iter().find(|d| d.0 >= input).map(|d| d.0);
        window > 0 && composed >= input && first == Some(composed) && arrived.since(input) <= window
    }

    /// The first change (with the avatar shown, not read still) composed after the latest move at
    /// or before `press`, if within the pacer's pointer span then: that move's pointer.
    fn pointer_before(&self, press: MonoTime) -> Option<MonoTime> {
        let (m, span) = *self.moves.iter().rev().find(|m| m.0 <= press)?;
        let change = |c: &MonoTime| *c >= m && !(self.pacer.classify && self.still.contains(c));
        self.delivered.iter().map(|d| d.0).find(change).filter(|c| c.since(m) <= span)
    }

    /// Whether the picture composed at `composed`, arrived at `arrived` and shown at `shown` may
    /// have been held for a press's answer ([`super::early`]): it was still waiting (arrived after
    /// the press, or waiting for its reading) but was composed before the press or is the pointer
    /// of a move before it, and went out by the end of the
    /// hold (the press's, or past the steady slot after the last frame) and `slack`.
    fn held_early(&self, (composed, arrived): (MonoTime, MonoTime), shown: MonoTime, pacing: Pacing, slack: u64) -> bool {
        let hold = u64::from(pacing.hold_steady_ms) * MS;
        if !pacing.hold_early_changes || hold == 0 {
            return false;
        }
        let reading = if self.pacer.classify { CLASSIFY_WAIT_NS } else { 0 };
        self.presses.iter().any(|&p| {
            let early = composed < p || self.pointer_before(p) == Some(composed);
            let steady = self.sent.iter().rev().find(|s| s.at <= p).map_or(u64::MAX / 2, |s| s.at.0 + pacing.base_gap_ns());
            early && arrived.0 + reading >= p.0 && shown.0 <= (p.0 + hold).min(steady + hold) + slack
        })
    }
    /// Whether the picture composed at `composed`, arrived at `arrived`, may be the pointer of a
    /// move before a press heard by then, as far as the pacer could tell before its reading: with
    /// the rule on and the avatar shown, no change came between that move and it, within the move's
    /// span. Such an action's first picture waits for its reading.
    fn reading_pointer(&self, composed: MonoTime, arrived: MonoTime, pacing: Pacing) -> bool {
        let on = pacing.hold_early_changes && pacing.hold_steady_ms > 0 && self.pacer.classify;
        let change_between = |m: MonoTime| self.delivered.iter().any(|d| d.0 >= m && d.0 < composed && !self.still.contains(&d.0));
        on && self.moves.iter().any(|&(m, span)| {
            composed >= m && composed.since(m) <= span && self.presses.iter().any(|&p| p >= m && p <= arrived) && !change_between(m)
        })
    }

    /// The time from each delivered picture's arrival to the first frame that shows it.
    fn waits(&self) -> Vec<u64> {
        self.delivered
            .iter()
            .filter_map(|&(composed, arrived)| self.sent.iter().find(|s| s.send.source >= composed).map(|s| s.at.since(arrived)))
            .collect()
    }
}

/// The invariants every run keeps.
fn check(sim: &Sim, pacing: Pacing, refresh: Option<u64>) {
    // While pictures are classified, a held one waits up to `CLASSIFY_WAIT_NS` for its reading.
    let wait = if sim.pacer.classify { CLASSIFY_WAIT_NS } else { 0 };
    let hold = u64::from(pacing.hold_steady_ms) * MS;
    let base = pacing.base_gap_ns();
    let postponed = LOCK_SLEW_NS.max(refresh.map_or(0, |t| t + t / OUTLIER_DIVISOR));
    for w in sim.sent.windows(2) {
        let (prev, s) = (&w[0], &w[1]);
        let gap = s.at.since(prev.at);
        assert!(gap >= pacing.min_gap_ns(), "{gap} ns between frames is above {} fps", pacing.max_fps);
        // A steady slot held for an input moves at most the hold, and a refresh to land just
        // after a composite, past where it was.
        let held = hold > 0 && sim.injected.iter().any(|&i| i <= s.at && i.0 + hold + LOCK_SLEW_NS >= prev.at.0 + base);
        let extra = if held { hold + refresh.map_or(LOCK_SLEW_NS, |t| t + t / OUTLIER_DIVISOR) } else { 0 };
        assert!(gap <= base + wait + postponed + extra, "{gap} ns without a frame ({:?})", s.send);
        if !s.send.postponed {
            assert!(gap <= base + LOCK_SLEW_NS + wait + extra, "{gap} ns without a frame ({:?})", s.send);
        }
        // Inside the hold after an input, a steady frame goes out only once it is the whole hold
        // past its slot.
        let input = sim.injected.iter().rev().find(|&&i| i < s.at).copied();
        if s.send.reason == SendReason::Steady
            && let Some(i) = input.filter(|i| hold > 0 && s.at.0 < i.0 + hold)
        {
            assert!(s.at.0 >= prev.at.0 + base + hold, "a steady frame {} ns into the hold after {i:?}", s.at.since(i));
        }
    }
    // Every frame carries the newest picture there is.
    for s in &sim.sent {
        let newest = sim.delivered.iter().filter(|d| d.1 <= s.at).map(|d| d.0).max();
        assert_eq!(Some(s.send.source), newest, "a frame at {:?} is not the newest picture", s.at);
    }
    check_pictures(sim, pacing, hold + base + postponed + wait, postponed + wait);
    // Only an action's first picture is sent as one.
    for s in sim.sent.iter().filter(|s| s.send.reason == SendReason::AfterAction) {
        assert!(sim.action_picture(s.send.source, pacing), "{:?} sent as an action's first picture", s.send);
    }
}

/// The invariants of each picture: every one goes out, and frames keep coming to the end of the
/// run (`tail`: the longest a frame may wait). A change that arrives once the gap has passed goes
/// out on the wake it arrives, after its reading's wait at most, and an action's first picture
/// with no wait; unless it was held for a press's answer ([`Sim::held_early`], `slack` past the
/// hold: the lock to the grid and the reading's wait).
fn check_pictures(sim: &Sim, pacing: Pacing, tail: u64, slack: u64) {
    let end = sim.now.0;
    if let Some(last) = sim.sent.last() {
        assert!(last.at.0 + tail >= end, "no frame since {:?}", last.at);
    }
    for &(composed, arrived) in &sim.delivered {
        let shown = sim.sent.iter().find(|s| s.send.source >= composed).map(|s| s.at);
        assert!(shown.is_some() || arrived.0 + tail > end, "the picture composed at {composed:?} never went out");
        let before = sim.sent.iter().rev().find(|s| s.at < arrived);
        if before.is_none_or(|b| arrived.since(b.at) < pacing.min_gap_ns()) {
            continue;
        }
        if shown != Some(arrived) && shown.is_some_and(|at| sim.held_early((composed, arrived), at, pacing, slack)) {
            continue;
        }
        if sim.action_picture(composed, pacing) {
            // Unless it may be the pointer of the move before the click: then it waits for its
            // reading, and goes out as it comes, or on the steady slot if still.
            let pointer = sim.reading_pointer(composed, arrived, pacing);
            let still = pointer && sim.still.contains(&composed);
            let reading = if pointer { CLASSIFY_WAIT_NS } else { 0 };
            assert!(
                still || shown.is_some_and(|at| at.since(arrived) <= reading),
                "an action's first picture waited: {composed:?}, shown {shown:?}"
            );
        } else if sim.pacer.classify {
            // Shown on the steady slot when still; a change waits for its reading at most.
            let still = sim.still.contains(&composed);
            assert!(
                still || shown.is_none_or(|at| at.since(arrived) <= CLASSIFY_WAIT_NS),
                "a picture after the gap waited: {composed:?}, shown {shown:?}"
            );
        } else {
            assert_eq!(shown, Some(arrived), "a change after the gap waited");
        }
    }
}

/// How a click's pointer reaches the pictures: drawn on the first composite after the move; on a
/// later one (the compositor sampled the cursor up to half a refresh before it composed); or, as
/// Desktop Duplication stamps a picture where only the pointer moved, stamped just after the move
/// (off the grid) and arriving with the next composite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pointer {
    Next,
    Late,
    OffGrid,
}
/// Changes on every `every`th composite of a `period` grid from `from` to `to`.
fn grid(sim: &mut Sim, period: u64, phase: u64, every: u64, from: u64, to: u64) {
    let mut c = phase;
    let mut k = 0;
    while c < to {
        if c >= from && k % every == 0 {
            sim.change(c);
        }
        c += period;
        k += 1;
    }
}

const RATES: [f64; 4] = [60.0, 75.0, 120.0, 144.0];
const SECOND: u64 = NS_PER_S;

#[test]
fn the_settings_default_to_a_steady_30_fps_with_prediction_on() {
    let p = Pacing::default();
    assert_eq!((p.base_fps, p.max_fps, p.predict_refreshes), (30, 30, 1));
    assert_eq!((p.hold_steady_ms, p.after_action_ms), (100, 0), "the slot held for 100 ms after input; the reading is never skipped");
    assert!(p.hold_early_changes, "a change too early to show a press is held");
    assert_eq!(p.problem(), None);
    assert_eq!(pacing(30, 1).problem(), None, "both off");
    assert!(Pacing { hold_steady_ms: 1_001, ..p }.problem().is_some());
    assert!(Pacing { after_action_ms: 1_001, ..p }.problem().is_some());
    assert_eq!(Pacing { base_fps: 60, max_fps: 30, ..p }.problem(), Some("video_base_fps must not be higher than video_max_fps"));
    assert!(Pacing { max_fps: 0, ..p }.problem().is_some());
    assert!(Pacing { max_fps: 241, ..p }.problem().is_some());
    assert!(Pacing { predict_refreshes: 9, ..p }.problem().is_some());
    assert_eq!(Pacing { predict_refreshes: 0, ..p }.problem(), None);
}

#[test]
fn nothing_goes_out_before_the_first_picture_and_the_first_goes_out_at_once() {
    let mut sim = Sim::new(Pacing::default());
    sim.run(SECOND);
    assert!(sim.sent.is_empty());
    sim.change(SECOND + 3 * MS);
    sim.run(SECOND + 5 * MS);
    assert_eq!(sim.sent.len(), 1);
    assert_eq!(sim.sent[0].at.0, SECOND + 3 * MS + LAG);
    assert_eq!(sim.sent[0].send.reason, SendReason::Change);
}

#[test]
fn a_still_screen_keeps_a_steady_stream_of_the_last_picture() {
    for max in [30, 60] {
        let pacing = pacing(max, 2);
        let mut sim = Sim::new(pacing);
        sim.change(5 * MS);
        sim.run(2 * SECOND);
        check(&sim, pacing, None);
        assert!(sim.sent.iter().skip(1).all(|s| s.send.reason == SendReason::Steady && s.send.source.0 == 5 * MS));
        // One picture says nothing of the refresh grid: the slots are exactly 1/30 s apart.
        assert!(sim.gaps().all(|(gap, _)| gap == pacing.base_gap_ns()));
        assert_eq!(sim.sent.len(), 60);
    }
}

#[test]
fn every_refresh_rate_keeps_the_rate_and_the_gap_and_sends_the_newest() {
    for rate in RATES {
        let t = hz(rate);
        for max in [30, 60] {
            for every in [1, 2, 3, 5] {
                let pacing = pacing(max, 2);
                let mut sim = Sim::new(pacing);
                grid(&mut sim, t, 3 * MS, every, 0, SECOND);
                sim.run(2 * SECOND);
                check(&sim, pacing, Some(t));
                // Changes every few refreshes cannot tell the grid from a multiple of it.
                let estimate = sim.pacer.refresh_ns().unwrap_or_default();
                let fits = estimate > 0 && {
                    let k = (every * t + estimate / 2) / estimate;
                    (k * estimate).abs_diff(every * t) < 1000 * k
                };
                assert!(fits, "{rate} Hz every {every}: {estimate}");
                let changes = sim.sent.iter().filter(|s| s.send.reason == SendReason::Change).count();
                assert!(changes > 0);
            }
        }
    }
}

#[test]
fn a_burst_inside_the_gap_sends_only_its_newest_picture() {
    let pacing = pacing(30, 2);
    let mut sim = Sim::new(pacing);
    sim.change(0);
    sim.run(MS * 5);
    let t = hz(144.0);
    // Four composites inside the 33 ms gap.
    for k in 1..=4 {
        sim.change(k * t);
    }
    sim.run(100 * MS);
    check(&sim, pacing, None);
    assert_eq!(sim.sent[1].send.source.0, 4 * t);
    assert_eq!(sim.sent[1].send.reason, SendReason::Change);
    assert_eq!(sim.sent[1].at.since(sim.sent[0].at), pacing.base_gap_ns());
}

#[test]
fn an_irregular_variable_refresh_keeps_the_invariants_without_a_lock() {
    let mut rng = Rng(7);
    for max in [30, 60] {
        let pacing = pacing(max, 2);
        let mut sim = Sim::new(pacing);
        let mut c = 0;
        while c < 3 * SECOND {
            sim.change(c);
            c += rng.range(7 * MS, 25 * MS);
        }
        for k in 1..40 {
            sim.input(k * 70 * MS + rng.range(0, 10 * MS));
        }
        sim.run(4 * SECOND);
        check(&sim, pacing, None);
        assert!(sim.sent.iter().all(|s| !s.send.postponed), "no prediction on an irregular grid");
    }
}

/// Learns a 60 Hz grid with changes on every composite for half a second, then the
/// screen stills. Returns the simulation, the period and the end of the busy part.
fn learned_60(predict: u32) -> (Sim, u64, u64) {
    let t = hz(60.0);
    let mut sim = Sim::new(pacing(30, predict));
    grid(&mut sim, t, 2 * MS, 1, 0, SECOND / 2);
    sim.run(SECOND / 2 + 100 * MS);
    assert!(sim.pacer.refresh_ns().is_some());
    (sim, t, SECOND / 2)
}

/// The composite `n` refreshes after the one at or before `at` on the learned grid.
fn composite(at: u64, t: u64, n: u64) -> u64 {
    let phase = 2 * MS;
    (at - phase) / t * t + phase + n * t
}

/// An input injected so the next steady slot falls one refresh before its predicted composite.
fn input_before_slot(sim: &mut Sim, t: u64) -> (u64, u64, u64) {
    let slot = sim.pacer.next_due().unwrap_or_default().0;
    // The slot follows the arrival of composite `c`; the input lands just before `c`, so its
    // prediction (the next vsync, plus one) is the composite after.
    let c = composite(slot - LAG, t, 0);
    let input = c - MS;
    sim.input(input);
    (slot, input, c + t)
}

#[test]
fn a_predicted_change_lands_on_a_postponed_slot() {
    let (mut sim, t, _) = learned_60(2);
    let (slot, input, predicted) = input_before_slot(&mut sim, t);
    sim.change(predicted);
    sim.run(slot + 200 * MS);
    check(&sim, pacing(30, 2), Some(t));
    let after = sim.sent.iter().find(|s| s.at.0 > input).copied().unwrap_or_else(|| panic!("no frame"));
    assert_eq!(after.at.0, predicted + LAG, "the change went out the moment it arrived");
    assert_eq!(after.send.reason, SendReason::Change);
    assert!(after.at.0 > slot && after.at.0 - slot <= t, "the steady slot moved by under a refresh");
    assert_eq!(sim.outcomes.len(), 1);
    assert!(sim.outcomes[0].hit);
    assert_eq!(sim.outcomes[0].offset_ns, Some(0));

    // Without prediction the steady slot goes first and the change waits a refresh more.
    let (mut sim, t, _) = learned_60(0);
    let (slot, _, predicted) = input_before_slot(&mut sim, t);
    sim.change(predicted);
    sim.run(slot + 200 * MS);
    let shown = sim.sent.iter().find(|s| s.send.source.0 == predicted).copied().unwrap_or_else(|| panic!("never sent"));
    assert!(shown.at.since(MonoTime(predicted + LAG)) >= t - MS, "waited {} ns", shown.at.since(MonoTime(predicted + LAG)));
    assert!(sim.outcomes.is_empty(), "prediction off records nothing");
}

#[test]
fn a_slow_page_misses_and_the_slot_moves_only_once() {
    let (mut sim, t, _) = learned_60(2);
    let (slot, input, predicted) = input_before_slot(&mut sim, t);
    // The page paints three refreshes late.
    sim.change(predicted + 3 * t);
    sim.run(slot + 300 * MS);
    let pacing = pacing(30, 2);
    check(&sim, pacing, Some(t));
    let after: Vec<_> = sim.sent.iter().filter(|s| s.at.0 > input).collect();
    assert!(after[0].send.postponed && after[0].send.reason == SendReason::Steady);
    assert!(after[1..].iter().all(|s| !s.send.postponed), "one postponement per input");
    assert_eq!(sim.outcomes.len(), 1);
    assert!(!sim.outcomes[0].hit);
    assert!(sim.outcomes[0].postponed);
    assert_eq!(sim.outcomes[0].offset_ns, i64::try_from(3 * t).ok());
}

#[test]
fn a_prediction_that_never_shows_expires_as_a_miss() {
    let (mut sim, t, _) = learned_60(2);
    let (slot, _, _) = input_before_slot(&mut sim, t);
    sim.run(slot + SECOND);
    assert_eq!(sim.outcomes.len(), 1);
    assert!(!sim.outcomes[0].hit);
    assert_eq!(sim.outcomes[0].offset_ns, None);
    check(&sim, pacing(30, 2), Some(t));
}

#[test]
fn back_to_back_inputs_postpone_at_most_once_each() {
    let (mut sim, t, _) = learned_60(2);
    let (slot, input, predicted) = input_before_slot(&mut sim, t);
    // A second key press a refresh later, and then the first change.
    sim.input(input + t);
    sim.change(predicted + t);
    sim.run(slot + 300 * MS);
    let pacing = pacing(30, 2);
    check(&sim, pacing, Some(t));
    let postponed = sim.sent.iter().filter(|s| s.send.postponed).count();
    assert!(postponed <= 2, "{postponed} postponements for two inputs");
    assert_eq!(sim.outcomes.len(), 2, "the first input is superseded, the second resolved");
    assert!(!sim.outcomes[0].hit);
    assert!(sim.outcomes[1].hit);
}

#[test]
fn a_change_never_waits_for_a_postponement() {
    let (mut sim, t, _) = learned_60(2);
    let (slot, _, _) = input_before_slot(&mut sim, t);
    // Something else changes just before the steady slot: it goes out on that slot.
    let other = composite(slot - LAG, t, 0);
    sim.change(other);
    sim.run(slot + 100 * MS);
    let first = sim.sent.iter().find(|s| s.send.source.0 == other).copied().unwrap_or_else(|| panic!("never sent"));
    assert!(!first.send.postponed);
    assert!(first.at.0 <= slot);
}

#[test]
fn prediction_keeps_the_rate_and_gap_invariants_over_random_runs() {
    let mut rng = Rng(42);
    for _ in 0..200 {
        let variable = rng.chance(20);
        let t = rng.range(hz(240.0), hz(30.0));
        let max = [30, 30, 60, 120][usize::try_from(rng.range(0, 3)).unwrap_or(0)];
        let predict = u32::try_from(rng.range(0, 4)).unwrap_or(2);
        let pacing = Pacing { max_fps: max, ..pacing(30, predict) };
        let mut sim = Sim::new(pacing);
        let busy = rng.range(10, 90);
        let mut c = rng.range(0, t);
        let end = 3 * SECOND;
        while c < end {
            if rng.chance(busy) {
                sim.change(c);
            }
            c += if variable { rng.range(hz(144.0), hz(40.0)) } else { t * rng.range(1, 3) };
        }
        let mut at = rng.range(0, 50 * MS);
        while at < end {
            sim.input(at);
            at += rng.range(5 * MS, 200 * MS);
        }
        sim.run(end + SECOND);
        check(&sim, pacing, (!variable).then_some(t));
        for o in &sim.outcomes {
            if o.hit {
                assert!(o.offset_ns.is_some_and(|d| d.unsigned_abs() <= t));
            }
        }
    }
}

/// The average wait from a change's arrival to the frame that shows it, for changes at least
/// 40 ms apart on random composites (typing, clicking): with 60 Hz and the default 30 fps, about
/// half a refresh plus the arrival margin.
fn average_wait(rate: f64, max: u32, seed: u64) -> f64 {
    let t = hz(rate);
    let pacing = pacing(max, 0);
    let mut sim = Sim::new(pacing);
    let mut rng = Rng(seed);
    let apart = (40 * MS).div_ceil(t);
    let mut c = 3 * MS;
    let end = 30 * SECOND;
    while c < end {
        sim.change(c);
        c += t * rng.range(apart, apart + 3);
    }
    sim.run(end + SECOND);
    check(&sim, pacing, Some(t));
    // Skip the first second while the grid is learned.
    let waits: Vec<u64> = sim.waits().into_iter().skip(30).collect();
    waits.iter().sum::<u64>() as f64 / waits.len() as f64 / 1e6
}

#[test]
fn a_locked_slot_halves_the_wait_at_60_hz() {
    let mut report = String::new();
    for max in [30, 60] {
        for rate in RATES {
            let wait = average_wait(rate, max, 9);
            let _ = writeln!(report, "max {max} fps, {rate} Hz: {wait:.1} ms");
            // Locked, a change waits for the next slot that follows a composite: half the
            // refreshes between slots, less one.
            let slot = 1000.0 / f64::from(max);
            let locked = (slot - 1000.0 / rate) / 2.0 + 1.0;
            if max == 30 && rate == 60.0 {
                assert!(wait < 10.0, "{rate} Hz waits {wait:.1} ms");
            }
            if (slot * rate / 1000.0).fract() == 0.0 {
                assert!(wait <= locked, "{rate} Hz at {max} fps waits {wait:.1} ms, locked {locked:.1}");
            }
            assert!(wait < slot / 2.0 + 1.0, "{rate} Hz at {max} fps waits {wait:.1} ms");
        }
    }
    eprintln!("{report}");
}

/// The avatar redrawing every `period` from `from` to `to` (exclusive), its readings saying so,
/// except at `app`, where the app changed too.
fn avatar(sim: &mut Sim, period: u64, from: u64, to: u64, app: Option<u64>) {
    let mut c = from;
    while c < to {
        sim.read(c, Some(c) != app);
        c += period;
    }
}

#[test]
fn the_avatar_redrawing_alone_goes_out_steady_and_an_app_change_still_counts() {
    let pacing = pacing(30, 2);
    let mut sim = Sim::new(pacing);
    sim.pacer.classify(true);
    // The droid animates at 50 Hz; the app changes once, at 500 ms.
    let app = 500 * MS;
    avatar(&mut sim, 20 * MS, 0, SECOND, Some(app));
    sim.run(SECOND);
    check(&sim, pacing, None);
    let changes: Vec<_> = sim.sent.iter().filter(|s| s.send.reason == SendReason::Change).collect();
    // The first picture went out before its reading came; after it only the app's change is one.
    assert_eq!(changes.len(), 2, "{changes:?}");
    assert_eq!(changes[0].send.source.0, 0);
    assert_eq!(changes[1].send.source.0, app);
    // The steady frames still carry the avatar's newest picture, at the steady rate.
    assert!(sim.sent.iter().all(|s| s.send.reason == SendReason::Change || s.send.source.0 % (20 * MS) == 0));
    assert!(sim.gaps().all(|(gap, _)| gap >= pacing.base_gap_ns() - LOCK_SLEW_NS));

    // Unclassified, every redraw is a change.
    let mut sim = Sim::new(pacing);
    avatar(&mut sim, 20 * MS, 0, SECOND, Some(app));
    sim.run(SECOND);
    assert!(sim.sent.iter().all(|s| s.send.reason == SendReason::Change));
}

#[test]
fn an_avatar_redraw_does_not_resolve_a_prediction_but_the_apps_change_does() {
    let t = hz(60.0);
    for classify in [true, false] {
        let mut sim = Sim::new(pacing(30, 2));
        if classify {
            sim.pacer.classify(true);
        }
        // The avatar redraws on every composite of a 60 Hz grid; five composites after the click
        // the page responds.
        let input = 2 * MS + 30 * t + MS;
        let app = 2 * MS + 36 * t;
        sim.input(input);
        avatar(&mut sim, t, 2 * MS, 2 * MS + 60 * t, Some(app));
        sim.run(SECOND + 100 * MS);
        assert_eq!(sim.outcomes.len(), 1);
        let o = sim.outcomes[0];
        let shown = i128::from(o.composite.0) + i128::from(o.offset_ns.unwrap_or_default());
        if classify {
            assert_eq!(shown, i128::from(app), "resolved by the app's change");
        } else {
            assert_eq!(shown, i128::from(2 * MS + 31 * t), "resolved by the next redraw");
        }
    }
}

/// The readings come from the change detector itself, as in a call: a 60 Hz desktop on which the
/// avatar (the bottom-right 3 × 3 tiles) animates on every composite and about half the samples
/// outside it are off by a luma level or two each time (scaling, dithering), and the app changes
/// one tile once. Only the first picture (sent before its reading) and the app's change are
/// changes; the rest go out steady.
#[test]
fn a_noisy_desktop_with_the_avatar_animating_goes_out_steady_except_for_the_apps_change() {
    use crate::change::{Detector, HEIGHT, Luma, WIDTH};
    const AVATAR: u64 = 0xE0E0_E000_0000_0000;
    let t = hz(60.0);
    let pacing = pacing(30, 2);
    let mut sim = Sim::new(pacing);
    sim.pacer.classify(true);
    let (mut rng, mut detector) = (Rng(11), Detector::default());
    let app = 30;
    for n in 0..60u64 {
        let mut img: Luma = [[128; WIDTH]; HEIGHT];
        for (y, row) in img.iter_mut().enumerate() {
            for (x, v) in row.iter_mut().enumerate() {
                if y >= 20 && x >= 40 {
                    *v = 40 + ((n * 23 + rng.range(0, 30)) % 180) as u8;
                } else if rng.chance(50) {
                    *v = if rng.chance(50) { 128 + rng.range(1, 2) as u8 } else { 128 - rng.range(1, 2) as u8 };
                }
            }
        }
        if n >= app {
            for row in &mut img[4..8] {
                row[8..16].fill(200);
            }
        }
        let composed = 2 * MS + n * t;
        let reading = detector.observe_masked(composed, 0, img, false, false, AVATAR);
        assert_eq!(reading.tiles != 0, n == app, "composite {n}");
        sim.read(composed, reading.still);
    }
    sim.run(SECOND + 100 * MS);
    check(&sim, pacing, Some(t));
    let changes: Vec<u64> = sim.sent.iter().filter(|s| s.send.reason == SendReason::Change).map(|s| s.send.source.0).collect();
    assert_eq!(changes, [2 * MS, 2 * MS + app * t], "the first picture, read too late, and the app's change");
    assert!(sim.sent.len() > 20, "the steady frames still go out: {}", sim.sent.len());
}

/// A reading later than [`CLASSIFY_WAIT_NS`] after its picture cannot hold the slot: the picture
/// goes out as a change. Readings must be ready that soon (the reduction is flushed to the GPU as
/// it is queued).
#[test]
fn a_reading_that_comes_after_the_wait_leaves_the_picture_a_change() {
    let t = hz(60.0);
    let pacing = pacing(30, 2);
    let mut sim = Sim::new(pacing);
    sim.pacer.classify(true);
    for n in 0..60u64 {
        let composed = 2 * MS + n * t;
        sim.change(composed);
        // The next refresh's step, as when the GPU only ran the reduction with the next frame's work.
        sim.readings.push_back((MonoTime(composed), MonoTime(composed + LAG + t), true));
    }
    sim.run(SECOND + 100 * MS);
    check(&sim, pacing, Some(t));
    // Until the pictures stop: then the last one repeats as steady frames.
    let last = 2 * MS + 59 * t;
    let steady: Vec<_> = sim.sent.iter().filter(|s| s.send.reason != SendReason::Change && s.send.source.0 < last).collect();
    assert!(steady.is_empty(), "every picture was sent before its reading: {steady:?}");
}

// Holding the slot after input (`video_hold_steady_ms`) and the action's first picture
// (`video_after_action_ms`).

/// A 60 Hz display whose grid the pacer learned from half a second of changes, then a still
/// screen; run to one second.
fn still_after_60(pacing: Pacing) -> (Sim, u64) {
    let t = hz(60.0);
    let mut sim = Sim::new(pacing);
    grid(&mut sim, t, 2 * MS, 1, 0, SECOND / 2);
    sim.run(SECOND);
    (sim, t)
}

#[test]
fn a_steady_frame_waits_out_the_hold_and_the_inputs_change_goes_the_moment_it_arrives() {
    let (mut held, mut grid_only) = (Vec::new(), Vec::new());
    for k in 0..16 {
        for (pacing, waits) in [(actions(100, 0), &mut held), (pacing(30, 1), &mut grid_only)] {
            let (mut sim, t) = still_after_60(pacing);
            // A click at a different phase against the steady slots each time; the app answers
            // three refreshes later.
            let input = SECOND + k * 2 * MS + MS;
            let answer = composite(input, t, 3);
            sim.input(input);
            sim.change(answer);
            sim.run(2 * SECOND);
            check(&sim, pacing, Some(t));
            let shown = sim.sent.iter().find(|s| s.send.source.0 == answer).copied().unwrap_or_else(|| panic!("never shown"));
            waits.push(shown.at.0 - (answer + LAG));
            if pacing.hold_steady_ms > 0 {
                // Nothing went out between the click and its change, which went out on arrival.
                assert_eq!((shown.at.0, shown.send.reason), (answer + LAG, SendReason::Change), "phase {k}");
                assert!(!sim.sent.iter().any(|s| s.at.0 > input && s.at < shown.at), "phase {k}: a steady frame took the slot");
            }
        }
    }
    assert!(held.iter().all(|&w| w == 0));
    // Without the hold, the steady frame before the change makes it wait at some phases.
    assert!(grid_only.iter().filter(|&&w| w > 0).count() >= 4, "{grid_only:?}");
}

#[test]
fn a_click_with_no_visible_change_holds_the_stream_by_at_most_the_hold() {
    for hold_ms in [50, 100, 250] {
        let pacing = actions(hold_ms, 100);
        let hold = u64::from(hold_ms) * MS;
        let (mut sim, t) = still_after_60(pacing);
        let last = sim.sent.last().map_or(MonoTime(0), |s| s.at);
        let input = last.0 + 10 * MS;
        sim.input(input);
        sim.run(3 * SECOND);
        check(&sim, pacing, Some(t));
        // The steady frame after the click waits for the hold's end, no more than the hold late.
        let next = sim.sent.iter().find(|s| s.at.0 > input).copied().unwrap_or_else(|| panic!("no frame"));
        assert_eq!(next.send.reason, SendReason::Steady);
        assert!(next.at.0 >= input + hold.min(pacing.base_gap_ns() + hold - 10 * MS), "{hold_ms} ms: {:?}", next.at);
        assert!(next.at.since(last) <= pacing.base_gap_ns() + hold + t, "{hold_ms} ms: {:?}", next.at);
        // Then the steady cadence again.
        let after: Vec<_> = sim.sent.iter().filter(|s| s.at > next.at).collect();
        assert!(after.windows(2).all(|w| w[1].at.since(w[0].at) <= pacing.base_gap_ns() + LOCK_SLEW_NS));
    }
}

#[test]
fn input_that_never_stops_never_holds_the_stream_longer_than_the_hold() {
    let pacing = Pacing::default();
    let (mut sim, t) = still_after_60(pacing);
    // A long drag: a step every 8 ms for a second, and nothing changes.
    let mut at = SECOND + MS;
    while at < 2 * SECOND {
        sim.input(at);
        at += 8 * MS;
    }
    sim.run(3 * SECOND);
    check(&sim, pacing, Some(t));
    let hold = u64::from(pacing.hold_steady_ms) * MS;
    let during: Vec<_> = sim.sent.iter().filter(|s| (SECOND..2 * SECOND).contains(&s.at.0)).collect();
    assert!(during.len() >= 7, "{} frames", during.len());
    assert!(sim.gaps().all(|(gap, _)| gap <= pacing.base_gap_ns() + hold + t));
}

/// Pacing with a 10 fps steady stream (so nothing but the test's pictures goes out near the
/// input), a still screen of one picture, and an input 50 ms after a steady frame. Returns the
/// sim, the input, and the refresh.
fn input_after_steady(pacing: Pacing) -> (Sim, u64, u64) {
    let t = hz(60.0);
    let pacing = Pacing { base_fps: 10, ..pacing };
    let mut sim = Sim::new(pacing);
    sim.pacer.classify(true);
    sim.read(5 * MS, true);
    sim.run(SECOND);
    let last = sim.sent.last().map_or(0, |s| s.at.0);
    (sim, last + 50 * MS, t)
}

#[test]
fn the_first_picture_after_an_action_never_waits_for_its_reading() {
    for window_ms in [0, 50, 100] {
        let pacing = actions(100, window_ms);
        let (mut sim, input, t) = input_after_steady(pacing);
        let pacing = Pacing { base_fps: 10, ..pacing };
        // The avatar redrew just before the click (composed before it); the page answers on the
        // next composite after it, and again a refresh later.
        let before = input - 9 * MS;
        let (first, second) = (input + 7 * MS, input + 7 * MS + t);
        sim.input(input);
        sim.read(before, true);
        sim.read(first, false);
        sim.read(second, false);
        sim.run(3 * SECOND);
        check(&sim, pacing, None);
        let shown = |c: u64| sim.sent.iter().find(|s| s.send.source.0 >= c).copied().unwrap_or_else(|| panic!("never shown"));
        let (a, b) = (shown(first), shown(second));
        assert_ne!(shown(before).send.source.0, before, "the avatar alone does not go out as a change");
        if window_ms == 0 {
            // Off: it waits for its reading like any other.
            assert_eq!((a.at.0, a.send.reason), (first + LAG + READ.min(CLASSIFY_WAIT_NS), SendReason::Change));
        } else {
            // On arrival, as `after_action`.
            assert_eq!((a.at.0, a.send.reason), (first + LAG, SendReason::AfterAction), "{window_ms} ms");
        }
        // The next picture is no action's first: it waits for the gap and is a plain change.
        assert_eq!(b.send.reason, SendReason::Change);
        assert!(b.at.since(a.at) >= pacing.min_gap_ns());
    }

    // A first picture that arrives after the window waits for its reading.
    let (mut sim, input, _) = input_after_steady(actions(100, 50));
    let late = input + 60 * MS;
    sim.input(input);
    sim.read(late, false);
    sim.run(3 * SECOND);
    let shown = sim.sent.iter().find(|s| s.send.source.0 == late).copied().unwrap_or_else(|| panic!("never shown"));
    assert_eq!((shown.at.0, shown.send.reason), (late + LAG + READ.min(CLASSIFY_WAIT_NS), SendReason::Change));
}

#[test]
fn any_input_step_holds_the_slot_and_opens_the_window_but_only_a_press_is_predicted() {
    let pacing = actions(DEFAULT_HOLD_STEADY_MS, 100);
    let (mut sim, step, t) = input_after_steady(pacing);
    // A wheel notch, noted as the real loop takes the hint; the page scrolls on the next composite.
    let scroll = step + 7 * MS;
    sim.run(step);
    sim.pacer.input_step(MonoTime(step));
    sim.injected.push(MonoTime(step));
    sim.read(scroll, false);
    sim.run(3 * SECOND);
    check(&sim, Pacing { base_fps: 10, ..pacing }, Some(t));
    let shown = sim.sent.iter().find(|s| s.send.source.0 == scroll).copied().unwrap_or_else(|| panic!("never shown"));
    assert_eq!((shown.at.0, shown.send.reason), (scroll + LAG, SendReason::AfterAction));
    assert!(sim.outcomes.is_empty() && sim.pacer.expect.is_none(), "a step predicts nothing");
}

#[test]
fn holding_the_slot_keeps_the_invariants_over_random_runs() {
    let mut rng = Rng(2026);
    for _ in 0..300 {
        let variable = rng.chance(20);
        let t = rng.range(hz(240.0), hz(30.0));
        let hold = [0, 50, 100, 250][usize::try_from(rng.range(0, 3)).unwrap_or(0)];
        let window = [0, 50, 100, 250][usize::try_from(rng.range(0, 3)).unwrap_or(0)];
        let max = [30, 30, 60, 120][usize::try_from(rng.range(0, 3)).unwrap_or(0)];
        let predict = u32::try_from(rng.range(0, 4)).unwrap_or(1);
        let pacing = Pacing { max_fps: max, predict_refreshes: predict, ..actions(hold, window) };
        let classify = rng.chance(50);
        let mut sim = Sim::new(pacing);
        sim.pacer.classify(classify);
        let busy = rng.range(10, 90);
        let mut c = rng.range(0, t);
        let end = 3 * SECOND;
        while c < end {
            if classify {
                // The avatar on every composite; the app changes on some.
                sim.read(c, !rng.chance(busy / 3));
            } else if rng.chance(busy) {
                sim.change(c);
            }
            c += if variable { rng.range(hz(144.0), hz(40.0)) } else { t * rng.range(1, 3) };
        }
        let mut at = rng.range(0, 50 * MS);
        while at < end {
            sim.input(at);
            at += rng.range(5 * MS, 400 * MS);
        }
        sim.run(end + SECOND);
        check(&sim, pacing, (!variable).then_some(t));
    }
}

#[test]
fn the_stream_level_is_chosen_for_video_max_fps() {
    let size = crate::CONTEXT_SIZE;
    let p = Pacing::default();
    assert_eq!((p.encoder_fps(), p.level(size)), (30, crate::nal::CONTEXT_LEVEL), "the default is the 30 fps level");
    // 1024 x 660 is 2,688 macroblocks: 80,640 a second at 30 fps fits 3.1 (108,000), 161,280 at
    // 60 fits 3.2 (216,000), 322,560 at 120 fits 4.2 (522,240), 645,120 at 240 fits 5.1 (983,040).
    for (max, level) in [(30, 31), (60, 32), (120, 42), (240, 51)] {
        let raised = Pacing { max_fps: max, ..p };
        assert_eq!((raised.encoder_fps(), raised.level(size)), (max, level), "{max} fps");
        assert_eq!(raised.level(size), crate::nal::level_for(size, max));
    }
    // The base rate never lowers it.
    assert_eq!(Pacing { base_fps: 10, max_fps: 60, ..p }.level(size), 32);
}

#[test]
fn send_reasons_name_themselves_for_the_trace() {
    for r in SendReason::ALL {
        assert_eq!(SendReason::parse(r.as_str()), Some(r));
    }
    assert_eq!(SendReason::ALL.map(SendReason::as_str), ["change", "after_action", "steady", "keyframe"]);
    assert_eq!(SendReason::parse("burst"), None);
    assert!(SendReason::Change.carries_change() && SendReason::AfterAction.carries_change());
    assert!(!SendReason::Steady.carries_change() && !SendReason::Keyframe.carries_change());
}

mod bench;
mod early;
