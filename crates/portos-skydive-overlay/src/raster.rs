//! [`render`]: a pure function from [`Scene`] to a premultiplied RGBA buffer, and the [`Rgba`]
//! buffer itself. The coverage primitives are in `coverage`.
//!
//! Compositing is premultiplied: pens, text and pasted ink go *over*, the `bg` highlighter goes
//! *under* (destination-over) what is already drawn, and the eraser and a selection cut clear
//! (destination-out).

use std::borrow::Cow;
use std::fmt;
use std::time::Duration;

use crate::coverage::{self, Canvas, MAX_CHANNEL, area_cost, stroke_cost};
use crate::ink::{Color, Point};
use crate::reveal::{self, Plate, Reveal};
use crate::scene::{BG_ALPHA, Item, Kind, Pointer, Scene, dist, same_line};
use crate::text::Glyphs;

/// A polyline's segments.
type Segments = Vec<(Point, Point)>;

/// The longest side of an [`Rgba`] buffer.
pub const MAX_SIDE: u32 = 16_384;
/// Bytes a pixel: R, G, B, A.
pub const BPP: usize = 4;
/// The alpha byte's index in a pixel (and the number of colour bytes before it).
pub(crate) const ALPHA: usize = 3;
/// The selection outline: a white base line under black dashes.
const OUTLINE_BASE_WIDTH: f32 = 3.0;
const OUTLINE_BASE_ALPHA: f32 = 0.9;
const OUTLINE_DASH_WIDTH: f32 = 1.5;
const DASH_ON: f64 = 6.0;
const DASH_OFF: f64 = 4.0;
/// Dash or gap steps one outline may take, so a huge outline costs no more than this.
const DASH_STEPS: u32 = 131_072;
/// The angle pointer: an arrowhead with its tip at the origin, pointing up, in overlay pixels.
const POINTER: [(f32, f32); 3] = [(0.0, 0.0), (-8.0, 22.0), (8.0, 22.0)];
const POINTER_EDGE: f32 = 1.5;

/// A premultiplied RGBA8 buffer, row-major, 4 bytes a pixel in R, G, B, A order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rgba {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

/// The buffer could not be made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferError {
    /// A side is larger than [`MAX_SIDE`].
    TooLarge { width: u32, height: u32 },
}

impl fmt::Display for BufferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { width, height } => write!(f, "overlay buffer {width}x{height} is larger than {MAX_SIDE} a side"),
        }
    }
}

impl std::error::Error for BufferError {}

impl Rgba {
    /// A fully transparent buffer.
    pub fn new(width: u32, height: u32) -> Result<Self, BufferError> {
        if width > MAX_SIDE || height > MAX_SIDE {
            return Err(BufferError::TooLarge { width, height });
        }
        Ok(Self { width, height, data: vec![0; width as usize * height as usize * BPP] })
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// A buffer with no pixels.
    pub(crate) const fn empty() -> Self {
        Self { width: 0, height: 0, data: Vec::new() }
    }

    /// The premultiplied bytes.
    #[must_use]
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// One pixel, premultiplied; transparent outside the buffer.
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; BPP] {
        if x >= self.width || y >= self.height {
            return [0; BPP];
        }
        let i = (y as usize * self.width as usize + x as usize) * BPP;
        self.data.get(i..i + BPP).and_then(|p| p.try_into().ok()).unwrap_or([0; BPP])
    }

    /// Fully transparent again.
    pub fn clear(&mut self) {
        self.data.fill(0);
    }

    /// The pixels with straight (not premultiplied) alpha, as image files want them.
    #[must_use]
    pub fn to_straight(&self) -> Vec<u8> {
        let mut out = self.data.clone();
        for px in out.as_chunks_mut::<BPP>().0 {
            let a = u32::from(px[ALPHA]);
            for c in &mut px[..ALPHA] {
                *c = (u32::from(*c) * u32::from(u8::MAX) + a / 2).checked_div(a).map_or(0, |v| u8::try_from(v).unwrap_or(u8::MAX));
            }
        }
        out
    }

    pub(crate) fn row_mut(&mut self, y: u32) -> &mut [u8] {
        let w = self.width as usize * BPP;
        let start = y as usize * w;
        self.data.get_mut(start..start + w).unwrap_or(&mut [])
    }
}

/// How a paint combines with what is already in the buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Over,
    Under,
    Erase,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Paint {
    pub color: [f32; BPP],
    pub mode: Mode,
}

impl Paint {
    pub fn over(c: Color) -> Self {
        Self { color: c.premul(1.0), mode: Mode::Over }
    }

    /// Composites coverage `cov` (0..=1) onto one premultiplied pixel.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped to 0..=255 first
    pub fn blend(self, px: &mut [u8], cov: f32) {
        let Ok(px) = <&mut [u8; BPP]>::try_from(px) else { return };
        let d = px.map(|v| f32::from(v) / MAX_CHANNEL);
        let s = self.color.map(|v| v * cov);
        let out: [f32; BPP] = match self.mode {
            Mode::Over => std::array::from_fn(|i| s[i] + d[i] * (1.0 - s[ALPHA])),
            Mode::Under => std::array::from_fn(|i| d[i] + s[i] * (1.0 - d[ALPHA])),
            Mode::Erase => d.map(|v| v * (1.0 - cov)),
        };
        let a = (out[ALPHA].clamp(0.0, 1.0) * MAX_CHANNEL).round() as u8;
        for (i, v) in out.iter().take(ALPHA).enumerate() {
            px[i] = ((v.clamp(0.0, 1.0) * MAX_CHANNEL).round() as u8).min(a);
        }
        px[ALPHA] = a;
    }
}

/// Renders the scene at its current time into `out`, which is cleared first, and returns the work
/// it counted (what [`crate::scene::FRAME_WORK`] charges; the clearing is not counted), never more
/// than [`Scene::work`] and so never more than `FRAME_WORK`, whatever the buffer's size.
pub fn render<G: Glyphs>(scene: &Scene<G>, out: &mut Rgba) -> u64 {
    out.clear();
    let mut c = Canvas::new(out, Point::default());
    draw_items(&mut c, scene.items(), scene.now());
    if let Some(poly) = scene.selection() {
        outline(&mut c, poly);
    }
    if let Some(p) = scene.pointer() {
        pointer(&mut c, p);
    }
    c.work
}

/// Draws the items in order. The strokes of one line drawn in several commands ([`same_line`]) are
/// drawn as one stroke, so the line is one even colour where their ends overlap.
pub(crate) fn draw_items<'a>(c: &mut Canvas<'_>, items: impl Iterator<Item = &'a Item>, now: Duration) {
    let mut line: Option<(&Item, Segments)> = None;
    for item in items {
        if let Some((last, segs)) = &mut line
            && same_line(last, item)
        {
            segs.extend(segments(&visible(item, now)));
            *last = item;
            continue;
        }
        if let Some((first, segs)) = line.take() {
            stroke(c, first, &segs);
        }
        if item.is_stroke() {
            line = Some((item, segments(&visible(item, now))));
        } else {
            draw_item(c, item, now);
        }
    }
    if let Some((first, segs)) = line {
        stroke(c, first, &segs);
    }
}

/// Draws `segs` with `item`'s paint and width.
fn stroke(c: &mut Canvas<'_>, item: &Item, segs: &[(Point, Point)]) {
    let paint = match item.kind {
        Kind::Highlight => Paint { color: item.color.premul(BG_ALPHA), mode: Mode::Under },
        Kind::Erase => Paint { color: [0.0; BPP], mode: Mode::Erase },
        _ => Paint::over(item.color),
    };
    if !segs.is_empty() {
        coverage::stroke(c, segs, item.width, paint);
    }
}

/// Draws one item on its own.
pub(crate) fn draw_item(c: &mut Canvas<'_>, item: &Item, now: Duration) {
    match item.kind {
        Kind::Pen | Kind::Highlight | Kind::Erase => stroke(c, item, &segments(&visible(item, now))),
        Kind::Text => {
            if let (Some(mask), Some(at)) = (&item.mask, item.points.first()) {
                let progress = |_| reveal::ease_out(item.revealed(now) / item.length);
                let shown = item.anim.map_or_else(|| Reveal::full(mask), |a| Reveal::at(mask, progress(a)));
                let plate = item.background.map(|bg| (Plate::new(mask, &shown), Paint::over(bg)));
                coverage::label(c, mask, *at, Paint::over(item.color), plate, &shown);
            }
        }
        Kind::Image => {
            if let (Some(img), Some(at)) = (&item.image, item.points.first()) {
                coverage::blit_image(c, img, *at);
            }
        }
        Kind::Cut => {
            coverage::fill_region(c, &item.points, item.limit, true, |p| p.fill(0));
        }
    }
}

/// An upper bound on the work of drawing `item` (all of it) into any buffer.
pub(crate) fn item_cost(item: &Item) -> u64 {
    match item.kind {
        Kind::Text => item.mask.as_ref().map_or(0, |m| coverage::label_cost(m, item.background.is_some())),
        Kind::Image => item.image.as_ref().map_or(0, |i| area_cost(i.width(), i.height())),
        Kind::Cut => coverage::region_cost(&item.points, item.limit),
        Kind::Pen | Kind::Highlight | Kind::Erase => stroke_cost(&segments(&item.path), item.width),
    }
}

/// The part of a stroke's line revealed at `now`: whole points, then one interpolated end.
fn visible(item: &Item, now: Duration) -> Cow<'_, [Point]> {
    if item.anim.is_none() {
        return Cow::Borrowed(&item.path);
    }
    let mut left = item.revealed(now);
    let mut out = Vec::new();
    let Some(&first) = item.path.first() else { return Cow::Owned(out) };
    out.push(first);
    for w in item.path.windows(2) {
        let [a, b] = w else { continue };
        let len = dist(*a, *b);
        if len <= left {
            out.push(*b);
            left -= len;
            continue;
        }
        #[allow(clippy::cast_possible_truncation)] // a fraction in 0..1
        let t = if len > 0.0 { (left / len) as f32 } else { 0.0 };
        out.push(Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t));
        break;
    }
    Cow::Owned(out)
}

/// The segments of a polyline; one point is a zero-length segment (a dot).
pub(crate) fn segments(pts: &[Point]) -> Vec<(Point, Point)> {
    match pts {
        [p] => vec![(*p, *p)],
        _ => pts.windows(2).filter_map(|w| if let [a, b] = w { Some((*a, *b)) } else { None }).collect(),
    }
}

/// The selection outline's segments: the white base line, then the black dashes.
fn outline_parts(poly: &[Point]) -> (Segments, Segments) {
    let mut closed = poly.to_vec();
    if let Some(&first) = poly.first() {
        closed.push(first);
    }
    let segs = segments(&closed);
    let dashed = dashes(&segs, DASH_ON, DASH_OFF);
    (segs, dashed)
}

/// The selection outline: black dashes on a white line, closed.
fn outline(c: &mut Canvas<'_>, poly: &[Point]) {
    let (base, dashed) = outline_parts(poly);
    let white = Paint { color: Color::rgb(u8::MAX, u8::MAX, u8::MAX).premul(OUTLINE_BASE_ALPHA), mode: Mode::Over };
    coverage::stroke(c, &base, OUTLINE_BASE_WIDTH, white);
    coverage::stroke(c, &dashed, OUTLINE_DASH_WIDTH, Paint::over(Color::rgb(0, 0, 0)));
}

/// An upper bound on the work of drawing the selection outline `poly`.
pub(crate) fn outline_cost(poly: &[Point]) -> u64 {
    let (base, dashed) = outline_parts(poly);
    stroke_cost(&base, OUTLINE_BASE_WIDTH).saturating_add(stroke_cost(&dashed, OUTLINE_DASH_WIDTH))
}

/// Cuts segments into dashes `on` long with `off` gaps, continuing across corners, in at most
/// [`DASH_STEPS`] steps.
fn dashes(segs: &[(Point, Point)], on: f64, off: f64) -> Vec<(Point, Point)> {
    let (mut out, mut phase, mut budget) = (Vec::new(), 0.0f64, DASH_STEPS);
    for &(a, b) in segs {
        let len = dist(a, b);
        let mut t = 0.0;
        while t < len && budget > 0 {
            budget -= 1;
            let (in_dash, left) = if phase < on { (true, on - phase) } else { (false, on + off - phase) };
            let step = left.min(len - t);
            if in_dash {
                out.push((lerp(a, b, t / len), lerp(a, b, (t + step) / len)));
            }
            t += step;
            phase = (phase + step) % (on + off);
        }
    }
    out
}

#[allow(clippy::cast_possible_truncation)] // a fraction in 0..=1
fn lerp(a: Point, b: Point, t: f64) -> Point {
    let t = t as f32;
    Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t)
}

/// The angle pointer's corners: an arrowhead with its tip at the point, turned clockwise from up.
fn pointer_poly(p: Pointer) -> Vec<Point> {
    let (s, c) = p.degrees.to_radians().sin_cos();
    POINTER.iter().map(|&(x, y)| Point::new(p.at.x + x * c - y * s, p.at.y + x * s + y * c)).collect()
}

/// The angle pointer: a black arrowhead, white-edged.
fn pointer(c: &mut Canvas<'_>, p: Pointer) {
    let poly = pointer_poly(p);
    coverage::fill_convex(c, &poly, Paint::over(Color::rgb(0, 0, 0)));
    let mut closed = poly.clone();
    closed.extend(poly.first());
    coverage::stroke(c, &segments(&closed), POINTER_EDGE, Paint::over(Color::rgb(u8::MAX, u8::MAX, u8::MAX)));
}

/// An upper bound on the pointer's work: its fill box and edge.
pub(crate) fn pointer_cost(p: Pointer) -> u64 {
    let poly = pointer_poly(p);
    let mut closed = poly.clone();
    closed.extend(poly.first());
    coverage::convex_cost(&poly).saturating_add(stroke_cost(&segments(&closed), POINTER_EDGE))
}
