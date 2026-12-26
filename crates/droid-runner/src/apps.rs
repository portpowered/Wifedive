//! The tabs a droid has besides its device: a piano, a notebook, and what it is told, which it may change
//! for its next session. They are made of the parts the desktop panel uses too ([`droid_apps`]). What moves
//! the device stays where it is on every tab, and so does STOP.
//!
//! [`Apps`] is what the tabs hold. The panel draws it over its own picture, and `app` passes it the
//! clicks and keys. It writes only to a folder on this computer: the run copies the notebook to the
//! agent's folder, which can be slow.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use droid_apps::canvas::{Canvas, Hits, MUTED, Point, RED, Rect, contains};
use droid_apps::me::{self, Me, Profile, Refused, Running, Stored};
use droid_apps::mixer::{FRAME, Mixer};
use droid_apps::notebook::{Album, Notebook};
use droid_apps::notes::{Edit, Layout, Notes};
use droid_apps::piano::{self, Instrument, Piano};
use droid_apps::tabs::Tabs;
use droid_devices::{CameraFrame, Line, Speaker};

use crate::panel::Panel;

/// The most pages and pictures of a droid's notebook.
pub const MAX_PAGES: usize = 50;
pub const MAX_PICTURES: usize = 100;
/// How wide a picture is kept, at most.
const PICTURE_W: u32 = 480;
const READING: &str = "Reading what is saved. Wait a moment";
const NOT_STORED: &str = "Not saved yet: your notes are kept for this session only";
const BUSY: &str = "The speaker is busy or cannot be reached";
/// The bar of tabs and Save picture, in design pixels; the rest is in the panel's own, for a panel of
/// 1024x576 or more.
const BAR: Rect = (848, 594, 424, 48);
const SAVE_PICTURE: Rect = (848, 462, 208, 44);
const KEYS: Rect = (8, 48, 648, 340);
const NOTES: Layout = Layout {
    page: (8, 8, 648, 350),
    tools: (8, 366),
    pictures: (8, 414),
    pages: (8, 462),
    hint: ((8, 506), 648),
    no_pictures: "No picture yet: Save picture, right",
};

/// The page of the Me tab.
const ME: Rect = (8, 8, 648, 516);

/// What a droid is told about its tabs, whatever its owner wrote about the device.
pub const TABS_GUIDE: &str = "The panel has tabs, bottom right; what moves the device, End session and STOP work on each. \
Piano: press and hold a key, or type A W S E D F T G Y H U J K (C4 to C5); Record, Play and Save as macro. \
Notes: your own notebook, kept for your next sessions. Type, Draw, Erase, turn pages; Save picture keeps what the camera shows, \
Insert image puts it on the page. Me: your name, your instructions, how you behave and how hard you think, from your next session on. \
Change something there only when a person clearly asks you to, and then say aloud what you changed. The first tab has the moves, macros and typed notes.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tab {
    /// The device, one that turns where it is.
    Camera,
    /// The device, one that drives.
    Drive,
    Piano,
    Notes,
    /// What the droid is told.
    Me,
}

impl Tab {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Tab::Camera => "Camera",
            Tab::Drive => "Drive",
            Tab::Piano => "Piano",
            Tab::Notes => "Notes",
            Tab::Me => "Me",
        }
    }

    #[must_use]
    pub fn is_device(self) -> bool {
        matches!(self, Tab::Camera | Tab::Drive)
    }
}

/// A button of a tab, or of the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabButton {
    Open(Tab),
    Key(usize),
    Record,
    Replay,
    SaveTune,
    SavePicture,
    Edit(Edit),
    Me(me::Edit),
}

impl TabButton {
    /// What the timeline calls it.
    #[must_use]
    pub fn label(self) -> String {
        match self {
            TabButton::Open(tab) => format!("{} tab", tab.label()),
            TabButton::Key(n) => format!("key {}", piano::NOTES[n]),
            TabButton::Record => "Record".to_owned(),
            TabButton::Replay => "Play tune".to_owned(),
            TabButton::SaveTune => "Save as macro".to_owned(),
            TabButton::SavePicture => "Save picture".to_owned(),
            TabButton::Edit(edit) => format!("notes {edit:?}"),
            TabButton::Me(edit) => format!("me {edit:?}"),
        }
    }
}

/// What a press asks of the rest of the panel.
#[derive(Debug, PartialEq, Eq)]
pub enum Pressed {
    Done,
    /// Another tab is open: what the old one held is to be let go.
    Switched,
    /// The recorded tune is to be saved as a macro with this text.
    Tune(String),
}

/// The notebook as the run found it, and the folder on this computer that has its pictures. An error is
/// why there is none in this run, in words for the droid.
pub type Found = (Result<Notebook, String>, PathBuf);

/// Where what the droid is told in its next session is kept. Calls may take long.
pub trait ProfileStore: Send + Sync {
    /// # Errors
    /// Why it cannot be read.
    fn read(&self) -> Result<Stored, Refused>;
    /// Saves `profile` and answers with what is saved then.
    ///
    /// # Errors
    /// Why it was not saved.
    fn save(&self, profile: &Profile) -> Result<Stored, Refused>;
}

/// What the tabs begin with.
pub struct Given {
    pub notebook: Found,
    /// What this session runs with.
    pub running: Running,
    pub store: Arc<dyn ProfileStore>,
}

/// The Me tab, and its calls to the store, each on a thread of its own.
struct Myself {
    page: Me,
    store: Arc<dyn ProfileStore>,
    answers: (Sender<Answer>, Receiver<Answer>),
    /// It is being read or saved.
    calling: bool,
    message: String,
    /// The message came while another tab was open.
    unseen: bool,
}

enum Answer {
    Read(Result<Stored, Refused>),
    Saved(Result<Stored, Refused>),
}

impl Myself {
    fn new(running: Running, store: Arc<dyn ProfileStore>) -> Myself {
        Myself { page: Me::new(ME, running), store, answers: channel(), calling: false, message: String::new(), unseen: false }
    }

    /// Reads what is saved: the owner may have changed it since the last time.
    fn read(&mut self) {
        self.page.cancel_confirm();
        if !std::mem::take(&mut self.unseen) {
            self.message.clear();
        }
        if !self.calling {
            let store = Arc::clone(&self.store);
            self.call(move || Answer::Read(store.read()));
        }
    }

    fn press(&mut self, edit: me::Edit) {
        self.message.clear();
        if edit == me::Edit::Save && self.calling {
            self.message = READING.into();
        } else if let Some(profile) = self.page.edit(edit, &mut self.message) {
            let store = Arc::clone(&self.store);
            self.call(move || Answer::Saved(store.save(&profile)));
        }
    }

    fn call(&mut self, call: impl FnOnce() -> Answer + Send + 'static) {
        self.calling = true;
        let answers = self.answers.0.clone();
        let started = std::thread::Builder::new().name("droid-profile".into()).spawn(move || _ = answers.send(call()));
        if let Err(e) = started {
            self.calling = false;
            self.page.stored(Err(Refused::Failed(e.to_string())), &mut self.message);
        }
    }

    /// Takes the answer to a call, if it is there; what came of it, for the timeline. `open` is whether the
    /// tab is.
    fn check(&mut self, open: bool) -> Option<String> {
        let answer = self.answers.1.try_recv().ok()?;
        self.calling = false;
        self.unseen = !open;
        Some(match answer {
            Answer::Read(answer) => {
                let known = answer.is_ok();
                let before = self.message.clone();
                if self.message == READING {
                    self.message.clear();
                }
                self.page.read(answer, &mut self.message);
                if known && (self.message.is_empty() || self.message == before) {
                    "read what is saved".to_owned()
                } else {
                    self.message.clone()
                }
            }
            Answer::Saved(answer) => {
                self.page.stored(answer, &mut self.message);
                self.message.clone()
            }
        })
    }
}

struct Desk {
    notes: Notes,
    book: Notebook,
    album: Album,
    dir: PathBuf,
}

/// The tabs of a droid.
pub struct Apps {
    panel: Panel,
    tabs: Tabs<Tab>,
    piano: Piano,
    out: Out,
    desk: Result<Desk, String>,
    me: Myself,
    /// The notebook has changed since it was last asked for.
    changed: bool,
    /// The last write of the notebook to the agent's folder failed.
    unsaved: bool,
    message: String,
}

impl Apps {
    #[must_use]
    pub fn new(panel: Panel, drives: bool, speaker: Arc<dyn Speaker>, given: Given) -> Apps {
        let Given { notebook: (book, dir), running, store } = given;
        let device = if drives { Tab::Drive } else { Tab::Camera };
        let desk = book.and_then(|book| match Album::open(&dir, &book) {
            Ok(album) => Ok(Desk { notes: Notes::new(NOTES).at_most(MAX_PAGES), book, album, dir }),
            Err(e) => Err(format!("The notebook could not be opened: {e}")),
        });
        Apps {
            panel,
            tabs: Tabs::new(vec![device, Tab::Piano, Tab::Notes, Tab::Me], device),
            piano: Piano::default(),
            out: Out::new(speaker),
            desk,
            me: Myself::new(running, store),
            changed: false,
            unsaved: false,
            message: String::new(),
        }
    }

    #[must_use]
    pub fn open(&self) -> Tab {
        self.tabs.open()
    }

    /// Draws the open tab and the bar over the panel's picture.
    pub fn draw(&self, canvas: &mut Canvas<'_>) -> Hits<TabButton> {
        let mut hits = Hits::new();
        match self.open() {
            Tab::Camera | Tab::Drive => {}
            Tab::Piano => self.draw_piano(canvas, &mut hits),
            Tab::Me => {
                let drawn = self.me.page.draw(canvas, &self.me.message);
                hits.extend(drawn.into_iter().map(|(r, edit)| (r, TabButton::Me(edit))));
            }
            Tab::Notes => match &self.desk {
                Err(why) => canvas.text((8, 16), 1, MUTED, why),
                Ok(desk) => {
                    let drawn = desk.notes.draw(canvas, &desk.book, &desk.album, &self.message);
                    hits.extend(drawn.into_iter().map(|(r, edit)| (r, TabButton::Edit(edit))));
                    let r = self.panel.scaled(SAVE_PICTURE);
                    canvas.button(r, "Save picture", None);
                    hits.push((r, TabButton::SavePicture));
                }
            },
        }
        let bar = self.tabs.draw(canvas, self.panel.scaled(BAR), Tab::label);
        hits.extend(bar.into_iter().map(|(r, tab)| (r, TabButton::Open(tab))));
        hits
    }

    fn draw_piano(&self, canvas: &mut Canvas<'_>, hits: &mut Hits<TabButton>) {
        canvas.text((8, 16), 2, MUTED, "Hold a key, or type A W S E D F T G Y H U J K");
        hits.extend(self.piano.draw(canvas, KEYS).into_iter().map(|(r, n)| (r, TabButton::Key(n))));
        let recording = self.piano.recording();
        let buttons = [
            ((8, 404, 116, 42), if recording { "Stop" } else { "Record" }, TabButton::Record),
            ((132, 404, 90, 42), "Play", TabButton::Replay),
            ((230, 404, 186, 42), "Save as macro", TabButton::SaveTune),
        ];
        for (r, label, button) in buttons {
            canvas.button(r, label, (recording && button == TabButton::Record).then_some(RED));
            hits.push((r, button));
        }
        canvas.text((430, 418), 2, MUTED, &format!("{} keys", self.piano.len()));
        canvas.text((8, 470), 2, MUTED, &self.message);
    }

    /// Says so if a sound broke off since the last time. Answers with what came of reading or saving what
    /// the droid is told, for the timeline.
    pub fn check(&mut self) -> Option<String> {
        if self.out.mixer.failed() {
            self.message = "The speaker stopped taking sound".into();
        }
        if let Some(why) = self.out.refusals.try_iter().last() {
            self.message = why;
        }
        self.me.check(self.tabs.open() == Tab::Me)
    }

    /// The button under `p`, as the panel is drawn now.
    #[must_use]
    pub fn hit(&self, p: Point) -> Option<TabButton> {
        let mut pixels = vec![0; self.panel.width() as usize * self.panel.height() as usize * 4];
        let hits = self.draw(&mut Canvas::new(&mut pixels, self.panel.width()));
        hits.into_iter().rev().find(|(r, _)| contains(*r, p)).map(|(_, b)| b)
    }

    /// A click on `button`; `camera` is what the camera shows. A key sounds until [`Apps::pointer_up`].
    pub fn press(&mut self, button: TabButton, camera: Option<&CameraFrame>) -> Pressed {
        self.message.clear();
        match button {
            TabButton::Open(tab) => {
                self.let_go();
                if tab == Tab::Me {
                    self.me.read();
                }
                if self.tabs.switch(tab) {
                    return Pressed::Switched;
                }
            }
            TabButton::Key(n) => {
                let played = self.piano.pointer_down(n, &mut self.out);
                self.tell(played);
            }
            TabButton::Record => {
                self.piano.release_all(&mut self.out);
                self.piano.record();
            }
            TabButton::Replay | TabButton::SaveTune => {
                self.piano.release_all(&mut self.out);
                let Some(tune) = self.piano.tune() else {
                    self.message = "Record some keys first".into();
                    return Pressed::Done;
                };
                if button == TabButton::SaveTune {
                    return Pressed::Tune(format!("{}{tune}", piano::TUNE));
                }
                if let Err(why) = piano::render(&tune).and_then(|sound| self.out.play(sound, None)) {
                    self.message = why;
                }
            }
            TabButton::SavePicture => {
                let saved = self.save_picture(camera);
                self.wrote(saved);
            }
            TabButton::Edit(edit) => {
                if let Ok(desk) = &mut self.desk {
                    let changed = desk.notes.edit(edit, &mut desk.book, &mut desk.album, &mut self.message);
                    self.wrote(changed);
                }
            }
            TabButton::Me(edit) => self.me.press(edit),
        }
        Pressed::Done
    }

    fn tell(&mut self, played: Result<bool, String>) {
        match played {
            Ok(false) => {}
            Ok(true) => self.message = "The recording is full".into(),
            Err(why) => self.message = why,
        }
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

    fn save_picture(&mut self, camera: Option<&CameraFrame>) -> io::Result<bool> {
        let Ok(desk) = &mut self.desk else { return Ok(false) };
        let Some(frame) = camera.filter(|f| f.is_complete()) else {
            self.message = "The camera shows nothing".into();
            return Ok(false);
        };
        if desk.book.pictures.len() >= MAX_PICTURES {
            desk.book.tidy(|_, used| !used);
            desk.notes = Notes::new(NOTES).at_most(MAX_PAGES);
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

    /// The pointer went down at `p`, on no button; whether something there takes it.
    pub fn pointer_down(&mut self, p: Point) -> bool {
        if self.tabs.open() == Tab::Me {
            self.me.message.clear();
            return self.me.page.pointer_down(p);
        }
        let Ok(desk) = &mut self.desk else { return false };
        if self.tabs.open() != Tab::Notes || !contains(NOTES.page, p) {
            return false;
        }
        let changed = desk.notes.pointer_down(p, &mut desk.book, &mut desk.album, &mut self.message);
        self.wrote(changed);
        true
    }

    pub fn pointer_move(&mut self, p: Point) {
        if let Ok(desk) = &mut self.desk {
            desk.notes.pointer_move(p, &mut desk.book, &desk.album);
        }
    }

    pub fn pointer_up(&mut self) {
        self.piano.pointer_up(&mut self.out);
        if let Ok(desk) = &mut self.desk {
            self.changed |= desk.notes.pointer_up();
        }
    }

    /// Holds or lets go of the piano key that `letter` plays; whether there is one.
    pub fn letter(&mut self, letter: char, down: bool) -> bool {
        let Some(n) = piano::key(letter) else { return false };
        if down {
            self.message.clear();
            let played = self.piano.play(n, true, &mut self.out);
            self.tell(played);
        } else {
            self.piano.release(n, &mut self.out);
        }
        true
    }

    /// Types `text` on the open tab: keys on the piano, one after the other, or words in the notebook
    /// or on the Me tab.
    /// `\u{8}` takes a letter back.
    pub fn write(&mut self, text: &str) {
        self.message.clear();
        match self.open() {
            Tab::Camera | Tab::Drive => {}
            Tab::Piano => {
                for n in text.chars().filter_map(piano::key) {
                    let played = self.piano.play(n, false, &mut self.out);
                    self.tell(played);
                }
            }
            Tab::Me => {
                self.me.message.clear();
                for (words, back) in parts(text) {
                    self.me.page.write(words, &mut self.me.message);
                    if back {
                        self.me.page.backspace(&mut self.me.message);
                    }
                }
            }
            Tab::Notes => {
                let Ok(desk) = &mut self.desk else { return };
                let mut written = Ok(());
                for (words, back) in parts(text) {
                    written = written.and(desk.notes.write(words, &mut desk.book, &mut desk.album, &mut self.message));
                    if back {
                        desk.notes.backspace(&mut desk.book);
                    }
                }
                self.wrote(written.map(|()| true));
            }
        }
    }

    /// Lets go of every key and of what is being drawn or moved. What is played goes on to its end.
    fn let_go(&mut self) {
        self.pointer_up();
        self.piano.release_all(&mut self.out);
    }

    /// Lets go of everything and ends every sound of the piano.
    pub fn hush(&mut self) {
        self.let_go();
        self.out.mixer.stop();
    }

    /// Opens the device's tab.
    pub fn back_to_device(&mut self) {
        self.tabs.switch(Tab::Camera);
        self.tabs.switch(Tab::Drive);
    }

    /// Shows `message` on the open tab.
    pub fn say(&mut self, message: &str) {
        message.clone_into(&mut self.message);
    }

    /// The notebook, if it has changed since the last time.
    pub fn changes(&mut self) -> Option<Notebook> {
        let desk = self.desk.as_ref().ok()?;
        std::mem::take(&mut self.changed).then(|| desk.book.clone())
    }

    /// The notebook was written to the agent's folder, or not: then it is asked for again. `true` for the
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
}

/// What is typed, in pieces: words, and whether a letter is taken back after them.
fn parts(text: &str) -> impl Iterator<Item = (&str, bool)> {
    text.split_inclusive('\u{8}').map(|part| part.strip_suffix('\u{8}').map_or((part, false), |words| (words, true)))
}

/// Where the piano sounds.
struct Out {
    mixer: Mixer,
    speaker: Arc<dyn Speaker>,
    /// A whole sound is on its way to the speaker.
    sending: Arc<AtomicBool>,
    /// Why whole sounds were not played.
    refused: Sender<String>,
    refusals: Receiver<String>,
}

impl Out {
    fn new(speaker: Arc<dyn Speaker>) -> Out {
        let (refused, refusals) = channel();
        Out { mixer: Mixer::default(), speaker, sending: Arc::default(), refused, refusals }
    }

    /// Plays a sound on a speaker that takes whole ones only. On a thread of its own: a robot can take
    /// many seconds to answer, and nobody must wait for that.
    fn send(&self, sound: Vec<i16>) -> Result<(), String> {
        if self.sending.swap(true, Ordering::AcqRel) {
            return Err(BUSY.to_owned());
        }
        let (speaker, sending, refused) = (Arc::clone(&self.speaker), Arc::clone(&self.sending), self.refused.clone());
        let started = std::thread::Builder::new().name("droid-piano".into()).spawn(move || {
            if let Err(e) = speaker.play(&sound) {
                let _ = refused.send(e.to_string());
            }
            sending.store(false, Ordering::Release);
        });
        started.map(drop).map_err(|e| {
            self.sending.store(false, Ordering::Release);
            e.to_string()
        })
    }

    fn play(&mut self, sound: Vec<i16>, key: Option<usize>) -> Result<(), String> {
        let Some(line) = self.speaker.line() else {
            return self.send(sound);
        };
        if !line.connected() {
            return Err(BUSY.to_owned());
        }
        // An earlier sound that broke off has nothing to do with this one.
        let _ = self.mixer.failed();
        self.mixer.play(&Arc::new(Through(Arc::clone(&self.speaker))), sound, Duration::ZERO, key).map_err(str::to_owned)
    }
}

impl Instrument for Out {
    type Error = String;
    /// A speaker that only takes whole sounds gets a short note: it could not be ended.
    fn sound(&mut self, n: usize, held: bool) -> Result<(), String> {
        let held = held && self.speaker.line().is_some();
        self.play(piano::saved_sound(&piano::note(n, held))?, held.then_some(n))
    }
    fn release(&mut self, n: usize) {
        self.mixer.release(n);
    }
}

/// The speaker's line, whichever it has at the moment.
struct Through(Arc<dyn Speaker>);

impl Line for Through {
    fn connected(&self) -> bool {
        self.0.line().is_some_and(Line::connected)
    }
    fn send(&self, frame: &[i16; FRAME]) -> bool {
        self.0.line().is_some_and(|l| l.send(frame))
    }
    fn sent(&self) -> u64 {
        self.0.line().map_or(0, Line::sent)
    }
}

/// A store that has nothing, for a panel that is only drawn.
struct NoStore;

impl ProfileStore for NoStore {
    fn read(&self) -> Result<Stored, Refused> {
        Err(Refused::Failed("there is no store".into()))
    }
    fn save(&self, _: &Profile) -> Result<Stored, Refused> {
        self.read()
    }
}

/// What tabs begin with when there is nothing yet: an empty notebook with its pictures in `dir`, and no store.
#[must_use]
pub fn nothing(dir: PathBuf) -> Given {
    Given { notebook: (Ok(Notebook::default()), dir), running: Running::default(), store: Arc::new(NoStore) }
}

/// Where the middle of `button` is on a panel whose open tab shows it, for tests and scripts.
#[must_use]
pub fn place(panel: Panel, tab: Tab, button: TabButton) -> Option<Point> {
    let drives = tab != Tab::Camera;
    let mut apps = Apps::new(panel, drives, Arc::new(droid_devices::SilentSpeaker), nothing(PathBuf::new()));
    apps.tabs.switch(tab);
    let mut pixels = vec![0; panel.width() as usize * panel.height() as usize * 4];
    let hits = apps.draw(&mut Canvas::new(&mut pixels, panel.width()));
    hits.into_iter().find(|(_, b)| *b == button).map(|((x, y, w, h), _)| (x + w / 2, y + h - h / 8))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Instant;

    use droid_devices::{RobotError, SilentSpeaker};

    use super::*;
    use crate::panel::PanelState;
    use crate::panel::writer::WriterView;

    fn apps(dir: &std::path::Path, speaker: Arc<dyn Speaker>) -> Apps {
        Apps::new(Panel::new(1024, 576), true, speaker, nothing(dir.to_owned()))
    }

    fn picture() -> CameraFrame {
        let (width, height) = (960, 540);
        CameraFrame { rgba: Arc::new(vec![200; width as usize * height as usize * 4]), width, height, captured: Instant::now() }
    }

    fn meets((ax, ay, aw, ah): Rect, (bx, by, bw, bh): Rect) -> bool {
        ax < bx + bw && bx < ax + aw && ay < by + bh && by < ay + ah
    }

    #[test]
    fn nothing_of_a_tab_lies_over_a_button_of_the_panel() {
        let dir = tempfile::tempdir().unwrap();
        let panel = Panel::new(1024, 576);
        for writer in [None, Some(WriterView::default())] {
            for tab in [Tab::Drive, Tab::Piano, Tab::Notes, Tab::Me] {
                let mut apps = apps(dir.path(), Arc::new(SilentSpeaker));
                apps.press(TabButton::Open(tab), None);
                let mut pixels = vec![0; 1024 * 576 * 4];
                let hits = apps.draw(&mut Canvas::new(&mut pixels, 1024));
                let state = PanelState { tab: Some(tab), end: Some(false), writer: writer.clone(), ..PanelState::default() };
                for b in state.visible() {
                    let over = hits.iter().find(|(r, _)| meets(*r, panel.button_rect(b)));
                    assert_eq!(over, None, "{b:?} on {tab:?}");
                }
                assert!(hits.iter().all(|((x, y, w, h), _)| x + w <= 1024 && y + h <= 576), "{tab:?}");
            }
        }
    }

    /// A Port OS that answers when it is let to.
    struct Slow(Mutex<Receiver<()>>);

    impl ProfileStore for Slow {
        fn read(&self) -> Result<Stored, Refused> {
            let _ = self.0.lock().unwrap().recv();
            Ok(Stored { profile: Profile { name: "Droid".into(), ..Profile::default() }, allowed: true, left: Some(1) })
        }
        fn save(&self, profile: &Profile) -> Result<Stored, Refused> {
            let _ = self.0.lock().unwrap().recv();
            Ok(Stored { profile: profile.clone(), allowed: true, left: Some(0) })
        }
    }

    #[test]
    fn a_slow_port_os_does_not_hold_the_panel_up() {
        let (let_go, held) = channel();
        let given = Given { store: Arc::new(Slow(Mutex::new(held))), ..nothing(PathBuf::new()) };
        let mut apps = Apps::new(Panel::new(1024, 576), true, Arc::new(SilentSpeaker), given);
        let draws = |apps: &mut Apps| {
            let mut pixels = vec![0; 1024 * 576 * 4];
            apps.draw(&mut Canvas::new(&mut pixels, 1024)).len()
        };
        let answered = |apps: &mut Apps| {
            let deadline = Instant::now() + std::time::Duration::from_secs(30);
            loop {
                if let Some(what) = apps.check() {
                    return what;
                }
                assert!(Instant::now() < deadline, "no answer");
                std::thread::yield_now();
            }
        };
        // Each call stays open while the panel goes on.
        apps.press(TabButton::Open(Tab::Me), None);
        assert!(draws(&mut apps) > 10 && apps.check().is_none());
        apps.press(TabButton::Me(me::Edit::Save), None);
        assert_eq!(apps.me.message, READING);
        apps.press(TabButton::Open(Tab::Drive), None);
        let_go.send(()).unwrap();
        assert_eq!(answered(&mut apps), "read what is saved");

        apps.press(TabButton::Open(Tab::Me), None);
        let_go.send(()).unwrap();
        answered(&mut apps);
        apps.press(TabButton::Me(me::Edit::Think(me::Effort::Low)), None);
        apps.press(TabButton::Me(me::Edit::Save), None);
        apps.press(TabButton::Me(me::Edit::Save), None);
        apps.press(TabButton::Open(Tab::Notes), None);
        assert!(draws(&mut apps) > 10 && apps.check().is_none());
        let_go.send(()).unwrap();
        let saved = "Saved for your next session. Saves left: 0";
        assert_eq!(answered(&mut apps), saved);
        apps.press(TabButton::Open(Tab::Me), None);
        let_go.send(()).unwrap();
        assert_eq!((answered(&mut apps).as_str(), apps.me.message.as_str()), ("read what is saved", saved), "it is told on return");
        apps.press(TabButton::Open(Tab::Drive), None);
        apps.press(TabButton::Open(Tab::Me), None);
        assert_eq!(apps.me.message, "", "once");
    }

    #[test]
    fn a_full_notebook_forgets_the_pictures_that_are_on_no_page() {
        let dir = tempfile::tempdir().unwrap();
        let mut apps = apps(dir.path(), Arc::new(SilentSpeaker));
        let camera = picture();
        apps.press(TabButton::Open(Tab::Notes), None);
        apps.press(TabButton::SavePicture, Some(&camera));
        apps.press(TabButton::Edit(Edit::Insert), None);
        for _ in 1..MAX_PICTURES {
            apps.press(TabButton::SavePicture, Some(&camera));
        }
        assert_eq!(apps.changes().unwrap().pictures.len(), MAX_PICTURES);
        assert!(apps.changes().is_none(), "asked for once");
        apps.press(TabButton::SavePicture, Some(&camera));
        let book = apps.changes().unwrap();
        assert_eq!(book.pictures.len(), 2, "the one on the page, and the new one");

        apps.press(TabButton::SavePicture, None);
        assert!(apps.changes().is_none() && apps.message.contains("shows nothing"));
    }

    #[test]
    fn a_notebook_that_could_not_be_stored_is_asked_for_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut apps = apps(dir.path(), Arc::new(SilentSpeaker));
        apps.press(TabButton::Open(Tab::Notes), None);
        apps.write("milk\u{8}\u{8}nt");
        assert_eq!(apps.changes().unwrap().page.text, "mint");
        assert!(apps.stored(false) && apps.changes().is_some());
        assert!(!apps.stored(false), "said once");
        assert!(!apps.stored(true));
        assert_eq!(apps.message, "", "it is saved now");
    }

    #[test]
    fn without_a_notebook_the_other_tabs_still_work() {
        let found = Given { notebook: (Err("no".to_owned()), PathBuf::new()), ..nothing(PathBuf::new()) };
        let mut apps = Apps::new(Panel::new(1024, 576), false, Arc::new(SilentSpeaker), found);
        for tab in [Tab::Notes, Tab::Piano, Tab::Camera] {
            assert_eq!(apps.press(TabButton::Open(tab), None), Pressed::Switched);
            apps.write("a");
            assert!(apps.hit((400, 480)).is_none() && apps.changes().is_none());
        }
    }

    /// A speaker that takes whole sounds only, and answers when the test lets it.
    #[derive(Default)]
    struct Whole {
        played: Mutex<Vec<usize>>,
        slow: Mutex<()>,
    }
    impl Speaker for Whole {
        fn play(&self, pcm: &[i16]) -> Result<(), RobotError> {
            drop(self.slow.lock().unwrap());
            let mut played = self.played.lock().unwrap();
            if played.len() == 2 {
                return Err(RobotError::SoundBusy);
            }
            played.push(pcm.len());
            Ok(())
        }
    }

    fn sent(apps: &Apps) {
        let end = Instant::now() + Duration::from_secs(10);
        while apps.out.sending.load(Ordering::Acquire) {
            assert!(Instant::now() < end, "the sound is not taken");
            std::thread::sleep(Duration::from_millis(1)); // a poll interval inside a deadline loop
        }
    }

    #[test]
    fn a_speaker_that_takes_whole_sounds_gets_short_notes_and_the_whole_tune() {
        let dir = tempfile::tempdir().unwrap();
        let speaker = Arc::new(Whole::default());
        let mut apps = apps(dir.path(), Arc::clone(&speaker) as Arc<dyn Speaker>);
        apps.press(TabButton::Open(Tab::Piano), None);
        assert_eq!(apps.press(TabButton::SaveTune, None), Pressed::Done);
        assert!(apps.message.contains("Record"));
        apps.press(TabButton::Record, None);
        // Nobody waits for the speaker's answer.
        let slow = speaker.slow.lock().unwrap();
        apps.press(TabButton::Key(0), None);
        apps.pointer_up();
        apps.press(TabButton::Key(1), None);
        assert_eq!(apps.message, BUSY);
        drop(slow);
        sent(&apps);
        apps.press(TabButton::Record, None);
        apps.press(TabButton::Replay, None);
        sent(&apps);
        assert_eq!(speaker.played.lock().unwrap().len(), 2);
        assert!(speaker.played.lock().unwrap()[0] < 48_000, "a note that ends by itself soon");
        apps.press(TabButton::Key(1), None);
        sent(&apps);
        apps.check();
        assert_eq!(apps.message, RobotError::SoundBusy.to_string());
        assert!(matches!(apps.press(TabButton::SaveTune, None), Pressed::Tune(text) if text.starts_with("keys ")));
    }
}
