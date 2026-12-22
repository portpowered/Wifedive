//! Executor timing across native input, pacing and held-input work.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub use portos_desktop_contract::input_timing::StepTimes as InputTimes;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepTimes {
    pub input: InputTimes,
    /// Command injections only. LAT still includes cleanup in total native work.
    pub effect: EffectTimes,
    pub epoch: u64,
    /// Coarse tile only. Never retain the cursor position in a timing record.
    pub target: Option<u8>,
    pub ledger: Duration,
    pub pacing_requested: Duration,
    /// The command's injected steps one by one (cleanup releases are not logged).
    pub log: StepLog,
}

/// Most injected steps a command's timing keeps one by one; later ones are only counted.
pub const LOGGED_STEPS: usize = 8;

/// What an injected step did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    Move,
    ButtonDown,
    ButtonUp,
    Wheel,
    KeyDown,
    KeyUp,
    /// A character typed as a press and release.
    KeyTap,
    /// A run of text.
    Text,
    /// An explicit release of everything held.
    Release,
}

impl StepKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Move => "move",
            Self::ButtonDown => "button_down",
            Self::ButtonUp => "button_up",
            Self::Wheel => "wheel",
            Self::KeyDown => "key_down",
            Self::KeyUp => "key_up",
            Self::KeyTap => "key_tap",
            Self::Text => "text",
            Self::Release => "release",
        }
    }
}

/// One injected step: when the executor started it, when its first `SendInput` call started and
/// its last one returned (the sink call itself where the sink is not native), and when the step
/// was done (after the held-input ledger).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoggedStep {
    pub kind: StepKind,
    pub start: Instant,
    pub first_send: Option<Instant>,
    pub last_send: Option<Instant>,
    pub end: Instant,
    /// `SendInput` calls the step made.
    pub calls: u64,
    pub accepted: bool,
    /// When our own low-level hook started and finished handling the step's injected event,
    /// where it saw one during the step (see [`hook_seen`]).
    pub hook: Option<(Instant, Instant)>,
}

/// Which injected event our low-level hook saw last, for a step to find its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEdge {
    /// A button or key going down.
    Down,
    /// A button or key going up.
    Up,
    /// Pointer motion or the wheel.
    Other,
}

impl StepKind {
    /// The hook edge a step's (single) injected event has; `None` for steps that inject several
    /// kinds of event (a tapped key, text).
    #[must_use]
    pub const fn hook_edge(self) -> Option<HookEdge> {
        match self {
            Self::ButtonDown | Self::KeyDown => Some(HookEdge::Down),
            Self::ButtonUp | Self::KeyUp | Self::Release => Some(HookEdge::Up),
            Self::Move | Self::Wheel => Some(HookEdge::Other),
            Self::KeyTap | Self::Text => None,
        }
    }
}

/// The last injected event of each edge our hook handled: entered and left, in ns after
/// [`hook_origin`] plus one (0: none yet). Process-wide: there is one hook thread.
static HOOK_SEEN: [[AtomicU64; 2]; 3] = [const { [const { AtomicU64::new(0) }; 2] }; 3];

fn hook_origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

const fn hook_slot(edge: HookEdge) -> usize {
    match edge {
        HookEdge::Down => 0,
        HookEdge::Up => 1,
        HookEdge::Other => 2,
    }
}

/// Our hook handled an injected `edge` event from `entered` to `left` (called on the hook thread;
/// two atomic stores, no allocation).
pub fn hook_saw(edge: HookEdge, entered: Instant, left: Instant) {
    let origin = hook_origin();
    let ns = |at: Instant| u64::try_from(at.saturating_duration_since(origin).as_nanos()).unwrap_or(u64::MAX - 1) + 1;
    if let Some([e, l]) = HOOK_SEEN.get(hook_slot(edge)) {
        e.store(ns(entered), Ordering::Relaxed);
        l.store(ns(left), Ordering::Release);
    }
}

/// When our hook last handled an injected `edge` event, if it entered at or after `since` (a step
/// asks with its own start, so an earlier step's event is not taken for its own).
pub fn hook_seen(edge: HookEdge, since: Instant) -> Option<(Instant, Instant)> {
    let [e, l] = HOOK_SEEN.get(hook_slot(edge))?;
    let left = l.load(Ordering::Acquire);
    let entered = e.load(Ordering::Relaxed);
    if entered == 0 || left < entered {
        return None;
    }
    let origin = hook_origin();
    let at = |ns: u64| origin + Duration::from_nanos(ns - 1);
    Some((at(entered), at(left))).filter(|(entered, _)| *entered >= since)
}

/// A command's first [`LOGGED_STEPS`] injected steps, fixed-size.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StepLog {
    steps: [Option<LoggedStep>; LOGGED_STEPS],
    /// Steps after the first [`LOGGED_STEPS`].
    pub omitted: u64,
}

impl StepLog {
    pub fn push(&mut self, step: LoggedStep) {
        match self.steps.iter_mut().find(|s| s.is_none()) {
            Some(slot) => *slot = Some(step),
            None => self.omitted = self.omitted.saturating_add(1),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &LoggedStep> {
        self.steps.iter().flatten()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffectTimes {
    pub first_accepted: Option<Instant>,
    pub last_accepted: Option<Instant>,
    pub accepted: u64,
    pub rejected_steps: u64,
}

impl EffectTimes {
    pub fn record(&mut self, step: &InputTimes) {
        self.first_accepted = self.first_accepted.or(step.first_accepted);
        self.last_accepted = step.last_accepted.or(self.last_accepted);
        self.accepted += step.accepted;
        self.rejected_steps += step.rejected_steps;
    }
}

/// Power-of-two buckets of a [`Spread`]: bucket 0 holds 0, bucket `n` holds `2^(n-1)..2^n`,
/// the last everything above.
pub const SPREAD_BUCKETS: usize = 24;
/// A quantile is asked for in thousandths.
const PER_MILLE: u64 = 1000;
/// The highest shift of a `u64`: the last bucket's bound is `2^63 - 1`.
const LAST_BIT: usize = u64::BITS as usize - 1;

/// A distribution in power-of-two buckets with its exact count and maximum. Fixed-size.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Spread {
    pub count: u64,
    pub max: u64,
    pub buckets: [u64; SPREAD_BUCKETS],
}

impl Spread {
    /// The quantile `per_mille` / 1000: the upper bound of the bucket it falls in, at most the
    /// maximum. 0 when empty.
    #[must_use]
    pub fn quantile(&self, per_mille: u64) -> u64 {
        if self.count == 0 {
            return 0;
        }
        let rank = (self.count.saturating_mul(per_mille)).div_ceil(PER_MILLE).max(1);
        let mut seen = 0u64;
        for (i, n) in self.buckets.iter().enumerate() {
            seen = seen.saturating_add(*n);
            if seen >= rank {
                let upper = if i == 0 { 0 } else { (1u64 << i.min(LAST_BIT)) - 1 };
                return upper.min(self.max);
            }
        }
        self.max
    }
}

/// A [`Spread`] written from one thread (the hooks') and read from any, without locks.
#[derive(Debug, Default)]
pub struct AtomicSpread {
    count: AtomicU64,
    max: AtomicU64,
    buckets: [AtomicU64; SPREAD_BUCKETS],
}

impl AtomicSpread {
    pub fn record(&self, value: u64) {
        let bucket = usize::try_from(value.checked_ilog2().map_or(0, |n| n + 1)).unwrap_or(usize::MAX).min(SPREAD_BUCKETS - 1);
        if let Some(b) = self.buckets.get(bucket) {
            b.fetch_add(1, Ordering::Relaxed);
        }
        self.max.fetch_max(value, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> Spread {
        let mut buckets = [0; SPREAD_BUCKETS];
        for (out, b) in buckets.iter_mut().zip(&self.buckets) {
            *out = b.load(Ordering::Relaxed);
        }
        Spread { count: self.count.load(Ordering::Relaxed), max: self.max.load(Ordering::Relaxed), buckets }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_keeps_the_first_steps_and_counts_the_rest() {
        let now = Instant::now();
        let step = |kind| LoggedStep {
            kind,
            start: now,
            first_send: Some(now),
            last_send: Some(now),
            end: now,
            calls: 1,
            accepted: true,
            hook: None,
        };
        let mut log = StepLog::default();
        log.push(step(StepKind::Move));
        for _ in 0..LOGGED_STEPS + 2 {
            log.push(step(StepKind::Wheel));
        }
        assert_eq!(log.iter().count(), LOGGED_STEPS);
        assert_eq!(log.iter().next().map(|s| s.kind), Some(StepKind::Move));
        assert_eq!(log.omitted, 3);
        assert_eq!(StepKind::ButtonUp.as_str(), "button_up");
    }

    #[test]
    fn a_step_finds_the_injected_event_our_hook_handled_during_it() {
        // The origin is set by the first call that needs it; set before `before`, so it is not later than
        // `entered` (a time before the origin reads back as the origin, after a slow start).
        hook_origin();
        let before = Instant::now();
        let (entered, left) = (before + Duration::from_micros(10), before + Duration::from_micros(30));
        hook_saw(HookEdge::Other, entered, left);
        let seen = hook_seen(HookEdge::Other, before).unwrap();
        assert!(seen.0.saturating_duration_since(entered) < Duration::from_micros(1) && seen.1 >= seen.0);
        assert_eq!(hook_seen(HookEdge::Other, before + Duration::from_millis(1)), None, "an earlier step's event");
        assert_eq!(StepKind::ButtonDown.hook_edge(), Some(HookEdge::Down));
        assert_eq!(StepKind::Text.hook_edge(), None);
    }

    #[test]
    fn a_spread_reports_bucket_bounds_capped_at_its_exact_max() {
        let spread = AtomicSpread::default();
        assert_eq!(spread.snapshot().quantile(500), 0, "empty");
        for v in [0, 3, 3, 3, 3, 3, 3, 3, 3, 900] {
            spread.record(v);
        }
        let s = spread.snapshot();
        assert_eq!((s.count, s.max), (10, 900));
        assert_eq!(s.quantile(500), 3, "2..4 bucket");
        assert_eq!(s.quantile(900), 3);
        assert_eq!(s.quantile(990), 900, "the 512..1024 bucket, capped at the max");
        assert_eq!(s.quantile(1000), 900);
    }
}
