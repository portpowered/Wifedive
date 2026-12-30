//! One app alone, for tests and scripts: a clock that only [`Bench::run_ms`] moves, a speaker that is a
//! tape, a list for the moves, and the app's buttons by name. Nothing here waits, so a run is always the
//! same. [`Bench::queue_for`] puts the droid's own queue of moves in place of the list: what other moves, GO
//! HOME or five quiet minutes do to an app shows only there.
//!
//! `cargo run -p droid-apps --example bench` plays a script on it and writes what came out to files.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use droid_devices::{Bounds, Camera, CameraFrame, Robot};
use droid_moves::controls::Holding;
use droid_moves::line::{Item, Limits, parse_line};
use droid_moves::{Clock, ControlStatus, Controls, Resolver};
use droid_sound::Tape;
use serde_json::Value;

use crate::app::{App, Host, Input, Moves, Report};
use crate::canvas::{BG, Canvas, Hits, Point, Rect};
use crate::home::{Device, Home, Media, Person, Reading, Reply, Sent};
use crate::look::Scale;
use crate::me::{Profile, ProfileStore, Refused, Stored};

/// How long a turn of the speaker is.
const TURN_MS: u64 = 20;
/// How long the queue's thread may take for one turn, in real time.
const STUCK: Duration = Duration::from_secs(20);

pub struct Bench<A> {
    pub app: A,
    pub host: Host,
    panel: Scale,
    tape: Arc<Tape>,
    shared: Arc<Shared>,
    queue: Option<Arc<Controls>>,
}

/// What the app did, and what it sees.
struct Shared {
    tape: Arc<Tape>,
    camera: Mutex<Option<CameraFrame>>,
    moves: Mutex<Vec<(Duration, String)>>,
    held: Mutex<Option<Held>>,
    /// The last click or key.
    acted: Mutex<Duration>,
    holds: AtomicU64,
    /// How often the queue's thread has done all that was due, and waited.
    looks: AtomicU64,
    notes: Mutex<Vec<String>>,
    rows: Mutex<Vec<(String, Value)>>,
}

/// A macro held, and when it is played next.
struct Held {
    shown: Holding,
    words: String,
    every: Duration,
    due: Duration,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<A: App> Bench<A> {
    /// `app` open on a panel of this size, with a camera that shows a grey picture.
    pub fn new(panel: Scale, app: A) -> Bench<A> {
        let tape = Arc::new(Tape::default());
        let camera = CameraFrame { rgba: Arc::new([90, 90, 90, 255].repeat(320 * 180)), width: 320, height: 180, captured: Instant::now() };
        let shared = Arc::new(Shared {
            tape: Arc::clone(&tape),
            camera: Mutex::new(Some(camera)),
            moves: Mutex::default(),
            held: Mutex::default(),
            acted: Mutex::default(),
            holds: AtomicU64::default(),
            looks: AtomicU64::default(),
            notes: Mutex::default(),
            rows: Mutex::default(),
        });
        let host = Host {
            clock: Arc::clone(&shared) as Arc<dyn Clock>,
            sound: Arc::clone(&tape) as _,
            moves: Arc::clone(&shared) as _,
            camera: Arc::clone(&shared) as _,
            report: Arc::clone(&shared) as _,
        };
        let mut bench = Bench { app, host, panel, tape, shared, queue: None };
        bench.input(Input::Open);
        bench
    }

    /// Sends the app's moves to `robot` from now on, through the queue that a droid has, which looks up
    /// macros in `book`. The queue goes by the bench's clock; its other buttons are on what this answers.
    /// [`Bench::moves`] stays empty then: `robot` hears them.
    pub fn queue_for(&mut self, robot: Arc<dyn Robot>, book: Arc<dyn Resolver>) -> Arc<Controls> {
        let queue = Arc::new(Controls::start_with_clock(robot, Arc::clone(&self.host.clock)));
        queue.set_resolver(book);
        self.host.moves = Arc::clone(&queue) as _;
        self.queue = Some(Arc::clone(&queue));
        queue
    }

    /// Waits until the queue has sent all that is due by now.
    fn settle(&self) {
        let Some(queue) = &self.queue else { return };
        let looks = || self.shared.looks.load(Ordering::Acquire);
        // The first look may have begun before the last thing that it was to see.
        let (enough, deadline) = (looks() + 2, Instant::now() + STUCK);
        let rests = |status: ControlStatus| status.running.is_none() && status.queued_ms == 0 && status.holding.is_none();
        while looks() < enough && !rests(queue.status()) {
            assert!(Instant::now() < deadline, "the queue is stuck: {:?}", queue.status());
            std::thread::yield_now();
        }
    }

    pub fn input(&mut self, input: Input<'_>) {
        *lock(&self.shared.acted) = self.tape.time();
        if let Some(queue) = &self.queue {
            queue.action();
        }
        self.app.input(input, &self.host);
    }

    /// Where the button of that name is, if it is shown.
    #[must_use]
    pub fn place(&self, name: &str) -> Option<Rect> {
        self.buttons().into_iter().rev().find(|(_, n)| n == name).map(|(r, _)| r)
    }

    /// The names of the buttons.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.buttons().into_iter().map(|(_, name)| name).collect()
    }

    fn buttons(&self) -> Hits<String> {
        self.app.draw(&mut Canvas::new(&mut [], 0))
    }

    /// Holds the button of that name until [`Bench::release`].
    ///
    /// # Panics
    /// There is no such button.
    #[track_caller]
    pub fn press(&mut self, name: &str) {
        let place = self.place(name);
        assert!(place.is_some(), "no button {name:?} among {:?}", self.names());
        self.input(Input::Down(spot(place.unwrap_or_default())));
    }

    pub fn release(&mut self) {
        self.input(Input::Up);
    }

    /// Clicks the button of that name.
    ///
    /// # Panics
    /// There is no such button.
    #[track_caller]
    pub fn click(&mut self, name: &str) {
        self.press(name);
        self.release();
    }

    pub fn text(&mut self, text: &str) {
        self.input(Input::Text(text));
    }

    /// Clicks a line and types into it.
    ///
    /// # Panics
    /// There is no such line.
    #[track_caller]
    pub fn text_in(&mut self, name: &str, text: &str) {
        self.click(name);
        self.text(text);
    }

    /// Lets `ms` pass, in turns of 20 ms.
    pub fn run_ms(&mut self, ms: u64) {
        for _ in 0..ms.div_ceil(TURN_MS) {
            self.turn(true);
        }
    }

    /// Lets 20 ms pass. An app that is busy elsewhere is not ticked in each.
    ///
    /// # Panics
    /// The queue of [`Bench::queue_for`] is stuck.
    pub fn turn(&mut self, tick: bool) {
        if tick {
            self.app.tick(&self.host);
        }
        self.shared.repeat();
        self.settle();
        self.tape.turn();
    }

    /// What the camera shows from now on.
    pub fn sees(&self, picture: Option<CameraFrame>) {
        *lock(&self.shared.camera) = picture;
    }

    /// All that was handed to the speaker so far, 48 kHz mono: what sounds until now, and 80 ms more.
    #[must_use]
    pub fn sound(&self) -> Vec<i16> {
        self.tape.heard()
    }

    /// What was sent to the queue of moves: the lines as they are, and macros by name, a held one each
    /// time it is repeated.
    #[must_use]
    pub fn moves(&self) -> Vec<String> {
        lock(&self.shared.moves).iter().map(|(_, what)| what.clone()).collect()
    }

    /// The same, each with when it was sent.
    #[must_use]
    pub fn timed_moves(&self) -> Vec<(Duration, String)> {
        lock(&self.shared.moves).clone()
    }

    /// The last line under the status line; empty without one.
    #[must_use]
    pub fn note(&self) -> String {
        lock(&self.shared.notes).last().cloned().unwrap_or_default()
    }

    /// The rows of that kind in the trace.
    #[must_use]
    pub fn rows(&self, kind: &str) -> Vec<Value> {
        lock(&self.shared.rows).iter().filter(|(k, _)| k == kind).map(|(_, what)| what.clone()).collect()
    }

    /// The tab as it is drawn now, RGBA8.
    #[must_use]
    pub fn picture(&self) -> Vec<u8> {
        let mut pixels = BG.repeat(self.panel.width as usize * self.panel.height as usize);
        self.app.draw(&mut Canvas::new(&mut pixels, self.panel.width));
        pixels
    }
}

/// Where a button is clicked: low, since the black keys of a piano lie over the middle of the white ones.
#[must_use]
pub fn spot((x, y, w, h): Rect) -> Point {
    (x + w / 2, y + h - h / 8 - 1)
}

impl Clock for Shared {
    fn now(&self) -> Duration {
        self.tape.time()
    }
    fn block_for(&self, _: Duration) -> Duration {
        self.looks.fetch_add(1, Ordering::Release);
        // Looks again at once: Windows makes any other wait 15 ms, in every turn.
        Duration::ZERO
    }
}

impl Camera for Shared {
    fn latest(&self) -> Option<CameraFrame> {
        lock(&self.camera).clone()
    }
}

impl Shared {
    fn send(&self, what: String) {
        lock(&self.moves).push((self.tape.time(), what));
    }

    /// Plays the macro held, when it is time.
    fn repeat(&self) {
        if let Some(held) = lock(&self.held).as_mut().filter(|held| held.due <= self.tape.time()) {
            held.due += held.every;
            held.shown.passes += 1;
            self.send(held.words.clone());
        }
    }
}

/// A queue that is never full and takes no time, for a robot with the default limits.
impl Moves for Shared {
    fn line(&self, text: &str) -> Result<(), String> {
        parse_line(text, &Limits::from(&Bounds::default())).map_err(|e| e.to_string())?;
        *lock(&self.held) = None;
        self.send(text.to_owned());
        Ok(())
    }

    fn play(&self, items: Vec<Item>, _cap_ms: u32) -> Result<(), String> {
        *lock(&self.held) = None;
        self.send(words(&items));
        Ok(())
    }

    fn play_if_free(&self, items: Vec<Item>, cap_ms: u32) -> Result<bool, String> {
        let free = lock(&self.held).is_none();
        if free {
            self.play(items, cap_ms)?;
        }
        Ok(free)
    }

    fn hold(&self, name: &str, items: Vec<Item>, every: Duration, wait: Option<Duration>) -> Result<u64, String> {
        let id = self.holds.fetch_add(1, Ordering::Relaxed) + 1;
        let shown = Holding { id, name: name.to_owned(), passes: 0, releasing: false };
        *lock(&self.held) = Some(Held { shown, words: words(&items), every, due: self.tape.time() + wait.unwrap_or_default() });
        Ok(id)
    }

    fn release(&self) {
        *lock(&self.held) = None;
    }

    fn status(&self) -> ControlStatus {
        ControlStatus { holding: lock(&self.held).as_ref().map(|held| held.shown.clone()), ..ControlStatus::default() }
    }

    fn idle(&self) -> Duration {
        self.tape.time().saturating_sub(*lock(&self.acted))
    }
}

fn words(items: &[Item]) -> String {
    items.iter().map(word).collect::<Vec<_>>().join(" ")
}

fn word(item: &Item) -> String {
    let secs = |ms: u32| f64::from(ms) / 1000.0;
    match item {
        Item::Move(m) => format!("M{},{},{}", m.velocity, m.omega, secs(m.duration_ms)),
        Item::Wait(ms) => format!("W{}", secs(*ms)),
        Item::Macro { name, scale } if (scale - 1.0).abs() < f64::EPSILON => name.clone(),
        Item::Macro { name, scale } => format!("{name}*{scale}"),
        Item::Sound(name) => format!("\u{266a}{name}"),
        Item::Tilt(deg) => format!("{}{}", if *deg < 0.0 { 'D' } else { 'U' }, deg.abs()),
    }
}

impl Report for Shared {
    fn note(&self, line: String) {
        lock(&self.notes).push(line);
    }
    fn input(&self, what: String) {
        self.row("input", what.into());
    }
    fn row(&self, kind: &str, what: Value) {
        lock(&self.rows).push((kind.to_owned(), what));
    }
}

/// Keeps what the droid is told, for a [`crate::me::MeApp`] on the bench.
#[derive(Default)]
pub struct Drawer(pub Mutex<Profile>);

impl ProfileStore for Drawer {
    fn read(&self) -> Result<Stored, Refused> {
        Ok(Stored { profile: lock(&self.0).clone(), allowed: true, left: None })
    }
    fn save(&self, profile: &Profile) -> Result<Stored, Refused> {
        lock(&self.0).clone_from(profile);
        self.read()
    }
}

/// A message as it was sent: to which address, the text, and what went with it.
pub type Written = (String, String, Option<Media>);

/// A home and its people for the bench. It answers questions at once, and what is sent or told when the test says.
#[derive(Default)]
pub struct Street(Mutex<Neighbours>);

#[derive(Default)]
struct Neighbours {
    devices: Option<Result<Vec<Device>, String>>,
    readings: Option<Result<Vec<Reading>, String>>,
    people: Option<Result<Vec<Person>, String>>,
    asked: usize,
    told: Vec<String>,
    written: Vec<Written>,
    waiting: Option<Sender<Sent>>,
}

/// An answer that is there already, or never comes.
fn at_once<T: Clone>(answer: Option<&T>) -> Reply<T> {
    let (tell, hear) = channel();
    if let Some(answer) = answer {
        let _ = tell.send(answer.clone());
    }
    hear
}

impl Street {
    pub fn devices(&self, devices: Result<Vec<Device>, String>) {
        lock(&self.0).devices = Some(devices);
    }

    /// What every device says of itself.
    pub fn readings(&self, readings: Result<Vec<Reading>, String>) {
        lock(&self.0).readings = Some(readings);
    }

    pub fn people(&self, people: Result<Vec<Person>, String>) {
        lock(&self.0).people = Some(people);
    }

    /// Answers the last command or message.
    pub fn answer(&self, sent: Sent) {
        if let Some(waiting) = lock(&self.0).waiting.take() {
            let _ = waiting.send(sent);
        }
    }

    /// The last command or message is never answered.
    pub fn vanish(&self) {
        lock(&self.0).waiting = None;
    }

    /// The commands so far: device, message and body.
    #[must_use]
    pub fn told(&self) -> Vec<String> {
        lock(&self.0).told.clone()
    }

    #[must_use]
    pub fn written(&self) -> Vec<Written> {
        lock(&self.0).written.clone()
    }

    /// How often a device was asked how it is.
    #[must_use]
    pub fn asked(&self) -> usize {
        lock(&self.0).asked
    }

    fn wait(neighbours: &mut Neighbours) -> Reply<Sent> {
        let (tell, hear) = channel();
        neighbours.waiting = Some(tell);
        hear
    }
}

impl Home for Street {
    fn devices(&self) -> Reply<Result<Vec<Device>, String>> {
        at_once(lock(&self.0).devices.as_ref())
    }

    fn readings(&self, _device: &str) -> Reply<Result<Vec<Reading>, String>> {
        let mut neighbours = lock(&self.0);
        neighbours.asked += 1;
        at_once(neighbours.readings.as_ref())
    }

    fn command(&self, device: &str, message: &str, body: Value) -> Reply<Sent> {
        let mut neighbours = lock(&self.0);
        neighbours.told.push(format!("{device} {message} {body}"));
        Street::wait(&mut neighbours)
    }

    fn people(&self) -> Reply<Result<Vec<Person>, String>> {
        at_once(lock(&self.0).people.as_ref())
    }

    fn write(&self, to: &Person, text: &str, media: Option<Media>) -> Reply<Sent> {
        let mut neighbours = lock(&self.0);
        neighbours.written.push((to.address.clone(), text.to_owned(), media));
        Street::wait(&mut neighbours)
    }
}
