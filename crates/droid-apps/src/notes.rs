//! The notebook's tab: type, draw, erase, place pictures and turn pages. Only the open page can be
//! changed. A picture's file stays when a page with it goes.

mod app;

use std::io;

use crate::canvas::{Canvas, Color, Hits, MINT, MUTED, Point, RED, Rect, WHITE, contains};
use crate::notebook::{Album, Notebook, PICTURE_W, Page};
use crate::{font, small};

pub use self::app::{Found, MAX_PAGES, MAX_PICTURES, NotesApp};

/// Where a page's corner is in its own coordinates, wherever it is drawn.
pub const ORIGIN: Point = (24, 80);
const PAPER: Color = [25, 37, 47, 255];
const DOTS: Color = [47, 64, 77, 255];
/// From the page's edge to its text, the height of a line, and the width of a letter.
const MARGIN: Point = (16, 12);
const LINE_H: u32 = 18;
const LETTER_W: u32 = 2 * font::ADVANCE;
/// The most pictures and strokes on a page, and points in a stroke.
const MAX_PINS: usize = 24;
const MAX_STROKES: usize = 1000;
const MAX_POINTS: usize = 4000;
const FULL: &str = "The notebook is full. Delete a page first";
/// How far from a stroke the eraser still takes it.
const REACH: f64 = 8.;

/// Where the parts of the tab are drawn: the page, and the corners of the three groups of buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub page: Rect,
    /// Text, Draw, Erase, Undo and Clear: 418 x 42.
    pub tools: Point,
    /// The picture to insert: 478 x 42.
    pub pictures: Point,
    /// Turn, add and delete pages: 504 x 36.
    pub pages: Point,
    /// The line that says what a click does, and how much room it has.
    pub hint: (Point, u32),
    /// What to say in the place of the pictures while there is none.
    pub no_pictures: &'static str,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    #[default]
    Text,
    Draw,
    Erase,
}

/// The tab's buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    Tool(Tool),
    Insert,
    PreviousPicture,
    NextPicture,
    Undo,
    Clear,
    Previous,
    Next,
    Add,
    DeletePage,
}

impl Edit {
    /// The words on the button.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Edit::Tool(Tool::Text) => "Text",
            Edit::Tool(Tool::Draw) => "Draw",
            Edit::Tool(Tool::Erase) => "Erase",
            Edit::Insert => "Insert image",
            Edit::PreviousPicture => "Prev",
            Edit::NextPicture => "Next",
            Edit::Undo => "Undo",
            Edit::Clear => "Clear",
            Edit::Previous => "<",
            Edit::Next => ">",
            Edit::Add => "+ Page",
            Edit::DeletePage => "Delete page",
        }
    }
}

enum Undo {
    Change(Page),
    Deleted(usize, Page),
}

enum Drag {
    /// A picture, and where in it the pointer took it.
    Pin(usize, Point),
    Ink,
}

/// The tab's own state. The notebook and its pictures belong to the program, which saves them
/// when a call answers that they changed.
pub struct Notes {
    layout: Layout,
    /// The most pages of the notebook.
    max_pages: usize,
    tool: Tool,
    undo: Option<Undo>,
    /// The last change was typing, so that Undo takes back all of it.
    typing: bool,
    confirm: Option<Edit>,
    drag: Option<Drag>,
}

impl Notes {
    #[must_use]
    pub fn new(layout: Layout) -> Self {
        Self { layout, max_pages: usize::MAX, tool: Tool::default(), undo: None, typing: false, confirm: None, drag: None }
    }

    /// The same for a notebook of at most `pages` pages.
    #[must_use]
    pub fn at_most(mut self, pages: usize) -> Self {
        self.max_pages = pages;
        self
    }

    /// Forgets a first click on Clear or Delete page.
    pub fn cancel_confirm(&mut self) {
        self.confirm = None;
    }

    fn reset(&mut self) {
        *self = Self::new(self.layout).at_most(self.max_pages);
    }

    fn remember(&mut self, page: &Page) {
        self.undo = Some(Undo::Change(page.clone()));
        self.typing = false;
        self.confirm = None;
    }

    fn type_on(&mut self, page: &Page) {
        if !self.typing {
            self.remember(page);
            self.typing = true;
        }
        self.confirm = None;
        self.tool = Tool::Text;
    }

    /// Letters in a line, and lines on a page.
    fn room(&self) -> (usize, usize) {
        let (_, _, w, h) = self.layout.page;
        ((w.saturating_sub(2 * MARGIN.0) / LETTER_W).max(1) as usize, (h.saturating_sub(MARGIN.1) / LINE_H).max(1) as usize)
    }

    fn on_page(&self, (x, y): Point) -> Point {
        let (px, py, _, _) = self.layout.page;
        ((x + ORIGIN.0).saturating_sub(px), (y + ORIGIN.1).saturating_sub(py))
    }

    fn on_screen(&self, (x, y): Point) -> Point {
        let (px, py, _, _) = self.layout.page;
        (x.saturating_add(px).saturating_sub(ORIGIN.0), y.saturating_add(py).saturating_sub(ORIGIN.1))
    }

    /// Draws the page and the buttons. `message` takes the place of the hint.
    pub fn draw(&self, canvas: &mut Canvas<'_>, book: &Notebook, album: &Album, message: &str) -> Hits<Edit> {
        self.draw_page(canvas, &book.page, album);
        let mut bar = Bar { canvas, hits: Hits::new() };
        self.draw_tools(&mut bar);
        self.draw_pictures(&mut bar, book, album);
        self.draw_pages(&mut bar, book);
        let hint = match self.tool {
            _ if !message.is_empty() => message,
            Tool::Draw => "Drag to draw",
            Tool::Erase => "Tap a line, stroke or picture",
            Tool::Text => "Type or drag an image",
        };
        let (at, room) = self.layout.hint;
        bar.canvas.text(at, if font::text_width(hint, 2) > room { 1 } else { 2 }, MUTED, hint);
        bar.hits
    }

    fn draw_page(&self, canvas: &mut Canvas<'_>, page: &Page, album: &Album) {
        let (px, py, w, h) = self.layout.page;
        canvas.fill(self.layout.page, PAPER);
        for y in (py + 16..py + h.saturating_sub(6)).step_by(24) {
            for x in (px + 16..px + w.saturating_sub(10)).step_by(24) {
                canvas.fill((x, y, 2, 2), DOTS);
            }
        }
        for (i, line) in page.text.lines().take(self.room().1).enumerate() {
            canvas.text((px + MARGIN.0, py + MARGIN.1 + small(i) * LINE_H), 2, WHITE, line);
        }
        for &(id, at) in &page.pins {
            if let Some(picture) = album.shown.get(&id) {
                let (x, y) = self.on_screen(at);
                canvas.picture((x, y, picture.size.0, picture.size.1), &picture.rgba, picture.size);
            }
        }
        for stroke in &page.lines {
            let mut previous = None;
            for &p in stroke {
                let p = self.on_screen(p);
                canvas.line(previous.unwrap_or(p), p, MINT);
                previous = Some(p);
            }
        }
    }

    fn draw_tools(&self, bar: &mut Bar<'_, '_>) {
        let (x, y) = self.layout.tools;
        for (i, tool) in [Tool::Text, Tool::Draw, Tool::Erase].into_iter().enumerate() {
            bar.button((x + small(i) * 86, y, 80, 42), Edit::Tool(tool), self.tool == tool);
        }
        bar.button((x + 258, y, 72, 42), Edit::Undo, false);
        bar.button((x + 336, y, 82, 42), Edit::Clear, self.confirm == Some(Edit::Clear));
    }

    fn draw_pictures(&self, bar: &mut Bar<'_, '_>, book: &Notebook, album: &Album) {
        let (x, y) = self.layout.pictures;
        if book.pictures.is_empty() {
            bar.canvas.text((x + 11, y + 15), 2, MUTED, self.layout.no_pictures);
            return;
        }
        bar.button((x, y, 64, 42), Edit::PreviousPicture, false);
        if let Some(picture) = album.shown.get(&album.selected) {
            bar.canvas.picture((x + 70, y + 1, 60, 40), &picture.rgba, picture.size);
        }
        let number = format!("{}/{}", album.selected + 1, book.pictures.len());
        bar.canvas.text((x + 136, y + 15), if number.len() > 5 { 1 } else { 2 }, MUTED, &number);
        bar.button((x + 212, y, 64, 42), Edit::NextPicture, false);
        bar.button((x + 284, y, 194, 42), Edit::Insert, false);
    }

    fn draw_pages(&self, bar: &mut Bar<'_, '_>, book: &Notebook) {
        let (x, y) = self.layout.pages;
        bar.button((x, y, 42, 36), Edit::Previous, false);
        let number = format!("Page {}/{}", book.page_index + 1, book.pages());
        bar.canvas.text((x + 50, y + 11), if number.len() > 12 { 1 } else { 2 }, MUTED, &number);
        bar.button((x + 202, y, 42, 36), Edit::Next, false);
        bar.button((x + 250, y, 100, 36), Edit::Add, false);
        bar.button((x + 356, y, 148, 36), Edit::DeletePage, self.confirm == Some(Edit::DeletePage));
    }

    /// Does what a button says and puts what to tell the agent into `message`. `true` when the
    /// notebook changed.
    ///
    /// # Errors
    /// A picture cannot be read.
    pub fn edit(&mut self, edit: Edit, book: &mut Notebook, album: &mut Album, message: &mut String) -> io::Result<bool> {
        // Choosing a picture changes nothing on the page, so typing goes on after it.
        self.typing &= matches!(edit, Edit::PreviousPicture | Edit::NextPicture);
        if self.confirm.take() != Some(edit) && matches!(edit, Edit::Clear | Edit::DeletePage) {
            self.confirm = Some(edit);
            *message = if edit == Edit::Clear { "Clear page? Click Clear again" } else { "Click Delete page again to confirm" }.into();
            return Ok(false);
        }
        let i = book.page_index;
        match edit {
            Edit::Tool(tool) => {
                self.tool = tool;
                return Ok(false);
            }
            Edit::PreviousPicture => album.selected = album.selected.saturating_sub(1),
            Edit::NextPicture => album.selected = (album.selected + 1).min(book.pictures.len().saturating_sub(1)),
            Edit::Insert => {
                if book.page.pins.len() >= MAX_PINS {
                    *message = "Full page. Add another page".into();
                    return Ok(false);
                }
                self.remember(&book.page);
                let d = small(book.page.pins.len() % 8) * 22;
                book.page.pins.push((album.selected, (54 + d, 110 + d)));
                self.tool = Tool::Text;
            }
            Edit::Previous | Edit::Next => {
                let target = if edit == Edit::Previous { i.saturating_sub(1) } else { (i + 1).min(book.other_pages.len()) };
                if i == target {
                    return Ok(false);
                }
                book.go_to(target);
                self.reset();
            }
            Edit::Add if book.pages() >= self.max_pages => {
                *message = FULL.into();
                return Ok(false);
            }
            Edit::Add => {
                book.insert_page(i + 1, Page::default());
                self.reset();
            }
            Edit::DeletePage | Edit::Clear => self.remove(edit, book, message),
            Edit::Undo => match self.undo.take() {
                Some(Undo::Deleted(index, page)) => book.insert_page(index, page),
                Some(Undo::Change(page)) => book.page = page,
                None => {
                    *message = "Nothing to undo".into();
                    return Ok(false);
                }
            },
        }
        album.load(book)?;
        Ok(true)
    }

    /// Deletes or clears the open page. The only page is cleared.
    fn remove(&mut self, edit: Edit, book: &mut Notebook, message: &mut String) {
        let index = book.page_index;
        if edit == Edit::DeletePage
            && let Some(page) = book.remove_page()
        {
            self.undo = Some(Undo::Deleted(index, page));
            *message = "Page deleted. Undo to restore".into();
        } else {
            self.undo = Some(Undo::Change(std::mem::take(&mut book.page)));
            *message = "Page cleared. Undo to restore".into();
        }
    }

    /// The pointer goes down at `p`, not on a button. `true` when the notebook changed and is to be
    /// saved now; a stroke or a dragged picture is to be saved at [`Notes::pointer_up`].
    ///
    /// # Errors
    /// A picture cannot be read.
    pub fn pointer_down(&mut self, p: Point, book: &mut Notebook, album: &mut Album, message: &mut String) -> io::Result<bool> {
        if !contains(self.layout.page, p) {
            return Ok(false);
        }
        message.clear();
        self.confirm = None;
        let p = self.on_page(p);
        let page = &mut book.page;
        let pin = page.pins.iter().rposition(|(id, (x, y))| {
            let (w, h) = album.size(*id);
            contains((*x, *y, w, h), p)
        });
        match self.tool {
            Tool::Text => {
                if let Some(i) = pin {
                    self.remember(page);
                    let (x, y) = page.pins[i].1;
                    // Raise the dragged picture above overlapping pictures.
                    let item = page.pins.remove(i);
                    page.pins.push(item);
                    self.drag = Some(Drag::Pin(page.pins.len() - 1, (p.0 - x, p.1 - y)));
                }
                Ok(false)
            }
            Tool::Draw if page.lines.len() >= MAX_STROKES => {
                *message = "Full page. Add another page".into();
                Ok(false)
            }
            Tool::Draw => {
                self.remember(page);
                page.lines.push(vec![p]);
                self.drag = Some(Drag::Ink);
                Ok(false)
            }
            Tool::Erase => {
                let before = page.clone();
                if !erase(page, pin, p) {
                    return Ok(false);
                }
                self.remember(&before);
                *message = "Removed. Undo to restore".into();
                album.load(book)?;
                Ok(true)
            }
        }
    }

    /// The pointer moves to `p`: drags a picture, or draws.
    pub fn pointer_move(&mut self, p: Point, book: &mut Notebook, album: &Album) {
        let p = self.on_page(p);
        let (_, _, w, h) = self.layout.page;
        let (right, bottom) = (ORIGIN.0 + w, ORIGIN.1 + h);
        match self.drag {
            Some(Drag::Pin(i, (dx, dy))) => {
                if let Some((id, at)) = book.page.pins.get_mut(i) {
                    let (_, pin_h) = album.size(*id);
                    *at = (
                        p.0.saturating_sub(dx).clamp(ORIGIN.0, right.saturating_sub(PICTURE_W).max(ORIGIN.0)),
                        p.1.saturating_sub(dy).clamp(ORIGIN.1, bottom.saturating_sub(pin_h).max(ORIGIN.1)),
                    );
                }
            }
            Some(Drag::Ink) => {
                if let Some(line) = book.page.lines.last_mut().filter(|l| l.len() < MAX_POINTS) {
                    line.push((p.0.clamp(ORIGIN.0, right - 2), p.1.clamp(ORIGIN.1, bottom - 1)));
                }
            }
            None => {}
        }
    }

    /// Ends a drag. `true` when there was one: the notebook changed.
    pub fn pointer_up(&mut self) -> bool {
        self.drag.take().is_some()
    }

    /// Types `text` at the end of the page. A full page goes on in a new one; in a full notebook the
    /// rest is left out, which `message` says.
    ///
    /// # Errors
    /// A picture cannot be read.
    pub fn write(&mut self, text: &str, book: &mut Notebook, album: &mut Album, message: &mut String) -> io::Result<()> {
        let (letters, lines) = self.room();
        for c in text.chars().filter(|c| c.is_ascii_graphic() || matches!(c, ' ' | '\n')) {
            self.type_on(&book.page);
            let full = book.page.text.rsplit('\n').next().is_some_and(|s| s.len() >= letters);
            if full || c == '\n' {
                if book.page.text.split('\n').count() >= lines {
                    if book.pages() >= self.max_pages {
                        *message = FULL.into();
                        break;
                    }
                    book.insert_page(book.page_index + 1, Page::default());
                    self.reset();
                    self.type_on(&book.page);
                } else {
                    book.page.text.push('\n');
                }
            }
            if c != '\n' {
                book.page.text.push(c);
            }
        }
        album.load(book)
    }

    pub fn backspace(&mut self, book: &mut Notebook) {
        self.type_on(&book.page);
        book.page.text.pop();
    }
}

/// Buttons, collected with what they do.
struct Bar<'c, 'p> {
    canvas: &'c mut Canvas<'p>,
    hits: Hits<Edit>,
}

impl Bar<'_, '_> {
    fn button(&mut self, r: Rect, edit: Edit, lit: bool) {
        let accent = if matches!(edit, Edit::Clear | Edit::DeletePage) { RED } else { MINT };
        self.canvas.button(r, edit.label(), lit.then_some(accent));
        self.hits.push((r, edit));
    }
}

/// Takes away what is on top at `p`: a stroke, else picture `pin`, else a line of text.
fn erase(page: &mut Page, pin: Option<usize>, p: Point) -> bool {
    if let Some(i) = page.lines.iter().rposition(|stroke| touches(stroke, p)) {
        page.lines.remove(i);
        return true;
    }
    if let Some(i) = pin {
        page.pins.remove(i);
        return true;
    }
    let top = ORIGIN.1 + MARGIN.1;
    let row = (p.1.saturating_sub(top) / LINE_H) as usize;
    let mut rows: Vec<_> = page.text.split('\n').collect();
    let on_text = |line: &&str| contains((ORIGIN.0 + 10, top + small(row) * LINE_H, font::text_width(line, 2) + 12, LINE_H), p);
    if !rows.get(row).is_some_and(on_text) {
        return false;
    }
    rows.remove(row);
    page.text = rows.join("\n");
    true
}

fn touches(stroke: &[Point], p: Point) -> bool {
    let delta = |a: Point, b: Point| (f64::from(a.0) - f64::from(b.0), f64::from(a.1) - f64::from(b.1));
    let mut previous = stroke.first().copied().unwrap_or_default();
    for &end in stroke {
        let (dx, dy) = delta(end, previous);
        let (x, y) = delta(p, previous);
        let t = ((dx * x + dy * y) / (dx * dx + dy * dy).max(1.)).clamp(0., 1.);
        if (x - t * dx).hypot(y - t * dy) <= REACH {
            return true;
        }
        previous = end;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page that is smaller than the desktop's and in another place.
    const SMALL: Layout =
        Layout { page: (8, 8, 640, 300), tools: (8, 320), pictures: (8, 370), pages: (8, 420), hint: ((8, 470), 600), no_pictures: "" };

    struct Desk {
        notes: Notes,
        book: Notebook,
        album: Album,
        said: String,
        _dir: tempfile::TempDir,
    }

    impl Desk {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let book = Notebook::default();
            let album = Album::open(dir.path(), &book).unwrap();
            Self { notes: Notes::new(SMALL), book, album, said: String::new(), _dir: dir }
        }
        fn edit(&mut self, edit: Edit) -> bool {
            self.notes.edit(edit, &mut self.book, &mut self.album, &mut self.said).unwrap()
        }
        fn drag(&mut self, from: Point, to: Point) -> bool {
            let changed = self.notes.pointer_down(from, &mut self.book, &mut self.album, &mut self.said).unwrap();
            self.notes.pointer_move(to, &mut self.book, &self.album);
            self.notes.pointer_up() || changed
        }
    }

    #[test]
    fn a_full_notebook_takes_no_more_pages() {
        let mut d = Desk::new();
        d.notes = Notes::new(SMALL).at_most(2);
        assert!(d.edit(Edit::Add) && !d.edit(Edit::Add));
        assert_eq!((d.book.pages(), d.said.as_str()), (2, FULL));
        d.said.clear();
        d.notes.write(&"line\n".repeat(40), &mut d.book, &mut d.album, &mut d.said).unwrap();
        assert_eq!((d.book.pages(), d.said.as_str()), (2, FULL));
        d.edit(Edit::DeletePage);
        d.edit(Edit::DeletePage);
        assert_eq!(d.book.pages(), 1);
        assert!(d.edit(Edit::Add), "there is room again");
    }

    #[test]
    fn choosing_a_picture_does_not_split_what_undo_takes_back() {
        let mut d = Desk::new();
        for _ in 0..2 {
            d.album.add(&mut d.book, &[9; 16], (2, 2)).unwrap();
        }
        d.notes.write("one", &mut d.book, &mut d.album, &mut d.said).unwrap();
        d.edit(Edit::PreviousPicture);
        d.notes.write("two", &mut d.book, &mut d.album, &mut d.said).unwrap();
        assert_eq!(d.book.page.text, "onetwo");
        d.edit(Edit::Undo);
        assert_eq!(d.book.page.text, "");
        d.notes.write("one", &mut d.book, &mut d.album, &mut d.said).unwrap();
        d.edit(Edit::Tool(Tool::Text));
        d.notes.write("two", &mut d.book, &mut d.album, &mut d.said).unwrap();
        d.edit(Edit::Undo);
        assert_eq!(d.book.page.text, "one", "another button does");
    }

    #[test]
    fn what_is_drawn_can_be_taken_away_where_it_is_seen() {
        let mut d = Desk::new();
        d.edit(Edit::Tool(Tool::Draw));
        assert!(d.drag((30, 100), (200, 100)));
        assert_eq!(d.book.page.lines, [[(46, 172), (216, 172)]]);
        let mut px = vec![0; 700 * 520 * 4];
        d.notes.draw(&mut Canvas::new(&mut px, 700), &d.book, &d.album, "");
        assert_eq!(px[(100 * 700 + 120) * 4..][..4], MINT);
        d.edit(Edit::Tool(Tool::Erase));
        assert!(!d.drag((120, 200), (120, 200)), "nothing there");
        assert!(d.drag((120, 104), (120, 104)));
        assert_eq!(d.book.page.lines.len(), 0);
        assert!(d.edit(Edit::Undo));
        assert_eq!(d.book.page.lines.len(), 1);
        assert!(!d.edit(Edit::Undo));
        assert_eq!(d.said, "Nothing to undo");
    }

    #[test]
    fn pictures_stay_on_the_page() {
        let mut d = Desk::new();
        d.album.add(&mut d.book, &[7; 40 * 30 * 4], (40, 30)).unwrap();
        d.album.load(&d.book).unwrap();
        assert!(d.edit(Edit::Insert));
        assert!(d.drag((60, 60), (5000, 5000)));
        let (_, at) = d.book.page.pins[0];
        assert_eq!(at, (24 + 640 - 240, 80 + 300 - 180));
        assert!(d.drag((500, 200), (0, 0)));
        assert_eq!(d.book.page.pins[0].1, ORIGIN);
        for _ in 1..MAX_PINS {
            assert!(d.edit(Edit::Insert));
        }
        assert!(!d.edit(Edit::Insert));
    }

    #[test]
    fn text_wraps_at_the_width_of_the_page() {
        let mut d = Desk::new();
        let (letters, lines) = d.notes.room();
        assert_eq!((letters, lines), (50, 16));
        d.notes.write(&"x".repeat(51), &mut d.book, &mut d.album, &mut d.said).unwrap();
        assert_eq!(d.book.page.text, format!("{}\nx", "x".repeat(50)));
        d.notes.write(&"\n".repeat(15), &mut d.book, &mut d.album, &mut d.said).unwrap();
        assert_eq!((d.book.page_index, d.book.pages()), (1, 2));
        d.notes.write("ok", &mut d.book, &mut d.album, &mut d.said).unwrap();
        d.notes.backspace(&mut d.book);
        assert_eq!(d.book.page.text, "o");
    }

    #[test]
    fn every_button_is_drawn_apart_from_the_page() {
        let mut d = Desk::new();
        d.album.add(&mut d.book, &[7; 4], (1, 1)).unwrap();
        d.album.load(&d.book).unwrap();
        let mut px = vec![0; 700 * 520 * 4];
        let hits = d.notes.draw(&mut Canvas::new(&mut px, 700), &d.book, &d.album, "");
        assert_eq!(hits.len(), 12);
        for (i, ((x, y, w, h), _)) in hits.iter().enumerate() {
            for corner in [(*x, *y), (x + w - 1, y + h - 1)] {
                assert!(!contains(SMALL.page, corner));
                assert_eq!(hits.iter().position(|(r, _)| contains(*r, corner)), Some(i));
            }
        }
    }
}
