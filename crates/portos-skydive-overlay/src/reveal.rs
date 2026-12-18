//! How a `text1` label writes itself in: left to right, line by line, behind a soft edge, on a
//! rounded background that grows with it.
//!
//! - **Order.** The lines are revealed one after another, each from its left edge to [`FEATHER`]
//!   past its right edge, so a line is whole before the next one starts. The front moves along that
//!   length eased out ([`ease_out`]): quick at first, settling at the end.
//! - **Edge.** A pixel's coverage is scaled from 1 to 0 across the [`FEATHER`] pixels behind the
//!   front of its line, so the edge is soft rather than a hard cut through a glyph.
//! - **Background** (`bg on`). A rounded rectangle [`PAD`] of a line's height round the text, its
//!   corners [`RADIUS`] of a line's height. While the label writes in, its right edge is the furthest
//!   any line's front has reached (never past the line's end) plus the padding, and its bottom the
//!   last started line's: never ahead of the text by more than its padding.
//! - **Time.** [`duration`]: the label's `@speed` when it has one; otherwise [`RATE`] logical pixels
//!   a second, scaled by the display's DPI, kept within [`MIN_TIME`] and [`MAX_TIME`]. A finished
//!   label draws exactly as one drawn with no animation, and the scene stops asking for frames.
//!
//! Every number here is in the overlay's (physical) pixels unless it says otherwise.

use std::time::Duration;

use crate::coverage::HALF;
use crate::ink::Point;
use crate::text::{Line, Mask};

/// The default writing rate, in logical pixels a second (at [`BASE_DPI`]).
pub const RATE: f64 = 800.0;
/// The shortest and longest a label takes to write in at the default rate.
pub const MIN_TIME: Duration = Duration::from_millis(150);
pub const MAX_TIME: Duration = Duration::from_millis(700);
/// Windows' 100 % scaling.
pub const BASE_DPI: u32 = 96;
/// The soft edge's width, as a share of a line's height, and its least width in pixels.
pub const FEATHER: f32 = 0.25;
const MIN_FEATHER: f32 = 2.0;
/// The background's padding round the text and its corner radius, as shares of a line's height.
pub const PAD: f32 = 0.2;
pub const RADIUS: f32 = 0.3;
/// The power of the ease-out curve (cubic).
const EASE_POWER: i32 = 3;

/// The default writing rate on a display of `dpi`, in physical pixels a second.
#[must_use]
pub fn rate(dpi: u32) -> f64 {
    let dpi = if dpi == 0 { BASE_DPI } else { dpi };
    RATE * f64::from(dpi) / f64::from(BASE_DPI)
}

/// `p` in 0..=1, eased out: quick at first, slow at the end.
#[must_use]
pub fn ease_out(p: f64) -> f64 {
    1.0 - (1.0 - p.clamp(0.0, 1.0)).powi(EASE_POWER)
}

/// The height of the mask's first line, which sets the edge, padding and radius.
#[allow(clippy::cast_precision_loss)] // line heights are far below 2^24
fn line_height(mask: &Mask) -> f32 {
    mask.lines().first().map_or(0.0, |l| (l.bottom - l.top) as f32)
}

fn feather(mask: &Mask) -> f32 {
    (line_height(mask) * FEATHER).max(MIN_FEATHER)
}

/// The background's padding in whole pixels: at least one.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // a small positive height share
#[must_use]
pub fn pad(mask: &Mask) -> u32 {
    ((line_height(mask) * PAD).round() as u32).max(1)
}

/// The length the front travels: each line's width and its edge.
#[must_use]
pub fn length(mask: &Mask) -> f64 {
    let f = f64::from(feather(mask));
    mask.lines().iter().map(|l| f64::from(l.width) + f).sum()
}

/// How long a label of `length` takes: at `speed` when the command gave one, else at `rate`
/// within [`MIN_TIME`] and [`MAX_TIME`]. `None` for nothing to reveal.
#[must_use]
pub fn duration(length: f64, speed: Option<f64>, rate: f64) -> Option<Duration> {
    if !(length.is_finite() && length > 0.0) {
        return None;
    }
    match speed {
        Some(s) => Duration::try_from_secs_f64(length / s).ok(),
        None => Duration::try_from_secs_f64(length / rate).ok().map(|d| d.clamp(MIN_TIME, MAX_TIME)),
    }
}

/// One frame of a label: how far each line is written.
#[derive(Debug, Clone)]
pub(crate) struct Reveal {
    lines: Vec<Line>,
    /// Each line's front, from its left edge; `None` when the whole label shows.
    fronts: Option<Vec<f32>>,
    /// The front of the line each row of the mask belongs to (empty when the whole label shows).
    rows: Vec<f32>,
    feather: f32,
}

impl Reveal {
    /// The whole label.
    pub fn full(mask: &Mask) -> Self {
        Self { lines: mask.lines(), fronts: None, rows: Vec::new(), feather: feather(mask) }
    }

    /// The label `eased` (0..=1) of the way written.
    #[allow(clippy::cast_possible_truncation)] // a distance within the mask
    pub fn at(mask: &Mask, eased: f64) -> Self {
        let full = Self::full(mask);
        if eased >= 1.0 {
            return full;
        }
        let mut left = eased.max(0.0) * length(mask);
        let f = f64::from(full.feather);
        let fronts = full
            .lines
            .iter()
            .map(|l| {
                let front = left.min(f64::from(l.width) + f);
                left -= front;
                front as f32
            })
            .collect::<Vec<f32>>();
        // A row belongs to the last line starting at or above it.
        let mut line = 0;
        let rows = (0..mask.height())
            .map(|y| {
                while full.lines.get(line + 1).is_some_and(|l| l.top <= y) {
                    line += 1;
                }
                fronts.get(line).copied().unwrap_or(0.0)
            })
            .collect();
        Self { fronts: Some(fronts), rows, ..full }
    }

    /// How much of pixel `(x, y)` of the mask shows: 1 behind the edge, 0 ahead of the front.
    #[allow(clippy::cast_precision_loss)] // pixel indices < MAX_MASK_SIDE, exact in f32
    pub fn coverage(&self, x: u32, y: u32) -> f32 {
        if self.fronts.is_none() {
            return 1.0;
        }
        let front = self.rows.get(y as usize).copied().unwrap_or(0.0);
        ((front - (x as f32 + HALF)) / self.feather).clamp(0.0, 1.0)
    }

    /// The written part's far corner, in mask pixels: the furthest any line's front reached (never
    /// past its end), and the bottom of the last line started.
    #[allow(clippy::cast_precision_loss)] // pixel sides < MAX_MASK_SIDE
    pub fn extent(&self) -> Point {
        let fronts = self.fronts.as_ref();
        let started = |i: usize| fronts.is_none_or(|f| i == 0 || f.get(i).is_some_and(|&v| v > 0.0));
        let front = |i: usize, l: &Line| fronts.and_then(|f| f.get(i)).map_or(l.width as f32, |&v| v.min(l.width as f32));
        let mut corner = Point::new(0.0, 0.0);
        for (i, l) in self.lines.iter().enumerate().filter(|(i, _)| started(*i)) {
            corner = Point::new(corner.x.max(front(i, l)), l.bottom as f32);
        }
        corner
    }
}

/// The label's background: a rounded rectangle in mask pixels.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Plate {
    min: Point,
    max: Point,
    radius: f32,
}

impl Plate {
    /// The background behind the written part of the label.
    #[allow(clippy::cast_precision_loss)] // small pixel counts
    pub fn new(mask: &Mask, reveal: &Reveal) -> Self {
        let p = pad(mask) as f32;
        let corner = reveal.extent();
        let (min, max) = (Point::new(-p, -p), Point::new(corner.x + p, corner.y + p));
        let half = (max.x - min.x).min(max.y - min.y) * HALF;
        Self { min, max, radius: (line_height(mask) * RADIUS).min(half).max(0.0) }
    }

    /// How much of the pixel whose top-left is `(x, y)` in mask pixels the plate covers.
    pub fn coverage(&self, x: f32, y: f32) -> f32 {
        let (cx, cy) = ((self.min.x + self.max.x) * HALF, (self.min.y + self.max.y) * HALF);
        let (hx, hy) = ((self.max.x - self.min.x) * HALF - self.radius, (self.max.y - self.min.y) * HALF - self.radius);
        let (qx, qy) = ((x + HALF - cx).abs() - hx, (y + HALF - cy).abs() - hy);
        let outside = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - self.radius;
        (HALF - outside).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
#[allow(clippy::cast_precision_loss, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::text::{BitmapFont, Glyphs};

    fn mask(text: &str) -> Mask {
        BitmapFont.render(text, 16.0)
    }

    #[test]
    fn the_rate_scales_with_the_dpi() {
        assert!((rate(96) - RATE).abs() < 1e-9);
        assert!((rate(144) - RATE * 1.5).abs() < 1e-9);
        assert!((rate(0) - RATE).abs() < 1e-9);
    }

    #[test]
    fn ease_out_starts_fast_and_ends_at_one() {
        assert!(ease_out(0.0).abs() < 1e-12);
        assert!((ease_out(1.0) - 1.0).abs() < 1e-12);
        assert!(ease_out(0.5) > 0.5);
        assert!((ease_out(2.0) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn the_default_duration_is_clamped_and_a_speed_is_honoured() {
        assert_eq!(duration(10.0, None, rate(96)), Some(MIN_TIME));
        assert_eq!(duration(100_000.0, None, rate(96)), Some(MAX_TIME));
        assert_eq!(duration(400.0, None, rate(96)), Some(Duration::from_millis(500)));
        assert_eq!(duration(400.0, Some(100.0), rate(96)), Some(Duration::from_secs(4)));
        assert_eq!(duration(0.0, None, rate(96)), None);
    }

    #[test]
    fn lines_are_written_in_order() {
        let m = mask("ab\ncd");
        let lines = m.lines();
        assert_eq!(lines.len(), 2);
        let mid_first = Reveal::at(&m, 0.25);
        assert!(mid_first.coverage(0, lines[0].top) > 0.0);
        assert!(mid_first.coverage(0, lines[1].top).abs() < f32::EPSILON, "the second line waits");
        let second = Reveal::at(&m, 0.75);
        let last = lines[0].width - 1;
        assert!((second.coverage(last, lines[0].top) - 1.0).abs() < f32::EPSILON, "the first line is whole");
        assert!(second.coverage(0, lines[1].top) > 0.0);
    }

    #[test]
    fn the_plate_is_never_ahead_of_the_text_by_more_than_its_padding() {
        let m = mask("Hello");
        let p = pad(&m) as f32;
        for step in 0..=20 {
            let r = Reveal::at(&m, f64::from(step) / 20.0);
            let front = r.fronts.as_ref().map_or(m.width() as f32, |f| f[0]);
            let plate = Plate::new(&m, &r);
            assert!(plate.max.x <= front + p + 1e-3, "step {step}: {} vs {front}", plate.max.x);
        }
    }

    #[test]
    fn the_plate_has_round_corners_and_a_full_inside() {
        let m = mask("Hello");
        let plate = Plate::new(&m, &Reveal::full(&m));
        assert!((plate.coverage(2.0, 2.0) - 1.0).abs() < f32::EPSILON);
        let p = pad(&m) as f32;
        assert!(plate.coverage(-p, -p) < 0.5, "the corner pixel is cut away");
    }
}
