//! A script as a tab. The script runs on a thread of its own and is called once at a time; the panel never waits for
//! it, and shows the page that it drew last.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use droid_apps::canvas::{Canvas, Hits, under};
use droid_apps::home::{Home, Reply, answer};
use droid_apps::look::{ERROR_TEXT, LABEL, MACRO_FILL, Scale};
use droid_apps::{App, Host, Input};
use droid_devices::CameraFrame;
use serde_json::json;

use crate::band::Band;
use crate::engine::{Call, Effect, Engine, Outcome, Wall, World};
use crate::house::House;
use crate::page::Picture;

/// How often a script's `turn` is called.
const TURN: Duration = Duration::from_millis(100);
/// How long a script waits for its devices before it starts without, and for the answer to a question.
const DEVICES_WITHIN: Duration = Duration::from_secs(15);
const ANSWER_WITHIN: Duration = Duration::from_mins(1);
/// The engine ends a call well before this. What is still not back then never will be.
const HANGS: Duration = Duration::from_secs(3);
/// The most clicks and letters that wait for the script.
const MOST_WAITING: usize = 32;
const AGAIN: &str = "Start again";

/// A question for a model.
pub struct Question {
    pub text: String,
    /// What the camera sees, when the script wants that looked at.
    pub picture: Option<CameraFrame>,
}

/// What a model said, or why it said nothing.
pub type Answer = Result<String, String>;

/// Who answers the questions of an app. How many there may be is for it to say.
pub trait Asks: Send + Sync {
    fn ask(&self, question: Question) -> Reply<Answer>;
}

/// What an app is made with.
#[derive(Clone)]
pub struct Parts {
    /// What the droid calls it.
    pub name: String,
    pub source: String,
    /// What it kept the last time, as [`OwnApp::changes`] gave it.
    pub saved: Option<String>,
    pub home: Arc<dyn Home>,
    pub asks: Arc<dyn Asks>,
    /// The time of day, in world time.
    pub wall: Arc<dyn Fn() -> Wall + Send + Sync>,
}

/// The script's thread. It ends when this is dropped.
struct Running {
    calls: Sender<(Call, World)>,
    outcomes: Receiver<Outcome>,
    /// When the call it is at was made.
    since: Option<Instant>,
}

enum State {
    /// It waits for the devices, until then.
    Waiting(Duration),
    Running(Running),
    /// Why, and whether it may be started again.
    Failed(String, bool),
}

#[allow(clippy::struct_excessive_bools, reason = "independent facts about one app, not one state")]
pub struct OwnApp {
    scale: Scale,
    parts: Parts,
    /// The panel waits for the script. Only for tests, where time stands still until it has answered.
    patient: bool,
    state: State,
    page: Picture,
    warnings: Vec<String>,
    took: Duration,
    open: bool,
    /// It has to be drawn, for something has changed.
    stale: bool,
    waiting: VecDeque<Call>,
    turn_at: Duration,
    house: House,
    band: Band,
    question: Option<(Duration, Option<Reply<Answer>>)>,
    saved: Option<String>,
    /// It has drawn its page once.
    drawn: bool,
}

impl OwnApp {
    #[must_use]
    pub fn new(scale: Scale, parts: Parts) -> OwnApp {
        OwnApp {
            scale,
            house: House::new(Arc::clone(&parts.home), parts.name.clone()),
            band: Band::default(),
            parts,
            patient: false,
            state: State::Waiting(Duration::MAX),
            page: Picture::default(),
            warnings: Vec::new(),
            took: Duration::ZERO,
            open: false,
            stale: true,
            waiting: VecDeque::new(),
            turn_at: Duration::ZERO,
            question: None,
            saved: None,
            drawn: false,
        }
    }

    /// Waits for the script after every call, so that a run on the bench is always the same.
    pub(crate) fn patient(mut self) -> OwnApp {
        self.patient = true;
        self
    }

    /// What the app keeps, if that has changed since the last time.
    pub fn changes(&mut self) -> Option<String> {
        self.saved.take()
    }

    /// It could not be written where it is kept: it is still to be.
    pub fn unsaved(&mut self) {
        self.saved = self.parts.saved.clone();
    }

    /// Why the app stands still, if it does.
    #[must_use]
    pub fn failed(&self) -> Option<&str> {
        if let State::Failed(why, _) = &self.state { Some(why) } else { None }
    }

    /// Whether it has started and drawn its page, or why it never will.
    pub(crate) fn started(&self) -> Option<Result<(), &str>> {
        match &self.state {
            State::Failed(why, _) => Some(Err(why)),
            _ => self.drawn.then_some(Ok(())),
        }
    }

    /// Takes what `old` keeps, to start with. `false` once it has started.
    pub(crate) fn follows(&mut self, old: &OwnApp) -> bool {
        let waits = matches!(self.state, State::Waiting(_));
        if waits {
            self.parts.saved.clone_from(&old.parts.saved);
        }
        waits
    }

    /// What looks wrong so far, and how long its slowest call took.
    pub(crate) fn findings(&mut self) -> (Vec<String>, Duration) {
        let of_page = std::mem::take(&mut self.page.warnings);
        (std::mem::take(&mut self.warnings).into_iter().chain(of_page).collect(), self.took)
    }

    pub(crate) fn asking(&self) -> bool {
        self.question.is_some()
    }

    fn world(&self, now: Duration) -> World {
        World {
            now_ms: millis(now),
            wall: (self.parts.wall)(),
            devices: self.house.devices(),
            readings: self.house.readings(),
            commands: self.house.commands(now),
            notes: self.band.waiting(),
            asking: self.question.is_some(),
            shown: self.open,
        }
    }

    /// Starts the script on its thread. Its first page comes as the outcome of a call.
    fn start(&mut self, now: Duration) {
        let (source, saved, world) = (self.parts.source.clone(), self.parts.saved.clone(), self.world(now));
        let (calls, to_make) = channel::<(Call, World)>();
        let (tell, outcomes) = channel();
        let panel = self.scale;
        let run = move || {
            let mut engine = match Engine::new(&source, saved, world.clone(), panel) {
                Ok(engine) => engine,
                Err(why) => {
                    let _ = tell.send(Outcome::failed(format!("it does not load: {why}")));
                    return;
                }
            };
            let mut next = Some((Call::Look, world));
            while let Some((call, world)) = next {
                if tell.send(engine.run(call, world)).is_err() {
                    return;
                }
                next = to_make.recv().ok();
            }
        };
        self.state = match std::thread::Builder::new().name("droid-own".into()).spawn(run) {
            Ok(_) => State::Running(Running { calls, outcomes, since: Some(Instant::now()) }),
            Err(e) => State::Failed(e.to_string(), true),
        };
        self.turn_at = now + TURN;
        self.stale = false;
    }

    /// Ends what it does, and shows why.
    fn fail(&mut self, why: String, again: bool, host: &Host) {
        self.silence(host);
        self.waiting.clear();
        self.question = None;
        host.report.row("own", json!({ "app": self.parts.name, "failed": why }));
        host.report.note(format!("{} stopped: {}", self.parts.name, why.lines().next().unwrap_or_default()));
        self.state = State::Failed(why, again);
    }

    /// Ends its sounds and its right to tell devices something, until the next click.
    fn silence(&mut self, host: &Host) {
        self.band.stop(host);
        self.house.stop();
    }

    /// Takes what the script answered, and makes the next call.
    fn run(&mut self, host: &Host) {
        loop {
            let State::Running(running) = &mut self.state else { return };
            if let Some(since) = running.since {
                let outcome = if self.patient {
                    running.outcomes.recv_timeout(HANGS)
                } else {
                    running.outcomes.try_recv().map_err(|e| match e {
                        TryRecvError::Empty => RecvTimeoutError::Timeout,
                        TryRecvError::Disconnected => RecvTimeoutError::Disconnected,
                    })
                };
                match outcome {
                    Ok(outcome) => {
                        running.since = None;
                        self.take(outcome, host);
                    }
                    Err(RecvTimeoutError::Timeout) if since.elapsed() < HANGS => return,
                    // Its thread cannot be ended. Another one beside it could do the same.
                    Err(RecvTimeoutError::Timeout) => return self.fail("it hangs, and cannot be stopped".into(), false, host),
                    Err(RecvTimeoutError::Disconnected) => return self.fail("its engine broke".into(), true, host),
                }
                continue;
            }
            let now = host.clock.now();
            let call = if let Some(call) = self.waiting.pop_front() {
                call
            } else if now >= self.turn_at {
                self.turn_at = now + TURN;
                Call::Turn
            } else if self.stale && self.open {
                Call::Look
            } else {
                return;
            };
            self.stale = false;
            if let Call::Press(_) = call {
                self.band.clicked();
                self.house.clicked(now);
            }
            let world = self.world(now);
            if let State::Running(running) = &mut self.state {
                running.since = Some(Instant::now());
                // When the engine broke, its outcome says so.
                let _ = running.calls.send((call, world));
            }
        }
    }

    fn take(&mut self, outcome: Outcome, host: &Host) {
        self.took = self.took.max(outcome.took);
        for warning in outcome.warnings {
            self.warn(warning);
        }
        for effect in outcome.effects {
            self.act(effect, host);
        }
        match outcome.page {
            Ok(Some(page)) => {
                self.page = page;
                self.drawn = true;
            }
            Ok(None) => self.stale = true,
            Err(why) => self.fail(why, true, host),
        }
    }

    fn warn(&mut self, warning: String) {
        if self.warnings.len() < 100 && !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
    }

    fn act(&mut self, effect: Effect, host: &Host) {
        let now = host.clock.now();
        match effect {
            Effect::Sound { kind, key, at_ms } => self.band.add(kind, key, at_ms),
            Effect::Hush => self.band.hush(host),
            Effect::Save(text) => {
                self.parts.saved = Some(text.clone());
                self.saved = Some(text);
            }
            Effect::Read(id) => self.house.read(id, now),
            Effect::Tell { device, message, body } => self.house.tell(device, message, body, now),
            Effect::Ask { question, picture } => {
                host.report.row("own", json!({ "app": self.parts.name, "asked": question, "picture": picture }));
                let picture = picture.then(|| host.camera.latest()).flatten();
                self.question = Some((now + ANSWER_WITHIN, Some(self.parts.asks.ask(Question { text: question, picture }))));
            }
        }
    }

    fn call(&mut self, call: Call) {
        if matches!(self.state, State::Running(_)) && self.waiting.len() < MOST_WAITING {
            self.waiting.push_back(call);
        }
    }

    /// Takes the answer to the script's question.
    fn hear_answer(&mut self, now: Duration) {
        let Some((until, waiting)) = &mut self.question else { return };
        let given = match answer(waiting) {
            Some(Some(Ok(text))) => Some(text),
            Some(why) => {
                let why = why.and_then(Result::err).unwrap_or_else(|| "nobody answered".into());
                self.warn(format!("the question was not answered: {why}"));
                None
            }
            None if now < *until => return,
            None => None,
        };
        self.question = None;
        // However much waits: the script was promised one.
        self.waiting.push_back(Call::Answer(given));
    }

    fn click(&mut self, name: String, host: &Host) {
        match self.state {
            State::Failed(_, true) => {
                self.page = Picture::default();
                self.start(host.clock.now());
            }
            _ => self.call(Call::Press(name)),
        }
    }
}

impl Outcome {
    fn failed(why: String) -> Outcome {
        Outcome { effects: Vec::new(), page: Err(why), warnings: Vec::new(), took: Duration::ZERO }
    }
}

pub(crate) fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

impl App for OwnApp {
    fn guide(&self) -> &'static str {
        "An app that you made. Its buttons do what you asked for when you had it made. When it stops with an error, have it repaired."
    }

    fn draw(&self, canvas: &mut Canvas<'_>) -> Hits<String> {
        let s = self.scale;
        let say = |canvas: &mut Canvas<'_>, color, text: &str| {
            // In the letters of the panel, as many as fit on a line.
            for (i, line) in (0..).zip(wrapped(text, 64).iter().take(12)) {
                canvas.text((s.x(20), s.y(20 + i * 28)), s.small_text(), color, line);
            }
        };
        match &self.state {
            State::Waiting(_) => say(canvas, LABEL, "Asking for your devices..."),
            State::Running(_) => return self.page.show(canvas),
            State::Failed(why, again) => {
                say(canvas, ERROR_TEXT, &format!("This app stopped: {why}"));
                if *again {
                    let r = s.rect((20, 380, 240, 56));
                    s.button(canvas, r, AGAIN, (MACRO_FILL, LABEL));
                    return vec![(r, AGAIN.to_owned())];
                }
            }
        }
        Hits::new()
    }

    fn input(&mut self, input: Input<'_>, host: &Host) {
        match input {
            Input::Open => {
                self.open = true;
                self.stale = true;
                if self.house.known() {
                    self.house.refresh(host.clock.now());
                }
            }
            Input::Close => self.open = false,
            Input::Stop => {
                self.waiting.retain(|call| matches!(call, Call::Answer(_)));
                self.silence(host);
            }
            Input::Down(p) => {
                if let Some(name) = under(p, |canvas| self.draw(canvas)) {
                    self.click(name, host);
                }
            }
            Input::Key(c, true) => self.call(Call::Type(c.to_string())),
            Input::Text(text) => self.call(Call::Type(text.to_owned())),
            _ => {}
        }
        if self.patient {
            self.run(host);
        }
    }

    fn tick(&mut self, host: &Host) {
        let now = host.clock.now();
        self.stale |= self.house.hear(host);
        self.hear_answer(now);
        match self.state {
            State::Waiting(Duration::MAX) => {
                self.house.refresh(now);
                self.state = State::Waiting(now + DEVICES_WITHIN);
            }
            State::Waiting(until) if self.house.known() || now >= until => self.start(now),
            _ => {}
        }
        self.run(host);
        self.band.play(host);
    }
}

/// `text` in lines of at most `most` letters, broken between words where that is possible.
fn wrapped(text: &str, most: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for line in text.lines() {
        let mut room = String::new();
        for word in line.split_whitespace() {
            if !room.is_empty() && room.len() + 1 + word.len() > most {
                lines.push(std::mem::take(&mut room));
            }
            if !room.is_empty() {
                room.push(' ');
            }
            room.extend(word.chars().take(most));
        }
        lines.push(room);
    }
    lines
}
