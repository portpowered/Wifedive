//! What of the tab can be clicked, and how it is drawn: the macro row right of the camera (Hold, New,
//! Edit and Rec, the filters, eight macros a page and the page buttons), and under the camera the MOVE and
//! NOTES lines with Go and Play, or the writer while a macro is open.

use droid_moves::macros::{Filter, Kind, Macro, PAGE_SIZE};

use super::{Field, Macros, writer};
use crate::canvas::{Canvas, Color, Hits, Rect};
use crate::font::{ADVANCE, GLYPH_H, text_width};
use crate::look::{
    FIELD_FILL, GREYED_FILL, GREYED_LABEL, LABEL, MACRO_FILL, OUTLINE, PRESSED_FILL, PRESSED_LABEL, ROW_BUTTON_FILL, ROW_LABEL, SOUND_FILL,
    STOP_FILL, Scale,
};
use crate::small;

/// The two columns of macros, and the rows of them.
const COLUMN_X: [u32; 2] = [848, 1064];
const GRID_Y: u32 = 292;
const ROW_STEP: u32 = 41;
/// The left edge of the row labels and of the help line.
const LABEL_X: u32 = 12;
/// The help line under the rows, when the writer is closed.
const HELP_Y: u32 = 590;
const HELP: &str = "MOVE takes moves (F B L R AL AR M W), macros (@name) and sounds (\u{266a}name). NOTES plays notes.";
/// The same for a pan-tilt camera.
const HELP_PAN_TILT: &str = "MOVE takes turns (L R), tilts (U D), waits (W), macros (@name) and sounds (\u{266a}name). NOTES plays notes.";

pub const FOCUS_OUTLINE: Color = [255, 200, 0, 255];
const FIELD_TEXT: Color = [230, 230, 160, 255];

/// A button or a text field of the tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    /// While it is on, a click on a macro repeats it, and a second one lets it go.
    Hold,
    /// Opens the writer on a new macro.
    New,
    /// The next macro clicked opens in the writer instead of playing.
    Edit,
    /// Records driving into a draft; a second click opens it in the writer.
    Rec,
    Filter(Filter),
    PagePrev,
    PageNext,
    /// The macro in this slot of the page (0 to 7, two columns of four).
    Macro(usize),
    /// Typed text goes into it after a click.
    Field(Field),
    /// Runs the MOVE line.
    Go,
    /// Plays the NOTES line.
    Play,
    /// The writer's Moves or Sound tab.
    Tab(Kind),
    Pin,
    Delete,
    Preview,
    /// Plays the writer's text without saving it.
    Try,
    Save,
    Cancel,
}

impl Button {
    /// Its rectangle in design pixels.
    pub(super) fn design_rect(self) -> Rect {
        match self {
            Button::Hold => (924, 214, 84, 36),
            Button::New => (1012, 214, 84, 36),
            Button::Edit => (1100, 214, 84, 36),
            Button::Rec => (1188, 214, 84, 36),
            Button::Filter(f) => (COLUMN_X[0] + 106 * small(Filter::ALL.iter().position(|x| *x == f).unwrap_or(0)), 254, 100, 34),
            Button::Macro(i) => (COLUMN_X[i % 2], GRID_Y + small(i / 2) * ROW_STEP, 208, 37),
            Button::PagePrev => (COLUMN_X[0], 456, 80, 36),
            Button::PageNext => (1192, 456, 80, 36),
            Button::Field(Field::Move) => (90, 478, 620, 44),
            Button::Field(Field::Notes) => (90, 530, 620, 44),
            Button::Go => (718, 478, 114, 44),
            Button::Play => (718, 530, 114, 44),
            Button::Tab(Kind::Moves) => (12, 478, 92, 34),
            Button::Tab(Kind::Sound) => (110, 478, 92, 34),
            Button::Field(Field::Name) => (266, 478, 170, 34),
            Button::Pin => (442, 478, 86, 34),
            Button::Field(Field::Text) => (12, 518, 516, 62),
            Button::Delete => (368, 584, 160, 28),
            Button::Preview => (12, 616, 116, 38),
            Button::Try => (134, 616, 150, 38),
            Button::Save => (290, 616, 110, 38),
            Button::Cancel => (406, 616, 122, 38),
        }
    }

    /// Its rectangle in panel pixels.
    #[must_use]
    pub fn rect(self, scale: Scale) -> Rect {
        scale.rect(self.design_rect())
    }

    /// The words on it when nothing has changed them. A macro has its name, and a field what is typed.
    pub(super) fn label(self) -> &'static str {
        match self {
            Button::Hold => "Hold",
            Button::New => "New",
            Button::Edit => "Edit",
            Button::Rec => "Rec",
            Button::Filter(f) => f.label(),
            Button::PagePrev => "<",
            Button::PageNext => ">",
            Button::Macro(_) => "",
            Button::Field(f) => f.label(),
            Button::Go => "Go",
            Button::Play => "Play",
            Button::Tab(Kind::Moves) => "Moves",
            Button::Tab(Kind::Sound) => "Sound",
            Button::Pin => "Pin",
            Button::Delete => "Delete",
            Button::Preview => "Preview",
            Button::Try => "Try on robot",
            Button::Save => "Save",
            Button::Cancel => "Cancel",
        }
    }
}

impl Macros {
    /// Draws the tab, and says where its buttons are.
    pub(super) fn paint(&self, c: &mut Canvas<'_>) -> Hits<Button> {
        let mut hits = Hits::new();
        self.paint_row(c, &mut hits);
        if self.writer.is_some() {
            self.paint_writer(c, &mut hits);
        } else {
            for (f, button) in [(Field::Move, Button::Go), (Field::Notes, Button::Play)] {
                self.paint_field(c, &mut hits, f);
                self.paint_button(c, &mut hits, button, button.label(), None);
            }
            let help = if self.pan_tilts { HELP_PAN_TILT } else { HELP };
            let x = self.scale.x(LABEL_X);
            c.text_within((x, self.scale.y(HELP_Y)), self.scale.width.saturating_sub(x), self.scale.small_text(), ROW_LABEL, help);
        }
        hits
    }

    fn paint_row(&self, c: &mut Canvas<'_>, hits: &mut Hits<Button>) {
        let s = self.scale;
        let lit = |on: bool| on.then_some((PRESSED_FILL, PRESSED_LABEL));
        let recording = self.recording().is_some().then_some((STOP_FILL, LABEL));
        for (button, colors) in
            [(Button::Hold, lit(self.hold)), (Button::New, None), (Button::Edit, lit(self.edit)), (Button::Rec, recording)]
        {
            self.paint_button(c, hits, button, button.label(), colors);
        }
        let (_, y, _, h) = Button::New.rect(s);
        c.text((s.x(COLUMN_X[0]), y + h.saturating_sub(GLYPH_H * s.small_text()) / 2), s.small_text(), ROW_LABEL, "MACROS");
        for f in Filter::ALL {
            self.paint_button(c, hits, Button::Filter(f), f.label(), lit(f == self.filter));
        }
        let book = self.book();
        let page = book.page(self.filter, self.page);
        let sounding = self.sounding.as_ref().map(|(name, _)| name);
        let is = |name: Option<&String>, m: &Macro| name.is_some_and(|name| name.eq_ignore_ascii_case(&m.name));
        for (i, m) in page.items.iter().filter_map(|name| book.get(name)).take(PAGE_SIZE).enumerate() {
            let colors = match m.kind {
                _ if is(sounding, m) || is(self.held.as_ref(), m) => (PRESSED_FILL, PRESSED_LABEL),
                Kind::Sound if sounding.is_some() => (GREYED_FILL, GREYED_LABEL),
                Kind::Sound => (SOUND_FILL, LABEL),
                Kind::Moves => (MACRO_FILL, LABEL),
            };
            // `*~wiggle`: `*` when pinned, `~` for moves or a note for a sound.
            let kind = if m.kind == Kind::Moves { '~' } else { '\u{266a}' };
            // And a square on the one that repeats, as on the tabs' strip: a click stops it.
            let held = if is(self.held.as_ref(), m) { " \u{25a0}" } else { "" };
            let label = format!("{}{kind}{}{held}", if book.is_pinned(&m.name) { "*" } else { "" }, m.name);
            self.paint_button(c, hits, Button::Macro(i), &label, Some(colors));
        }
        let (px, py, pw, ph) = Button::PagePrev.rect(s);
        let between = (px + pw, py, Button::PageNext.rect(s).0.saturating_sub(px + pw), ph);
        // Before the buttons: a long one goes under them.
        c.label(between, s.small_text(), ROW_LABEL, &page.label());
        for button in [Button::PagePrev, Button::PageNext] {
            self.paint_button(c, hits, button, button.label(), None);
        }
    }

    fn paint_writer(&self, c: &mut Canvas<'_>, hits: &mut Hits<Button>) {
        let Some(w) = &self.writer else { return };
        let book = self.book();
        let (delete, pinned) = (w.delete(&book), w.pinned(&book));
        drop(book);
        let lit = |on: bool| on.then_some((PRESSED_FILL, PRESSED_LABEL));
        for kind in [Kind::Moves, Kind::Sound] {
            let button = Button::Tab(kind);
            self.paint_button(c, hits, button, button.label(), lit(kind == w.kind));
        }
        self.paint_field(c, hits, Field::Name);
        self.paint_button(c, hits, Button::Pin, if pinned { "*Pin" } else { "Pin" }, lit(pinned));
        self.paint_field(c, hits, Field::Text);
        if let Some(asked) = delete {
            let label = if asked { "Click again to delete" } else { "Delete" };
            self.paint_button(c, hits, Button::Delete, label, Some((STOP_FILL, LABEL)));
        }
        for button in [Button::Preview, Button::Try, Button::Save, Button::Cancel] {
            self.paint_button(c, hits, button, button.label(), None);
        }
        writer::draw(self.scale, c, w, delete.is_some());
    }

    fn paint_button(&self, c: &mut Canvas<'_>, hits: &mut Hits<Button>, b: Button, text: &str, colors: Option<(Color, Color)>) {
        let r = b.rect(self.scale);
        self.scale.button(c, r, text, colors.unwrap_or((ROW_BUTTON_FILL, LABEL)));
        hits.push((r, b));
    }

    fn paint_field(&self, c: &mut Canvas<'_>, hits: &mut Hits<Button>, f: Field) {
        let r = Button::Field(f).rect(self.scale);
        let (x, y, w, h) = r;
        hits.push((r, Button::Field(f)));
        let text = self.scale.small_text();
        let middle = y + h.saturating_sub(GLYPH_H * text) / 2;
        let label_x = match f {
            Field::Move | Field::Notes => Some(self.scale.x(LABEL_X)),
            Field::Name => Some(x.saturating_sub(text_width(f.label(), text) + self.scale.x(8))),
            Field::Text => None,
        };
        if let Some(at) = label_x {
            c.text((at, middle), text, ROW_LABEL, f.label());
        }
        let focused = self.focus == Some(f);
        self.scale.outlined(c, r, if focused { FOCUS_OUTLINE } else { OUTLINE }, FIELD_FILL);
        let shown = format!("{}{}", self.text(f), if focused { "_" } else { "" });
        let pad = 4 * self.scale.border();
        let fits = ((w.saturating_sub(2 * pad) / text + 1) / ADVANCE).max(1) as usize;
        if f == Field::Text {
            // The last lines stay in view: that is where the typing is.
            let line_h = (GLYPH_H + 2) * text;
            let rows = (h.saturating_sub(2 * pad) / line_h).max(1) as usize;
            let lines = wrap(&shown, fits);
            for (i, line) in lines.iter().skip(lines.len().saturating_sub(rows)).enumerate() {
                c.text((x + pad, y + pad + small(i) * line_h), text, FIELD_TEXT, line);
            }
            return;
        }
        // The end of a long line stays in view, for the same reason.
        let tail: String = shown.chars().skip(shown.chars().count().saturating_sub(fits)).collect();
        c.text((x + pad, middle), text, FIELD_TEXT, &tail);
    }
}

/// `text` in lines of at most `width` characters, broken at spaces where it can be (a word
/// longer than a line is cut).
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = vec![String::new()];
    for word in text.split(' ') {
        let mut word: Vec<char> = word.chars().collect();
        while let Some(line) = lines.last_mut() {
            let len = line.chars().count();
            let sep = usize::from(len > 0);
            if len + sep + word.len() <= width {
                if sep == 1 {
                    line.push(' ');
                }
                line.extend(word.iter());
                break;
            }
            if len == 0 {
                let rest = word.split_off(width);
                line.extend(word.iter());
                word = rest;
            }
            lines.push(String::new());
        }
    }
    lines
}
