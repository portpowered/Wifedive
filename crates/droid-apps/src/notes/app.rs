//! The notebook as a tab. It writes only to a folder on this computer; the program copies the notebook
//! to where it is kept, which can be slow.

use std::io;
use std::path::PathBuf;

use super::{Edit, Layout, Notes};
use crate::app::{App, Host, Input};
use crate::canvas::{Canvas, Hits, MUTED, Point, Rect, contains, under};
use crate::look::Scale;
use crate::notebook::{Album, Notebook};
use crate::typed;

/// The most pages and pictures of a droid's notebook.
pub const MAX_PAGES: usize = 50;
pub const MAX_PICTURES: usize = 100;
/// How wide a picture is kept, at most.
const PICTURE_W: u32 = 480;
const NOT_STORED: &str = "Not saved yet: your notes are kept for this session only";
/// Right of the page, in design pixels; the rest is in the panel's own, for a panel of 1024x576 or more.
const SAVE_PICTURE: Rect = (848, 462, 208, 44);
const LAYOUT: Layout = Layout {
    page: (8, 8, 648, 350),
    tools: (8, 366),
    pictures: (8, 414),
    pages: (8, 462),
    hint: ((8, 506), 648),
    no_pictures: "No picture yet: Save picture, right",
};

/// The notebook as the program found it, and the folder on this computer that has its pictures. An error
/// is why there is none, in words for the droid.
pub type Found = (Result<Notebook, String>, PathBuf);

pub struct NotesApp {
    scale: Scale,
    desk: Result<Desk, String>,
    /// The notebook has changed since it was last asked for.
    changed: bool,
    /// The last write of the notebook to where it is kept failed.
    unsaved: bool,
    message: String,
}

struct Desk {
    notes: Notes,
    book: Notebook,
    album: Album,
    dir: PathBuf,
}

#[derive(Clone, Copy)]
enum Button {
    SavePicture,
    Edit(Edit),
}

impl Button {
    fn label(self) -> &'static str {
        match self {
            Button::SavePicture => "Save picture",
            Button::Edit(edit) => edit.label(),
        }
    }
}

impl NotesApp {
    #[must_use]
    pub fn new(scale: Scale, (book, dir): Found) -> NotesApp {
        let desk = book.and_then(|book| match Album::open(&dir, &book) {
            Ok(album) => Ok(Desk { notes: Notes::new(LAYOUT).at_most(MAX_PAGES), book, album, dir }),
            Err(e) => Err(format!("The notebook could not be opened: {e}")),
        });
        NotesApp { scale, desk, changed: false, unsaved: false, message: String::new() }
    }

    /// The notebook, if it has changed since the last time.
    pub fn changes(&mut self) -> Option<Notebook> {
        let desk = self.desk.as_ref().ok()?;
        std::mem::take(&mut self.changed).then(|| desk.book.clone())
    }

    /// The notebook was written to where it is kept, or not: then it is asked for again. `true` for the
    /// first failure in a row.
    pub fn stored(&mut self, ok: bool) -> bool {
        let first = !ok && !self.unsaved;
        self.unsaved = !ok;
        if !ok {
            self.changed = true;
            self.message = NOT_STORED.into();
        } else if self.message == NOT_STORED {
            self.message.clear();
        }
        first
    }

    fn paint(&self, canvas: &mut Canvas<'_>) -> Hits<Button> {
        let desk = match &self.desk {
            Ok(desk) => desk,
            Err(why) => {
                canvas.text((8, 16), 1, MUTED, why);
                return Hits::new();
            }
        };
        let drawn = desk.notes.draw(canvas, &desk.book, &desk.album, &self.message);
        let mut hits: Hits<Button> = drawn.into_iter().map(|(r, edit)| (r, Button::Edit(edit))).collect();
        let r = self.scale.rect(SAVE_PICTURE);
        canvas.button(r, Button::SavePicture.label(), None);
        hits.push((r, Button::SavePicture));
        hits
    }

    fn pointer_down(&mut self, p: Point, host: &Host) {
        let button = under(p, |canvas| self.paint(canvas));
        let Ok(desk) = &mut self.desk else { return };
        let changed = match button {
            Some(Button::SavePicture) => {
                self.message.clear();
                self.save_picture(host)
            }
            Some(Button::Edit(edit)) => {
                self.message.clear();
                desk.notes.edit(edit, &mut desk.book, &mut desk.album, &mut self.message)
            }
            None if contains(LAYOUT.page, p) => desk.notes.pointer_down(p, &mut desk.book, &mut desk.album, &mut self.message),
            None => Ok(false),
        };
        self.wrote(changed);
    }

    fn write(&mut self, text: &str) {
        self.message.clear();
        let Ok(desk) = &mut self.desk else { return };
        let mut written = Ok(());
        for (words, back) in typed(text) {
            written = written.and(desk.notes.write(words, &mut desk.book, &mut desk.album, &mut self.message));
            if back {
                desk.notes.backspace(&mut desk.book);
            }
        }
        self.wrote(written.map(|()| true));
    }

    fn wrote(&mut self, changed: io::Result<bool>) {
        match changed {
            Ok(changed) => self.changed |= changed,
            Err(e) => {
                // The page may have changed all the same.
                self.changed = true;
                self.message = format!("A picture could not be kept or read: {e}");
            }
        }
    }

    /// Keeps what the camera shows.
    fn save_picture(&mut self, host: &Host) -> io::Result<bool> {
        let Ok(desk) = &mut self.desk else { return Ok(false) };
        let Some(frame) = host.camera.latest().filter(droid_devices::CameraFrame::is_complete) else {
            self.message = "The camera shows nothing".into();
            return Ok(false);
        };
        if desk.book.pictures.len() >= MAX_PICTURES {
            desk.book.tidy(|_, used| !used);
            desk.notes = Notes::new(LAYOUT).at_most(MAX_PAGES);
            desk.album = Album::open(&desk.dir, &desk.book)?;
            self.changed = true;
            if desk.book.pictures.len() >= MAX_PICTURES {
                self.message = format!("There are {MAX_PICTURES} pictures. Erase one first");
                return Ok(false);
            }
        }
        let w = frame.width.min(PICTURE_W);
        let h = (frame.height * w / frame.width).max(1);
        let mut small = vec![0; w as usize * h as usize * 4];
        Canvas::new(&mut small, w).picture((0, 0, w, h), &frame.rgba, (frame.width, frame.height));
        desk.album.add(&mut desk.book, &small, (w, h))?;
        desk.album.load(&desk.book)?;
        self.message = "Picture saved. Insert image puts it here".into();
        Ok(true)
    }

    fn pointer_up(&mut self) {
        if let Ok(desk) = &mut self.desk {
            self.changed |= desk.notes.pointer_up();
        }
    }
}

impl App for NotesApp {
    fn guide(&self) -> &'static str {
        "Notes: your own notebook, kept for your next sessions. Type, Draw, Erase, turn pages; Save picture keeps what the camera shows, \
Insert image puts it on the page."
    }

    fn draw(&self, canvas: &mut Canvas<'_>) -> Hits<String> {
        self.paint(canvas).into_iter().map(|(r, b)| (r, b.label().to_owned())).collect()
    }

    fn input(&mut self, input: Input<'_>, host: &Host) {
        match input {
            Input::Open => self.message.clear(),
            Input::Down(p) => self.pointer_down(p, host),
            Input::Drag(p) => {
                if let Ok(desk) = &mut self.desk {
                    desk.notes.pointer_move(p, &mut desk.book, &desk.album);
                }
            }
            Input::Up | Input::Close | Input::Stop => self.pointer_up(),
            Input::Key(c, true) => self.write(c.encode_utf8(&mut [0; 4])),
            Input::Key(_, false) => {}
            Input::Text(text) => self.write(text),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::Bench;

    const PANEL: Scale = Scale { width: 1024, height: 576 };

    fn notebook(found: Found) -> Bench<NotesApp> {
        Bench::new(PANEL, NotesApp::new(PANEL, found))
    }

    #[test]
    fn a_page_is_written_drawn_on_and_gets_a_picture_with_the_pointer() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = notebook((Ok(Notebook::default()), dir.path().to_owned()));
        let empty = b.picture();
        b.text("Milk");
        b.input(Input::Key('\u{8}', true));
        b.input(Input::Key('\u{8}', false));
        b.click("Draw");
        b.input(Input::Down((100, 100)));
        b.input(Input::Drag((200, 140)));
        b.release();
        b.click("Save picture");
        b.click("Insert image");
        assert_ne!(b.picture(), empty);
        let page = b.app.changes().unwrap().page;
        assert_eq!((page.text.as_str(), page.lines.len(), page.pins.len()), ("Mil", 1, 1));
        b.click("+ Page");
        b.text("Two");
        b.click("<");
        assert_eq!(b.app.changes().unwrap().page.text, "Mil");
    }

    #[test]
    fn a_full_notebook_forgets_the_pictures_that_are_on_no_page() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = notebook((Ok(Notebook::default()), dir.path().to_owned()));
        b.click("Save picture");
        b.click("Insert image");
        for _ in 1..MAX_PICTURES {
            b.click("Save picture");
        }
        assert_eq!(b.app.changes().unwrap().pictures.len(), MAX_PICTURES);
        assert!(b.app.changes().is_none(), "asked for once");
        b.click("Save picture");
        let book = b.app.changes().unwrap();
        assert_eq!(book.pictures.len(), 2, "the one on the page, and the new one");

        b.sees(None);
        b.click("Save picture");
        assert!(b.app.changes().is_none() && b.app.message.contains("shows nothing"));
    }

    #[test]
    fn a_notebook_that_could_not_be_stored_is_asked_for_again() {
        let mut b = notebook((Ok(Notebook::default()), PathBuf::new()));
        b.text("milk\u{8}\u{8}nt");
        assert_eq!(b.app.changes().unwrap().page.text, "mint");
        assert!(b.app.stored(false) && b.app.changes().is_some());
        assert!(!b.app.stored(false), "said once");
        assert!(!b.app.stored(true));
        assert_eq!(b.app.message, "", "it is saved now");
    }

    #[test]
    fn without_a_notebook_the_tab_says_why() {
        let mut b = notebook((Err("There is none".into()), PathBuf::new()));
        let shown = b.picture();
        b.text("a");
        b.input(Input::Down((100, 100)));
        assert!(b.names().is_empty() && b.app.changes().is_none());
        assert!(shown == b.picture() && shown.as_chunks::<4>().0.contains(&MUTED));
    }
}
