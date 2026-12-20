//! The path a list of moves drives, and how well two paths cover each other: the letter test
//! compares a letter's drawn strokes with the trail its moves leave (spec 3.5).

use std::collections::HashSet;
use std::f64::consts::FRAC_PI_2;

/// How far apart trail points are at most, in metres.
const POINT_EVERY_M: f64 = 0.0025;
/// The grid [`overlap`] paints on, in metres.
const CELL_M: f64 = 0.005;

/// The points the robot passes driving `moves` (`[velocity m/s, omega rad/s, duration ms]` each,
/// back to back), from (0, 0) facing up (+y), the first point included. Each move is an exact
/// arc (a line when `omega` is 0, a turn on the spot when `velocity` is 0), sampled every few
/// millimetres; a turn on the spot adds no point.
#[must_use]
pub fn trail(moves: &[[f64; 3]]) -> Vec<(f64, f64)> {
    let (mut x, mut y, mut h) = (0.0_f64, 0.0_f64, FRAC_PI_2);
    let mut out = vec![(x, y)];
    for &[v, w, ms] in moves {
        let secs = (ms / 1000.0).max(0.0);
        if !(v.is_finite() && w.is_finite() && secs.is_finite()) {
            continue;
        }
        let length = (v * secs).abs();
        let pieces = (length / POINT_EVERY_M).ceil().max(1.0);
        let dt = secs / pieces;
        let mut t = 0.0;
        while t < secs - 1e-12 {
            let step = dt.min(secs - t);
            // The exact pose after `step` on an arc of velocity v and turn rate w.
            if w.abs() < 1e-12 {
                x += v * step * h.cos();
                y += v * step * h.sin();
            } else {
                let h1 = h + w * step;
                x += v / w * (h1.sin() - h.sin());
                y -= v / w * (h1.cos() - h.cos());
                h = h1;
            }
            if length > 0.0 {
                out.push((x, y));
            }
            t += step;
        }
    }
    out
}

/// How well two paths cover the same ground: each drawn as a line `thickness_m` wide, the area
/// both cover over the area either covers (1 for the same path, 0 for paths that never meet).
#[must_use]
pub fn overlap(a: &[(f64, f64)], b: &[(f64, f64)], thickness_m: f64) -> f64 {
    let (pa, pb) = (paint(a, thickness_m), paint(b, thickness_m));
    let union = pa.union(&pb).count();
    if union == 0 {
        return 0.0;
    }
    let both = pa.intersection(&pb).count();
    count_ratio(both, union)
}

#[allow(clippy::cast_precision_loss)]
fn count_ratio(a: usize, b: usize) -> f64 {
    a as f64 / b as f64
}

/// The grid cells within `thickness_m / 2` of the polyline through `points`.
fn paint(points: &[(f64, f64)], thickness_m: f64) -> HashSet<(i64, i64)> {
    let r = (thickness_m / 2.0).max(CELL_M / 2.0);
    let reach = cells(r) + 1;
    let mut out = HashSet::new();
    let mut stamp = |(x, y): (f64, f64)| {
        let (cx, cy) = (cells(x), cells(y));
        for gx in cx - reach..=cx + reach {
            for gy in cy - reach..=cy + reach {
                let (px, py) = (centre(gx), centre(gy));
                if (px - x).hypot(py - y) <= r {
                    out.insert((gx, gy));
                }
            }
        }
    };
    match points {
        [] => {}
        [only] => stamp(*only),
        _ => {
            for pair in points.windows(2) {
                let ((x0, y0), (x1, y1)) = (pair[0], pair[1]);
                let n = ((x1 - x0).hypot(y1 - y0) / (CELL_M / 2.0)).ceil().max(1.0);
                let mut i = 0.0;
                while i <= n {
                    let t = i / n;
                    stamp((x0 + (x1 - x0) * t, y0 + (y1 - y0) * t));
                    i += 1.0;
                }
            }
        }
    }
    out
}

/// The grid cell holding coordinate `v`.
#[allow(clippy::cast_possible_truncation)]
fn cells(v: f64) -> i64 {
    (v / CELL_M).floor() as i64
}

#[allow(clippy::cast_precision_loss)]
fn centre(cell: i64) -> f64 {
    (cell as f64 + 0.5) * CELL_M
}

#[cfg(test)]
mod tests {
    use super::*;

    fn end(points: &[(f64, f64)]) -> (f64, f64) {
        points.last().copied().unwrap_or((f64::NAN, f64::NAN))
    }

    #[test]
    fn straight_turn_and_arc() {
        // 0.6 m up, turn right 90 degrees, 0.3 m right.
        let t = trail(&[[0.3, 0.0, 2000.0], [0.0, -FRAC_PI_2, 1000.0], [0.3, 0.0, 1000.0]]);
        let (x, y) = end(&t);
        assert!((x - 0.3).abs() < 1e-9 && (y - 0.6).abs() < 1e-9, "{x} {y}");
        // A quarter circle of radius 0.5 to the left, from facing up: ends at (-0.5, 0.5).
        let r = 0.5;
        let w = 0.5;
        let t = trail(&[[r * w, w, 1000.0 * FRAC_PI_2 / w]]);
        let (x, y) = end(&t);
        assert!((x + 0.5).abs() < 1e-9 && (y - 0.5).abs() < 1e-9, "{x} {y}");
        assert!(t.windows(2).all(|p| (p[1].0 - p[0].0).hypot(p[1].1 - p[0].1) <= POINT_EVERY_M + 1e-9));
        // Backwards.
        let (x, y) = end(&trail(&[[-0.2, 0.0, 1000.0]]));
        assert!(x.abs() < 1e-9 && (y + 0.2).abs() < 1e-9);
        assert_eq!(trail(&[]), vec![(0.0, 0.0)]);
    }

    #[test]
    fn overlap_of_the_same_and_of_different_paths() {
        let a = trail(&[[0.3, 0.0, 2000.0]]);
        assert!((overlap(&a, &a, 0.05) - 1.0).abs() < 1e-12);
        let beside: Vec<(f64, f64)> = a.iter().map(|(x, y)| (x + 0.5, *y)).collect();
        assert!(overlap(&a, &beside, 0.05) < 1e-12);
        let near: Vec<(f64, f64)> = a.iter().map(|(x, y)| (x + 0.01, *y)).collect();
        let o = overlap(&a, &near, 0.05);
        assert!(o > 0.5 && o < 0.9, "{o}");
        assert!(overlap(&[], &[], 0.05).abs() < 1e-12);
    }
}
