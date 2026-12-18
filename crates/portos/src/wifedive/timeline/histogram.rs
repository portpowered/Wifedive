//! A latency distribution as a small inline SVG: a histogram with markers at avg, median, p90 and p95.

use std::fmt::Write as _;

use super::report::esc;
use super::stats::Row;

const WIDTH: f64 = 340.0;
const HEIGHT: f64 = 176.0;
const LEFT: f64 = 30.0;
const RIGHT: f64 = 14.0;
/// Room above the bars for one marker label per row.
const TOP: f64 = 50.0;
const BOTTOM: f64 = 30.0;
const MARKER_ROW: f64 = 11.0;
const MARKER_PAD: f64 = 3.0;
const TICK_LABEL_DROP: f64 = 13.0;
const CAPTION_DROP: f64 = 26.0;
const BINS: usize = 24;
/// Above this max / min the axis is logarithmic, so a long tail does not squash the body.
const LOG_RATIO: f64 = 20.0;
/// The smallest value a log axis shows; anything below sits in the first bin.
const LOG_FLOOR_MS: f64 = 0.1;
/// Headroom over the largest value on a linear axis.
const HEADROOM: f64 = 1.05;
const MAX_TICKS: f64 = 5.0;
/// More than enough linear ticks: [`MAX_TICKS`] steps and the ends.
const TICK_LIMIT: u32 = 8;
const MS_PER_S: f64 = 1000.0;
/// Log decades few enough that 2 and 5 also get ticks.
const FEW_DECADES: f64 = 2.0;
const NICE: [f64; 3] = [1.0, 2.0, 5.0];
const BAR_GAP: f64 = 1.0;
const HALF: f64 = 0.5;

/// The markers drawn on every distribution: name, colour.
pub const MARKERS: [(&str, &str); 4] = [("avg", "#1d1d1f"), ("median", "#8e8e93"), ("p90", "#ff9f0a"), ("p95", "#ff375f")];

enum Scale {
    Linear(f64, f64),
    Log(f64, f64),
}

impl Scale {
    /// `values` finite, sorted and not empty.
    fn of(values: &[f64]) -> Self {
        let (min, max) = (values.first().copied().unwrap_or(0.0), values.last().copied().unwrap_or(0.0));
        let floor = min.max(LOG_FLOOR_MS);
        if max / floor > LOG_RATIO {
            let lo = 10f64.powf(floor.log10().floor());
            let hi = 10f64.powf(max.log10().ceil());
            return Self::Log(lo, if hi > lo { hi } else { lo * 10.0 });
        }
        let lo = min.min(0.0);
        let hi = nice_step((max * HEADROOM - lo) / MAX_TICKS) * MAX_TICKS + lo;
        Self::Linear(lo, if hi > lo { hi } else { lo + 1.0 })
    }

    /// Where `v` falls, 0 at the left end and 1 at the right, clamped.
    fn frac(&self, v: f64) -> f64 {
        let f = match *self {
            Self::Linear(lo, hi) => (v - lo) / (hi - lo),
            Self::Log(lo, hi) => (v.max(lo).log10() - lo.log10()) / (hi.log10() - lo.log10()),
        };
        f.clamp(0.0, 1.0)
    }

    fn at(&self, frac: f64) -> f64 {
        match *self {
            Self::Linear(lo, hi) => lo + frac * (hi - lo),
            Self::Log(lo, hi) => 10f64.powf(lo.log10() + frac * (hi.log10() - lo.log10())),
        }
    }

    fn ticks(&self) -> Vec<f64> {
        match *self {
            Self::Linear(lo, hi) => {
                let step = nice_step((hi - lo) / MAX_TICKS);
                let first = (lo / step).ceil();
                (0..TICK_LIMIT).map(|i| (first + f64::from(i)) * step).take_while(|t| *t <= hi * (1.0 + f64::EPSILON)).collect()
            }
            Self::Log(lo, hi) => {
                let few = hi.log10() - lo.log10() <= FEW_DECADES;
                let mut ticks = Vec::new();
                let mut decade = lo;
                while decade <= hi * (1.0 + f64::EPSILON) {
                    ticks.extend(
                        NICE.iter()
                            .enumerate()
                            .filter(|(i, _)| few || *i == 0)
                            .map(|(_, m)| m * decade)
                            .filter(|t| *t <= hi * (1.0 + f64::EPSILON)),
                    );
                    decade *= 10.0;
                }
                ticks
            }
        }
    }
}

/// The smallest 1, 2 or 5 × 10ⁿ at least `least`.
fn nice_step(least: f64) -> f64 {
    if least <= 0.0 || !least.is_finite() {
        return 1.0;
    }
    let decade = 10f64.powf(least.log10().floor());
    NICE.iter().map(|m| m * decade).find(|s| *s >= least).unwrap_or(decade * 10.0)
}

/// A tick label: `250`, `0.5`, `2 s`.
fn tick(v: f64) -> String {
    if v >= MS_PER_S { format!("{} s", trim(v / MS_PER_S)) } else { trim(v) }
}

/// At most three decimals, without trailing zeros.
fn trim(v: f64) -> String {
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// One `<figure>` with the distribution of `row`, whose bars are `colour`.
pub fn figure(row: &Row, colour: &str) -> String {
    let Some(spread) = row.spread else { return String::new() };
    let scale = Scale::of(&row.values);
    let plot = WIDTH - LEFT - RIGHT;
    let base = HEIGHT - BOTTOM;
    let x = |v: f64| LEFT + scale.frac(v) * plot;
    let mut counts = [0usize; BINS];
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)]
    for v in &row.values {
        let bin = ((scale.frac(*v) * BINS as f64) as usize).min(BINS - 1);
        if let Some(c) = counts.get_mut(bin) {
            *c += 1;
        }
    }
    let tallest = counts.iter().copied().max().unwrap_or(1).max(1);
    let mut svg = format!(
        r#"<svg class="dist" width="{WIDTH}" height="{HEIGHT}" viewBox="0 0 {WIDTH} {HEIGHT}" role="img" aria-label="{} distribution">"#,
        esc(&row.name)
    );
    #[allow(clippy::cast_precision_loss)]
    for (b, n) in counts.iter().enumerate().filter(|(_, n)| **n > 0) {
        let (from, to) = (b as f64 / BINS as f64, (b + 1) as f64 / BINS as f64);
        let h = (base - TOP) * *n as f64 / tallest as f64;
        let _ = write!(
            svg,
            r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{h:.1}" fill="{colour}"><title>{}–{} ms: {n}</title></rect>"#,
            LEFT + from * plot,
            base - h,
            (plot / BINS as f64 - BAR_GAP).max(BAR_GAP),
            tick(scale.at(from)),
            tick(scale.at(to)),
        );
    }
    let _ = write!(svg, r##"<line x1="{LEFT}" x2="{}" y1="{base}" y2="{base}" stroke="#c7c7cc"/>"##, WIDTH - RIGHT);
    let _ =
        write!(svg, r#"<text x="{}" y="{}" class="axis" text-anchor="end">{tallest}</text>"#, LEFT - MARKER_PAD, TOP + MARKER_ROW * HALF);
    for t in scale.ticks() {
        let _ = write!(
            svg,
            r##"<line x1="{0:.1}" x2="{0:.1}" y1="{base}" y2="{1}" stroke="#c7c7cc"/><text x="{0:.1}" y="{2}" class="axis" text-anchor="middle">{3}</text>"##,
            x(t),
            base + MARKER_PAD,
            base + TICK_LABEL_DROP,
            tick(t)
        );
    }
    let unit = if matches!(scale, Scale::Log(..)) { "ms (log scale)" } else { "ms" };
    let _ = write!(svg, r#"<text x="{}" y="{}" class="axis" text-anchor="end">{unit}</text>"#, WIDTH - RIGHT, base + CAPTION_DROP);
    // Lines first, then each label on its own row with a white halo, so no line crosses a label.
    let values = [spread.avg, spread.median, spread.p90, spread.p95];
    let mut labels = String::new();
    for (row_n, ((name, colour), v)) in MARKERS.iter().zip(values).enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let label_y = MARKER_ROW * (row_n + 1) as f64;
        let mx = x(v);
        let (anchor, dx) = if mx > LEFT + plot * HALF { ("end", -MARKER_PAD) } else { ("start", MARKER_PAD) };
        let _ = write!(
            svg,
            r#"<line class="marker" data-marker="{name}" x1="{mx:.1}" x2="{mx:.1}" y1="{:.1}" y2="{base}" stroke="{colour}" stroke-width="1.5"><title>{name} {v:.1} ms</title></line>"#,
            label_y - MARKER_ROW + MARKER_PAD,
        );
        let _ = write!(
            labels,
            r##"<text x="{:.1}" y="{label_y}" fill="{colour}" text-anchor="{anchor}" stroke="#fff" stroke-width="3" paint-order="stroke">{name} {v:.1}</text>"##,
            mx + dx,
        );
    }
    svg.push_str(&labels);
    svg.push_str("</svg>");
    format!(r#"<figure><figcaption>{} <span class="n">n = {}</span></figcaption>{svg}</figure>"#, esc(&row.name), spread.count)
}
