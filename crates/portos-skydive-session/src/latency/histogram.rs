use super::Percentiles;

const BUCKETS: usize = 132;
const SUB_BUCKET_BITS: u32 = 2;
const SUB_BUCKETS: u64 = 1 << SUB_BUCKET_BITS;
const PERCENT: u64 = 100;
const MEDIAN: u64 = 50;
const P90: u64 = 90;
const P95: u64 = 95;
const P99: u64 = 99;

fn bucket(us: u64) -> usize {
    let exp = us.checked_ilog2().unwrap_or(0).saturating_sub(SUB_BUCKET_BITS);
    let bin = (us >> exp).saturating_add(u64::from(exp) * SUB_BUCKETS);
    usize::try_from(bin).unwrap_or(usize::MAX).min(BUCKETS - 1)
}
/// Four buckets per power of two at durations above 4 µs, with an exact running maximum.
#[derive(Debug, Clone)]
pub(super) struct Histogram {
    bins: [u64; BUCKETS],
    count: u64,
    max: u64,
}

impl Default for Histogram {
    fn default() -> Self {
        Self { bins: [0; BUCKETS], count: 0, max: 0 }
    }
}

impl Histogram {
    pub fn record(&mut self, us: u64) {
        self.add(bucket(us), 1);
        self.max = self.max.max(us);
    }

    fn add(&mut self, bin: usize, count: u64) {
        if let Some(n) = self.bins.get_mut(bin) {
            *n = n.saturating_add(count);
            self.count = self.count.saturating_add(count);
        }
    }

    fn percentile(&self, pct: u64) -> u64 {
        let rank = self.count.saturating_mul(pct).div_ceil(PERCENT);
        let mut n = 0u64;
        for (bin, count) in self.bins.iter().enumerate() {
            n = n.saturating_add(*count);
            if n >= rank && *count > 0 {
                let bin = u64::try_from(bin).unwrap_or(0);
                let exp = u32::try_from(bin.saturating_sub(SUB_BUCKETS) / SUB_BUCKETS).unwrap_or(0);
                let base = bin.saturating_sub(u64::from(exp) * SUB_BUCKETS);
                return ((base + 1) << exp).saturating_sub(1).min(self.max);
            }
        }
        0
    }

    pub fn merge_steps(&mut self, timing: &portos_skydive_input::timing::InputTimes) {
        for (power, n) in timing.histogram.iter().copied().enumerate().filter(|(_, n)| *n != 0) {
            let upper = ((1u64 << power) - 1).min(timing.max_step_us);
            self.add(bucket(upper), n);
        }
        self.max = self.max.max(timing.max_step_us);
    }

    pub fn summary(&self) -> Percentiles {
        Percentiles {
            count: self.count,
            p50_us: self.percentile(MEDIAN),
            p90_us: self.percentile(P90),
            p95_us: self.percentile(P95),
            p99_us: self.percentile(P99),
            max_us: self.max,
        }
    }
}
