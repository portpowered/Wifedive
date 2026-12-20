//! The display's refresh grid, learned from the composition stamps, and the slots locked to it.

use super::{
    COMMENSURATE_DIVISOR, CONFIRMING_GAPS, LOCK_GUARD_NS, LOCK_SLEW_NS, LONG_BASELINE, MAX_FOLD, MAX_MARGIN_NS, MAX_PATTERN,
    MAX_REFRESH_NS, MIN_MARGIN_NS, MIN_REFRESH_NS, OUTLIER_DIVISOR, RESEED_OUTLIERS, SMOOTHING, STABLE_DIVISOR,
};
use crate::clock::MonoTime;
/// The display's refresh grid, as the composition stamps show it.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Refresh {
    /// The period; 0 until two stamps gave one.
    pub(super) period: u64,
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
    /// Stamps set aside off a stable grid ([`Self::off_grid`]), and on-grid gaps since the last.
    set_aside: u32,
    clean: u32,
}

const fn smooth(old: u64, new: u64) -> u64 {
    (old * (SMOOTHING - 1) + new) / SMOOTHING
}

impl Refresh {
    pub(super) fn observe(&mut self, composed: MonoTime, arrived: MonoTime) {
        if self.off_grid(composed) {
            return;
        }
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

    /// Whether the stamp `composed` is set aside: off a stable grid's phase, as a picture stamped
    /// off the composites would be (Desktop Duplication's pointer-only pictures do not come here:
    /// [`super::FramePacer::pointer_arrived`]). It then moves neither the period, its jitter, the
    /// grid's phase nor the arrival delay. The phase is extrapolated over the gap, so the period's
    /// error grows with it: the tolerance grows by twice the jitter a refresh, and a gap too long
    /// for it to say anything is not judged. [`RESEED_OUTLIERS`] of them before [`CONFIRMING_GAPS`]
    /// on-grid gaps clear the count are a real change (a new rate, or a variable one), and the last
    /// is observed as before.
    fn off_grid(&mut self, composed: MonoTime) -> bool {
        let Some(last) = self.last.filter(|&l| self.stable() && composed > l) else { return false };
        let (gap, t) = (composed.since(last), self.period);
        let k = (gap + t / 2) / t;
        let tolerance = (t / OUTLIER_DIVISOR).saturating_add(k.saturating_mul(2 * self.jitter));
        if tolerance >= t / 2 {
            return false;
        }
        if k > 0 && gap.abs_diff(k * t) <= tolerance {
            self.clean += 1;
            if self.clean >= CONFIRMING_GAPS {
                self.set_aside = 0;
            }
            return false;
        }
        self.clean = 0;
        self.set_aside += 1;
        if self.set_aside >= RESEED_OUTLIERS {
            self.set_aside = 0;
            return false;
        }
        true
    }

    /// Starts over from one gap: unlocked until [`CONFIRMING_GAPS`] confirm it.
    fn reseed(&mut self, gap: u64) {
        self.period = gap;
        self.jitter = 0;
        self.outliers = 0;
        self.run = 0;
    }

    pub(super) fn stable(&self) -> bool {
        self.period > 0 && self.run >= CONFIRMING_GAPS && self.jitter * STABLE_DIVISOR <= self.period && self.last.is_some()
    }

    /// From a composite to the slot that should carry it.
    pub(super) fn arrival_delay(&self) -> Option<u64> {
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
    pub(super) fn after_arrival(&self, x: MonoTime) -> MonoTime {
        match self.phase(x) {
            Some(off) if off > LOCK_GUARD_NS.min(self.period / 2) => x.add_ns(self.period - off),
            _ => x,
        }
    }

    /// The next composite at or after `x` (its composition time, not its arrival).
    pub(super) fn next_composite(&self, x: MonoTime) -> Option<MonoTime> {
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
    pub(super) fn lock(&self, nominal: MonoTime, period: u64) -> MonoTime {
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

#[cfg(test)]
impl Refresh {
    /// The latest composite observed.
    pub(super) fn last(&self) -> Option<MonoTime> {
        self.last
    }
}
