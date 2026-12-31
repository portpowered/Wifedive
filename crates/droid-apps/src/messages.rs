//! Messages to the people in the owner's address book as a tab: a list to pick from, and a sheet for what is
//! written to the one that is picked, with a picture or a film. It takes two clicks to send, and nothing is ever
//! sent again by itself.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use droid_devices::CameraFrame;

use crate::app::{App, Host, Input};
use crate::canvas::{Canvas, Hits, Point, Rect, under};
use crate::home::{Film, Found, Home, Marked, Marks, Media, People, Person, Reply, Sent, answer, drawable, tell_apart};
use crate::look::{
    FIELD_FILL, GREYED_FILL, GREYED_LABEL, LABEL, OUTLINE, PRESSED_FILL, PRESSED_LABEL, ROW_BUTTON_FILL, ROW_LABEL, SOUND_FILL, STOP_FILL,
    Scale, fitting,
};
use crate::pick::{Pick, Picker, SAID, say, tail};
use crate::{files, notebook, typed};

/// The most letters of a message.
pub const MAX_LETTERS: usize = 900;
/// How many of the people written to last are on top.
pub const MAX_RECENT: usize = 10;
/// The largest picture of a notebook that is sent.
const MAX_PICTURE: u64 = 5 * 1024 * 1024;
/// How wide a picture of the camera is sent, at most, and one of a film.
const PICTURE_W: u32 = 960;
const FILM_W: u32 = 480;
const FILM_EACH: Duration = Duration::from_millis(125);
const FILM_PICTURES: usize = 80;
const FILM_LONGEST: Duration = Duration::from_secs(10);
/// An address book older than this is asked for again when the tab is opened.
const OLD: Duration = Duration::from_mins(10);
/// In design pixels, as all here.
const BACK: Rect = (12, 8, 220, 44);
const NAME: Point = (250, 20);
const FIELD: Rect = (12, 62, 820, 220);
const CAMERA: Rect = (12, 292, 196, 50);
const NOTES: Rect = (220, 292, 196, 50);
const FILM: Rect = (428, 292, 196, 50);
const REMOVE: Rect = (636, 292, 196, 50);
const PREVIEW: Rect = (12, 352, 320, 180);
const ATTACHED: Rect = (344, 352, 280, 180);
const SEND: Rect = (636, 352, 196, 90);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Button {
    Pick(Pick),
    Back,
    Camera,
    Notes,
    Film,
    Remove,
    Send,
}

/// What is written to somebody, until it is sent.
#[derive(Default)]
struct Draft {
    to: Person,
    text: String,
    attached: Option<Attached>,
    filming: Option<Filming>,
    /// SEND was clicked once.
    armed: bool,
    sending: Option<Reply<Sent>>,
}

struct Attached {
    media: Media,
    what: String,
    /// One picture of it, RGBA8.
    shown: (Vec<u8>, Point),
}

struct Filming {
    film: Film,
    /// When the next picture is due.
    due: Duration,
    /// When it ends, however little the camera showed.
    until: Duration,
}

pub struct MessagesApp {
    scale: Scale,
    home: Arc<dyn Home>,
    /// Where the pictures of the notebook are, if there is one.
    pictures: Option<PathBuf>,
    /// The notebook's picture that was taken last, counted from the newest.
    picture: Option<usize>,
    recent: Marked,
    picker: Picker,
    /// By name, those written to last first.
    people: Vec<Person>,
    /// How many have a name that the panel cannot draw.
    nameless: usize,
    asked: Option<Reply<Result<People, String>>>,
    /// Why there are people who are not in the list.
    missing: Option<String>,
    came: Option<Duration>,
    draft: Option<Draft>,
    said: String,
}

impl MessagesApp {
    #[must_use]
    pub fn new(scale: Scale, home: Arc<dyn Home>, recent: Found, pictures: Option<PathBuf>) -> MessagesApp {
        MessagesApp {
            scale,
            home,
            pictures,
            picture: None,
            recent: Marked::new(recent),
            picker: Picker::default(),
            people: Vec::new(),
            nameless: 0,
            asked: None,
            missing: None,
            came: None,
            draft: None,
            said: String::new(),
        }
    }

    /// Those written to last, if they have changed since the last time.
    pub fn changes(&mut self) -> Option<Marks> {
        self.recent.changes()
    }

    /// Takes back the first click on SEND.
    pub fn disarm(&mut self) {
        if let Some(draft) = self.draft.as_mut().filter(|draft| draft.armed) {
            draft.armed = false;
            self.said.clear();
        }
    }

    /// They could not be written where they are kept: they are still to be.
    pub fn unsaved(&mut self) {
        self.recent.unsaved();
    }

    fn sort(&mut self) {
        let MessagesApp { people, recent, .. } = self;
        people.sort_by_cached_key(|p| (recent.place(&p.address), p.name.to_lowercase(), p.address.clone()));
    }

    fn names(&self) -> Vec<String> {
        self.people.iter().map(|p| p.name.clone()).collect()
    }

    fn paint(&self, canvas: &mut Canvas<'_>) -> Hits<Button> {
        let s = self.scale;
        let Some(draft) = &self.draft else {
            let names = self.names();
            let hits = self.picker.draw(s, canvas, &names, "Type a part of a name");
            let said = match self.asked {
                Some(_) if names.is_empty() => "Asking for the address book...".to_owned(),
                _ if !self.said.is_empty() => self.said.clone(),
                None if names.is_empty() && self.nameless > 0 => {
                    format!("The names of all {} people are in letters that cannot be shown here", self.nameless)
                }
                None if names.is_empty() && self.came.is_some() => {
                    "There is nobody to write to: your owner has linked no WhatsApp account, or its address book is empty".to_owned()
                }
                _ if !names.is_empty() && self.picker.found(&names).is_empty() => match &self.missing {
                    Some(why) => format!("Nobody has that name, but one address book could not be read: {why}"),
                    None => "Nobody has that name".to_owned(),
                },
                _ if self.missing.is_some() => {
                    format!("Not everybody is here. One address book could not be read: {}", self.missing.as_deref().unwrap_or_default())
                }
                _ if self.nameless > 0 => format!("{} more have names in letters that cannot be shown here", self.nameless),
                _ => String::new(),
            };
            say(s, canvas, SAID, LABEL, &said);
            return hits.into_iter().map(|(r, pick)| (r, Button::Pick(pick))).collect();
        };
        let mut hits = Hits::new();
        let mut button = |canvas: &mut Canvas<'_>, r: Rect, label: &str, colors, what: Button| {
            let r = s.rect(r);
            s.button(canvas, r, label, colors);
            hits.push((r, what));
        };
        let grey = (GREYED_FILL, GREYED_LABEL);
        let busy = draft.sending.is_some();
        let plain = if busy { grey } else { (ROW_BUTTON_FILL, LABEL) };
        button(canvas, BACK, "< All people", plain, Button::Back);
        // Smaller rather than cut: the end of a phone number is in it.
        let (to, room) = (format!("To {}", draft.to.name), s.x(580));
        canvas.text_within((s.x(NAME.0), s.y(NAME.1)), room, fitting(&to, room, s.text(3)), LABEL, &to);
        s.outlined(canvas, s.rect(FIELD), OUTLINE, FIELD_FILL);
        let field = (FIELD.0 + 12, FIELD.1 + 12, FIELD.2 - 24, FIELD.3 - 24);
        if draft.text.is_empty() {
            say(s, canvas, field, ROW_LABEL, "Type your message");
        } else {
            tail(s, canvas, field, LABEL, &format!("{}{}", draft.text, if busy { "" } else { "_" }));
        }
        let filming = draft.filming.is_some();
        button(canvas, CAMERA, "Take picture", if filming { grey } else { plain }, Button::Camera);
        button(canvas, NOTES, "From Notes", if filming || self.pictures.is_none() { grey } else { plain }, Button::Notes);
        button(
            canvas,
            FILM,
            if filming { "Stop film" } else { "Film 10 s" },
            if filming { (STOP_FILL, LABEL) } else { plain },
            Button::Film,
        );
        button(canvas, REMOVE, "Remove", if draft.attached.is_some() { plain } else { grey }, Button::Remove);
        if let Some(attached) = &draft.attached {
            let ((pixels, size), (x, y, w, h)) = (&attached.shown, s.rect(PREVIEW));
            // As large as fits, in its own shape.
            let r = if size.0 * h > size.1 * w { (x, y, w, w * size.1 / size.0) } else { (x, y, h * size.0 / size.1, h) };
            canvas.picture(r, pixels, *size);
            say(s, canvas, ATTACHED, ROW_LABEL, &format!("With this {}", attached.what));
        } else if let Some(filming) = &draft.filming {
            let seconds = filming.film.pictures.len() * 125 / 1000;
            say(s, canvas, ATTACHED, ROW_LABEL, &format!("Filming what the camera shows: {seconds} s. You can use the other tabs"));
        }
        let (label, colors) = match (busy, draft.armed) {
            (true, _) => ("Sending", grey),
            (_, true) => ("Yes, send", (PRESSED_FILL, PRESSED_LABEL)),
            _ => ("SEND", if draft.ready() { (SOUND_FILL, LABEL) } else { grey }),
        };
        button(canvas, SEND, label, colors, Button::Send);
        say(s, canvas, SAID, LABEL, &self.said);
        hits
    }

    fn ask_people(&mut self) {
        if self.asked.is_none() {
            self.asked = Some(self.home.people());
        }
    }

    fn click(&mut self, button: Button, host: &Host) {
        if let Button::Pick(pick) = button {
            let found = self.picker.found(&self.names());
            match pick {
                Pick::Row(row) => {
                    if let Some(i) = self.picker.at(&found, row) {
                        self.said.clear();
                        self.picture = None;
                        self.draft = Some(Draft { to: self.people[i].clone(), ..Draft::default() });
                    }
                }
                pick => self.picker.turn(pick, found.len()),
            }
            return;
        }
        let Some(draft) = &mut self.draft else { return };
        if draft.sending.is_some() {
            return;
        }
        let armed = std::mem::take(&mut draft.armed);
        self.said.clear();
        match button {
            Button::Back => self.draft = None,
            Button::Camera if draft.filming.is_none() => match seen(host).map(|frame| shrunk(&frame, PICTURE_W)) {
                Some(shown) => match files::png(&shown.0, shown.1) {
                    Ok(png) => draft.attached = Some(Attached { media: Media::Picture(png), what: "picture of the camera".into(), shown }),
                    Err(e) => self.said = format!("The picture could not be taken: {e}"),
                },
                None => self.said = "The camera shows nothing".into(),
            },
            Button::Notes if draft.filming.is_none() => self.next_picture(),
            Button::Film => {
                if draft.filming.is_some() {
                    self.said = draft.end_film();
                } else if seen(host).is_none() {
                    self.said = "The camera shows nothing".into();
                } else {
                    draft.attached = None;
                    let film = Film { each_ms: u32::try_from(FILM_EACH.as_millis()).unwrap_or_default(), ..Film::default() };
                    let now = host.clock.now();
                    draft.filming = Some(Filming { film, due: now, until: now + FILM_LONGEST });
                }
            }
            Button::Remove => draft.attached = None,
            Button::Send if draft.filming.is_some() => self.said = "Stop the film first".into(),
            Button::Send if !draft.ready() => self.said = "There is nothing to send yet: type, or add a picture".into(),
            Button::Send if !armed => {
                draft.armed = true;
                self.said = format!("Send this to {}? Click Yes, send. Anything else goes back to it", draft.to.name);
            }
            Button::Send => {
                let media = draft.attached.as_ref().map(|a| a.media.clone());
                let with = draft.attached.as_ref().map_or_else(String::new, |a| format!(" [{}]", a.what));
                // What it says is the recipient's, not the log's.
                let letters = draft.text.trim().chars().count();
                host.report.input(format!("message of {letters} letters to {}{with}", draft.to.name));
                self.said = format!("Sending to {}...", draft.to.name);
                draft.sending = Some(self.home.write(&draft.to, draft.text.trim(), media));
            }
            _ => {}
        }
    }

    /// Takes the next older picture of the notebook, and after the oldest the newest again.
    fn next_picture(&mut self) {
        let Some(draft) = &mut self.draft else { return };
        let Some(dir) = &self.pictures else {
            self.said = "Your owner has switched Notes off for you".into();
            return;
        };
        let names = newest_first(dir);
        if names.is_empty() {
            self.said = "There is no picture in your Notes".into();
            return;
        }
        let i = self.picture.map_or(0, |last| (last + 1) % names.len());
        self.picture = Some(i);
        let path = dir.join(&names[i]);
        let small = std::fs::metadata(&path).is_ok_and(|file| file.len() <= MAX_PICTURE);
        match notebook::preview(dir, &names[i]).and_then(|shown| Ok((shown, std::fs::read(&path)?))) {
            Ok((shown, png)) if small => {
                let what = format!("picture from Notes, {} of {}. Click From Notes again for an older one", i + 1, names.len());
                draft.attached = Some(Attached { media: Media::Picture(png), what, shown });
            }
            Ok(_) => self.said = "That picture is too large to send. Click From Notes again for the next one".into(),
            Err(_) => self.said = "That picture could not be read. Click From Notes again for the next one".into(),
        }
    }

    fn write(&mut self, text: &str) {
        let Some(draft) = self.draft.as_mut().filter(|draft| draft.sending.is_none()) else { return };
        draft.armed = false;
        self.said.clear();
        for (words, back) in typed(text) {
            let room = MAX_LETTERS.saturating_sub(draft.text.chars().count());
            if words.chars().count() > room {
                self.said = format!("A message has at most {MAX_LETTERS} letters. The rest was left out");
            }
            draft.text.extend(words.chars().filter(|c| *c == '\n' || !c.is_control()).take(room));
            if back {
                draft.text.pop();
            }
        }
    }

    /// Takes what became of the message.
    fn hear(&mut self) {
        let Some(draft) = &mut self.draft else { return };
        let Some(sent) = answer(&mut draft.sending) else { return };
        let (name, address) = (draft.to.name.clone(), draft.to.address.clone());
        let sent = sent.unwrap_or(Sent::Unknown);
        self.said = match &sent {
            Sent::Taken => format!("Sent to {name}"),
            Sent::Refused(why) => format!("Not sent to {name}: {why}"),
            Sent::Unknown => format!("This may have been sent to {name}, or not. Do not send it again unless they say that it is missing"),
        };
        if !matches!(sent, Sent::Refused(_)) {
            *draft = Draft { to: std::mem::take(&mut draft.to), ..Draft::default() };
            self.recent.first(&address, MAX_RECENT);
            self.sort();
        }
    }
}

impl Draft {
    fn ready(&self) -> bool {
        self.attached.is_some() || !self.text.trim().is_empty()
    }

    /// Puts the film with the message, unless nothing was seen. Answers with what there is to say.
    fn end_film(&mut self) -> String {
        let Some(Filming { film, .. }) = self.filming.take() else { return String::new() };
        if let Some(first) = film.pictures.first() {
            let seconds = (film.pictures.len() * film.each_ms as usize).div_ceil(1000);
            let shown = (first.clone(), film.size);
            self.attached = Some(Attached { media: Media::Film(film), what: format!("film of {seconds} s, without sound"), shown });
            String::new()
        } else {
            "The camera showed nothing: there is no film".into()
        }
    }

    /// Takes the picture that is due. When the film has ended, answers with what there is to say.
    fn film(&mut self, host: &Host) -> Option<String> {
        let now = host.clock.now();
        let filming = self.filming.as_mut().filter(|filming| filming.due <= now)?;
        let over = filming.until <= now;
        // After a gap it goes on from now: each picture lasts as long as the others.
        filming.due = (filming.due + FILM_EACH).max(now);
        let film = &mut filming.film;
        let taken = seen(host).map(|frame| shrunk(&frame, FILM_W));
        match taken {
            Some((pixels, size)) if film.pictures.is_empty() || size == film.size => {
                film.size = size;
                film.pictures.push(pixels);
            }
            // The camera shows nothing for a moment: the last picture stays.
            _ => film.pictures.extend(film.pictures.last().cloned()),
        }
        (over || film.pictures.len() >= FILM_PICTURES).then(|| self.end_film())
    }
}

/// What the camera shows, unless that is nothing.
fn seen(host: &Host) -> Option<CameraFrame> {
    host.camera.latest().filter(CameraFrame::is_complete)
}

/// The picture at most `most` wide. Its sides are even, as a film needs them.
fn shrunk(frame: &CameraFrame, most: u32) -> (Vec<u8>, Point) {
    let w = (frame.width.min(most) & !1).max(2);
    let h = ((frame.height * w / frame.width) & !1).max(2);
    let mut small = vec![0; w as usize * h as usize * 4];
    Canvas::new(&mut small, w).picture((0, 0, w, h), &frame.rgba, (frame.width, frame.height));
    (small, (w, h))
}

/// The names of the pictures in a notebook's folder.
fn newest_first(dir: &Path) -> Vec<String> {
    let mut found: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|file| Some((file.metadata().ok()?.modified().ok()?, file.file_name().into_string().ok()?)))
        .filter(|(_, name)| Path::new(name).extension() == Some("png".as_ref()))
        .collect();
    found.sort_unstable_by(|a, b| b.cmp(a));
    found.into_iter().map(|(_, name)| name).collect()
}

impl App for MessagesApp {
    fn guide(&self) -> &'static str {
        "Messages: WhatsApp messages to the people in your owner's address book. They come from your owner's own account. Type a part of a \
name, click the person, type the message; Take picture, From Notes and Film 10 s put a picture or a film with it; then SEND, and Yes, send. \
Write only when your owner's instructions or a person ask for it, and say in it that you are the droid. You cannot see answers. Never send \
the same message twice. Digits after a name are the end of the phone number: when you know the number, write only if they match. Without digits, trust the name."
    }

    fn draw(&self, canvas: &mut Canvas<'_>) -> Hits<String> {
        let names = self.names();
        let found = self.picker.found(&names);
        let name = |button| match button {
            Button::Pick(Pick::Row(row)) => self.picker.at(&found, row).map_or_else(String::new, |i| names[i].clone()),
            Button::Pick(Pick::Previous) => "<".to_owned(),
            Button::Pick(Pick::Next) => ">".to_owned(),
            Button::Pick(Pick::Clear) => "Clear".to_owned(),
            Button::Back => "All people".to_owned(),
            Button::Camera => "Take picture".to_owned(),
            Button::Notes => "From Notes".to_owned(),
            Button::Film => "Film 10 s".to_owned(),
            Button::Remove => "Remove".to_owned(),
            Button::Send => "SEND".to_owned(),
        };
        self.paint(canvas).into_iter().map(|(r, b)| (r, name(b))).collect()
    }

    fn input(&mut self, input: Input<'_>, host: &Host) {
        match input {
            Input::Open if self.asked.is_none() && self.came.is_none_or(|came| host.clock.now() >= came + OLD) => self.ask_people(),
            Input::Down(p) => {
                if let Some(button) = under(p, |canvas| self.paint(canvas)) {
                    self.click(button, host);
                } else if let Some(draft) = &mut self.draft {
                    draft.armed = false;
                }
            }
            Input::Close => {
                if let Some(draft) = &mut self.draft {
                    draft.armed = false;
                }
            }
            Input::Stop => {
                if let Some(draft) = &mut self.draft {
                    draft.armed = false;
                    let said = draft.end_film();
                    if !said.is_empty() {
                        self.said = said;
                    }
                }
            }
            Input::Key(c, true) => self.input(Input::Text(c.encode_utf8(&mut [0; 4])), host),
            Input::Text(text) if self.draft.is_some() => self.write(text),
            // Enter takes the only one that is left.
            Input::Text(text) if self.picker.write(text) && self.picker.found(&self.names()).len() == 1 => {
                self.click(Button::Pick(Pick::Row(0)), host);
            }
            _ => {}
        }
    }

    fn tick(&mut self, host: &Host) {
        match answer(&mut self.asked) {
            Some(Some(Ok(People { people, missing }))) => {
                let all = people.len();
                self.people = people.into_iter().filter_map(|p| Some(Person { name: drawable(&p.name)?, ..p })).collect();
                self.nameless = all - self.people.len();
                self.missing = missing;
                tell_apart(self.people.iter_mut().map(|p| &mut p.name));
                self.came = Some(host.clock.now());
                self.sort();
                if self.draft.is_none() {
                    self.said.clear();
                }
            }
            Some(why) => {
                let why = why.and_then(Result::err).unwrap_or_else(|| "nobody answered".into());
                self.said = format!("The address book could not be read: {why}. Open the tab again to retry");
            }
            None => {}
        }
        if let Some(said) = self.draft.as_mut().and_then(|draft| draft.film(host)) {
            self.said = said;
        }
        self.hear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::{Bench, Street};

    const PANEL: Scale = Scale { width: 1024, height: 576 };

    fn person(name: &str) -> Person {
        Person { address: format!("address of {name}"), account: "account".into(), name: name.into() }
    }

    fn tab(names: &[&str], pictures: Option<PathBuf>) -> (Bench<MessagesApp>, Arc<Street>) {
        let street = Arc::new(Street::default());
        street.people(Ok(People { people: names.iter().map(|name| person(name)).collect(), missing: None }));
        let mut bench = Bench::new(PANEL, MessagesApp::new(PANEL, Arc::clone(&street) as _, Ok(Marks::default()), pictures));
        bench.run_ms(20);
        (bench, street)
    }

    fn send(b: &mut Bench<MessagesApp>) {
        b.click("SEND");
        b.click("SEND");
    }

    #[test]
    fn a_message_goes_to_the_one_that_was_picked_after_two_clicks() {
        let (mut b, street) = tab(&["Bob", "Anna Lee", "Anna Bell", "\u{674e}\u{660e}"], None);
        assert_eq!(b.names(), ["Clear", "Anna Bell", "Anna Lee", "Bob"]);
        b.text("lee\n");
        b.text("Dinner is ready!\u{8}.");
        b.click("SEND");
        assert_eq!(b.app.said, "Send this to Anna Lee? Click Yes, send. Anything else goes back to it");
        b.text("\n");
        b.click("SEND");
        assert!(street.written().is_empty(), "typing takes the first click back");
        b.click("SEND");
        b.text("more");
        b.click("SEND");
        b.click("All people");
        assert_eq!(street.written(), [("address of Anna Lee".to_owned(), "Dinner is ready.".to_owned(), None)]);
        street.answer(Sent::Taken);
        b.run_ms(20);
        assert_eq!(b.app.said, "Sent to Anna Lee");
        assert_eq!(b.app.changes().unwrap().marked, ["address of Anna Lee"]);
        send(&mut b);
        assert_eq!(street.written().len(), 1, "the sheet is empty again");
        b.click("All people");
        b.click("Clear");
        assert_eq!(b.names()[1], "Anna Lee", "the last one is on top");
        assert_eq!(b.rows("input"), ["message of 16 letters to Anna Lee"]);
    }

    #[test]
    fn the_end_of_a_number_is_seen_after_a_long_name_that_can_be_searched() {
        let sheet = |ending: &str| {
            let name = format!("Hans-J\u{fc}rgen M\u{fc}ller-L\u{fc}denscheidt of the Third Floor ...{ending}, Acme");
            let (mut b, _) = tab(&[&name, "Bob"], None);
            b.text("floor");
            let list = b.picture();
            assert_eq!(b.names().len(), 2, "only one is found");
            b.text("\n");
            assert!(b.app.draft.is_some());
            (list, b.picture())
        };
        let (one, other) = (sheet("0123"), sheet("0124"));
        assert!(one.0 != other.0 && one.1 != other.1, "the last digit is on the list and on the sheet");
    }

    #[test]
    fn a_refused_message_stays_and_one_that_nobody_knows_of_does_not() {
        let (mut b, street) = tab(&["Bob"], None);
        b.click("Bob");
        b.text("Hi");
        send(&mut b);
        street.answer(Sent::Refused("too many messages, wait 3 minutes".into()));
        b.run_ms(20);
        assert_eq!(b.app.said, "Not sent to Bob: too many messages, wait 3 minutes");
        assert!(b.app.changes().is_none());
        send(&mut b);
        street.vanish();
        b.run_ms(20);
        assert!(b.app.said.starts_with("This may have been sent to Bob"));
        b.run_ms(60_000);
        send(&mut b);
        assert_eq!(street.written().len(), 2);
    }

    #[test]
    fn a_picture_of_the_camera_or_of_the_notebook_goes_with_it() {
        let dir = tempfile::tempdir().unwrap();
        for (name, grey, age) in [("old.png", 10, 60), ("new.png", 20, 0)] {
            files::write_png(&dir.path().join(name), &[grey; 4 * 4 * 2], (4, 2)).unwrap();
            let file = std::fs::File::options().write(true).open(dir.path().join(name)).unwrap();
            file.set_modified(std::time::SystemTime::now() - Duration::from_secs(age)).unwrap();
        }
        let file = |name: &str| Some(Media::Picture(std::fs::read(dir.path().join(name)).unwrap()));
        let (mut b, street) = tab(&["Bob"], Some(dir.path().to_owned()));
        b.click("Bob");
        let empty = b.picture();
        for (buttons, sent) in
            [(&["From Notes"][..], file("new.png")), (&["From Notes"; 2], file("old.png")), (&["From Notes", "Remove"], None)]
        {
            b.app.picture = None;
            for button in buttons {
                b.click(button);
            }
            assert_eq!(b.picture() != empty, sent.is_some());
            b.text("See");
            send(&mut b);
            street.answer(Sent::Taken);
            b.run_ms(20);
            b.app.said.clear();
            assert_eq!(street.written().pop().unwrap().2, sent);
        }
        b.click("Take picture");
        send(&mut b);
        let (_, text, media) = street.written().pop().unwrap();
        assert!(text.is_empty() && matches!(media, Some(Media::Picture(png)) if png.starts_with(b"\x89PNG")));
        street.answer(Sent::Taken);
        b.run_ms(20);
        b.sees(None);
        b.click("Take picture");
        assert_eq!(b.app.said, "The camera shows nothing");
    }

    #[test]
    fn a_film_is_taken_on_any_tab_and_ends_after_ten_seconds_or_at_a_click() {
        let (mut b, street) = tab(&["Bob"], None);
        b.click("Bob");
        for (ms, pictures) in [(20_000, 80), (1000, 8)] {
            b.click("Film 10 s");
            b.input(Input::Close);
            b.run_ms(ms);
            if ms < 10_000 {
                b.click("SEND");
                assert_eq!(b.app.said, "Stop the film first");
                b.click("Film 10 s");
            }
            send(&mut b);
            let Some((_, _, Some(Media::Film(film)))) = street.written().pop() else { panic!("no film") };
            assert_eq!((film.size, film.pictures.len(), film.each_ms), ((320, 180), pictures, 125));
            street.answer(Sent::Taken);
            b.run_ms(20);
        }
    }

    #[test]
    fn people_who_look_the_same_are_numbered_and_who_is_not_there_is_said() {
        let (mut b, street) = tab(&["Anna \u{1f3e0}", "Anna \u{1f4bc}", "Jos\u{e9}", "Jose"], None);
        assert_eq!(
            b.names(),
            [
                "Clear",
                "Anna (1 of 2 with this name)",
                "Anna (2 of 2 with this name)",
                "Jose (1 of 2 with this name)",
                "Jose (2 of 2 with this name)"
            ]
        );
        let shown = b.picture();
        for people in [
            People { people: vec![person("Bob")], missing: Some("it is offline".into()) },
            People { people: vec![person("\u{674e}")], missing: None },
        ] {
            street.people(Ok(people));
            b.run_ms(600_000);
            b.input(Input::Open);
            b.run_ms(20);
            assert_ne!(b.picture(), shown);
        }
        assert_eq!((b.names().len(), b.app.nameless), (1, 1));
    }

    #[test]
    fn a_film_of_nothing_ends_too_and_is_none() {
        let (mut b, _) = tab(&["Bob"], None);
        b.click("Bob");
        b.sees(None);
        b.click("Film 10 s");
        assert!(b.app.draft.as_ref().unwrap().filming.is_none() && b.app.said.contains("shows nothing"));
        let picture = droid_devices::CameraFrame {
            rgba: Arc::new([90; 4 * 4 * 2].to_vec()),
            width: 4,
            height: 2,
            captured: std::time::Instant::now(),
        };
        b.sees(Some(picture));
        b.click("Film 10 s");
        b.sees(None);
        b.run_ms(11_000);
        let draft = b.app.draft.as_ref().unwrap();
        assert!(draft.filming.is_none() && draft.attached.is_none() && b.app.said.contains("there is no film"));
    }

    #[test]
    fn a_long_message_is_cut_and_said_so() {
        let (mut b, _) = tab(&["Bob"], None);
        b.click("Bob");
        b.text(&"word ".repeat(200));
        assert_eq!(b.app.draft.as_ref().unwrap().text.len(), MAX_LETTERS);
        assert!(b.app.said.contains("900 letters"));
    }
}
