//! The macros of the device's tab: a row of them to play, the MOVE and NOTES lines, and the writer
//! that makes and changes them. Macros are kept in a [`Book`], which the queue of moves reads too.

#[cfg(test)]
mod tests;
mod view;
pub mod writer;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use droid_moves::Resolver as _;
use droid_moves::controls::TAP;
use droid_moves::line::{Item, compile_token};
use droid_moves::macros::{Book, Filter, Kind, MAX_MOVES_MS, MAX_NAME, Macro, MacroError, Snapshot};
use droid_moves::sounds::{SAMPLE_RATE, notes};
use droid_sound::tune::saved_sound;
use serde_json::json;

use self::writer::{TEXT_MAX, Writer};
use crate::app::{App, Host, Input};
use crate::canvas::{Canvas, Hits, under};
use crate::look::Scale;
use crate::player::Player;

pub use self::view::Button;

/// The most characters the MOVE and NOTES lines hold.
const LINE_MAX: usize = 200;

/// How often a macro that is held begins again.
const HOLD_EVERY: Duration = Duration::from_secs(2);

/// A text line of the tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    /// Moves, run by Go or Enter.
    Move,
    /// Notes, played by Play or Enter.
    Notes,
    /// The writer's name for the open macro.
    Name,
    /// The macro's moves or notes, in the writer. Enter is Preview.
    Text,
}

impl Field {
    fn label(self) -> &'static str {
        match self {
            Field::Move => "MOVE",
            Field::Notes => "NOTES",
            Field::Name => "name",
            Field::Text => "text",
        }
    }

    /// The most characters it holds.
    fn max(self) -> usize {
        match self {
            Field::Move | Field::Notes => LINE_MAX,
            Field::Name => MAX_NAME,
            Field::Text => TEXT_MAX,
        }
    }
}

/// The move-line tokens that Rec has so far, while it is on. The program adds what is driven by hand.
pub type Recording = Arc<Mutex<Option<Vec<String>>>>;

/// A sound the speaker was given.
struct Asked {
    what: Asks,
    length: Duration,
}

enum Asks {
    Macro(String),
    /// The NOTES line.
    Notes(String),
}

/// A macro whose button is down, and played once.
struct Pressed {
    name: String,
    /// When it is no click any more.
    due: Duration,
    /// It is repeated until the button comes up.
    held: bool,
}

#[allow(clippy::struct_excessive_bools)] // switches that go on and off apart
pub struct Macros {
    scale: Scale,
    pan_tilts: bool,
    book: Arc<Mutex<Book>>,
    move_text: String,
    notes_text: String,
    focus: Option<Field>,
    filter: Filter,
    page: usize,
    edit: bool,
    /// The Hold switch.
    hold: bool,
    /// The macro that is repeated.
    held: Option<String>,
    pressed: Option<Pressed>,
    writer: Option<Writer>,
    /// New was clicked once over an unsaved draft.
    new_armed: bool,
    recording: Recording,
    player: Player,
    /// The sound the speaker has not answered for yet.
    asked: Option<Asked>,
    /// The sound macro that plays, and until when.
    sounding: Option<(String, Duration)>,
}

impl Macros {
    #[must_use]
    pub fn new(scale: Scale, pan_tilts: bool, book: Arc<Mutex<Book>>) -> Macros {
        Macros {
            scale,
            pan_tilts,
            book,
            move_text: String::new(),
            notes_text: String::new(),
            focus: None,
            filter: Filter::default(),
            page: 0,
            edit: false,
            hold: false,
            held: None,
            pressed: None,
            writer: None,
            new_armed: false,
            recording: Recording::default(),
            player: Player::default(),
            asked: None,
            sounding: None,
        }
    }

    /// What Rec writes to.
    #[must_use]
    pub fn recorder(&self) -> Recording {
        Arc::clone(&self.recording)
    }

    /// Whether typed text goes into one of the lines.
    #[must_use]
    pub fn typing(&self) -> bool {
        self.focus.is_some()
    }

    /// Forgets first clicks that wait for a second one.
    pub fn disarm(&mut self) {
        self.disarm_but(None);
    }

    fn disarm_but(&mut self, b: Option<Button>) {
        self.new_armed &= b == Some(Button::New);
        if let Some(w) = &mut self.writer {
            w.delete_armed &= b == Some(Button::Delete);
            if b != Some(Button::Save) {
                w.replace_armed = None;
            }
        }
    }

    /// Opens a tune in the writer, to be named. `false` when there is a draft that is not saved.
    pub fn open_tune(&mut self, text: String) -> bool {
        if self.writer.as_ref().is_some_and(Writer::unsaved) {
            return false;
        }
        let mut writer = Writer { text, ..Writer::new(Kind::Sound) };
        writer.check(&self.book());
        self.writer = Some(writer);
        self.focus = Some(Field::Name);
        true
    }

    /// Plays macro `name`: a sound at once, moves after what is queued.
    pub fn play(&mut self, name: &str, host: &Host) {
        let kind = self.book().get(name).map(|m| m.kind);
        match kind {
            None => host.report.note(format!("{name} is missing")),
            Some(Kind::Sound) => {
                self.record(&self.token(name));
                let sound = self.book().sound(name);
                self.sound(Asks::Macro(name.to_owned()), sound, host);
            }
            Some(Kind::Moves) => {
                self.record(&self.token(name));
                // The queue shows why it refuses one.
                let _ = self.queue(name, 1.0, host);
            }
        }
    }

    /// Runs a move line. `by` is who asked, for the trace.
    ///
    /// # Errors
    /// Why it was refused.
    pub fn run_line(&mut self, text: &str, by: &str, host: &Host) -> Result<(), String> {
        // One `@name` alone may be as long as a macro, not only as a line.
        let (what, ran) = match self.lone_macro(text) {
            Some((name, scale)) => ("macro", self.queue(&name, scale, host)),
            None => ("move line", host.moves.line(text)),
        };
        match &ran {
            Ok(()) => self.record(text),
            Err(why) => host.report.row("refused", json!({ "by": by, "what": what, "why": why })),
        }
        ran
    }

    fn book(&self) -> MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn recording(&self) -> MutexGuard<'_, Option<Vec<String>>> {
        self.recording.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds move-line tokens to the recording, while Rec is on.
    fn record(&self, tokens: &str) {
        if let Some(r) = self.recording().as_mut() {
            r.extend(tokens.split_whitespace().map(str::to_owned));
        }
    }

    /// The text of `f` (empty for one of the writer's while it is closed).
    fn text(&self, f: Field) -> &str {
        match (f, &self.writer) {
            (Field::Move, _) => &self.move_text,
            (Field::Notes, _) => &self.notes_text,
            (Field::Name, Some(w)) => &w.name,
            (Field::Text, Some(w)) => &w.text,
            (_, None) => "",
        }
    }

    fn text_mut(&mut self, f: Field) -> Option<&mut String> {
        match f {
            Field::Move => Some(&mut self.move_text),
            Field::Notes => Some(&mut self.notes_text),
            Field::Name => self.writer.as_mut().map(|w| &mut w.name),
            Field::Text => self.writer.as_mut().map(|w| &mut w.text),
        }
    }

    /// The name of the macro in slot `i` of the page.
    fn at(&self, i: usize) -> Option<String> {
        self.book().page(self.filter, self.page).items.get(i).cloned()
    }

    fn press(&mut self, b: Button, host: &Host) {
        self.disarm_but(Some(b));
        let stays = matches!(
            b,
            Button::Field(_)
                | Button::Go
                | Button::Play
                | Button::Tab(_)
                | Button::Preview
                | Button::Try
                | Button::Save
                | Button::Delete
                | Button::Pin
        );
        if !stays {
            self.focus = None;
        }
        match b {
            Button::Hold => self.hold = !self.hold,
            Button::New => self.new_draft(host),
            Button::Edit => self.edit = !self.edit,
            Button::Rec => self.toggle_rec(host),
            Button::Filter(f) => (self.filter, self.page) = (f, 0),
            Button::PagePrev => self.page = self.shown_page().0.saturating_sub(1),
            Button::PageNext => {
                let (page, pages) = self.shown_page();
                self.page = (page + 1).min(pages - 1);
            }
            Button::Macro(i) => self.clicked(i, host),
            Button::Field(f) => self.focus = Some(f),
            Button::Go => self.enter(Field::Move, host),
            Button::Play => self.enter(Field::Notes, host),
            Button::Tab(kind) => {
                if let Some(w) = &mut self.writer {
                    w.kind = kind;
                }
                self.check();
            }
            Button::Preview => self.check(),
            Button::Try => self.try_out(host),
            Button::Save => self.save(host),
            Button::Cancel => self.writer = None,
            Button::Delete => self.delete(host),
            Button::Pin => self.pin(host),
        }
    }

    /// The page that is shown, which macros that went may have brought nearer, and how many there are.
    fn shown_page(&self) -> (usize, usize) {
        let page = self.book().page(self.filter, self.page);
        (page.page, page.pages)
    }

    /// An unsaved draft is dropped only on a second click.
    fn new_draft(&mut self, host: &Host) {
        if self.writer.as_ref().is_some_and(Writer::unsaved) && !self.new_armed {
            self.new_armed = true;
            host.report.note("New: the open draft is not saved; click New again to drop it".to_owned());
            return;
        }
        let kind = if self.filter == Filter::Sounds { Kind::Sound } else { Kind::Moves };
        self.writer = Some(Writer::new(kind));
        self.focus = Some(Field::Text);
        self.edit = false;
        self.new_armed = false;
    }

    /// Plays a macro, repeats it or lets it go; in edit mode opens it in the writer.
    fn clicked(&mut self, i: usize, host: &Host) {
        let Some(name) = self.at(i) else { return };
        if !std::mem::take(&mut self.edit) {
            if self.held.as_ref() == Some(&name) {
                host.moves.release();
            } else if self.hold {
                self.record(&self.token(&name));
                self.repeat(&name, host);
            } else {
                // A sound is repeated once it is over; moves wait for each other.
                let sounds = self.book().sound(&name).map_or(Duration::ZERO, |sound| length(&sound));
                self.pressed = Some(Pressed { name: name.clone(), due: host.clock.now() + TAP.max(sounds), held: false });
                self.play(&name, host);
            }
            return;
        }
        let book = self.book();
        let opened = book.get(&name).map(|m| Writer::open(m, book.is_own(&name), &book));
        drop(book);
        if opened.is_some() {
            self.writer = opened;
            self.focus = Some(Field::Text);
        }
    }

    /// The move-line token that plays macro `name`.
    fn token(&self, name: &str) -> String {
        let sound = self.book().get(name).is_some_and(|m| m.kind == Kind::Sound);
        format!("{}{name}", if sound { '\u{266a}' } else { '@' })
    }

    /// Repeats macro `name` until it is let go; `false` when that is refused, which the queue shows.
    fn repeat(&mut self, name: &str, host: &Host) -> bool {
        let sound = self.book().sound(name);
        let items = match sound {
            Ok(sound) => vec![Item::Sound(name.to_owned()), Item::Wait(u32::try_from(length(&sound).as_millis()).unwrap_or(u32::MAX))],
            Err(_) => vec![Item::Macro { name: name.to_owned(), scale: 1.0 }],
        };
        host.moves.hold(name, items, HOLD_EVERY).is_ok()
    }

    /// The button of a macro came up.
    fn let_go(&mut self, host: &Host) {
        if self.pressed.take().is_some_and(|pressed| pressed.held) {
            host.moves.release();
        }
    }

    /// Queues move macro `name`, played on its own: up to its own cap, not a line's.
    fn queue(&self, name: &str, scale: f64, host: &Host) -> Result<(), String> {
        let cap = self.book().get(name).map_or(MAX_MOVES_MS, Macro::cap_ms);
        host.moves.play(vec![Item::Macro { name: name.to_owned(), scale }], cap)
    }

    /// The move macro and scale of a line that is one `@name[*scale]` token and nothing else.
    fn lone_macro(&self, text: &str) -> Option<(String, f64)> {
        let mut tokens = text.split_whitespace();
        let (Some(token), None) = (tokens.next(), tokens.next()) else { return None };
        let book = self.book();
        let items = compile_token(token, &book.limits()).ok()?;
        let [Item::Macro { name, scale }] = items.as_slice() else { return None };
        book.get(name).filter(|m| m.kind == Kind::Moves).map(|m| (m.name.clone(), *scale))
    }

    /// Starts recording, or stops and opens what was recorded in the writer.
    fn toggle_rec(&mut self, host: &Host) {
        let recorded = {
            let mut recording = self.recording();
            let recorded = recording.take();
            if recorded.is_none() {
                *recording = Some(Vec::new());
            }
            recorded
        };
        let note = match recorded {
            None => "recording: drive, then click Rec again",
            Some(tokens) if tokens.is_empty() => "Rec: nothing was recorded",
            Some(tokens) => {
                let writer = Writer::recorded(&tokens, &self.book());
                self.writer = Some(writer);
                self.focus = Some(Field::Name);
                "recorded: name it and Save"
            }
        };
        host.report.note(note.to_owned());
    }

    /// Checks the writer's text and draws it.
    fn check(&mut self) {
        let book = self.book.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(w) = &mut self.writer {
            w.check(&book);
        }
    }

    /// Plays the writer's text without saving it.
    fn try_out(&mut self, host: &Host) {
        self.check();
        let Some(w) = &self.writer else { return };
        if w.kind == Kind::Sound {
            let (name, sound) = (w.draft_name().to_owned(), saved_sound(&w.text));
            return self.sound(Asks::Macro(name), sound, host);
        }
        let cap = Macro::moves(w.draft_name(), &w.text, &[]).cap_ms();
        let items = self.book().expand(&w.text).map_err(|e| e.to_string());
        if let Err(why) = items.and_then(|items| host.moves.play(items, cap)) {
            self.refuse(why);
        }
    }

    /// Shows what is wrong in the place of the writer's summary.
    fn refuse(&mut self, why: String) {
        if let Some(w) = &mut self.writer {
            (w.summary, w.ok) = (why, false);
        }
    }

    fn close(&mut self) {
        self.writer = None;
        self.focus = None;
    }

    /// Stores the open macro and closes the writer. A name taken, the open macro's own included, is
    /// replaced only on a second Save.
    fn save(&mut self, host: &Host) {
        let Some(w) = &self.writer else { return };
        let (name, replace) = (w.name.trim().to_owned(), w.replace_armed.as_deref());
        let replace = replace.is_some_and(|n| n.eq_ignore_ascii_case(&name));
        let mut book = self.book();
        let made = match w.kind {
            Kind::Moves => book.draft_moves(&name, &w.text).map_err(|e| (e.to_string(), false)),
            Kind::Sound => Ok(Macro::sound(&name, w.text.trim())),
        };
        let saved = made.and_then(|m| book.save_staged(m, replace).map_err(|e| (e.to_string(), matches!(e, MacroError::Exists(_)))));
        // The pin's snapshot is newer and holds the save too.
        let (snapshot, pinned) = match &saved {
            Ok(_) if w.pin && !book.is_pinned(&name) => match book.pin_staged(&name, true) {
                Ok(snapshot) => (snapshot, Ok(())),
                Err(e) => (None, Err(e)),
            },
            _ => (None, Ok(())),
        };
        drop(book);
        match saved {
            Ok(saved) => {
                self.close();
                host.report.row("macro", json!({ "saved": name }));
                host.report.note(match pinned {
                    Ok(()) => format!("saved {name}"),
                    Err(e) => format!("saved {name}, not pinned: {e}"),
                });
                write(snapshot.or(saved), &format!("saved {name}"), host);
            }
            Err((why, taken)) => {
                self.check();
                self.refuse(why);
                if let Some(w) = self.writer.as_mut().filter(|_| taken) {
                    w.replace_armed = Some(name);
                }
            }
        }
    }

    /// The first click asks, the second deletes the open saved macro.
    fn delete(&mut self, host: &Host) {
        let mut book = self.book.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(w) = &mut self.writer else { return };
        let Some(name) = w.editing.clone().filter(|n| book.is_own(n)) else { return };
        if !w.delete_armed {
            w.delete_armed = true;
            return;
        }
        w.delete_armed = false;
        let deleted = book.delete_staged(&name);
        drop(book);
        match deleted {
            Ok((users, snapshot)) => {
                self.close();
                host.report.row("macro", json!({ "deleted": name, "used_by": users }));
                host.report.note(if users.is_empty() {
                    format!("deleted {name}")
                } else {
                    format!("deleted {name} \u{b7} {} played it and now say {name} is missing", users.join(", "))
                });
                write(snapshot, &format!("deleted {name}"), host);
            }
            Err(e) => self.refuse(e.to_string()),
        }
    }

    /// Pins or unpins the open macro; a draft, once it is saved.
    fn pin(&mut self, host: &Host) {
        let mut book = self.book.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(w) = &mut self.writer else { return };
        let name = w.name.trim().to_owned();
        if book.get(&name).is_none() {
            w.pin = !w.pin;
            return;
        }
        let on = !book.is_pinned(&name);
        let pinned = book.pin_staged(&name, on);
        drop(book);
        match pinned {
            Ok(snapshot) => write(snapshot, if on { "pinned" } else { "unpinned" }, host),
            Err(e) => self.refuse(e.to_string()),
        }
    }

    /// Go, Play, or Enter in a line. A line that runs is cleared; a refused one stays to be fixed.
    fn enter(&mut self, f: Field, host: &Host) {
        let text = self.text(f).trim().to_owned();
        match f {
            Field::Name | Field::Text => self.check(),
            Field::Move => {
                host.report.input(format!("line {text}"));
                if self.run_line(&text, "model", host).is_ok() {
                    self.move_text.clear();
                }
            }
            Field::Notes => {
                host.report.input(format!("notes {text}"));
                let sound = notes(&text);
                self.sound(Asks::Notes(text), sound, host);
            }
        }
    }

    /// Types into the line that has the focus.
    fn write(&mut self, text: &str, host: &Host) {
        let Some(f) = self.focus else { return };
        for c in text.chars() {
            if matches!(c, '\n' | '\r') {
                self.enter(f, host);
                continue;
            }
            if c != '\u{8}' && c.is_control() {
                continue;
            }
            if let Some(w) = &mut self.writer {
                w.disarm();
            }
            let Some(line) = self.text_mut(f) else { return };
            if c == '\u{8}' {
                line.pop();
            } else if line.chars().count() < f.max() {
                line.push(c);
            }
        }
    }

    /// Gives a sound to the speaker.
    fn sound(&mut self, what: Asks, sound: Result<Vec<i16>, String>, host: &Host) {
        let length = sound.as_ref().map_or(Duration::ZERO, |sound| length(sound));
        let asked = Asked { what, length };
        match sound.map_or_else(|why| Some(Err(why)), |sound| self.player.play(sound, host)) {
            Some(answer) => self.answered(asked, answer, host),
            None => self.asked = Some(asked),
        }
    }

    /// Waits for a sound that the speaker is still being asked for: the program may end after this, and the
    /// sound would be lost.
    pub fn finish(&mut self, limit: Duration, host: &Host) {
        if let Some(answer) = self.player.last_answer(limit)
            && let Some(asked) = self.asked.take()
        {
            self.answered(asked, answer, host);
        }
    }

    /// The speaker took a sound, or did not.
    fn answered(&mut self, asked: Asked, answer: Result<(), String>, host: &Host) {
        let ok = answer.is_ok();
        let (row, called) = match &asked.what {
            Asks::Macro(name) => (json!({ "sound": name, "ok": ok }), name.as_str()),
            Asks::Notes(text) => (json!({ "notes": text, "ok": ok }), "NOTES"),
        };
        if let Err(why) = answer {
            host.report.note(format!("{called}: {why}"));
        }
        host.report.row("sound", row);
        match asked.what {
            Asks::Macro(name) if ok => self.sounding = Some((name, host.clock.now() + asked.length)),
            Asks::Notes(text) if ok && self.notes_text.trim() == text => self.notes_text.clear(),
            _ => {}
        }
    }
}

/// The macro that is repeated, until it is let go or something else ends it.
fn held(host: &Host) -> Option<String> {
    host.moves.status().holding.filter(|held| !held.releasing).map(|held| held.name)
}

/// How long a sound lasts.
fn length(sound: &[i16]) -> Duration {
    Duration::from_millis(u64::try_from(sound.len()).unwrap_or(0) * 1000 / u64::from(SAMPLE_RATE))
}

/// Writes the macros file after a change; the change holds for this run when that fails.
fn write(snapshot: Option<Snapshot>, what: &str, host: &Host) {
    if let Some(Err(e)) = snapshot.map(Snapshot::write) {
        host.report.row("macros", json!({ "problem": e.to_string() }));
        host.report.note(format!("{what} for this run only: {e}"));
    }
}

impl App for Macros {
    fn guide(&self) -> &'static str {
        "The first tab has the moves, macros and typed notes. With Hold on there, a click on a macro repeats it until \
         you click it again."
    }

    fn draw(&self, canvas: &mut Canvas<'_>) -> Hits<String> {
        let name = |b| match b {
            Button::Macro(i) => format!("macro {}", self.at(i).unwrap_or_default()),
            Button::Filter(_) => format!("filter {}", b.label()),
            Button::Tab(_) => format!("tab {}", b.label()),
            _ => b.label().to_owned(),
        };
        self.paint(canvas).into_iter().map(|(r, b)| (r, name(b))).collect()
    }

    fn input(&mut self, input: Input<'_>, host: &Host) {
        match input {
            Input::Down(p) => match under(p, |canvas| self.paint(canvas)) {
                Some(b) => self.press(b, host),
                None => self.focus = None,
            },
            Input::Text(text) => self.write(text, host),
            Input::Key(c, true) => self.write(c.encode_utf8(&mut [0; 4]), host),
            Input::Up => self.let_go(host),
            Input::Close => {
                self.let_go(host);
                self.disarm();
                self.focus = None;
            }
            Input::Stop => {
                // It may have begun to repeat since the controls were stopped.
                self.let_go(host);
                self.disarm();
            }
            Input::Open => self.disarm(),
            Input::Key(_, false) | Input::Drag(_) => {}
        }
        self.held = held(host);
    }

    fn tick(&mut self, host: &Host) {
        if let Some(answer) = self.player.answer()
            && let Some(asked) = self.asked.take()
        {
            self.answered(asked, answer, host);
        }
        if self.sounding.as_ref().is_some_and(|(_, until)| *until <= host.clock.now()) {
            self.sounding = None;
        }
        if let Some(mut pressed) = self.pressed.take_if(|p| !p.held && p.due <= host.clock.now())
            && self.repeat(&pressed.name, host)
        {
            pressed.held = true;
            self.pressed = Some(pressed);
        }
        self.held = held(host);
    }
}
