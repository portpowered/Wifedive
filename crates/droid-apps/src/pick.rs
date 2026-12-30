//! A list to pick from: what is typed narrows it, and it has pages. The tabs of the devices and of the messages
//! begin with one.

use crate::canvas::{Canvas, Color, Hits, Rect};
use crate::font::{ADVANCE, GLYPH_H};
use crate::look::{FIELD_FILL, GREYED_FILL, GREYED_LABEL, LABEL, MACRO_FILL, OUTLINE, ROW_BUTTON_FILL, ROW_LABEL, Scale};
use crate::me::wrap;
use crate::{small, typed};

/// How many are on a page.
pub(crate) const PAGE: usize = 8;
/// In design pixels, as all here.
const SEARCH: Rect = (12, 8, 690, 44);
const CLEAR: Rect = (712, 8, 120, 44);
const ROW: Rect = (12, 62, 820, 46);
const ROW_STEP: u32 = 54;
const PREVIOUS: Rect = (12, 502, 120, 44);
const NEXT: Rect = (712, 502, 120, 44);
/// The line for what there is to say.
pub(crate) const SAID: Rect = (12, 556, 820, 100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pick {
    /// The row on the page.
    Row(usize),
    Previous,
    Next,
    Clear,
}

#[derive(Default)]
pub(crate) struct Picker {
    search: String,
    page: usize,
}

impl Picker {
    /// The places in `names` of those that have every word of what was typed.
    pub(crate) fn found(&self, names: &[String]) -> Vec<usize> {
        let words: Vec<String> = self.search.split_whitespace().map(str::to_lowercase).collect();
        let has = |name: &String| {
            let name = name.to_lowercase();
            words.iter().all(|word| name.contains(word.as_str()))
        };
        names.iter().enumerate().filter(|(_, name)| has(name)).map(|(i, _)| i).collect()
    }

    /// The page that is shown, and how many there are.
    fn pages(&self, found: usize) -> (usize, usize) {
        let pages = found.div_ceil(PAGE).max(1);
        (self.page.min(pages - 1), pages)
    }

    /// Which of `found` is on that row.
    pub(crate) fn at(&self, found: &[usize], row: usize) -> Option<usize> {
        found.get(self.pages(found.len()).0 * PAGE + row).copied()
    }

    pub(crate) fn turn(&mut self, to: Pick, found: usize) {
        let (page, pages) = self.pages(found);
        match to {
            Pick::Previous => self.page = page.saturating_sub(1),
            Pick::Next => self.page = (page + 1).min(pages - 1),
            Pick::Clear => *self = Picker::default(),
            Pick::Row(_) => {}
        }
    }

    /// Types into the search. `true` when Enter was among it.
    pub(crate) fn write(&mut self, text: &str) -> bool {
        self.page = 0;
        for (words, back) in typed(text) {
            self.search.extend(words.chars().filter(|c| !c.is_control()));
            if back {
                self.search.pop();
            }
        }
        text.contains('\n')
    }

    pub(crate) fn draw(&self, s: Scale, canvas: &mut Canvas<'_>, names: &[String], hint: &str) -> Hits<Pick> {
        let mut hits = Hits::new();
        let found = self.found(names);
        let (page, pages) = self.pages(found.len());
        let r = s.rect(SEARCH);
        s.outlined(canvas, r, OUTLINE, FIELD_FILL);
        let (at, room) = ((r.0 + s.x(12), r.1 + s.y(13)), r.2.saturating_sub(s.x(24)));
        if self.search.is_empty() {
            canvas.text_within(at, room, s.text(3), ROW_LABEL, hint);
        } else {
            canvas.text_within(at, room, s.text(3), LABEL, &format!("{}_", self.search));
        }
        let mut button = |r: Rect, label: &str, pick: Pick, there: bool, fill| {
            let r = s.rect(r);
            s.button(canvas, r, label, if there { (fill, LABEL) } else { (GREYED_FILL, GREYED_LABEL) });
            hits.push((r, pick));
        };
        button(CLEAR, "Clear", Pick::Clear, !self.search.is_empty(), ROW_BUTTON_FILL);
        for (row, i) in found.iter().skip(page * PAGE).take(PAGE).enumerate() {
            let (x, y, w, h) = ROW;
            button((x, y + small(row) * ROW_STEP, w, h), &names[*i], Pick::Row(row), true, MACRO_FILL);
        }
        if pages > 1 {
            button(PREVIOUS, "<", Pick::Previous, page > 0, ROW_BUTTON_FILL);
            button(NEXT, ">", Pick::Next, page + 1 < pages, ROW_BUTTON_FILL);
            let (x, y, w, h) = PREVIOUS;
            canvas.label(s.rect((x + w, y, NEXT.0 - x - w, h)), s.text(3), ROW_LABEL, &format!("{} of {pages}", page + 1));
        }
        hits
    }
}

/// Writes `text` in lines at the top of `r`, in design pixels, and as many as fit.
pub(crate) fn say(s: Scale, canvas: &mut Canvas<'_>, r: Rect, color: Color, text: &str) {
    lines(s, canvas, r, color, text, false);
}

/// [`say`], but of a text that is too long its end.
pub(crate) fn tail(s: Scale, canvas: &mut Canvas<'_>, r: Rect, color: Color, text: &str) {
    lines(s, canvas, r, color, text, true);
}

fn lines(s: Scale, canvas: &mut Canvas<'_>, r: Rect, color: Color, text: &str, end: bool) {
    let (x, y, w, h) = s.rect(r);
    let line = (GLYPH_H + 3) * s.text(3);
    let lines = wrap(text, (w / (ADVANCE * s.text(3))).max(1) as usize);
    let fit = (h / line).max(1) as usize;
    let skipped = if end { lines.len().saturating_sub(fit) } else { 0 };
    for (i, (from, to)) in lines.into_iter().skip(skipped).take(fit).enumerate() {
        canvas.text((x, y + small(i) * line), s.text(3), color, text[from..to].trim_end());
    }
}
