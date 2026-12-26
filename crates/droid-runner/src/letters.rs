//! The driving letter font (spec 3.5): A–Z, 0–9 and `gap`, each one continuous drive.
//!
//! The robot has no pen, so a letter is driven like cursive: a stroke that would need the pen
//! lifted is driven back over instead. Each letter sits in a box 0.6 m tall (most 0.35 m wide),
//! starts at its bottom-left facing up and ends at the next letter's start, `width + 0.2` m along
//! the bottom, facing up again.
//!
//! Letters are written as strokes ([`Stroke`]: lines and quarter arcs in the box, generated from a
//! few points per letter), and [`compile`] turns strokes into moves within the robot's limits:
//! turn to the stroke's heading, drive its length (backwards when it is negative), arcs as one arc
//! move. [`text`] writes the same strokes as a move line, so a letter is a macro like any other.
//! `assets/letters.json` is generated from the strokes (`SKYDIVE_UPDATE_FONT=1 cargo test -p
//! skydive-roborock --test letters`). Pure functions, no I/O.
//!
//! (The spec calls this module `font`; that name is the panel's bitmap text font here.)

use serde_json::{Value, json};

use crate::line::{Limits, fit};
use crate::macros::Macro;
use crate::robot::MoveCmd;

/// Every letter's height, in metres.
pub const HEIGHT_M: f64 = 0.6;
/// The space after every letter, in metres.
pub const GAP_M: f64 = 0.2;
/// The glyphs, in font order: `' '` is the `gap` macro.
pub const GLYPHS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 ";
/// Turns smaller than this (degrees) are rounding, not turns.
const TURN_EPS: f64 = 1e-6;

/// One stroke of a letter, driven from where the last one ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stroke {
    /// Turn on the spot to face `heading_deg` (0 is right along the bottom, 90 is up), then drive
    /// `len_m` (negative: backwards, still facing that way). A length of 0 only turns.
    Line { len_m: f64, heading_deg: f64 },
    /// Drive forwards along a circle of `radius_m`, turning `sweep_deg` (positive is left).
    Arc { radius_m: f64, sweep_deg: f64 },
}

/// How a letter is written: points to drive to, arcs, turns, and driving back over.
#[derive(Clone, Copy, Debug)]
enum Op {
    /// Drive to the point in a straight line, forwards or backwards, whichever needs less turning.
    To(f64, f64),
    /// A quarter (or any) arc forwards: radius, sweep in degrees (positive is left).
    Arc(f64, f64),
    /// Drive back over the last `n` strokes that moved, to where they began.
    Retrace(usize),
    /// Turn on the spot to face this heading (degrees, 0 right, 90 up).
    Face(f64),
}

use Op::{Arc, Face, Retrace, To};

/// A letter's width and how it is written (the move to the next start is added after).
fn glyph(c: char) -> Option<(f64, Vec<Op>)> {
    const W: f64 = 0.35;
    const H: f64 = HEIGHT_M;
    const M: f64 = 0.3;
    let ops = match c.to_ascii_uppercase() {
        'A' => (W, vec![To(W / 2.0, H), To(W, 0.0), To(0.75 * W, M), To(0.25 * W, M), To(0.75 * W, M), To(W, 0.0)]),
        'B' => (
            W,
            vec![
                To(0.0, H),
                To(0.2, H),
                Arc(0.15, -90.0),
                Arc(0.15, -90.0),
                To(0.0, M),
                To(0.2, M),
                Face(0.0),
                Arc(0.15, -90.0),
                Arc(0.15, -90.0),
                To(0.0, 0.0),
            ],
        ),
        'C' => (W, vec![To(0.0, 0.45), Arc(0.15, -90.0), To(W, H), Retrace(3), To(W, 0.0)]),
        'D' => (0.3, vec![To(0.0, H), To(0.15, H), Arc(0.15, -90.0), To(0.3, 0.15), Arc(0.15, -90.0), To(0.0, 0.0)]),
        'E' => (W, vec![To(0.0, H), To(W, H), To(0.0, H), To(0.0, M), To(0.28, M), To(0.0, M), To(0.0, 0.0), To(W, 0.0)]),
        'F' => (W, vec![To(0.0, H), To(W, H), To(0.0, H), To(0.0, M), To(0.28, M), To(0.0, M), To(0.0, 0.0)]),
        'G' => (W, vec![To(0.0, 0.45), Arc(0.15, -90.0), To(W, H), Retrace(3), To(W, 0.0), To(W, 0.25), To(0.2, 0.25), Retrace(2)]),
        'H' => (W, vec![To(0.0, H), To(0.0, M), To(W, M), To(W, H), To(W, 0.0)]),
        'I' => (0.2, vec![To(0.2, 0.0), To(0.1, 0.0), To(0.1, H), To(0.0, H), To(0.2, H), To(0.1, H), To(0.1, 0.0)]),
        'J' => (0.3, vec![To(0.0, 0.15), To(0.0, 0.0), To(0.15, 0.0), Arc(0.15, 90.0), To(0.3, H), To(0.1, H), Retrace(3)]),
        'K' => (W, vec![To(0.0, H), To(0.0, M), To(W, H), Retrace(1), To(W, 0.0)]),
        'L' => (W, vec![To(0.0, H), To(0.0, 0.0), To(W, 0.0)]),
        'M' => (0.4, vec![To(0.0, H), To(0.2, M), To(0.4, H), To(0.4, 0.0)]),
        'N' => (W, vec![To(0.0, H), To(W, 0.0), To(W, H), To(W, 0.0)]),
        'O' => (W, vec![To(0.0, 0.45), Arc(0.15, -90.0), To(0.2, H), Arc(0.15, -90.0), To(W, 0.15), Arc(0.15, -90.0), To(0.0, 0.0)]),
        'P' => (0.25, vec![To(0.0, H), To(0.1, H), Arc(0.15, -90.0), Arc(0.15, -90.0), To(0.0, M), To(0.0, 0.0)]),
        'Q' => (
            0.45,
            vec![
                To(0.0, 0.45),
                Arc(0.15, -90.0),
                To(0.2, H),
                Arc(0.15, -90.0),
                To(W, 0.15),
                To(0.25, 0.25),
                To(0.45, 0.05),
                To(W, 0.15),
                Face(-90.0),
                Arc(0.15, -90.0),
                To(0.0, 0.0),
            ],
        ),
        'R' => (0.3, vec![To(0.0, H), To(0.1, H), Arc(0.15, -90.0), Arc(0.15, -90.0), To(0.0, M), To(0.1, M), To(0.3, 0.0)]),
        'S' => {
            (W, vec![To(0.2, 0.0), Arc(0.15, 90.0), Arc(0.15, 90.0), To(0.15, M), Arc(0.15, -90.0), Arc(0.15, -90.0), To(W, H), Retrace(6)])
        }
        'T' => (W, vec![To(W / 2.0, 0.0), To(W / 2.0, H), To(0.0, H), To(W, H), To(W / 2.0, H), To(W / 2.0, 0.0)]),
        'U' => (W, vec![To(0.0, H), To(0.0, 0.0), To(0.2, 0.0), Arc(0.15, 90.0), To(W, H), Retrace(2)]),
        'V' => (W, vec![To(W / 2.0, 0.0), To(0.0, H), Retrace(1), To(W, H), Retrace(1)]),
        'W' => (0.45, vec![To(0.1, 0.0), To(0.0, H), Retrace(1), To(0.225, 0.4), To(0.35, 0.0), To(0.45, H), Retrace(1)]),
        'X' => (W, vec![To(W, H), Retrace(1), To(W, 0.0), To(0.0, H), Retrace(1)]),
        'Y' => (W, vec![To(W / 2.0, 0.0), To(W / 2.0, M), To(0.0, H), Retrace(1), To(W, H), Retrace(1), To(W / 2.0, 0.0)]),
        'Z' => (W, vec![To(W, H), To(0.0, H), Retrace(1), To(0.0, 0.0), To(W, 0.0)]),
        '0' => (W, vec![To(0.0, H), To(W, H), To(W, 0.0), To(0.0, 0.0), To(W, H), Retrace(1)]),
        '1' => (0.2, vec![To(0.2, 0.0), To(0.1, 0.0), To(0.1, H), To(0.0, 0.5), Retrace(1), To(0.1, 0.0)]),
        '2' => (W, vec![To(0.0, M), To(W, M), To(W, H), To(0.0, H), Retrace(4), To(W, 0.0)]),
        '3' => (W, vec![To(W, 0.0), To(W, H), To(0.0, H), Retrace(1), To(W, M), To(0.05, M), Retrace(1), To(W, 0.0)]),
        '4' => (W, vec![To(0.25, 0.0), To(0.25, H), To(0.0, 0.2), To(W, 0.2), To(0.25, 0.2), To(0.25, 0.0)]),
        '5' => (W, vec![To(W, 0.0), To(W, M), To(0.0, M), To(0.0, H), To(W, H), Retrace(4)]),
        '6' => (W, vec![To(0.0, H), To(W, H), Retrace(1), To(0.0, 0.0), To(W, 0.0), To(W, M), To(0.0, M), Retrace(2)]),
        '7' => (W, vec![To(0.1, 0.0), To(W, H), To(0.0, H), Retrace(2)]),
        '8' => (W, vec![To(0.0, H), To(W, H), To(W, 0.0), To(0.0, 0.0), To(0.0, M), To(W, M), Retrace(2)]),
        '9' => (W, vec![To(W, 0.0), To(W, H), To(0.0, H), To(0.0, M), To(W, M), To(W, 0.0)]),
        ' ' => (0.1, vec![]),
        _ => return None,
    };
    Some(ops)
}

/// The macro name of a glyph: the letter or digit itself, `gap` for the space.
#[must_use]
pub fn name(c: char) -> String {
    if c == ' ' { "gap".to_owned() } else { c.to_ascii_uppercase().to_string() }
}

/// How far a letter moves the robot along the bottom: its width and the gap after it.
#[must_use]
pub fn advance(c: char) -> Option<f64> {
    glyph(c).map(|(w, _)| round(w + GAP_M, 3))
}

/// A letter's strokes, from its bottom-left facing up to the next letter's start facing up;
/// `None` for a character the font does not have.
#[must_use]
pub fn strokes(c: char) -> Option<Vec<Stroke>> {
    let (width, ops) = glyph(c)?;
    let mut pen = Pen::default();
    for op in ops {
        pen.op(op);
    }
    pen.op(To(width + GAP_M, 0.0));
    pen.face(90.0);
    // One line, not two, where the drive goes straight on.
    let mut out: Vec<Stroke> = Vec::new();
    for s in pen.strokes {
        if let (Some(Stroke::Line { len_m: a, heading_deg: ha }), Stroke::Line { len_m: b, heading_deg: hb }) = (out.last_mut(), s)
            && (*ha - hb).abs() <= TURN_EPS
            && *a != 0.0
            && a.signum() == b.signum()
        {
            *a += b;
            continue;
        }
        out.push(s);
    }
    Some(out)
}

/// Where a writer of strokes is, and what it wrote.
struct Pen {
    x: f64,
    y: f64,
    heading: f64,
    strokes: Vec<Stroke>,
    /// The strokes that moved, with where each began: `(x, y, heading, stroke)`.
    moved: Vec<(f64, f64, f64, Stroke)>,
}

impl Default for Pen {
    fn default() -> Self {
        Pen { x: 0.0, y: 0.0, heading: 90.0, strokes: Vec::new(), moved: Vec::new() }
    }
}

impl Pen {
    fn op(&mut self, op: Op) {
        match op {
            To(x, y) => self.to(x, y),
            Arc(r, sweep) => self.arc(r, sweep),
            Face(heading) => self.face(heading),
            Retrace(n) => {
                let back: Vec<(f64, f64, f64, Stroke)> = self.moved.iter().rev().take(n).copied().collect();
                for (x0, y0, h0, stroke) in back {
                    match stroke {
                        Stroke::Line { .. } => self.to(x0, y0),
                        Stroke::Arc { radius_m, sweep_deg } => {
                            // Turned around, the same circle back is the opposite turn.
                            self.face(norm(h0 + sweep_deg + 180.0));
                            self.arc(radius_m, -sweep_deg);
                        }
                    }
                }
            }
        }
    }

    /// Turn on the spot to `heading`, unless already facing it.
    fn face(&mut self, heading: f64) {
        let heading = norm(heading);
        if norm(heading - self.heading).abs() > TURN_EPS {
            self.strokes.push(Stroke::Line { len_m: 0.0, heading_deg: heading });
            self.heading = heading;
        }
    }

    fn to(&mut self, x: f64, y: f64) {
        let (dx, dy) = (x - self.x, y - self.y);
        let d = dx.hypot(dy);
        if d < 1e-9 {
            return;
        }
        let travel = dy.atan2(dx).to_degrees();
        let (heading, len) = if norm(travel - self.heading).abs() <= 90.0 + 1e-6 { (travel, d) } else { (travel + 180.0, -d) };
        // Driving on (or back) the way it faces needs no turn, whatever the rounding.
        let heading = if norm(heading - self.heading).abs() <= TURN_EPS { self.heading } else { norm(heading) };
        let stroke = Stroke::Line { len_m: len, heading_deg: heading };
        self.moved.push((self.x, self.y, self.heading, stroke));
        self.strokes.push(stroke);
        self.heading = heading;
        self.x += len * heading.to_radians().cos();
        self.y += len * heading.to_radians().sin();
    }

    fn arc(&mut self, radius: f64, sweep: f64) {
        if sweep == 0.0 {
            return;
        }
        let stroke = Stroke::Arc { radius_m: radius, sweep_deg: sweep };
        self.moved.push((self.x, self.y, self.heading, stroke));
        self.strokes.push(stroke);
        let (x, y, h) = arc_end((self.x, self.y, self.heading), radius, sweep);
        (self.x, self.y, self.heading) = (x, y, norm(h));
    }
}

/// Where an arc of `radius` turning `sweep` degrees ends, from (`x`, `y`) facing `heading`.
fn arc_end((x, y, heading): (f64, f64, f64), radius: f64, sweep: f64) -> (f64, f64, f64) {
    let side = if sweep > 0.0 { 90.0 } else { -90.0 };
    let (cx, cy) = (x + radius * (heading + side).to_radians().cos(), y + radius * (heading + side).to_radians().sin());
    let h1 = heading + sweep;
    (cx + radius * (h1 - side).to_radians().cos(), cy + radius * (h1 - side).to_radians().sin(), h1)
}

/// The moves that drive `strokes` within `limits`, from facing up.
#[must_use]
pub fn compile(strokes: &[Stroke], limits: &Limits) -> Vec<MoveCmd> {
    let mut heading = 90.0;
    let mut out = Vec::new();
    for s in strokes {
        match *s {
            Stroke::Line { len_m, heading_deg } => {
                let turn = norm(heading_deg - heading);
                if turn.abs() > TURN_EPS {
                    out.extend(fit(0.0, turn.to_radians(), limits));
                }
                heading = heading_deg;
                if len_m != 0.0 {
                    out.extend(fit(len_m, 0.0, limits));
                }
            }
            Stroke::Arc { radius_m, sweep_deg } => {
                let sweep = sweep_deg.to_radians();
                out.extend(fit(radius_m * sweep.abs(), sweep, limits));
                heading = norm(heading + sweep_deg);
            }
        }
    }
    out
}

/// The strokes as a move line (`F0.6 R90 F0.1 AR0.15 ...`), from facing up; `None` when an arc is
/// not made of quarter circles (the move line has no other arc).
#[must_use]
pub fn text(strokes: &[Stroke]) -> Option<String> {
    let mut heading = 90.0;
    let mut out: Vec<String> = Vec::new();
    for s in strokes {
        match *s {
            Stroke::Line { len_m, heading_deg } => {
                let turn = round(norm(heading_deg - heading), 2);
                if turn > 0.0 {
                    out.push(format!("L{}", number(turn)));
                } else if turn < 0.0 {
                    out.push(format!("R{}", number(-turn)));
                }
                heading = heading_deg;
                if len_m > 0.0 {
                    out.push(format!("F{}", number(len_m)));
                } else if len_m < 0.0 {
                    out.push(format!("B{}", number(-len_m)));
                }
            }
            Stroke::Arc { radius_m, sweep_deg } => {
                let quarters = sweep_deg / 90.0;
                if (quarters - quarters.round()).abs() > 1e-9 || radius_m <= 0.0 {
                    return None;
                }
                let token = if sweep_deg > 0.0 { "AL" } else { "AR" };
                let mut left = quarters.abs().round();
                while left > 0.0 {
                    out.push(format!("{token}{}", number(radius_m)));
                    left -= 1.0;
                }
                heading = norm(heading + sweep_deg);
            }
        }
    }
    Some(out.join(" "))
}

/// The ground the strokes cover, worked out from the strokes themselves (not from moves): points a
/// few millimetres apart from (0, 0), for comparing with the trail the moves leave.
#[must_use]
pub fn outline(strokes: &[Stroke]) -> Vec<(f64, f64)> {
    const EVERY: f64 = 0.0025;
    let (mut x, mut y, mut heading) = (0.0_f64, 0.0_f64, 90.0_f64);
    let mut out = vec![(x, y)];
    for s in strokes {
        match *s {
            Stroke::Line { len_m, heading_deg } => {
                heading = heading_deg;
                let n = (len_m.abs() / EVERY).ceil();
                let (dx, dy) = (len_m * heading.to_radians().cos(), len_m * heading.to_radians().sin());
                let mut i = 1.0;
                while i <= n {
                    out.push((x + dx * i / n, y + dy * i / n));
                    i += 1.0;
                }
                x += dx;
                y += dy;
            }
            Stroke::Arc { radius_m, sweep_deg } => {
                let n = (radius_m * sweep_deg.to_radians().abs() / EVERY).ceil().max(1.0);
                let mut i = 1.0;
                while i <= n {
                    let (px, py, _) = arc_end((x, y, heading), radius_m, sweep_deg * i / n);
                    out.push((px, py));
                    i += 1.0;
                }
                (x, y, heading) = arc_end((x, y, heading), radius_m, sweep_deg);
            }
        }
    }
    out
}

/// Whether `macro_name` is a glyph's: A–Z, 0–9 or `gap`.
#[must_use]
pub fn is_glyph(macro_name: &str) -> bool {
    GLYPHS.chars().any(|c| name(c) == macro_name)
}

/// The font as built-in move macros for a robot with these limits: A–Z, 0–9 and `gap`, each
/// played from its move line.
#[must_use]
pub fn font(limits: &Limits) -> Vec<Macro> {
    GLYPHS
        .chars()
        .filter_map(|c| {
            let s = strokes(c)?;
            Some(Macro::moves(&name(c), &text(&s)?, &compile(&s, limits)).built_in())
        })
        .collect()
}

/// `assets/letters.json`: every glyph's name, width, move line and strokes.
#[must_use]
pub fn font_json() -> String {
    let letters: Vec<Value> = GLYPHS
        .chars()
        .filter_map(|c| {
            let s = strokes(c)?;
            let strokes: Vec<Value> = s
                .iter()
                .map(|st| match *st {
                    Stroke::Line { len_m, heading_deg } => {
                        // Rounded first: a hair above -180 on one platform's math is 180 on another's.
                        json!({ "line": [round(len_m, 6), norm(round(heading_deg, 6))] })
                    }
                    Stroke::Arc { radius_m, sweep_deg } => json!({ "arc": [round(radius_m, 6), round(sweep_deg, 6)] }),
                })
                .collect();
            Some(json!({ "name": name(c), "advance_m": advance(c), "text": text(&s), "strokes": strokes }))
        })
        .collect();
    let doc = json!({
        "version": 1,
        "about": "Generated by skydive-roborock::letters (SKYDIVE_UPDATE_FONT=1). Each letter starts at its bottom-left facing up and ends advance_m along the bottom, facing up. line: [metres (negative is backwards), heading degrees (0 right, 90 up)]; arc: [radius metres, sweep degrees (positive is left)].",
        "height_m": HEIGHT_M,
        "gap_m": GAP_M,
        "letters": letters,
    });
    serde_json::to_string_pretty(&doc).unwrap_or_default() + "\n"
}

/// An angle in degrees in `(-180, 180]`.
fn norm(deg: f64) -> f64 {
    let mut d = deg % 360.0;
    if d > 180.0 {
        d -= 360.0;
    } else if d <= -180.0 {
        d += 360.0;
    }
    d
}

fn round(v: f64, places: i32) -> f64 {
    let f = 10f64.powi(places);
    let r = (v * f).round() / f;
    if r == 0.0 { 0.0 } else { r }
}

/// A number with no trailing zeros: `0.45`, `90`, `16.26`.
fn number(v: f64) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.to_owned()
}
