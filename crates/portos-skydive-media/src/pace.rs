//! Frame-paced sending: which captured picture goes out, and when. Pure: the capture thread tells
//! it each picture's composition time as the picture arrives and asks it with the current time.
//!
//! Windows Graphics Capture delivers a picture only when the display changed, stamped with the
//! refresh the compositor presents it at (`SystemRelativeTime`, QPC); capture turns that into the
//! composition time, a refresh earlier and never after the picture arrived
//! ([`crate::clock::composition_time`]). Decisions are made from those times, not from a
//! free-running timer or a refresh count:
//!
//! - **Change.** A picture that has not been sent goes out the moment it arrives once
//!   `1/max_fps` has passed since the last frame, whatever it carried; one that comes sooner is
//!   held, and the newest held picture goes out at the first slot after it. No two frames are ever
//!   closer than `1/max_fps` (30 fps by default, the rate the stream's level is chosen for).
//! - **Holding the slot after input.** For `hold_steady_ms` after the executor injects input (a
//!   click or a key press, [`FramePacer::input`], or any other step, [`FramePacer::input_step`]),
//!   a steady frame is held: the change the input should bring then finds the slot free and goes
//!   out the moment it arrives, provided `1/max_fps` has passed since the last frame. A held
//!   steady frame goes out just after the first composite to arrive once the window ends: at most
//!   `hold_steady_ms` and a refresh past its slot.
//! - **After an action.** The first picture composed after an input, if it arrives within
//!   `after_action_ms` of it, goes out without waiting for its change reading (see *Our own
//!   avatar*), as `after_action`: the picture most likely to show the action never waits for the
//!   reading. The `1/max_fps` gap still applies.
//! - **Steady.** If `1/base_fps` passes with nothing sent, the newest picture is sent again, so a
//!   still screen keeps a steady stream.
//! - **Phase lock.** Composition stamps fall on the display's refresh grid. The pacer learns the
//!   refresh period from successive stamps (folding gaps of several refreshes) and the delay
//!   from a composite to its arrival here. When a whole number of refreshes is (within 1/64) the
//!   slot period, or a few slot periods, a timed slot is placed just after a predicted arrival: a
//!   change composited there is sent with no wait. A slot is only ever moved later, by at most
//!   [`LOCK_SLEW_NS`], so it is never closer than the minimum gap. Variable refresh, and rates
//!   whose pattern is longer than four slots (144 Hz at 30 fps), leave the slots where the gaps
//!   put them.
//! - **Prediction.** When the executor injects a click or a key press, the change should first
//!   appear `predict_refreshes` composites after it (the next one by default). If
//!   the next steady slot falls up to one refresh before that composite and nothing changed since
//!   the last sent frame, that steady frame is postponed onto the predicted composite: at most one
//!   refresh, once per input, never for a frame that carries a change. Each input's outcome (did
//!   its first change land on the predicted composite) is reported once.
//! - **Our own avatar.** The pacer hears each picture's change reading
//!   ([`FramePacer::classified`]). While our avatar's window is on the display
//!   ([`FramePacer::classify`]), its tiles are left out of the readings, and a held picture whose
//!   reading, and that of every picture since the last sent frame, shows no changed tile is not a
//!   change: it goes out at the next steady slot as the newest picture. Noise below a tile's
//!   threshold outside the avatar does not make a picture a change. A held picture not read yet
//!   waits for its reading up to [`CLASSIFY_WAIT_NS`] after it arrived (never past the lock's
//!   slew), except an action's first picture (*After an action*); one sent before its reading came stays a
//!   change. A prediction then resolves on the first picture with a changed tile.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::clock::{MonoTime, NS_PER_MS, NS_PER_S};

/// `video_base_fps` by default: today's steady 30 fps stream.
pub const DEFAULT_BASE_FPS: u32 = 30;
/// `video_max_fps` by default: no more than the steady rate unless raised.
pub const DEFAULT_MAX_FPS: u32 = 30;
/// `video_predict_refreshes` by default: the next composite, the one the compositor starts at the
/// next vsync (composition times are a refresh before the vsync that shows the picture).
pub const DEFAULT_PREDICT_REFRESHES: u32 = 1;
/// `video_hold_steady_ms` by default: long enough for most clicks and key presses to show (a few
/// refreshes), short enough that a click with no visible effect costs the stream at most a
/// 133 ms gap at 30 fps.
pub const DEFAULT_HOLD_STEADY_MS: u32 = 100;
/// `video_after_action_ms` by default: off. Skipping the reading's wait lets a picture where only
/// the avatar redrew take the slot, so the input's real change waits a whole frame; with the slot
/// held after input, waiting the reading's up to 2 ms is faster.
pub const DEFAULT_AFTER_ACTION_MS: u32 = 0;
/// The frame rates a setting may ask for.
pub const FPS_RANGE: std::ops::RangeInclusive<u32> = 1..=240;
/// The prediction offsets a setting may ask for (0 turns prediction off).
pub const PREDICT_RANGE: std::ops::RangeInclusive<u32> = 0..=8;
/// The steady holds a setting may ask for, in milliseconds (0 turns it off).
pub const HOLD_STEADY_RANGE: std::ops::RangeInclusive<u32> = 0..=1_000;
/// The after-action windows a setting may ask for, in milliseconds (0 turns it off).
pub const AFTER_ACTION_RANGE: std::ops::RangeInclusive<u32> = 0..=1_000;

/// The most a locked slot moves later to land just after a composite.
pub const LOCK_SLEW_NS: u64 = 2 * NS_PER_MS;
/// While the avatar is on the display, a held picture's slot waits up to this long after the
/// picture arrived for its change reading, also when it arrived after the gap (with the slots
/// locked just after a composite's arrival, it mostly does). A picture whose reading shows no
/// changed tile then goes out at the steady slot; one with a changed tile at once. A frame can
/// thus come this much past the steady bound while the avatar is shown.
pub const CLASSIFY_WAIT_NS: u64 = LOCK_SLEW_NS;
/// A slot this soon after a predicted arrival already counts as just after it.
const LOCK_GUARD_NS: u64 = 2 * NS_PER_MS;
/// A slot is placed this long after the predicted arrival of a composite's picture (plus twice the
/// arrival delay's mean deviation, up to [`MAX_MARGIN_NS`]), so the picture is there when the slot
/// comes.
const MIN_MARGIN_NS: u64 = NS_PER_MS / 2;
const MAX_MARGIN_NS: u64 = 3 * NS_PER_MS;
/// The lock holds when some whole number of refreshes is within 1/64 of the slot period (or of
/// up to [`MAX_PATTERN`] slot periods).
const COMMENSURATE_DIVISOR: u64 = 64;
/// The most slots whose phases against the refresh grid the lock follows as one pattern.
const MAX_PATTERN: u64 = 4;
/// Refresh periods the estimate accepts: 500 Hz down to 20 Hz.
const MIN_REFRESH_NS: u64 = 2 * NS_PER_MS;
const MAX_REFRESH_NS: u64 = 50 * NS_PER_MS;
/// A gap of more refreshes than this says nothing reliable about the period, until a run of
/// [`LONG_BASELINE`] refreshes measured it precisely.
const MAX_FOLD: u64 = 8;
/// From a run this long the period is its span over its refresh count, precise enough to fold
/// gaps as long as the run (a still screen sends no composites).
const LONG_BASELINE: u64 = 32;
/// Inconsistent gaps in a row that make the estimate start over (the refresh rate changed).
const RESEED_OUTLIERS: u32 = 3;
/// Smoothing of the period, its jitter and the arrival delay (an average over about 8 frames).
const SMOOTHING: u64 = 8;
/// A gap more than 1/8 of a refresh off a whole number of refreshes is irregular (variable
/// refresh).
const OUTLIER_DIVISOR: u64 = 8;
/// Consistent gaps in a row that confirm a new estimate.
const CONFIRMING_GAPS: u32 = 4;
/// The refresh grid counts as stable when its jitter is within 1/64 of the period.
const STABLE_DIVISOR: u64 = 64;
/// A change within half a refresh of the predicted composite landed on it.
const HIT_DIVISOR: u64 = 2;
/// A prediction with no change this many refreshes after its composite is a miss.
const EXPECT_REFRESHES: u64 = 30;
/// Prediction outcomes kept until the capture thread takes them.
const OUTCOMES_KEPT: usize = 4;

/// The pacing settings (`video_base_fps`, `video_max_fps`, `video_predict_refreshes`,
/// `video_hold_steady_ms`, `video_after_action_ms`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pacing {
    pub base_fps: u32,
    pub max_fps: u32,
    pub predict_refreshes: u32,
    /// For this long after any injected input step (a click, a key press, a move, a wheel notch,
    /// an up), a steady frame is held so the change finds its slot free. 0 turns it off.
    pub hold_steady_ms: u32,
    /// The first picture composed after an input step goes out without waiting for its change
    /// reading if it arrives within this long of the input. 0 turns it off.
    pub after_action_ms: u32,
}

impl Default for Pacing {
    fn default() -> Self {
        Self {
            base_fps: DEFAULT_BASE_FPS,
            max_fps: DEFAULT_MAX_FPS,
            predict_refreshes: DEFAULT_PREDICT_REFRESHES,
            hold_steady_ms: DEFAULT_HOLD_STEADY_MS,
            after_action_ms: DEFAULT_AFTER_ACTION_MS,
        }
    }
}

impl Pacing {
    /// Why these settings cannot be used, if they cannot: each rate within [`FPS_RANGE`], the
    /// base no higher than the maximum, the prediction within [`PREDICT_RANGE`].
    #[must_use]
    pub fn problem(&self) -> Option<&'static str> {
        if !FPS_RANGE.contains(&self.base_fps) || !FPS_RANGE.contains(&self.max_fps) {
            Some("video_base_fps and video_max_fps must be from 1 to 240 frames a second")
        } else if self.base_fps > self.max_fps {
            Some("video_base_fps must not be higher than video_max_fps")
        } else if !PREDICT_RANGE.contains(&self.predict_refreshes) {
            Some("video_predict_refreshes must be from 0 to 8")
        } else if !HOLD_STEADY_RANGE.contains(&self.hold_steady_ms) {
            Some("video_hold_steady_ms must be from 0 to 1000")
        } else if !AFTER_ACTION_RANGE.contains(&self.after_action_ms) {
            Some("video_after_action_ms must be from 0 to 1000")
        } else {
            None
        }
    }

    /// The most frames a second the stream carries (`max_fps`, never below `base_fps`): the
    /// encoder's nominal rate, and the rate its level is chosen for ([`Self::level`]).
    #[must_use]
    pub fn encoder_fps(&self) -> u32 {
        self.max_fps.max(self.base_fps)
    }

    /// The H.264 level (`level_idc`) of a stream of `size` pictures: the lowest whose macroblock
    /// rate takes them at [`Self::encoder_fps`], so a raised `video_max_fps` stays in spec.
    #[must_use]
    pub fn level(&self, size: crate::Size) -> u8 {
        crate::nal::level_for(size, self.encoder_fps())
    }

    /// The shortest gap between two sent frames.
    #[must_use]
    pub fn min_gap_ns(&self) -> u64 {
        NS_PER_S / u64::from(self.max_fps.max(self.base_fps).max(1))
    }

    /// The longest a running stream goes without a frame (before the lock's slew and a
    /// prediction's postponement).
    #[must_use]
    pub fn base_gap_ns(&self) -> u64 {
        NS_PER_S / u64::from(self.base_fps.max(1))
    }
}

/// The latest input the executor injected, for the capture thread: the input lane notes it, the
/// capture thread takes it at its next step, before it paces. A click or a key press (a button or
/// key down, a character, typed text) is predicted and opens the after-action window; any other
/// step (a move, a wheel notch, a button or key up) only opens the window.
#[derive(Debug, Default)]
pub struct InputHint {
    press: AtomicU64,
    step: AtomicU64,
}

impl InputHint {
    /// An input expected to change the screen is injected at `at`.
    pub fn note(&self, at: MonoTime) {
        self.press.store(at.0.max(1), Ordering::Release);
    }

    /// Another input step (a move, a wheel notch, a button or key up) is injected at `at`.
    pub fn note_step(&self, at: MonoTime) {
        self.step.store(at.0.max(1), Ordering::Release);
    }

    /// The latest click or key press noted since the last take.
    pub fn take(&self) -> Option<MonoTime> {
        let at = self.press.swap(0, Ordering::AcqRel);
        (at != 0).then_some(MonoTime(at))
    }

    /// The latest other input step noted since the last take.
    pub fn take_step(&self) -> Option<MonoTime> {
        let at = self.step.swap(0, Ordering::AcqRel);
        (at != 0).then_some(MonoTime(at))
    }
}

/// Why a frame was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SendReason {
    /// A picture capture delivered that had not been sent: as it arrived, or when the `1/max_fps`
    /// gap (or its reading) let it.
    Change,
    /// The first picture composed after an injected input, arrived within the after-action window
    /// ([`Pacing::after_action_ms`]), sent without waiting for its change reading.
    AfterAction,
    /// The newest picture again (or a picture only our avatar changed), to keep the stream steady.
    Steady,
    /// A steady slot that carried a forced IDR (the first frame, after an inspect, a display
    /// change, a new encoder, PLI/FIR). Set by the scheduler; a change carrying an IDR keeps its
    /// own reason.
    Keyframe,
}

impl SendReason {
    /// Every reason, in the order the timeline lists them.
    pub const ALL: [Self; 4] = [Self::Change, Self::AfterAction, Self::Steady, Self::Keyframe];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Change => "change",
            Self::AfterAction => "after_action",
            Self::Steady => "steady",
            Self::Keyframe => "keyframe",
        }
    }

    /// The reason a trace row names (`send_reason`).
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.as_str() == name)
    }

    /// The frame carries a picture that changed the screen (not a steady repeat).
    #[must_use]
    pub const fn carries_change(self) -> bool {
        matches!(self, Self::Change | Self::AfterAction)
    }
}

/// A frame to send now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacedFrame {
    pub reason: SendReason,
    /// The composition time of the picture to send.
    pub source: MonoTime,
    /// When it was due.
    pub due: MonoTime,
    /// A steady slot moved onto a predicted composite.
    pub postponed: bool,
}

/// Whether an input's first change landed on the composite predicted for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prediction {
    /// When the input was injected.
    pub input: MonoTime,
    /// The composite predicted for its first change.
    pub composite: MonoTime,
    pub hit: bool,
    /// The first change's composition time minus the predicted composite, when there was one.
    pub offset_ns: Option<i64>,
    /// A steady slot was postponed for this input.
    pub postponed: bool,
}

/// The display's refresh grid, as the composition stamps show it.
#[derive(Debug, Clone, Copy, Default)]
struct Refresh {
    /// The period; 0 until two stamps gave one.
    period: u64,
    jitter: u64,
    last: Option<MonoTime>,
    /// From a composite to its picture's arrival here, and its mean deviation.
    lag: Option<u64>,
    lag_deviation: u64,
    /// The composite a run of consistent gaps started at, and how many refreshes it spans.
    anchor: (MonoTime, u64),
    /// Inconsistent gaps in a row, and consistent ones since the estimate last changed course.
    outliers: u32,
    run: u32,
}

const fn smooth(old: u64, new: u64) -> u64 {
    (old * (SMOOTHING - 1) + new) / SMOOTHING
}

impl Refresh {
    fn observe(&mut self, composed: MonoTime, arrived: MonoTime) {
        let delay = arrived.0.saturating_sub(composed.0);
        if let Some(lag) = self.lag {
            self.lag_deviation = smooth(self.lag_deviation, delay.abs_diff(lag));
        }
        self.lag = Some(self.lag.map_or(delay, |lag| smooth(lag, delay)));
        let Some(previous) = self.last else {
            self.last = Some(composed);
            self.anchor = (composed, 0);
            return;
        };
        if composed <= previous {
            return;
        }
        self.last = Some(composed);
        let gap = composed.since(previous);
        let t = self.period;
        // Unknown, or a gap clearly shorter than the estimate: a faster refresh (or a variable one).
        if t == 0 || gap + t / OUTLIER_DIVISOR < t {
            // A long first gap is a few refreshes: guess the fewest that fit, and let a later gap
            // that does not fit a whole number of them divide the guess.
            if gap >= MIN_REFRESH_NS {
                self.reseed(gap / gap.div_ceil(MAX_REFRESH_NS));
            }
            self.anchor = (composed, 0);
            return;
        }
        let k = (gap + t / 2) / t;
        // Many refreshes fold reliably only once a long run of them pinned the period down.
        if k > MAX_FOLD.max(self.anchor.1) {
            self.anchor = (composed, 0);
            return;
        }
        let residual = gap.abs_diff(k * t);
        if residual * OUTLIER_DIVISOR <= t {
            self.outliers = 0;
            self.run = self.run.saturating_add(1);
            self.jitter = smooth(self.jitter, residual);
            self.anchor.1 += k;
            self.period = if self.anchor.1 >= LONG_BASELINE { composed.since(self.anchor.0) / self.anchor.1 } else { smooth(t, gap / k) };
        } else if let Some(sub) = (2..=MAX_PATTERN).map(|j| t / j).find(|&sub| {
            let k = (gap + sub / 2) / sub;
            sub >= MIN_REFRESH_NS && gap.abs_diff(k * sub) * OUTLIER_DIVISOR <= sub
        }) {
            // Changes came every few refreshes: the grid is a fraction of the estimate.
            self.reseed(sub);
            self.anchor = (composed, 0);
        } else {
            self.jitter = smooth(self.jitter, t);
            self.anchor = (composed, 0);
            self.run = 0;
            self.outliers += 1;
            if self.outliers >= RESEED_OUTLIERS && gap <= MAX_REFRESH_NS {
                self.reseed(gap);
            }
        }
    }

    /// Starts over from one gap: unlocked until [`CONFIRMING_GAPS`] confirm it.
    fn reseed(&mut self, gap: u64) {
        self.period = gap;
        self.jitter = 0;
        self.outliers = 0;
        self.run = 0;
    }

    fn stable(&self) -> bool {
        self.period > 0 && self.run >= CONFIRMING_GAPS && self.jitter * STABLE_DIVISOR <= self.period && self.last.is_some()
    }

    /// From a composite to the slot that should carry it.
    fn arrival_delay(&self) -> Option<u64> {
        Some(self.lag? + (MIN_MARGIN_NS + 2 * self.lag_deviation).min(MAX_MARGIN_NS))
    }

    /// When the picture of the latest composite is there to send.
    fn arrival_base(&self) -> Option<i128> {
        Some(i128::from(self.last?.0) + i128::from(self.arrival_delay()?))
    }

    /// How long after the latest predicted arrival at or before `x` it is.
    fn phase(&self, x: MonoTime) -> Option<u64> {
        if !self.stable() {
            return None;
        }
        let t = i128::from(self.period);
        u64::try_from((i128::from(x.0) - self.arrival_base()?).rem_euclid(t)).ok()
    }

    /// The first moment at or after `x` just after a predicted arrival (`x` itself within
    /// [`LOCK_GUARD_NS`] of one, or with no stable grid): later by less than a refresh.
    fn after_arrival(&self, x: MonoTime) -> MonoTime {
        match self.phase(x) {
            Some(off) if off > LOCK_GUARD_NS.min(self.period / 2) => x.add_ns(self.period - off),
            _ => x,
        }
    }

    /// The next composite at or after `x` (its composition time, not its arrival).
    fn next_composite(&self, x: MonoTime) -> Option<MonoTime> {
        if !self.stable() {
            return None;
        }
        let t = i128::from(self.period);
        let ahead = (i128::from(self.last?.0) - i128::from(x.0)).rem_euclid(t);
        u64::try_from(i128::from(x.0) + ahead).ok().map(MonoTime)
    }

    /// The slot for `nominal` with slots `period` apart: just after a predicted arrival when the
    /// grid is stable and commensurate with the period, else `nominal`. When the slot period is
    /// not a whole number of refreshes but `m` slots are (75 Hz at 30 fps: 2 slots, 5 refreshes),
    /// the slots repeat `m` phases a refresh apart over `m`, and one of them is put just after an
    /// arrival.
    fn lock(&self, nominal: MonoTime, period: u64) -> MonoTime {
        let t = self.period;
        if t == 0 {
            return nominal;
        }
        let commensurate = |m: u64| {
            let span = m * period;
            let k = (span + t / 2) / t;
            k > 0 && (k * t).abs_diff(span) * COMMENSURATE_DIVISOR <= span
        };
        let Some(off) = self.phase(nominal) else { return nominal };
        if let Some(m) = (1..=MAX_PATTERN).find(|&m| commensurate(m)) {
            let sub = t / m;
            let off = off % sub;
            if off > LOCK_GUARD_NS.min(sub / 2) {
                return nominal.add_ns((sub - off).min(LOCK_SLEW_NS));
            }
        } else if t - off <= LOCK_SLEW_NS {
            // No pattern to follow, but a slot just before an arrival would miss it by a hair.
            return nominal.add_ns(t - off);
        }
        nominal
    }
}

/// What an injected input is expected to change.
#[derive(Debug, Clone, Copy)]
struct Expect {
    injected: MonoTime,
    /// The predicted composite (composition time) and when its picture should arrive here.
    composite: MonoTime,
    arrival: MonoTime,
    period: u64,
    postponed: bool,
}

/// The frame pacer of the context stream.
#[derive(Debug, Clone)]
pub struct FramePacer {
    min_gap: u64,
    base_gap: u64,
    predict: u32,
    last_sent: Option<MonoTime>,
    /// The newest picture not yet sent: its composition time and when it arrived.
    held: Option<(MonoTime, MonoTime)>,
    newest: Option<MonoTime>,
    refresh: Refresh,
    expect: Option<Expect>,
    /// Outcomes not taken yet, oldest first (two inputs can resolve in one step).
    outcomes: VecDeque<Prediction>,
    /// The pending slot is already past its steady time for an input a newer one replaced.
    late_slot: bool,
    /// The avatar is on the display: pictures are classified by their change readings
    /// ([`Self::classified`]).
    classify: bool,
    /// The picture the last sent frame carried: readings of it and older pictures are of frames
    /// already sent.
    sent_source: Option<MonoTime>,
    /// Since the last sent frame, a picture's reading showed a changed tile.
    noisy: bool,
    /// How long after an input a steady frame is held (0: never).
    hold_steady: u64,
    /// How long after an input its first picture may arrive and still skip its reading's wait
    /// (0: never).
    after_action: u64,
    /// The latest input step the executor injected.
    last_input: Option<MonoTime>,
    /// The latest input step no picture composed after it arrived for yet.
    pending_input: Option<MonoTime>,
    /// The first picture composed after an input, when it arrived within the after-action window.
    action_picture: Option<MonoTime>,
}

impl FramePacer {
    #[must_use]
    pub fn new(pacing: Pacing) -> Self {
        Self {
            min_gap: pacing.min_gap_ns(),
            base_gap: pacing.base_gap_ns(),
            predict: pacing.predict_refreshes,
            last_sent: None,
            held: None,
            newest: None,
            refresh: Refresh::default(),
            expect: None,
            outcomes: VecDeque::with_capacity(OUTCOMES_KEPT),
            late_slot: false,
            classify: false,
            sent_source: None,
            noisy: false,
            hold_steady: u64::from(pacing.hold_steady_ms) * NS_PER_MS,
            after_action: u64::from(pacing.after_action_ms) * NS_PER_MS,
            last_input: None,
            pending_input: None,
            action_picture: None,
        }
    }

    /// The picture composed at `composed` is the first after an input and arrived within the
    /// after-action window: it skips its reading's wait.
    fn after_action(&self, composed: MonoTime) -> bool {
        self.action_picture == Some(composed)
    }

    /// When a steady frame due at `steady` goes out instead, held for the change of an input:
    /// the end of the hold after the latest input, if the slot falls before it, never more than
    /// the hold past the slot; then just after the next composite's arrival (less than a refresh
    /// later), so the frames after it stay on the composites like locked slots.
    fn held_steady(&self, steady: MonoTime) -> Option<MonoTime> {
        let input = self.last_input.filter(|_| self.hold_steady > 0)?;
        (steady <= input.add_ns(self.hold_steady)).then(|| self.refresh.after_arrival(steady.min(input).add_ns(self.hold_steady)))
    }

    /// Whether our avatar's window is on the display. While it is, a prediction waits for a
    /// reading with a changed tile instead of resolving on arrival, and a picture whose readings
    /// show no changed tile is not a change.
    pub fn classify(&mut self, on: bool) {
        self.classify = on;
    }

    /// The change reading of the picture composed at `composed`, oldest first: whether it was
    /// still (no tile outside the avatar's changed, [`crate::change::Change::still`]). A held
    /// picture that, with every picture since the last sent frame, was still is no longer a change.
    pub fn classified(&mut self, composed: MonoTime, still: bool) {
        if self.classify && !still {
            self.first_change(composed);
        }
        if self.sent_source.is_some_and(|s| composed <= s) {
            return;
        }
        self.noisy |= !still;
        if self.classify && !self.noisy && self.held.is_some_and(|(c, _)| c == composed) {
            self.held = None;
        }
    }

    /// The display's refresh period as the pacer sees it, once it is stable.
    #[must_use]
    pub fn refresh_ns(&self) -> Option<u64> {
        self.refresh.stable().then_some(self.refresh.period)
    }

    /// A picture composed at `composed` arrived from capture at `now`.
    pub fn arrived(&mut self, composed: MonoTime, now: MonoTime) {
        if self.newest.is_some_and(|n| composed <= n) {
            return;
        }
        self.refresh.observe(composed, now);
        self.newest = Some(composed);
        self.held = Some((composed, now));
        if let Some(at) = self.pending_input
            && composed >= at
        {
            self.pending_input = None;
            if now >= at && now.since(at) <= self.after_action {
                self.action_picture = Some(composed);
            }
        }
        if !self.classify {
            self.first_change(composed);
        }
    }

    /// A picture composed at `composed` changed the screen: the prediction of an input before it
    /// resolves.
    fn first_change(&mut self, composed: MonoTime) {
        if let Some(e) = self.expect
            && composed > e.injected
        {
            let offset = i128::from(composed.0) - i128::from(e.composite.0);
            let hit = offset.unsigned_abs() <= u128::from(e.period / HIT_DIVISOR);
            self.resolve(Prediction {
                input: e.injected,
                composite: e.composite,
                hit,
                offset_ns: i64::try_from(offset).ok(),
                postponed: e.postponed,
            });
        }
    }

    /// The executor is about to inject a click or a key press at `at`. Holds the steady slot and
    /// opens the after-action window ([`Self::input_step`]), and predicts the composite it should first show on, when the refresh grid is known
    /// and prediction is on. An earlier prediction that saw no change yet is a miss.
    pub fn input(&mut self, at: MonoTime) {
        self.input_step(at);
        if matches!(self.due(), Some((_, true))) && self.steady().is_some_and(|s| s < at) {
            self.late_slot = true;
        }
        if let Some(e) = self.expect {
            self.resolve(Prediction { input: e.injected, composite: e.composite, hit: false, offset_ns: None, postponed: e.postponed });
        }
        if self.predict == 0 {
            return;
        }
        let (Some(next), Some(delay)) = (self.refresh.next_composite(at), self.refresh.arrival_delay()) else { return };
        let period = self.refresh.period;
        let composite = next.add_ns(period * u64::from(self.predict - 1));
        let arrival = composite.add_ns(delay);
        self.expect = Some(Expect { injected: at, composite, arrival, period, postponed: false });
    }

    /// The executor injected another input step at `at` (a move, a wheel notch, a button or key
    /// up): holds the steady slot, and opens the after-action window for the first picture
    /// composed after it. Predicts nothing.
    pub fn input_step(&mut self, at: MonoTime) {
        if self.last_input.is_some_and(|last| last > at) {
            return;
        }
        self.last_input = Some(at);
        if self.after_action > 0 {
            self.pending_input = Some(at);
        }
    }

    /// The oldest resolved prediction not taken yet, once.
    pub fn take_prediction(&mut self) -> Option<Prediction> {
        self.outcomes.pop_front()
    }

    fn resolve(&mut self, p: Prediction) {
        self.expect = None;
        if self.outcomes.len() == OUTCOMES_KEPT {
            self.outcomes.pop_front();
        }
        self.outcomes.push_back(p);
    }

    /// A prediction whose composite passed long ago without a change is a miss.
    fn expire(&mut self, now: MonoTime) {
        if let Some(e) = self.expect
            && now.0 > e.composite.0.saturating_add(e.period * EXPECT_REFRESHES)
        {
            self.resolve(Prediction { input: e.injected, composite: e.composite, hit: false, offset_ns: None, postponed: e.postponed });
        }
    }

    /// The steady slot after the last sent frame.
    fn steady(&self) -> Option<MonoTime> {
        let last = self.last_sent?;
        Some(self.refresh.lock(last.add_ns(self.base_gap), self.base_gap))
    }

    /// When the next frame is due, and whether it is later than the steady slot for a
    /// prediction. `None` until a picture arrived.
    fn due(&self) -> Option<(MonoTime, bool)> {
        let (Some(last), Some(steady)) = (self.last_sent, self.steady()) else {
            return self.held.map(|_| (MonoTime(0), false));
        };
        if let Some((composed, arrived)) = self.held {
            // Not read yet, and maybe still: a moment for its reading, unless it is an action's
            // first picture.
            let wait = self.classify && !self.noisy && !self.after_action(composed);
            let read = if wait { arrived.add_ns(CLASSIFY_WAIT_NS) } else { arrived };
            let gap_end = last.add_ns(self.min_gap);
            if arrived >= gap_end {
                // Later than the steady slot only while a postponed one waited.
                return Some((read, arrived > steady));
            }
            return Some((self.refresh.lock(gap_end, self.min_gap).max(read), false));
        }
        self.newest?;
        // Postpone onto the predicted composite: once, and by no more than a refresh past the
        // steady gap.
        let slot = match self.expect {
            Some(e) if !e.postponed && e.arrival > steady && e.arrival <= last.add_ns(self.base_gap + e.period + LOCK_GUARD_NS) => {
                (e.arrival.min(last.add_ns(self.base_gap + e.period)), true)
            }
            _ => (steady, false),
        };
        // Held after an input, so its change finds the slot free.
        match self.held_steady(steady) {
            Some(until) if until > slot.0 => Some((until, false)),
            _ => Some(slot),
        }
    }

    /// When the next frame is due (`MonoTime(0)`: now), or `None` until a picture arrived.
    #[must_use]
    pub fn next_due(&self) -> Option<MonoTime> {
        self.due().map(|(at, _)| at)
    }

    /// The frame to send at `now`, if one is due. Nothing changes until [`Self::sent`].
    pub fn poll(&mut self, now: MonoTime) -> Option<PacedFrame> {
        self.expire(now);
        let (due, postponed) = self.due()?;
        if now < due {
            return None;
        }
        let (reason, source) = match self.held {
            Some((composed, _)) if self.after_action(composed) => (SendReason::AfterAction, composed),
            Some((composed, _)) => (SendReason::Change, composed),
            None => (SendReason::Steady, self.newest?),
        };
        Some(PacedFrame { reason, source, due, postponed: postponed || self.late_slot })
    }

    /// `send` went to the encoder at `now`.
    pub fn sent(&mut self, send: PacedFrame, now: MonoTime) {
        self.last_sent = Some(now);
        self.late_slot = false;
        self.sent_source = Some(send.source);
        self.noisy = false;
        if send.reason.carries_change() && self.held.is_some_and(|(c, _)| c <= send.source) {
            self.held = None;
        }
        if send.postponed
            && let Some(e) = &mut self.expect
        {
            e.postponed = true;
        }
    }

    /// `send` was polled but not taken (no free encoder surface, or no picture): its slot is
    /// used up, and a changed picture it carried is held again, for the next slot.
    pub fn put_back(&mut self, send: PacedFrame) {
        self.late_slot = false;
        if send.reason.carries_change() && self.held.is_none() && self.newest == Some(send.source) {
            self.held = Some((send.source, send.due));
            // Still a change that waits, whatever the avatar does meanwhile.
            self.noisy = true;
        }
    }
}

#[cfg(test)]
mod tests;
