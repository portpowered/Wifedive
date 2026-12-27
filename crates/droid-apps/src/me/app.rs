//! What the droid is told, as a tab. Its calls to the store run on a thread of their own.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use serde_json::json;

use super::{Edit, Me, Profile, Refused, Running, Stored};
use crate::app::{App, Host, Input};
use crate::canvas::{Canvas, Hits, Point, Rect, under};
use crate::typed;

const PAGE: Rect = (8, 8, 648, 516);
const READING: &str = "Reading what is saved. Wait a moment";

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

pub struct MeApp {
    page: Me,
    store: Arc<dyn ProfileStore>,
    answers: (Sender<Answer>, Receiver<Answer>),
    /// It is being read or saved.
    calling: bool,
    message: String,
    open: bool,
    /// The message came while another tab was open.
    unseen: bool,
}

enum Answer {
    Read(Result<Stored, Refused>),
    Saved(Result<Stored, Refused>),
}

impl MeApp {
    #[must_use]
    pub fn new(running: Running, store: Arc<dyn ProfileStore>) -> MeApp {
        let page = Me::new(PAGE, running);
        MeApp { page, store, answers: channel(), calling: false, message: String::new(), open: false, unseen: false }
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

    fn pointer_down(&mut self, p: Point) {
        self.message.clear();
        let Some(edit) = under(p, |canvas| self.page.draw(canvas, "")) else {
            self.page.pointer_down(p);
            return;
        };
        if edit == Edit::Save && self.calling {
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

    /// Takes the answer to a call; what came of it, for the trace.
    fn answered(&mut self, answer: Answer) -> String {
        self.calling = false;
        self.unseen = !self.open;
        match answer {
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
        }
    }

    fn write(&mut self, text: &str) {
        self.message.clear();
        for (words, back) in typed(text) {
            self.page.write(words, &mut self.message);
            if back {
                self.page.backspace(&mut self.message);
            }
        }
    }
}

impl App for MeApp {
    fn guide(&self) -> &'static str {
        "Me: your name, your instructions, how you behave and how hard you think, from your next session on. \
Change something there only when a person clearly asks you to, and then say aloud what you changed."
    }

    fn draw(&self, canvas: &mut Canvas<'_>) -> Hits<String> {
        self.page.draw(canvas, &self.message).into_iter().map(|(r, edit)| (r, edit.label().to_owned())).collect()
    }

    fn input(&mut self, input: Input<'_>, _host: &Host) {
        match input {
            Input::Open => {
                self.open = true;
                self.read();
            }
            Input::Close => self.open = false,
            Input::Down(p) => self.pointer_down(p),
            Input::Key(c, true) => self.write(c.encode_utf8(&mut [0; 4])),
            Input::Text(text) => self.write(text),
            Input::Stop | Input::Drag(_) | Input::Up | Input::Key(_, false) => {}
        }
    }

    fn tick(&mut self, host: &Host) {
        if let Ok(answer) = self.answers.1.try_recv() {
            let what = self.answered(answer);
            host.report.row("me", json!({ "what": what }));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::bench::{Bench, Drawer};
    use crate::look::Scale;

    fn page(store: Arc<dyn ProfileStore>) -> Bench<MeApp> {
        Bench::new(Scale { width: 1024, height: 576 }, MeApp::new(Running::default(), store))
    }

    /// Ticks until the store has answered `n` times in all; what came of the last call.
    fn answered(b: &mut Bench<MeApp>, n: usize) -> String {
        let deadline = Instant::now() + Duration::from_secs(30);
        while b.rows("me").len() < n {
            assert!(Instant::now() < deadline, "no answer");
            b.run_ms(20);
            std::thread::yield_now();
        }
        b.rows("me")[n - 1]["what"].as_str().unwrap().to_owned()
    }

    #[test]
    fn a_droid_changes_what_it_is_told_from_the_next_session_on() {
        let store = Arc::new(Drawer(Mutex::new(Profile { instructions: "Be kind.".into(), ..Profile::default() })));
        let mut b = page(Arc::clone(&store) as _);
        assert_eq!(answered(&mut b, 1), "read what is saved");
        b.text(" Hum.!\u{8}");
        b.text_in("Name", "Max");
        b.click("Low");
        b.click("Save");
        assert_eq!(store.0.lock().unwrap().name, "", "one click only asks");
        b.click("Save");
        assert_eq!(answered(&mut b, 2), "Saved for your next session");
        let saved = store.0.lock().unwrap().clone();
        assert_eq!((saved.name.as_str(), saved.instructions.as_str()), ("Max", "Be kind. Hum."));
        assert_eq!(saved.effort, Some(super::super::Effort::Low));
    }

    /// A store that answers when it is let to.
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
    fn a_slow_store_does_not_hold_the_tab_up() {
        let (let_go, held) = channel();
        let mut b = page(Arc::new(Slow(Mutex::new(held))));
        // Each call stays open while the tab goes on.
        b.run_ms(100);
        assert!(b.names().len() > 10 && b.rows("me").is_empty());
        b.click("Save");
        assert_eq!(b.app.message, READING);
        b.input(Input::Close);
        let_go.send(()).unwrap();
        assert_eq!(answered(&mut b, 1), "read what is saved");

        b.input(Input::Open);
        let_go.send(()).unwrap();
        answered(&mut b, 2);
        b.click("Low");
        b.click("Save");
        b.click("Save");
        b.input(Input::Close);
        b.run_ms(100);
        assert_eq!(b.rows("me").len(), 2);
        let_go.send(()).unwrap();
        let saved = "Saved for your next session. Saves left: 0";
        assert_eq!(answered(&mut b, 3), saved);
        b.input(Input::Open);
        let_go.send(()).unwrap();
        assert_eq!((answered(&mut b, 4).as_str(), b.app.message.as_str()), ("read what is saved", saved), "it is told on return");
        b.input(Input::Close);
        b.input(Input::Open);
        assert_eq!(b.app.message, "", "once");
    }
}
