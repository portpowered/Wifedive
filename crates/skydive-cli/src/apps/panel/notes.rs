//! Only the active page is editable. Media stays in the session when a page is removed.
use super::{Command, Drag, Failure, H, IMAGE, MUTED, Panel, Point, W, blit, contains, font, io_failure};
use crate::apps::memory::Page;

#[derive(Default, Clone, Copy, PartialEq)]
pub(super) enum Tool {
    #[default]
    Text,
    Draw,
    Erase,
}
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Edit {
    Tool(Tool),
    Insert,
    Undo,
    Clear,
    Previous,
    Next,
    Add,
    DeletePage,
}
enum Undo {
    Change(Page),
    Deleted(usize, Page),
}
#[derive(Default)]
pub(super) struct Editor {
    tool: Tool,
    undo: Option<Undo>,
    typing: bool,
    pub(super) confirm: Option<Edit>,
}
impl Editor {
    fn remember(&mut self, page: &Page) {
        self.undo = Some(Undo::Change(page.clone()));
        self.typing = false;
        self.confirm = None;
    }
    pub(super) fn typing(&mut self, page: &Page) {
        if !self.typing {
            self.remember(page);
            self.typing = true;
        }
        self.confirm = None;
        self.tool = Tool::Text;
    }
}

impl Panel {
    pub(super) fn notes_toolbar(&mut self) {
        use Edit as E;
        for (i, (name, tool)) in [("Text", Tool::Text), ("Draw", Tool::Draw), ("Erase", Tool::Erase)].into_iter().enumerate() {
            self.button((24 + super::small(i) * 86, 480, 80, 42), name, Command::Notes(E::Tool(tool)), self.editor.tool == tool);
        }
        self.button((282, 480, 72, 42), "Undo", Command::Notes(E::Undo), false);
        self.button((360, 480, 82, 42), "Clear", Command::Notes(E::Clear), self.editor.confirm == Some(E::Clear));
        let n = self.memory.board.pictures.len();
        if n > 0 {
            self.button((458, 480, 64, 42), "Prev", Command::Prev, false);
            if let Some(image) = self.memory.thumbnails.get(&self.memory.selected) {
                blit(&mut self.pixels, (528, 481, 60, 40), image, W, H);
            }
            let number = format!("{}/{}", self.memory.selected + 1, n);
            self.text(594, 495, if number.len() > 5 { 1 } else { 2 }, MUTED, &number);
            self.button((670, 480, 64, 42), "Next", Command::Next, false);
            self.button((742, 480, 194, 42), "Insert image", Command::Notes(E::Insert), false);
        } else {
            self.text(469, 495, 2, MUTED, "Use Save image in any tab");
        }
        self.button((24, 531, 42, 36), "<", Command::Notes(E::Previous), false);
        let number = format!("Page {}/{}", self.memory.board.page_index + 1, self.memory.board.other_pages.len() + 1);
        self.text(74, 542, if number.len() > 12 { 1 } else { 2 }, MUTED, &number);
        self.button((226, 531, 42, 36), ">", Command::Notes(E::Next), false);
        self.button((274, 531, 100, 36), "+ Page", Command::Notes(E::Add), false);
        self.button((380, 531, 148, 36), "Delete page", Command::Notes(E::DeletePage), self.editor.confirm == Some(E::DeletePage));
        let hint = if self.message.is_empty() {
            match self.editor.tool {
                Tool::Draw => "Drag to draw",
                Tool::Erase => "Tap a line, stroke or picture",
                Tool::Text => "Type or drag an image",
            }
        } else {
            &self.message
        };
        font::draw_text(&mut self.pixels, W, 542, 542, if font::text_width(hint, 2) > 394 { 1 } else { 2 }, MUTED, hint);
    }
    pub(super) fn edit_page(&mut self, edit: Edit) -> Result<(), Failure> {
        let e = &mut self.editor;
        e.typing = false;
        if e.confirm.take() != Some(edit) && matches!(edit, Edit::Clear | Edit::DeletePage) {
            e.confirm = Some(edit);
            self.message = if edit == Edit::Clear { "Clear page? Click Clear again" } else { "Click Delete page again to confirm" }.into();
            return Ok(());
        }
        let b = &mut self.memory.board;
        let i = b.page_index;
        match edit {
            Edit::Tool(tool) => {
                e.tool = tool;
                return Ok(());
            }
            Edit::Insert => {
                if b.page.pins.len() >= 24 {
                    self.message = "Full page. Add another page".into();
                    return Ok(());
                }
                e.remember(&b.page);
                let d = super::small(b.page.pins.len() % 8) * 22;
                b.page.pins.push((self.memory.selected, (54 + d, 110 + d)));
                e.tool = Tool::Text;
            }
            Edit::Previous | Edit::Next => {
                let target = if edit == Edit::Previous { i.saturating_sub(1) } else { (i + 1).min(b.other_pages.len()) };
                if i == target {
                    return Ok(());
                }
                b.go_to(target);
                *e = Editor::default();
            }
            Edit::Add => {
                b.insert_page(i + 1, Page::default());
                *e = Editor::default();
            }
            Edit::DeletePage if !b.other_pages.is_empty() => {
                b.page_index = i.min(b.other_pages.len() - 1);
                let next = b.other_pages.remove(b.page_index);
                e.undo = Some(Undo::Deleted(i, std::mem::replace(&mut b.page, next)));
                self.message = "Page deleted. Undo to restore".into();
            }
            Edit::DeletePage | Edit::Clear => {
                e.undo = Some(Undo::Change(std::mem::take(&mut b.page)));
                self.message = "Page cleared. Undo to restore".into();
            }
            Edit::Undo => match e.undo.take() {
                Some(Undo::Deleted(index, page)) => b.insert_page(index, page),
                Some(Undo::Change(page)) => b.page = page,
                None => {
                    self.message = "Nothing to undo".into();
                    return Ok(());
                }
            },
        }
        self.memory.load_images().map_err(io_failure)?;
        self.memory.save().map_err(io_failure)
    }
    pub(super) fn touch_page(&mut self) -> Result<(), Failure> {
        self.message.clear();
        let e = &mut self.editor;
        e.confirm = None;
        let p = self.pointer;
        let page = &mut self.memory.board.page;
        let pin = page.pins.iter().rposition(|(_, (x, y))| contains((*x, *y, IMAGE.0, IMAGE.1), p));
        match e.tool {
            Tool::Text => {
                if let Some(i) = pin {
                    e.remember(page);
                    let (x, y) = page.pins[i].1;
                    // Raise the dragged picture above overlapping pictures.
                    let item = page.pins.remove(i);
                    page.pins.push(item);
                    self.drag = Some(Drag::Pin(page.pins.len() - 1, (p.0 - x, p.1 - y)));
                }
            }
            Tool::Draw => {
                e.remember(page);
                page.lines.push(vec![p]);
                self.drag = Some(Drag::Ink);
            }
            Tool::Erase => {
                // Reverse paint order. Erase only the top item at the pointer.
                if let Some(i) = page.lines.iter().rposition(|stroke| touches(stroke, p)) {
                    e.remember(page);
                    page.lines.remove(i);
                } else if let Some(i) = pin {
                    e.remember(page);
                    page.pins.remove(i);
                } else {
                    let row = (p.1.saturating_sub(92) / 18) as usize;
                    let mut rows: Vec<_> = page.text.split('\n').collect();
                    if !rows.get(row).is_some_and(|line| contains((34, 92 + super::small(row) * 18, font::text_width(line, 2) + 12, 18), p))
                    {
                        return Ok(());
                    }
                    e.remember(page);
                    rows.remove(row);
                    page.text = rows.join("\n");
                }
                self.moves += 1;
                self.message = "Removed. Undo to restore".into();
                self.memory.load_images().map_err(io_failure)?;
                self.memory.save().map_err(io_failure)?;
            }
        }
        Ok(())
    }
    pub(super) fn write_notes(&mut self, text: &str) -> Result<(), Failure> {
        let b = &mut self.memory.board;
        self.message.clear();
        for c in text.chars().filter(|c| c.is_ascii_graphic() || *c == ' ' || *c == '\n') {
            self.editor.typing(&b.page);
            let wrap = b.page.text.rsplit('\n').next().is_some_and(|s| s.len() >= 73);
            if wrap || c == '\n' {
                if b.page.text.split('\n').count() >= 20 {
                    b.insert_page(b.page_index + 1, Page::default());
                    self.editor = Editor::default();
                    self.editor.typing(&b.page);
                } else {
                    b.page.text.push('\n');
                }
            }
            if c != '\n' {
                b.page.text.push(c);
            }
        }
        self.memory.load_images().map_err(io_failure)
    }
}

fn touches(stroke: &[Point], p: Point) -> bool {
    let delta = |a: Point, b: Point| (f64::from(a.0) - f64::from(b.0), f64::from(a.1) - f64::from(b.1));
    let mut prev = stroke.first().copied().unwrap_or_default();
    for &end in stroke {
        let (dx, dy) = delta(end, prev);
        let (x, y) = delta(p, prev);
        let t = ((dx * x + dy * y) / (dx * dx + dy * dy).max(1.)).clamp(0., 1.);
        if (x - t * dx).hypot(y - t * dy) <= 8. {
            return true;
        }
        prev = end;
    }
    false
}
