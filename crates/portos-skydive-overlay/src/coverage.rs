//! The coverage primitives behind [`crate::render`], each beside the work estimate that bounds it.
//!
//! A stroke is the union of round-capped capsules around its segments. Each pixel's coverage is
//! `clamp(r + ½ − d, 0, 1)`, where `d` is the distance from the pixel's centre to the nearest
//! segment, so edges, caps and joins are anti-aliased alike and a join is never blended twice.
//! Segments are clipped to the buffer (plus the stroke's reach) first, rows are walked with an
//! active list sorted by top, and every write goes through a bounds-checked slice.
//!
//! **Work.** Every primitive counts its per-pixel operations in [`Canvas::work`]: each coverage
//! evaluation, and for a stroke also each pixel it composites (and, once a canvas, its row buffer).
//! A stroke composites only the union of the intervals its segments touched on a row, never the
//! gap between them, so that part is at most its evaluations. Each primitive has an estimate
//! ([`stroke_cost`], [`area_cost`], [`region_cost`]) that is never below its count for any
//! buffer, because clipping only removes work. The scene keeps the sum of its estimates within
//! [`crate::scene::FRAME_WORK`], so a frame's work is bounded and deterministic.
//!
//! **Geometry shared with the groups' bounds** ([`crate::group`]): a stroke is at least 1 px wide
//! ([`radius`]) and its coverage reaches [`HALF`] past its radius; masks and pasted images sit at
//! their origin rounded to whole pixels ([`pixel_origin`]).

use crate::group::Bounds;
use crate::ink::Point;
use crate::raster::{BPP, Paint, Rgba};
use crate::reveal::{self, Plate, Reveal};
use crate::text::Mask;

/// A pixel's centre is half a pixel from its corner, and coverage ramps over one pixel around an edge.
pub(crate) const HALF: f32 = 0.5;
/// Below this a segment counts as horizontal, and a polygon as having no area.
pub(crate) const EPS: f32 = 1e-6;
/// The largest channel value.
pub(crate) const MAX_CHANNEL: f32 = 255.0;
/// A polygon has at least three corners.
pub(crate) const MIN_POLYGON: usize = 3;
/// Slack added to each side of an estimate, above the pixels a span may round out to.
const SLACK: f64 = 3.0;

/// A buffer being drawn into: `origin` is the overlay pixel at the buffer's top-left (whole
/// pixels), and `work` counts per-pixel operations.
pub(crate) struct Canvas<'a> {
    pub buf: &'a mut Rgba,
    pub origin: Point,
    pub work: u64,
    /// A stroke's coverage for one buffer row, allocated by the first stroke and zeroed after each row.
    row: Vec<f32>,
}

impl<'a> Canvas<'a> {
    pub fn new(buf: &'a mut Rgba, origin: Point) -> Self {
        Self { buf, origin, work: 0, row: Vec::new() }
    }

    /// The row buffer, the buffer's width long (allocated once, counted as work then).
    fn row(&mut self) -> Vec<f32> {
        let w = self.buf.width() as usize;
        if self.row.len() < w {
            self.work += u64::from(self.buf.width());
            self.row = vec![0.0; w];
        }
        std::mem::take(&mut self.row)
    }

    fn local(&self, p: Point) -> Point {
        Point::new(p.x - self.origin.x, p.y - self.origin.y)
    }
}

/// A stroke's radius: at least half a pixel.
pub(crate) fn radius(width: f32) -> f32 {
    if width.is_finite() { width.max(1.0) * HALF } else { HALF }
}

/// The whole pixel a mask or image with its top-left at `at` starts at.
#[allow(clippy::cast_possible_truncation)] // saturating float to int
pub(crate) fn pixel_origin(at: Point) -> (i64, i64) {
    (at.x.round() as i64, at.y.round() as i64)
}

fn finite(p: Point) -> bool {
    p.x.is_finite() && p.y.is_finite()
}

/// The pixel range `[lo, hi)` of an axis of `len` pixels whose centres may lie in `[a, b]`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)] // clamped to 0..=len first
pub(crate) fn span(a: f32, b: f32, len: u32) -> Option<(u32, u32)> {
    if a.partial_cmp(&b).is_none_or(std::cmp::Ordering::is_gt) {
        return None;
    }
    let lo = a.floor().max(0.0);
    let hi = (b.ceil() + 1.0).min(len as f32);
    (lo < hi).then_some((lo as u32, hi as u32))
}

/// Distance from `p` to the segment `a`–`b`.
fn seg_dist(p: Point, a: Point, b: Point) -> f32 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 { (((p.x - a.x) * dx + (p.y - a.y) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
    (p.x - (a.x + dx * t)).hypot(p.y - (a.y + dy * t))
}

/// The x range on the row centred at `cy` where the capsule `a`–`b` of reach `reach` may cover.
fn row_span(a: Point, b: Point, cy: f32, reach: f32, width: u32) -> Option<(u32, u32)> {
    let dy = b.y - a.y;
    let (x0, x1) = if dy.abs() < EPS {
        (a.x.min(b.x), a.x.max(b.x))
    } else {
        let t0 = ((cy - reach - a.y) / dy).clamp(0.0, 1.0);
        let t1 = ((cy + reach - a.y) / dy).clamp(0.0, 1.0);
        let (xa, xb) = (a.x + (b.x - a.x) * t0, a.x + (b.x - a.x) * t1);
        (xa.min(xb), xa.max(xb))
    };
    span(x0 - reach, x1 + reach, width)
}

/// Clips `a`–`b` to the box `lo`..`hi` (Liang–Barsky); `None` when it misses.
pub(crate) fn clip(a: Point, b: Point, lo: Point, hi: Point) -> Option<(Point, Point)> {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let (mut t0, mut t1) = (0.0f32, 1.0f32);
    for (p, q) in [(-dx, a.x - lo.x), (dx, hi.x - a.x), (-dy, a.y - lo.y), (dy, hi.y - a.y)] {
        if p.abs() < EPS {
            if q < 0.0 {
                return None;
            }
            continue;
        }
        let t = q / p;
        if p < 0.0 { t0 = t0.max(t) } else { t1 = t1.min(t) }
    }
    (t0 <= t1).then(|| (Point::new(a.x + dx * t0, a.y + dy * t0), Point::new(a.x + dx * t1, a.y + dy * t1)))
}

/// An upper bound on the work [`stroke`] counts for `segs` at `width`, in any buffer: each
/// segment's evaluations twice (once evaluated, at most once composited). The row buffer, allocated
/// once a canvas, is the scene's [`crate::scene::ROW_WORK`].
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // saturating float to int
pub(crate) fn stroke_cost(segs: &[(Point, Point)], width: f32) -> u64 {
    let reach = f64::from(radius(width)) + 1.0;
    let mut total = 0u64;
    for &(a, b) in segs.iter().filter(|(a, b)| finite(*a) && finite(*b)) {
        let (dx, dy) = ((f64::from(b.x) - f64::from(a.x)).abs(), (f64::from(b.y) - f64::from(a.y)).abs());
        let ext = if dy < f64::from(EPS) { dx } else { dx.min(dx * 2.0 * reach / dy) };
        let rows = (dy + 2.0 * reach + SLACK).ceil();
        let cols = (ext + 2.0 * reach + SLACK).ceil();
        total = total.saturating_add((2.0 * rows * cols) as u64);
    }
    total
}

/// Fills the union of round-capped capsules of width `width` around `segs` (overlay pixels).
#[allow(clippy::cast_precision_loss)] // pixel indices < MAX_SIDE, exact in f32
pub(crate) fn stroke(c: &mut Canvas<'_>, segs: &[(Point, Point)], width: f32, paint: Paint) {
    let r = radius(width);
    let reach = r + 1.0;
    let (w, h) = (c.buf.width(), c.buf.height());
    let (lo, hi) = (Point::new(-reach - 1.0, -reach - 1.0), Point::new(w as f32 + reach + 1.0, h as f32 + reach + 1.0));
    let segs: Vec<(Point, Point)> = segs
        .iter()
        .map(|&(a, b)| (c.local(a), c.local(b)))
        .filter(|(a, b)| finite(*a) && finite(*b))
        .filter_map(|(a, b)| clip(a, b, lo, hi))
        .collect();
    let top = |s: &(Point, Point)| s.0.y.min(s.1.y);
    let bottom = |s: &(Point, Point)| s.0.y.max(s.1.y);
    let (ys, xs) = (segs.iter().flat_map(|s| [s.0.y, s.1.y]), segs.iter().flat_map(|s| [s.0.x, s.1.x]));
    let Some((y0, y1)) = span(ys.clone().fold(f32::INFINITY, f32::min) - reach, ys.fold(f32::NEG_INFINITY, f32::max) + reach, h) else {
        return;
    };
    if span(xs.clone().fold(f32::INFINITY, f32::min) - reach, xs.fold(f32::NEG_INFINITY, f32::max) + reach, w).is_none() {
        return;
    }
    let mut order: Vec<&(Point, Point)> = segs.iter().collect();
    order.sort_by(|a, b| top(a).total_cmp(&top(b)));
    let (mut next, mut active) = (0usize, Vec::<&(Point, Point)>::new());
    let mut row = c.row();
    let mut touched: Vec<(u32, u32)> = Vec::new();
    for y in y0..y1 {
        let cy = y as f32 + HALF;
        while let Some(s) = order.get(next).filter(|s| top(s) - reach <= cy) {
            active.push(s);
            next += 1;
        }
        active.retain(|s| bottom(s) + reach >= cy);
        touched.clear();
        for &&(a, b) in &active {
            let Some((xa, xb)) = row_span(a, b, cy, reach, w) else { continue };
            c.work += u64::from(xb - xa);
            for x in xa..xb {
                let cov = (r + HALF - seg_dist(Point::new(x as f32 + HALF, cy), a, b)).clamp(0.0, 1.0);
                if let Some(v) = row.get_mut(x as usize) {
                    *v = v.max(cov);
                }
            }
            touched.push((xa, xb));
        }
        c.work += flush_union(c.buf.row_mut(y), &mut row, &mut touched, paint);
    }
    c.row = row;
}

/// Composites the union of the `touched` intervals of `row` onto a buffer row, zeroing them, and
/// returns how many pixels it went over: at most the intervals' total, never the gaps between them.
fn flush_union(px: &mut [u8], row: &mut [f32], touched: &mut [(u32, u32)], paint: Paint) -> u64 {
    touched.sort_unstable();
    let mut done = 0u64;
    let mut end = 0u32;
    for &(a, b) in touched.iter() {
        let a = a.max(end);
        if a < b {
            done += flush(px, row, a, b, paint);
            end = b;
        }
    }
    done
}

/// Composites `row[xa..xb]` onto a buffer row and zeroes it; returns the pixels it went over,
/// counted in the loop itself.
fn flush(px: &mut [u8], row: &mut [f32], xa: u32, xb: u32, paint: Paint) -> u64 {
    let mut done = 0u64;
    for x in xa as usize..xb as usize {
        done += 1;
        let Some(v) = row.get_mut(x) else { continue };
        if *v > 0.0
            && let Some(p) = px.get_mut(x * BPP..x * BPP + BPP)
        {
            paint.blend(p, *v);
        }
        *v = 0.0;
    }
    done
}

/// The work of touching every pixel of a `w`×`h` block once.
pub(crate) fn area_cost(w: u32, h: u32) -> u64 {
    u64::from(w) * u64::from(h)
}

/// An upper bound on [`fill_convex`]'s work for `poly`: its box grown by a pixel a side.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // saturating float to int
pub(crate) fn convex_cost(poly: &[Point]) -> u64 {
    let (w, h) = extent(poly);
    if !(w.is_finite() && h.is_finite()) {
        return 0;
    }
    ((w + 2.0 + SLACK).ceil() * (h + 2.0 + SLACK).ceil()) as u64
}

/// The width and height of `poly`'s bounding box.
fn extent(poly: &[Point]) -> (f64, f64) {
    let (xs, ys) = (poly.iter().map(|p| f64::from(p.x)), poly.iter().map(|p| f64::from(p.y)));
    let w = xs.clone().fold(f64::NEG_INFINITY, f64::max) - xs.fold(f64::INFINITY, f64::min);
    let h = ys.clone().fold(f64::NEG_INFINITY, f64::max) - ys.fold(f64::INFINITY, f64::min);
    (w, h)
}

/// Fills a convex polygon, anti-aliased by signed edge distance.
#[allow(clippy::cast_precision_loss)] // pixel indices < MAX_SIDE, exact in f32
pub(crate) fn fill_convex(c: &mut Canvas<'_>, poly: &[Point], paint: Paint) {
    let poly: Vec<Point> = poly.iter().map(|p| c.local(*p)).collect();
    let n = poly.len();
    let area: f32 = (0..n).filter_map(|i| Some((poly.get(i)?, poly.get((i + 1) % n)?))).map(|(a, b)| a.x * b.y - b.x * a.y).sum();
    if n < MIN_POLYGON || area.abs() < EPS || !area.is_finite() {
        return;
    }
    let sign = area.signum();
    // Outward unit normal and offset per edge: distance = n·p − c.
    let edges: Vec<(f32, f32, f32)> = (0..n)
        .filter_map(|i| {
            let (a, b) = (poly.get(i)?, poly.get((i + 1) % n)?);
            let (ex, ey) = (b.x - a.x, b.y - a.y);
            let len = ex.hypot(ey);
            (len > 0.0).then(|| (sign * ey / len, -sign * ex / len)).map(|(nx, ny)| (nx, ny, nx * a.x + ny * a.y))
        })
        .collect();
    let Some(((x0, x1), (y0, y1))) = bbox_spans(&poly, 1.0, c.buf.width(), c.buf.height()) else { return };
    c.work += area_cost(x1 - x0, y1 - y0);
    for y in y0..y1 {
        let row = c.buf.row_mut(y);
        for x in x0..x1 {
            let (px, py) = (x as f32 + HALF, y as f32 + HALF);
            let sd = edges.iter().map(|(nx, ny, k)| nx * px + ny * py - k).fold(f32::NEG_INFINITY, f32::max);
            let cov = (HALF - sd).clamp(0.0, 1.0);
            if cov > 0.0
                && let Some(p) = row.get_mut(x as usize * BPP..x as usize * BPP + BPP)
            {
                paint.blend(p, cov);
            }
        }
    }
}

/// The pixel ranges of `poly`'s bounding box grown by `grow`, within a `w`×`h` buffer.
fn bbox_spans(poly: &[Point], grow: f32, w: u32, h: u32) -> Option<((u32, u32), (u32, u32))> {
    let (xs, ys) = (poly.iter().map(|p| p.x), poly.iter().map(|p| p.y));
    let xr = span(xs.clone().fold(f32::INFINITY, f32::min) - grow, xs.fold(f32::NEG_INFINITY, f32::max) + grow, w)?;
    let yr = span(ys.clone().fold(f32::INFINITY, f32::min) - grow, ys.fold(f32::NEG_INFINITY, f32::max) + grow, h)?;
    Some((xr, yr))
}

/// Calls `each(x, y, i)` for the buffer pixel `(x, y)` under pixel `i` of a `w`×`h` block placed at
/// overlay pixel `at` (rounded), counting each as work. `at` is rounded in overlay pixels, then
/// moved by the canvas's whole-pixel origin, so a block lands on the same overlay pixel in any buffer.
fn place(c: &mut Canvas<'_>, at: Point, w: u32, h: u32, mut each: impl FnMut(&mut [u8], usize)) {
    let ((ax, ay), (bx, by)) = (pixel_origin(at), pixel_origin(c.origin));
    let (ox, oy) = (ax.saturating_sub(bx), ay.saturating_sub(by));
    let (bw, bh) = (i64::from(c.buf.width()), i64::from(c.buf.height()));
    let (x0, x1) = (ox.clamp(0, bw), ox.saturating_add(i64::from(w)).clamp(0, bw));
    let (y0, y1) = (oy.clamp(0, bh), oy.saturating_add(i64::from(h)).clamp(0, bh));
    for y in y0..y1 {
        let (Ok(yu), Ok(row_i)) = (u32::try_from(y), usize::try_from(y - oy)) else { continue };
        let row = c.buf.row_mut(yu);
        for x in x0..x1 {
            let (Ok(xu), Ok(col)) = (usize::try_from(x), usize::try_from(x - ox)) else { continue };
            if let Some(p) = row.get_mut(xu * BPP..xu * BPP + BPP) {
                each(p, row_i * w as usize + col);
            }
        }
        c.work += u64::try_from(x1 - x0).unwrap_or(0);
    }
}

/// Tints a coverage mask with its top-left at `at`.
pub(crate) fn blit(c: &mut Canvas<'_>, mask: &Mask, at: Point, paint: Paint) {
    label(c, mask, at, paint, None, &Reveal::full(mask));
}

/// A label: the part of its mask `shown` reveals, tinted, over its background `plate` (in mask
/// pixels, within [`reveal::pad`] of the mask), in one visit per pixel of the padded box.
#[allow(clippy::cast_precision_loss)] // pixel indices < MAX_MASK_SIDE, exact in f32
pub(crate) fn label(c: &mut Canvas<'_>, mask: &Mask, at: Point, paint: Paint, plate: Option<(Plate, Paint)>, shown: &Reveal) {
    let pad = plate.map_or(0, |_| reveal::pad(mask));
    let (w, h) = (mask.width().saturating_add(pad.saturating_mul(2)), mask.height().saturating_add(pad.saturating_mul(2)));
    let p = pad as f32;
    place(c, Point::new(at.x - p, at.y - p), w, h, |px, i| {
        let (row, col) = (i / w.max(1) as usize, i % w.max(1) as usize);
        let (Ok(row), Ok(col)) = (u32::try_from(row), u32::try_from(col)) else { return };
        if let Some((plate, bg)) = plate {
            let cov = plate.coverage(col as f32 - p, row as f32 - p);
            if cov > 0.0 {
                bg.blend(px, cov);
            }
        }
        let (Some(x), Some(y)) = (col.checked_sub(pad), row.checked_sub(pad)) else { return };
        let cov = mask.row(y).get(x as usize).copied().unwrap_or(0);
        if cov > 0 {
            let cov = f32::from(cov) / MAX_CHANNEL * shown.coverage(x, y);
            if cov > 0.0 {
                paint.blend(px, cov);
            }
        }
    });
}

/// An upper bound on [`label`]'s work: the mask, padded when it has a background.
pub(crate) fn label_cost(mask: &Mask, background: bool) -> u64 {
    let pad = if background { reveal::pad(mask).saturating_mul(2) } else { 0 };
    area_cost(mask.width().saturating_add(pad), mask.height().saturating_add(pad))
}

/// Composites a premultiplied image *over* the buffer with its top-left at `at`.
pub(crate) fn blit_image(c: &mut Canvas<'_>, img: &Rgba, at: Point) {
    let data = img.data();
    place(c, at, img.width(), img.height(), |p, i| {
        let Some(s) = data.get(i * BPP..i * BPP + BPP) else { return };
        let inv = u32::from(u8::MAX - s[BPP - 1]);
        for (d, &v) in p.iter_mut().zip(s) {
            let mixed = u32::from(v) + (u32::from(*d) * inv + u32::from(u8::MAX) / 2) / u32::from(u8::MAX);
            *d = u8::try_from(mixed).unwrap_or(u8::MAX);
        }
    });
}

/// The `[x0, x1)` intervals where the row centred at `cy` lies inside `poly` (even-odd).
fn inside_runs(poly: &[Point], cy: f32) -> Vec<(f32, f32)> {
    let n = poly.len();
    let mut xs: Vec<f32> = (0..n)
        .filter_map(|i| {
            let (a, b) = (poly.get(i)?, poly.get((i + 1) % n)?);
            ((a.y > cy) != (b.y > cy)).then(|| a.x + (cy - a.y) * (b.x - a.x) / (b.y - a.y))
        })
        .collect();
    xs.sort_by(f32::total_cmp);
    xs.as_chunks::<2>().0.iter().map(|[a, b]| (*a, *b)).collect()
}

/// An upper bound on [`fill_region`]'s work for `poly` within `limit`: the box, plus one crossing
/// test an edge a row.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)] // saturating
pub(crate) fn region_cost(poly: &[Point], limit: Option<Bounds>) -> u64 {
    let (w, h) = limit.map_or_else(|| extent(poly), |b| (f64::from(b.max.x - b.min.x), f64::from(b.max.y - b.min.y)));
    if !(w.is_finite() && h.is_finite()) {
        return 0;
    }
    let rows = (h + SLACK).ceil();
    (rows * ((w + SLACK).ceil() + poly.len() as f64)) as u64
}

/// Calls `each` on every buffer pixel whose centre is inside `poly` (even-odd) when `inside`, or
/// outside it when not, and within `limit` when one is given. The test is the same for cut and
/// copy, so a cut clears exactly what a copy of the same region keeps.
#[allow(clippy::cast_precision_loss)] // pixel indices < MAX_SIDE, exact in f32
pub(crate) fn fill_region(c: &mut Canvas<'_>, poly: &[Point], limit: Option<Bounds>, inside: bool, mut each: impl FnMut(&mut [u8])) {
    let poly: Vec<Point> = poly.iter().map(|p| c.local(*p)).collect();
    let (w, h) = (c.buf.width(), c.buf.height());
    let rows = if inside { bbox_spans(&poly, 0.0, w, h).map(|(_, y)| y) } else { Some((0, h)) };
    let Some((mut y0, mut y1)) = rows else { return };
    let (mut lx0, mut lx1) = (0, w);
    if let Some(b) = limit {
        let (lo, hi) = (c.local(b.min), c.local(b.max));
        (lx0, lx1) = (first_centre(lo.x, w), first_centre(hi.x, w));
        (y0, y1) = (y0.max(first_centre(lo.y, h)), y1.min(first_centre(hi.y, h)));
    }
    for y in y0..y1 {
        let runs = inside_runs(&poly, y as f32 + HALF);
        let row = c.buf.row_mut(y);
        c.work += poly.len() as u64;
        let mut x = 0u32;
        for (a, b) in runs.iter().map(|&(a, b)| (first_centre(a, w), first_centre(b, w))).chain([(w, w)]) {
            let (from, to) = if inside { (a, b) } else { (x, a) };
            let (from, to) = (from.max(lx0), to.min(lx1));
            for px in from..to.max(from) {
                if let Some(p) = row.get_mut(px as usize * BPP..px as usize * BPP + BPP) {
                    each(p);
                }
            }
            c.work += u64::from(to.saturating_sub(from));
            x = b;
        }
    }
}

/// The first pixel whose centre is at or right of `x`, within `0..=w`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)] // clamped first
fn first_centre(x: f32, w: u32) -> u32 {
    (x - HALF).ceil().clamp(0.0, w as f32) as u32
}
