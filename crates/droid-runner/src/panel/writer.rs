//! The macro writer (spec 3.4): under the camera while a macro is open, in place of MOVE and
//! NOTES. Moves and Sound tabs, the name and ★ Pin, the text box, the summary line (with Delete
//! for a saved macro), Preview, Try on robot, Save and Cancel, and on the right the preview: the
//! path the moves drive, top-down, or the notes as a piano roll.
//!
//! [`Writer`] is the open macro and what its last check found; the app turns clicks into calls on
//! it and on the macro book. [`WriterView`] is what the panel draws.

use droid_apps::piano;
use skydive_sim::trail;

use super::{ADVANCE, BORDER, Canvas, ERROR_TEXT, FIELD_FILL, GLYPH_H, OUTLINE, PanelButton, ROW_LABEL, SMALL_SCALE, narrow, text_width};
use crate::macros::{Book, Kind, MAX_NAME, Macro};
use crate::robot::MoveCmd;
use crate::sounds::{Note, NoteLine, parse_saved_notes};

/// The preview box, in design pixels.
pub(super) const PREVIEW: (u32, u32, u32, u32) = (536, 478, 296, 176);
/// The summary line, in design pixels: its left edge, top and width (less Delete when shown).
const SUMMARY: (u32, u32, u32) = (12, 588, 516);
const DELETE: (u32, u32, u32, u32) = (368, 584, 160, 28);
/// A move macro "ends at start" when its end is this close to its start, in metres.
const AT_START_M: f64 = 0.01;
/// The smallest stretch the path preview shows, in metres, so a short wiggle is not drawn huge.
const MIN_SPAN_M: f64 = 0.4;
/// The most characters the writer's text box holds.
pub const TEXT_MAX: usize = 600;

const OK_TEXT: [u8; 4] = [120, 220, 120, 255];
const GRID: [u8; 4] = [60, 60, 68, 255];
const PATH: [u8; 4] = [90, 160, 255, 255];
/// The path's start mark (a dot and S).
pub const START: [u8; 4] = [110, 230, 110, 255];
/// The path's end mark (a dot and E).
pub const END: [u8; 4] = [255, 140, 60, 255];
/// A note's bar in the piano roll.
pub const BAR: [u8; 4] = [90, 160, 255, 255];

/// The writer buttons' rectangles in design pixels.
pub(super) fn design_rect(b: PanelButton) -> Option<(u32, u32, u32, u32)> {
    Some(match b {
        PanelButton::Tab(Kind::Moves) => (12, 478, 92, 34),
        PanelButton::Tab(Kind::Sound) => (110, 478, 92, 34),
        PanelButton::Field(super::Field::Name) => (266, 478, 170, 34),
        PanelButton::Pin => (442, 478, 86, 34),
        PanelButton::Field(super::Field::Text) => (12, 518, 516, 62),
        PanelButton::Delete => DELETE,
        PanelButton::Preview => (12, 616, 116, 38),
        PanelButton::Try => (134, 616, 150, 38),
        PanelButton::Save => (290, 616, 110, 38),
        PanelButton::Cancel => (406, 616, 122, 38),
        _ => return None,
    })
}

/// What the preview shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Preview {
    /// Nothing checked yet, or the text has a mistake.
    #[default]
    Empty,
    /// The path the moves drive, from (0, 0) facing up, in metres.
    Path(Vec<(f64, f64)>),
    /// The notes, one bar each (a rest has none).
    Notes(Vec<Note>),
}

/// What the panel draws for the open writer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WriterView {
    pub kind: Kind,
    pub name: String,
    pub text: String,
    /// `5 moves · 0.2 m · 2.0 s · ends at start`, or what is wrong.
    pub summary: String,
    /// The summary is a good result, not a mistake.
    pub ok: bool,
    pub preview: Preview,
    /// Delete is shown (a saved macro of the session is open); `Some(true)` once clicked, waiting
    /// for the second click.
    pub delete: Option<bool>,
    /// The open macro is pinned (or will be, once saved).
    pub pinned: bool,
}

/// The macro open in the writer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Writer {
    pub kind: Kind,
    pub name: String,
    pub text: String,
    /// The saved macro of the session that was opened with Edit: Delete shows.
    pub editing: Option<String>,
    /// The kind and text as opened (empty for a new draft): anything else is an unsaved change.
    pub opened: (Kind, String),
    /// Delete was clicked once.
    pub delete_armed: bool,
    /// Save found this name taken; a second Save replaces it.
    pub replace_armed: Option<String>,
    /// Pin the draft once it is saved.
    pub pin: bool,
    pub summary: String,
    pub ok: bool,
    pub preview: Preview,
}

impl Writer {
    /// An empty draft.
    #[must_use]
    pub fn new(kind: Kind) -> Writer {
        Writer { kind, opened: (kind, String::new()), ..Writer::default() }
    }

    /// The text or kind changed since it was opened (a recording counts as a change).
    #[must_use]
    pub fn unsaved(&self) -> bool {
        let (kind, text) = &self.opened;
        self.text.trim() != text.trim() || (self.kind != *kind && !self.text.trim().is_empty())
    }

    /// `m` opened with Edit: the session's own macro itself, or a copy (a built-in or shared
    /// macro cannot be changed) named to be saved anew. Checked straight away.
    #[must_use]
    pub fn open(m: &Macro, own: bool, book: &Book) -> Writer {
        let name = if own { m.name.clone() } else { copy_name(&m.name, book) };
        let text = if m.text.is_empty() { raw_moves(&m.move_cmds()) } else { m.text.clone() };
        let opened = (m.kind, text.clone());
        let mut w = Writer { kind: m.kind, name, text, editing: own.then(|| m.name.clone()), opened, ..Writer::default() };
        w.check(book);
        if !own {
            w.summary = format!("{} · a copy of {}: save it under a new name", w.summary, m.name);
        }
        w
    }

    /// A draft of what Rec recorded.
    #[must_use]
    pub fn recorded(tokens: &[String], book: &Book) -> Writer {
        let mut w = Writer { kind: Kind::Moves, text: tokens.join(" "), ..Writer::default() };
        w.check(book);
        w
    }

    /// Forgets a first click on Delete or Save: anything else in between leaves them.
    pub fn disarm(&mut self) {
        self.delete_armed = false;
        self.replace_armed = None;
    }

    /// Checks the text (Preview): the summary, and the path or the piano roll.
    pub fn check(&mut self, book: &Book) {
        let text = self.text.trim();
        let (summary, ok, preview) = match self.kind {
            Kind::Moves if text.is_empty() => ("type moves like F0.3 L90 AR0.2 or a macro @P".to_owned(), false, Preview::Empty),
            Kind::Moves => match book.draft_moves(self.draft_name(), text) {
                Ok(m) => {
                    let (summary, path) = moves_summary(&m.move_cmds());
                    (summary, true, Preview::Path(path))
                }
                Err(e) => (e.to_string(), false, Preview::Empty),
            },
            Kind::Sound if text.is_empty() => ("type notes like C5 E5 G5 /fast or droid happy 1.5".to_owned(), false, Preview::Empty),
            // Its keys overlap, which the piano roll cannot show.
            Kind::Sound if text.starts_with(piano::TUNE) => match piano::saved_sound(text) {
                Ok(sound) => (tune_summary(text, sound.len()), true, Preview::Empty),
                Err(e) => (e, false, Preview::Empty),
            },
            Kind::Sound => match parse_saved_notes(text) {
                Ok(line) => (notes_summary(text, &line), true, Preview::Notes(line.notes)),
                Err(e) => (e, false, Preview::Empty),
            },
        };
        self.summary = summary;
        self.ok = ok;
        self.preview = preview;
    }

    /// The name, or `draft` while it has none.
    #[must_use]
    pub fn draft_name(&self) -> &str {
        if self.name.trim().is_empty() { "draft" } else { self.name.trim() }
    }

    /// What the panel draws.
    #[must_use]
    pub fn view(&self, book: &Book) -> WriterView {
        let saved = book.get(self.name.trim()).is_some();
        WriterView {
            kind: self.kind,
            name: self.name.clone(),
            text: self.text.clone(),
            summary: self.summary.clone(),
            ok: self.ok,
            preview: self.preview.clone(),
            delete: self.editing.as_ref().filter(|n| book.is_own(n)).map(|_| self.delete_armed),
            pinned: if saved { book.is_pinned(self.name.trim()) } else { self.pin },
        }
    }
}

/// `P-copy`, or `P-copy2` and on when that is taken, cut to the longest name allowed.
#[must_use]
pub fn copy_name(name: &str, book: &Book) -> String {
    (1..1000)
        .map(|n| {
            let suffix = if n == 1 { "-copy".to_owned() } else { format!("-copy{n}") };
            let keep = MAX_NAME.saturating_sub(suffix.len());
            format!("{}{suffix}", name.chars().take(keep).collect::<String>())
        })
        .find(|n| book.get(n).is_none())
        .unwrap_or_default()
}

/// Moves as raw `M` tokens, for a macro kept only as moves.
fn raw_moves(moves: &[MoveCmd]) -> String {
    moves.iter().map(|m| format!("M{},{},{}", m.velocity, m.omega, f64::from(m.duration_ms) / 1000.0)).collect::<Vec<_>>().join(" ")
}

/// `5 moves · 0.2 m · 2.0 s · ends at start` (or `ends 0.35 m from start`), and the path.
#[must_use]
pub fn moves_summary(moves: &[MoveCmd]) -> (String, Vec<(f64, f64)>) {
    let raw: Vec<[f64; 3]> = moves.iter().map(|m| [m.velocity, m.omega, f64::from(m.duration_ms)]).collect();
    let path = trail(&raw);
    let metres: f64 = moves.iter().map(|m| m.velocity.abs() * f64::from(m.duration_ms) / 1000.0).sum();
    let secs = f64::from(moves.iter().map(|m| m.duration_ms).fold(0_u32, u32::saturating_add)) / 1000.0;
    let end = path.last().map_or(0.0, |(x, y)| x.hypot(*y));
    let ends = if end < AT_START_M { "ends at start".to_owned() } else { format!("ends {end:.2} m from start") };
    let n = moves.len();
    let plural = if n == 1 { "move" } else { "moves" };
    (format!("{n} {plural} · {metres:.1} m · {secs:.1} s · {ends}"), path)
}

/// `7 notes · 2.0 s`, or `droid phrase · 1.5 s`.
#[must_use]
pub fn notes_summary(text: &str, line: &NoteLine) -> String {
    let secs = f64::from(line.ms()) / 1000.0;
    if text.trim_start().to_ascii_lowercase().starts_with("droid") {
        return format!("droid phrase · {secs:.1} s");
    }
    let n = line.notes.iter().filter(|n| !n.is_rest()).count();
    let plural = if n == 1 { "note" } else { "notes" };
    format!("{n} {plural} · {secs:.1} s")
}

/// `tune · 12 keys · 4.2 s`.
fn tune_summary(text: &str, samples: usize) -> String {
    let tenths = samples * 10 / crate::sounds::SAMPLE_RATE as usize;
    format!("tune · {} keys · {}.{} s", text.split_whitespace().count() - 1, tenths / 10, tenths % 10)
}

/// The piano roll's bars inside `rect` (x, y, width, height): one per note that is not a rest,
/// left to right in time, higher notes higher up; a glide's bar is at its first note.
#[must_use]
pub fn piano_bars(notes: &[Note], rect: (u32, u32, u32, u32)) -> Vec<(u32, u32, u32, u32)> {
    let Some((lo, hi, total)) = roll_range(notes) else {
        return Vec::new();
    };
    let mut at = 0_u32;
    let mut bars = Vec::new();
    for n in notes {
        if !n.is_rest() {
            bars.push(bar(rect, lo, hi, total, at, n.ms, n.midi_from));
        }
        at += n.ms;
    }
    bars
}

/// The lowest and highest pitch shown (at least an octave) and the length, for a roll with notes.
fn roll_range(notes: &[Note]) -> Option<(u8, u8, u32)> {
    let pitches = notes.iter().filter(|n| !n.is_rest()).flat_map(|n| [n.midi_from, n.midi_to]);
    let (lo, hi) = pitches.fold(None, |r: Option<(u8, u8)>, p| Some(r.map_or((p, p), |(lo, hi)| (lo.min(p), hi.max(p)))))?;
    let pad = 12_u8.saturating_sub(hi - lo) / 2;
    let total = notes.iter().map(|n| n.ms).sum::<u32>().max(1);
    Some((lo.saturating_sub(pad + 1), hi.saturating_add(pad + 1), total))
}

/// The bar of a note at `midi` from `at` for `ms`.
fn bar(rect: (u32, u32, u32, u32), lo: u8, hi: u8, total: u32, at: u32, ms: u32, midi: u8) -> (u32, u32, u32, u32) {
    let (x, y, w, h) = rect;
    let rows = u32::from(hi - lo) + 1;
    let row_h = (h / rows).max(1);
    let x0 = x + narrow(u64::from(at) * u64::from(w) / u64::from(total));
    let x1 = x + narrow(u64::from(at + ms) * u64::from(w) / u64::from(total));
    let row = u32::from(hi.saturating_sub(midi));
    (x0, y + row * row_h, x1.saturating_sub(x0).saturating_sub(1).max(1), row_h.saturating_sub(1).max(1))
}

impl super::Panel {
    /// The summary line and the preview; the writer's buttons and fields are drawn with the rest.
    pub(super) fn draw_writer(self, c: &mut Canvas<'_>, w: &WriterView) {
        let scale = self.text_scale(SMALL_SCALE);
        let (sx, sy, sw) = SUMMARY;
        let room = if w.delete.is_some() { DELETE.0 - sx - 8 } else { sw };
        c.text_within(self.sx(sx), self.sy(sy), self.sx(room), scale, if w.ok { OK_TEXT } else { ERROR_TEXT }, &w.summary);
        let (px, py, pw, ph) = self.preview_rect();
        let border = self.sx(BORDER).max(1);
        c.fill(px, py, pw, ph, OUTLINE);
        c.fill(px + border, py + border, pw.saturating_sub(2 * border), ph.saturating_sub(2 * border), FIELD_FILL);
        let pad = 3 * border;
        let top = py + pad + (GLYPH_H + 3) * scale;
        let inner = (px + pad, top, pw.saturating_sub(2 * pad), (py + ph).saturating_sub(top + pad));
        let title = match &w.preview {
            Preview::Empty => "preview".to_owned(),
            Preview::Path(points) => match draw_path(c, inner, points, scale) {
                Some(step) => format!("path · grid {step} m"),
                None => "path".to_owned(),
            },
            Preview::Notes(notes) => {
                draw_roll(c, inner, notes, scale);
                "piano roll".to_owned()
            }
        };
        c.text_within(px + pad, py + pad, pw.saturating_sub(2 * pad), scale, ROW_LABEL, &title);
    }
}

/// The path inside `rect`, fitted and centred, on a grid, with the start (S, green) and the end
/// (E, orange) marked; the grid's size in metres, for the title.
fn draw_path(c: &mut Canvas<'_>, (x, y, w, h): (u32, u32, u32, u32), points: &[(f64, f64)], text: u32) -> Option<f64> {
    if w < 4 || h < 4 {
        return None;
    }
    let (mut x0, mut x1, mut y0, mut y1) = (0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64);
    for (px, py) in points {
        (x0, x1, y0, y1) = (x0.min(*px), x1.max(*px), y0.min(*py), y1.max(*py));
    }
    let (span_x, span_y) = ((x1 - x0).max(MIN_SPAN_M), (y1 - y0).max(MIN_SPAN_M));
    let scale = (f64::from(w - 4) / span_x).min(f64::from(h - 4) / span_y);
    let (cx, cy) = (f64::midpoint(x0, x1), f64::midpoint(y0, y1));
    let to_px = |px: f64, py: f64| -> Option<(u32, u32)> {
        let sx = f64::from(x) + f64::from(w) / 2.0 + (px - cx) * scale;
        let sy = f64::from(y) + f64::from(h) / 2.0 - (py - cy) * scale;
        let inside = sx >= f64::from(x) && sy >= f64::from(y) && sx < f64::from(x + w) && sy < f64::from(y + h);
        inside.then(|| (to_u32(sx), to_u32(sy)))
    };
    // The grid: every 0.1 m, or every 0.5 m when that would be too dense.
    let step = if 0.1 * scale >= 6.0 { 0.1 } else { 0.5 };
    let half = (f64::from(w.max(h)) / scale / step).ceil();
    let mut k = -half;
    while k <= half {
        let gx = (cx / step).round() * step + k * step;
        let gy = (cy / step).round() * step + k * step;
        if let Some((sx, _)) = to_px(gx, cy) {
            c.fill(sx, y, 1, h, GRID);
        }
        if let Some((_, sy)) = to_px(cx, gy) {
            c.fill(x, sy, w, 1, GRID);
        }
        k += 1.0;
    }
    for (px, py) in points {
        if let Some((sx, sy)) = to_px(*px, *py) {
            c.fill(sx.saturating_sub(1), sy.saturating_sub(1), 3, 3, PATH);
        }
    }
    let mut mark = |p: (f64, f64), rgba, label: &str, right: bool| {
        if let Some((sx, sy)) = to_px(p.0, p.1) {
            c.fill(sx.saturating_sub(3), sy.saturating_sub(3), 7, 7, rgba);
            // The letter beside the dot, kept inside the box.
            let lw = text_width(label, text);
            let lx = if right { (sx + 6).min((x + w).saturating_sub(lw)) } else { sx.saturating_sub(6 + lw).max(x) };
            let ly = sy.saturating_sub(GLYPH_H * text / 2).clamp(y, (y + h).saturating_sub(GLYPH_H * text));
            c.text(lx, ly, text, rgba, label);
        }
    };
    if let Some(end) = points.last() {
        mark(*end, END, "E", true);
    }
    mark((0.0, 0.0), START, "S", false);
    Some(step)
}

/// The piano roll inside `rect`: the highest and lowest notes named up the side, the length
/// along the bottom (`0` and `2.0 s`), one bar a note; a glide is drawn as a stair from one note to
/// the other.
fn draw_roll(c: &mut Canvas<'_>, (x, y, w, h): (u32, u32, u32, u32), notes: &[Note], text: u32) {
    let Some((lo, hi, total)) = roll_range(notes) else {
        return;
    };
    let pitches = notes.iter().filter(|n| !n.is_rest()).flat_map(|n| [n.midi_from, n.midi_to]);
    let (top, bottom) = (pitches.clone().max().unwrap_or(hi), pitches.min().unwrap_or(lo));
    let label_w = 3 * ADVANCE * text + 2;
    let axis_h = (GLYPH_H + 2) * text;
    let rect = (x + label_w, y, w.saturating_sub(label_w), h.saturating_sub(axis_h));
    // Pitch labels beside their rows, the time axis under the bars.
    for midi in if top == bottom { vec![top] } else { vec![top, bottom] } {
        let (_, by, _, bh) = bar(rect, lo, hi, total, 0, 0, midi);
        let ly = (by + bh / 2).saturating_sub(GLYPH_H * text / 2).clamp(y, (y + rect.3).saturating_sub(GLYPH_H * text));
        c.text(x, ly, text, ROW_LABEL, &note_name(midi));
    }
    let axis_y = y + rect.3 + 1;
    c.fill(rect.0, axis_y, rect.2, 1, GRID);
    c.text(rect.0, axis_y + 2, text, ROW_LABEL, "0");
    let end = format!("{:.1} s", f64::from(total) / 1000.0);
    c.text((rect.0 + rect.2).saturating_sub(text_width(&end, text)), axis_y + 2, text, ROW_LABEL, &end);
    let mut at = 0_u32;
    for n in notes {
        if n.midi_from == n.midi_to || n.is_rest() {
            if !n.is_rest() {
                let (bx, by, bw, bh) = bar(rect, lo, hi, total, at, n.ms, n.midi_from);
                c.fill(bx, by, bw, bh, BAR);
            }
        } else {
            const STEPS: u32 = 8;
            for k in 0..STEPS {
                let t = f64::from(k) / f64::from(STEPS - 1);
                let midi = f64::from(n.midi_from) + (f64::from(n.midi_to) - f64::from(n.midi_from)) * t;
                let (from, to) = (at + n.ms * k / STEPS, at + n.ms * (k + 1) / STEPS);
                let (bx, by, bw, bh) = bar(rect, lo, hi, total, from, to - from, to_u8(midi));
                c.fill(bx, by, bw + 1, bh, BAR);
            }
        }
        at += n.ms;
    }
}

/// `C5`, `F#4`: a MIDI pitch's name.
#[must_use]
pub fn note_name(midi: u8) -> String {
    const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
    format!("{}{}", NAMES[usize::from(midi % 12)], i32::from(midi / 12) - 1)
}

/// A pixel coordinate already checked to be on the panel.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn to_u32(v: f64) -> u32 {
    v.clamp(0.0, f64::from(u32::MAX)) as u32
}

/// A MIDI pitch between two MIDI pitches.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn to_u8(v: f64) -> u8 {
    v.round().clamp(0.0, 127.0) as u8
}
