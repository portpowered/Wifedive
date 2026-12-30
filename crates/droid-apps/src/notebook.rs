//! What an agent wrote down: pages with text, strokes and pictures. The pages are plain data for
//! the program to store; the pictures are files in a folder.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::canvas::Point;
use crate::files;

/// How wide a picture is on a page.
pub const PICTURE_W: u32 = 240;
/// The largest picture that is read, in pixels.
const MAX_PIXELS: usize = 4_000_000;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    pub text: String,
    /// Strokes, in the page's coordinates (see [`crate::notes::ORIGIN`]).
    pub lines: Vec<Vec<Point>>,
    /// Pictures by their number in [`Notebook::pictures`], and where their corner is.
    pub pins: Vec<(usize, Point)>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notebook {
    /// The open page. The others are in [`Notebook::other_pages`], so files from before there were
    /// several pages still open.
    #[serde(flatten)]
    pub page: Page,
    #[serde(default)]
    pub other_pages: Vec<Page>,
    /// The place of the open page among all.
    #[serde(default)]
    pub page_index: usize,
    /// File names of the pictures.
    #[serde(default)]
    pub pictures: Vec<String>,
}

impl Notebook {
    #[must_use]
    pub fn pages(&self) -> usize {
        self.other_pages.len() + 1
    }

    pub fn go_to(&mut self, index: usize) {
        if index != self.page_index && index <= self.other_pages.len() {
            self.other_pages.insert(self.page_index, std::mem::take(&mut self.page));
            self.page = self.other_pages.remove(index);
            self.page_index = index;
        }
    }

    /// Puts `page` at `index` and opens it.
    pub fn insert_page(&mut self, index: usize, page: Page) {
        self.other_pages.insert(self.page_index, std::mem::replace(&mut self.page, page));
        self.page_index = index;
    }

    /// Takes the open page out, unless it is the only one.
    pub fn remove_page(&mut self) -> Option<Page> {
        if self.other_pages.is_empty() {
            return None;
        }
        self.page_index = self.page_index.min(self.other_pages.len() - 1);
        let next = self.other_pages.remove(self.page_index);
        Some(std::mem::replace(&mut self.page, next))
    }

    /// Forgets the pictures that `gone` names, and takes them off their pages. It is given a picture's
    /// name and whether it is on a page.
    pub fn tidy(&mut self, gone: impl Fn(&str, bool) -> bool) {
        let mut places = vec![None; self.pictures.len()];
        let mut pages: Vec<&mut Page> = self.other_pages.iter_mut().chain([&mut self.page]).collect();
        let mut kept = Vec::new();
        for (id, name) in std::mem::take(&mut self.pictures).into_iter().enumerate() {
            if !gone(&name, pages.iter().any(|p| p.pins.iter().any(|(i, _)| *i == id))) {
                places[id] = Some(kept.len());
                kept.push(name);
            }
        }
        for page in &mut pages {
            page.pins = page.pins.iter().filter_map(|(id, at)| Some(((*places.get(*id)?)?, *at))).collect();
        }
        self.pictures = kept;
    }
}

/// Whether `name` is a picture in `dir` that can be shown.
#[must_use]
pub fn readable(dir: &Path, name: &str) -> bool {
    read(dir, name).is_ok()
}

/// A picture as it is on a page: RGBA8, [`PICTURE_W`] wide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub size: Point,
    pub rgba: Vec<u8>,
}

/// The picture files, and the pictures that are shown now.
#[derive(Debug)]
pub struct Album {
    dir: PathBuf,
    /// The picture that Insert puts on the page.
    pub selected: usize,
    pub shown: HashMap<usize, Picture>,
}

impl Album {
    /// The pictures of `book` in `dir`, with the newest one selected.
    ///
    /// # Errors
    /// A picture that is shown cannot be read, or the notebook is damaged.
    pub fn open(dir: &Path, book: &Notebook) -> io::Result<Self> {
        if book.page_index > book.other_pages.len() {
            return Err(io::Error::other("invalid Notes page index"));
        }
        let mut album = Self { dir: dir.to_owned(), selected: book.pictures.len().saturating_sub(1), shown: HashMap::new() };
        album.load(book)?;
        Ok(album)
    }

    /// Reads the pictures of the open page and the selected one, and forgets the others.
    ///
    /// # Errors
    /// A picture cannot be read.
    pub fn load(&mut self, book: &Notebook) -> io::Result<()> {
        let needed = |i: usize| i == self.selected || book.page.pins.iter().any(|(id, _)| *id == i);
        self.shown.retain(|i, _| needed(*i));
        for i in book.page.pins.iter().map(|p| p.0).chain([self.selected]) {
            if let (false, Some(name)) = (self.shown.contains_key(&i), book.pictures.get(i)) {
                self.shown.insert(i, read(&self.dir, name)?);
            }
        }
        Ok(())
    }

    /// Saves RGBA8 pixels as a new picture, listed in `book` and selected. The caller saves
    /// `book`, then calls [`Album::load`].
    ///
    /// # Errors
    /// The folder cannot be written.
    pub fn add(&mut self, book: &mut Notebook, rgba: &[u8], size: Point) -> io::Result<()> {
        let name = format!("{}.png", uuid::Uuid::new_v4());
        files::write_png(&self.dir.join(&name), rgba, size)?;
        self.selected = book.pictures.len();
        book.pictures.push(name);
        Ok(())
    }

    /// How much room picture `id` takes on a page.
    #[must_use]
    pub fn size(&self, id: usize) -> Point {
        self.shown.get(&id).map_or((PICTURE_W, PICTURE_W * 2 / 3), |p| p.size)
    }
}

/// A small one of the picture in that file of a notebook, RGBA8, and its size.
///
/// # Errors
/// It is no picture, or cannot be read.
pub(crate) fn preview(dir: &Path, name: &str) -> io::Result<(Vec<u8>, Point)> {
    read(dir, name).map(|picture| (picture.rgba, picture.size))
}

fn read(dir: &Path, name: &str) -> io::Result<Picture> {
    let invalid = || io::Error::other("invalid picture");
    if Path::new(name).extension() != Some("png".as_ref()) || Path::new(name).file_name() != Some(name.as_ref()) {
        return Err(io::Error::other("invalid picture name"));
    }
    let mut reader = png::Decoder::new(BufReader::new(File::open(dir.join(name))?)).read_info()?;
    let bytes = reader.output_buffer_size().filter(|n| *n <= MAX_PIXELS * 4).ok_or_else(invalid)?;
    let mut rgba = vec![0; bytes];
    let info = reader.next_frame(&mut rgba)?;
    if (info.color_type, info.bit_depth) != (png::ColorType::Rgba, png::BitDepth::Eight) || info.width == 0 || info.height > 4 * info.width
    {
        return Err(invalid());
    }
    let size = (PICTURE_W, (PICTURE_W * info.height / info.width).max(1));
    let mut small = vec![0; (size.0 * size.1 * 4) as usize];
    crate::canvas::Canvas::new(&mut small, size.0).picture((0, 0, size.0, size.1), &rgba, (info.width, info.height));
    Ok(Picture { size, rgba: small })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(text: &str) -> Page {
        Page { text: text.into(), ..Page::default() }
    }

    #[test]
    fn pages_keep_their_order() {
        let mut book = Notebook { page: page("a"), ..Notebook::default() };
        assert_eq!(book.remove_page(), None, "the only page stays");
        book.insert_page(1, page("b"));
        book.insert_page(2, page("c"));
        book.go_to(9);
        assert_eq!((book.page_index, book.pages()), (2, 3));
        book.go_to(0);
        assert_eq!(book.page.text, "a");
        book.go_to(1);
        assert_eq!(book.remove_page(), Some(page("b")));
        assert_eq!((book.page_index, book.page.text.as_str()), (1, "c"));
        book.remove_page();
        assert_eq!((book.page_index, book.page.text.as_str()), (0, "a"));
    }

    #[test]
    fn pictures_of_any_shape_fit_the_page_and_only_the_shown_ones_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let mut book = Notebook::default();
        let mut album = Album::open(dir.path(), &book).unwrap();
        for (value, size) in [(10, (960, 640)), (20, (1280, 720))] {
            album.add(&mut book, &vec![value; (size.0 * size.1 * 4) as usize], size).unwrap();
            album.load(&book).unwrap();
        }
        assert_eq!((album.selected, album.shown.len(), album.size(1)), (1, 1, (240, 135)));
        book.page.pins.push((0, (24, 80)));
        let album = Album::open(dir.path(), &book).unwrap();
        assert_eq!(album.shown[&0], Picture { size: (240, 160), rgba: vec![10; 240 * 160 * 4] });
        assert_eq!(album.shown.len(), 2);
    }

    #[test]
    fn pictures_on_no_page_and_missing_ones_are_forgotten() {
        let mut book = Notebook { pictures: ["a", "b", "c", "d"].map(|n| format!("{n}.png")).into(), ..Notebook::default() };
        book.page.pins = vec![(3, (1, 1)), (0, (2, 2)), (9, (3, 3))];
        book.other_pages.push(Page { pins: vec![(3, (4, 4)), (1, (5, 5))], ..Page::default() });
        book.tidy(|name, used| name == "a.png" || !used);
        assert_eq!(book.pictures, ["b.png", "d.png"]);
        assert_eq!(book.page.pins, [(1, (1, 1))]);
        assert_eq!(book.other_pages[0].pins, [(1, (4, 4)), (0, (5, 5))]);
    }

    #[test]
    fn a_damaged_notebook_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("bad.png"), "not a picture").unwrap();
        for name in ["../bad.png", "bad.txt", "missing.png", "bad.png"] {
            let book = Notebook { pictures: vec![name.into()], ..Notebook::default() };
            assert!(Album::open(dir.path(), &book).is_err(), "{name}");
        }
        assert!(Album::open(dir.path(), &Notebook { page_index: 1, ..Notebook::default() }).is_err());
    }
}
