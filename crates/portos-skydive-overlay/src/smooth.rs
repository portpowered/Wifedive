//! Smooth strokes: a centripetal Catmull-Rom spline through the model's points, flattened into the
//! short straight pieces the coverage rasteriser draws.
//!
//! - The curve passes through every point, the first and last included. The centripetal
//!   parametrisation (α = ½) never makes a loop or a cusp inside a span, so it stays close to the
//!   polyline instead of overshooting it.
//! - A turn sharper than 75° ([`CORNER_COS`]) stays a corner: a box drawn as four points is still a
//!   box and an arrowhead keeps its point (the round join rounds it as a pen would).
//! - A span's tangents come from the points on either side: inside the stroke, or across a join to
//!   the stroke it continues (`lead`) and the one that continues it (`tail`), so a line drawn in
//!   several commands is one spline. An end with no neighbour, or at a corner, is straight there,
//!   so a two-point stroke is exactly its segment.
//! - Each span becomes at most [`MAX_PIECES`] pieces, as few as keep it within about
//!   [`TOLERANCE`] of the spline; a straight span stays one segment.

use crate::ink::Point;

/// How far the pieces may stray from the true curve, in overlay pixels.
const TOLERANCE: f32 = 0.2;
/// The most pieces one span is cut into.
const MAX_PIECES: f32 = 16.0;
/// The cosine of the sharpest turn that is smoothed: 75°. Sharper turns stay corners.
pub(crate) const CORNER_COS: f32 = 0.258_819;
/// Consecutive points nearer than this are one point.
const SAME: f32 = 1e-3;
/// A cubic's largest distance from its chord is at most ¾ of its control points' (and shrinks with
/// the square of the number of pieces).
const CUBIC_BULGE: f32 = 0.75;

/// The drawn path of a stroke through `points`, which continues `lead`'s stroke and is continued
/// toward `tail`: the first and last points exactly, every point on the way, and the curve between
/// them in straight pieces. Fewer than two distinct points are returned as they are.
pub(crate) fn path(points: &[Point], lead: Option<Point>, tail: Option<Point>) -> Vec<Point> {
    let pts = distinct(points);
    if pts.len() < 2 {
        return pts;
    }
    let mut out = Vec::with_capacity(pts.len());
    out.extend(pts.first());
    for (i, w) in pts.windows(2).enumerate() {
        let [a, b] = w else { continue };
        let before = if i == 0 { lead } else { pts.get(i - 1).copied() };
        let after = pts.get(i + 2).copied().or(tail);
        let before = before.filter(|p| apart(*p, *a) && !corner(*p, *a, *b));
        let after = after.filter(|p| apart(*p, *b) && !corner(*a, *b, *p));
        span(&mut out, before, *a, *b, after);
    }
    out
}

/// The points without consecutive repeats or non-finite points.
fn distinct(points: &[Point]) -> Vec<Point> {
    let mut out: Vec<Point> = Vec::with_capacity(points.len());
    for p in points.iter().filter(|p| p.x.is_finite() && p.y.is_finite()) {
        if out.last().is_none_or(|l| apart(*l, *p)) {
            out.push(*p);
        }
    }
    out
}

/// Whether two points are apart: not one point drawn twice.
pub(crate) fn apart(a: Point, b: Point) -> bool {
    dist(a, b) > SAME
}

fn dist(a: Point, b: Point) -> f32 {
    (b.x - a.x).hypot(b.y - a.y)
}

/// Whether the line turns more sharply than [`CORNER_COS`] at `b`, coming from `a` and going to `c`.
pub(crate) fn corner(a: Point, b: Point, c: Point) -> bool {
    let (ux, uy, vx, vy) = (b.x - a.x, b.y - a.y, c.x - b.x, c.y - b.y);
    let cos = (ux * vx + uy * vy) / (ux.hypot(uy) * vx.hypot(vy));
    // A non-finite cosine (a huge or empty segment) is a corner: drawn straight, never guessed.
    !(cos.is_finite() && cos >= CORNER_COS)
}

/// Appends the span `a`–`b` after `a`: the Catmull-Rom curve with neighbours `before` and `after`
/// (each mirrored from the span when absent), as a cubic Bézier cut into pieces.
fn span(out: &mut Vec<Point>, before: Option<Point>, a: Point, b: Point, after: Option<Point>) {
    let mirror = |p: Point, q: Point| Point::new(2.0 * p.x - q.x, 2.0 * p.y - q.y);
    let p0 = before.unwrap_or_else(|| mirror(a, b));
    let p3 = after.unwrap_or_else(|| mirror(b, a));
    let (l1, l2, l3) = (dist(p0, a), dist(a, b), dist(b, p3));
    let (d1, d2, d3) = (l1.sqrt(), l2.sqrt(), l3.sqrt());
    let mix = |w0: f32, p: Point, w1: f32, q: Point, w2: f32, r: Point, k: f32| {
        Point::new((w0 * p.x + w1 * q.x + w2 * r.x) / k, (w0 * p.y + w1 * q.y + w2 * r.y) / k)
    };
    // Barry and Goldman's control points for the centripetal spline (Yuksel et al. 2011).
    let c1 = mix(l1, b, -l2, p0, 2.0 * l1 + 3.0 * d1 * d2 + l2, a, 3.0 * d1 * (d1 + d2));
    let c2 = mix(l3, a, -l2, p3, 2.0 * l3 + 3.0 * d3 * d2 + l2, b, 3.0 * d3 * (d3 + d2));
    let bulge = off_chord(c1, a, b).max(off_chord(c2, a, b));
    if !(bulge.is_finite() && c1.x.is_finite() && c1.y.is_finite() && c2.x.is_finite() && c2.y.is_finite()) || bulge <= TOLERANCE {
        out.push(b);
        return;
    }
    let pieces = (CUBIC_BULGE * bulge / TOLERANCE).sqrt().ceil().clamp(2.0, MAX_PIECES);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped to 2..=16 first
    let n = pieces as u32;
    for k in 1..n {
        #[allow(clippy::cast_precision_loss)] // k < 16
        let t = k as f32 / pieces;
        out.push(bezier(a, c1, c2, b, t));
    }
    out.push(b);
}

/// The distance from `p` to the line through `a` and `b`.
fn off_chord(p: Point, a: Point, b: Point) -> f32 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    ((p.x - a.x) * dy - (p.y - a.y) * dx).abs() / dx.hypot(dy)
}

fn bezier(a: Point, c1: Point, c2: Point, b: Point, t: f32) -> Point {
    let s = 1.0 - t;
    let (w0, w1, w2, w3) = (s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t);
    Point::new(w0 * a.x + w1 * c1.x + w2 * c2.x + w3 * b.x, w0 * a.y + w1 * c1.y + w2 * c2.y + w3 * b.y)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::cast_precision_loss)]
mod tests {
    use super::*;

    fn p(x: f32, y: f32) -> Point {
        Point::new(x, y)
    }

    /// A banana's outer edge: an arc of a circle sampled coarsely, as a model draws one.
    fn arc(n: usize, r: f32) -> Vec<Point> {
        (0..n)
            .map(|i| {
                let a = 0.3 + 2.4 * i as f32 / (n - 1) as f32;
                p(200.0 + r * a.cos(), 200.0 + r * a.sin())
            })
            .collect()
    }

    /// The largest turn, in degrees, between consecutive pieces of `path`.
    fn sharpest_turn(path: &[Point]) -> f32 {
        path.windows(3)
            .map(|w| {
                let (u, v) = ((w[1].x - w[0].x, w[1].y - w[0].y), (w[2].x - w[1].x, w[2].y - w[1].y));
                ((u.0 * v.0 + u.1 * v.1) / (u.0.hypot(u.1) * v.0.hypot(v.1))).clamp(-1.0, 1.0).acos().to_degrees()
            })
            .fold(0.0, f32::max)
    }

    #[test]
    fn the_curve_keeps_the_endpoints_and_passes_through_every_point() {
        let pts = arc(7, 120.0);
        let path = path(&pts, None, None);
        assert_eq!(path.first(), pts.first());
        assert_eq!(path.last(), pts.last());
        for q in &pts {
            assert!(path.contains(q), "{q:?} is on the curve");
        }
        assert!(path.len() > pts.len(), "the spans were cut into pieces");
    }

    #[test]
    fn the_curve_has_no_corner_spikes_and_stays_on_the_arc() {
        let pts = arc(7, 120.0);
        // The polyline turns 23° at every point; the smooth curve turns only a little each piece.
        assert!(sharpest_turn(&pts) > 20.0);
        let smooth = path(&pts, None, None);
        assert!(sharpest_turn(&smooth) < 10.0, "sharpest turn {}", sharpest_turn(&smooth));
        for q in &smooth {
            let r = (q.x - 200.0).hypot(q.y - 200.0);
            assert!((r - 120.0).abs() < 1.5, "{q:?} is {r} from the centre: no overshoot");
        }
    }

    #[test]
    fn straight_lines_and_corners_stay_as_drawn() {
        assert_eq!(path(&[p(1.0, 2.0), p(90.0, 40.0)], None, None), [p(1.0, 2.0), p(90.0, 40.0)]);
        let line = [p(0.0, 0.0), p(10.0, 0.0), p(20.0, 0.0), p(30.0, 0.0)];
        assert_eq!(path(&line, None, None), line);
        let square = [p(0.0, 0.0), p(50.0, 0.0), p(50.0, 50.0), p(0.0, 50.0), p(0.0, 0.0)];
        assert_eq!(path(&square, None, None), square);
        assert_eq!(path(&[p(3.0, 3.0), p(3.0, 3.0)], None, None), [p(3.0, 3.0)], "a repeat is one dot");
    }

    #[test]
    fn a_line_drawn_in_two_parts_is_the_same_curve() {
        let pts = arc(9, 80.0);
        let whole = path(&pts, None, None);
        let (a, b) = (&pts[..5], &pts[4..]);
        let mut joined = path(a, None, Some(pts[5]));
        joined.extend(path(b, Some(pts[3]), None).into_iter().skip(1));
        assert_eq!(joined.len(), whole.len());
        for (x, y) in joined.iter().zip(&whole) {
            assert!(dist(*x, *y) < 1e-3, "{x:?} vs {y:?}");
        }
    }

    #[test]
    fn uneven_spacing_makes_no_loop() {
        // A long span beside very short ones: a uniform spline would loop here.
        let pts = [p(0.0, 0.0), p(100.0, 0.0), p(102.0, 3.0), p(104.0, 0.0), p(200.0, 10.0)];
        let smooth = path(&pts, None, None);
        for q in &smooth {
            assert!((-4.0..=204.0).contains(&q.x) && (-15.0..=20.0).contains(&q.y), "{q:?} strays");
        }
        for w in smooth.windows(3) {
            assert!(!corner(w[0], w[1], w[2]) || pts.contains(&w[1]), "a spike at {:?}", w[1]);
        }
    }

    #[test]
    fn huge_or_broken_points_are_drawn_straight() {
        let pts = [p(0.0, 0.0), p(f32::MAX, 1.0), p(f32::NAN, 2.0), p(1.0, f32::MAX)];
        let path = path(&pts, None, None);
        assert!(path.iter().all(|q| q.x.is_finite() && q.y.is_finite()));
        assert_eq!(path.len(), 3);
    }
}
