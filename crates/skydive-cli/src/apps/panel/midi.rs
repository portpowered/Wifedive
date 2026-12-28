//! The MIDI tab on this panel: the shared [`Midi`], what it sounds through, and where its pads are kept.
use super::{BROKE_OFF, Command, Device, MUTED, Memory, Panel, Point, Tab, W, small};
use crate::apps::{Failure, ring::book};
use droid_apps::{
    App, Host, Input, Moves, Report,
    canvas::Canvas,
    files,
    look::Scale,
    me::wrap,
    midi::{Found, Midi, State, Unread},
};
use droid_moves::{
    ControlStatus, SystemClock,
    line::Item,
    macros::{Book, Macro, Samples},
    sounds::builtin_sounds,
};
use droid_sound::{Voices, mixer::Begun};
use serde_json::{Value, json};
use skydive_roborock::{Camera, CameraFrame, RobotError, Speaker};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Where the tab begins on the panel. It is laid out for a wider one, whose right side it leaves free.
const ORIGIN: Point = (12, 58);
const SCALE: Scale = Scale { width: 1024, height: 576 };
/// The pads and patterns, in the session's folder of saved application data.
const FILE: &str = "midi.json";
/// How long until they are written again: while one plays, each hit that is recorded changes them.
const SAVE_EVERY: Duration = Duration::from_secs(1);
/// Where a sound goes.
pub(super) const LOCAL: usize = 0;
pub(super) const CAMERA: usize = 1;
/// The most players at once. A chord needs them all.
const PLAYERS: usize = 8;

/// What the tab says beside its outputs when this computer is one of them.
const ONCE: &str = if cfg!(target_os = "macos") {
    "This computer plays a pattern once, up to 10 s, and does not repeat pads."
} else {
    "This computer makes no sound, it only writes files. With it, a pattern plays once."
};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct Music {
    midi: Midi,
    host: Host,
    rig: Arc<Rig>,
    /// The sound macros of this panel, for the pads.
    book: Arc<Mutex<Book>>,
    /// What they sound like, kept until one is written differently.
    made: HashMap<book::Source, Samples>,
    file: PathBuf,
    saved: Option<Instant>,
    /// The output that was chosen: this computer, the camera or both.
    chosen: Option<usize>,
}

impl Music {
    pub(super) fn new(memory: &Memory, players: Arc<Players>) -> Self {
        let rig = Arc::new(Rig {
            players,
            dir: memory.dir.clone(),
            files: AtomicUsize::default(),
            out: Mutex::default(),
            acted: Mutex::new(Instant::now()),
            said: Mutex::default(),
        });
        let file = memory.dir.join(FILE);
        let book = Arc::new(Mutex::new(Book::new(vec![])));
        let midi = Midi::new(SCALE, Arc::clone(&book), kept(&file, &rig));
        let host = Host {
            clock: Arc::new(SystemClock::default()),
            sound: Arc::clone(&rig) as _,
            moves: Arc::clone(&rig) as _,
            camera: Arc::clone(&rig) as _,
            report: Arc::clone(&rig) as _,
        };
        Self { midi, host, rig, book, made: HashMap::new(), file, saved: None, chosen: None }
    }
    fn input(&mut self, input: Input<'_>) {
        self.midi.input(input, &self.host);
    }
    fn save(&mut self) {
        let Some(state) = self.midi.changes() else { return };
        self.saved = Some(Instant::now());
        let written = files::write(&self.file, &state.write());
        if self.midi.stored(written.is_ok()) {
            self.rig.note("The pads and patterns could not be saved".into());
        }
    }
    fn camera(&self) -> Option<Arc<dyn Voices>> {
        lock(&self.rig.out).1.clone()
    }
    /// Whether the camera takes sound now.
    pub(super) fn camera_plays(&self) -> bool {
        self.camera().is_some_and(|c| c.connected())
    }
    pub(super) fn output(&self) -> usize {
        self.chosen.unwrap_or(if self.camera_plays() { CAMERA } else { LOCAL })
    }
}
impl Drop for Music {
    fn drop(&mut self) {
        self.save();
    }
}

/// What was kept. A damaged file is set aside, and one that cannot be read is left alone.
fn kept(file: &Path, rig: &Rig) -> Found {
    let read = || -> io::Result<State> {
        let bytes = match std::fs::read(file) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(State::default()),
            Err(e) => return Err(e),
        };
        match State::read(&bytes) {
            Ok(state) => Ok(state),
            Err(Unread::Newer) => Err(io::Error::other("a newer version wrote it")),
            Err(Unread::Damaged) => {
                let aside = format!("midi-damaged-{}.json", uuid::Uuid::new_v4());
                std::fs::rename(file, file.with_file_name(&aside))?;
                rig.note(format!("The pads and patterns were damaged. They are in {aside} now, and new ones begun"));
                Ok(State::default())
            }
        }
    };
    read().map_err(|e| format!("The pads and patterns cannot be read: {e}. Nothing here is saved in this run"))
}

/// The sound macros of the panel, as they sound there, and those that every droid has. None is made here: there can be
/// 200 of them, and the panel stands still meanwhile.
fn sounds(m: &Memory, made: &mut HashMap<book::Source, Samples>) -> Vec<Macro> {
    let before = std::mem::take(made);
    let visible = book::visible_names(m).into_iter().filter(|n| book::lookup(m, n).is_some_and(|body| body.starts_with('|')));
    let own = visible.filter_map(|name| {
        let source = book::source(m, &name, false).ok()?;
        let sound = made.entry(source.clone()).or_insert_with(|| {
            before.get(&source).cloned().unwrap_or_else(|| {
                Samples::new(move || {
                    let mut samples = vec![0; source.delay as usize * 48];
                    samples.extend(source.samples().map_err(|e| e.0.message)?);
                    Ok(samples)
                })
            })
        });
        Some(Macro::recorded(&name, sound.clone()))
    });
    let own: Vec<Macro> = own.collect();
    let taken = book::names(m);
    own.into_iter().chain(builtin_sounds().into_iter().filter(|b| !taken.contains(&b.name))).collect()
}

/// What the tab reaches of this panel. Nothing moves here: the queue of the Ring tab has its own steps and
/// cannot repeat a macro, and the tab of a Roborock sends single moves.
struct Rig {
    players: Arc<Players>,
    dir: PathBuf,
    /// Counts the files of the players, so that a sound does not take the place of one that is being opened.
    files: AtomicUsize,
    /// The output, and the camera's speaker when there is one.
    out: Mutex<(usize, Option<Arc<dyn Voices>>)>,
    /// The last click or key.
    acted: Mutex<Instant>,
    /// What the tab said, and its rows for the trace.
    said: Mutex<(Option<String>, Vec<Value>)>,
}
impl Rig {
    /// Whether this computer sounds, and the camera if it does.
    fn outputs(&self) -> (bool, Option<Arc<dyn Voices>>) {
        let out = lock(&self.out);
        (out.0 != CAMERA, out.1.clone().filter(|_| out.0 != LOCAL))
    }
}
impl Speaker for Rig {
    /// It is music all the same: STOP ends it.
    fn play(&self, pcm: &[i16]) -> Result<(), RobotError> {
        self.press(pcm.to_vec(), None, self.now()).map(drop)
    }
}
/// The camera mixes. This computer has a program that plays a file each time: starting one takes too long
/// and too unevenly for a beat, so whatever it is to play goes to it whole.
impl Voices for Rig {
    fn mixes(&self) -> bool {
        lock(&self.out).0 == CAMERA
    }
    fn holds(&self) -> bool {
        true
    }
    fn connected(&self) -> bool {
        true
    }
    fn say(&self, _: &[i16]) -> Result<Duration, RobotError> {
        Err(RobotError::Unavailable("this panel has no voice".into()))
    }
    fn now(&self) -> Instant {
        self.outputs().1.map_or_else(Instant::now, |camera| camera.now())
    }
    fn press(&self, sound: Vec<i16>, key: Option<usize>, at: Instant) -> Result<Begun, RobotError> {
        let (local, camera) = self.outputs();
        // First the camera: when it refuses, nothing is to go on here.
        let begun = match camera {
            Some(camera) => camera.press(sound.clone(), key, at)?,
            None if local => Begun::now(),
            None => return Err(RobotError::SoundBusy),
        };
        if local {
            let name = format!("midi-{}", self.files.fetch_add(1, Ordering::Relaxed) % PLAYERS);
            self.players.play(&sound, &self.dir, &name, key).map_err(|e| RobotError::Unavailable(e.to_string()))?;
        }
        Ok(begun)
    }
    fn sing(&self, _: Vec<i16>, _: usize, _: Instant) -> Result<Begun, RobotError> {
        Err(RobotError::Unavailable("this panel has no voice".into()))
    }
    fn release(&self, key: usize) {
        self.players.release(key);
        if let Some(camera) = &lock(&self.out).1 {
            camera.release(key);
        }
    }
    fn hush(&self) {
        self.players.stop();
        if let Some(camera) = &lock(&self.out).1 {
            camera.hush();
        }
    }
    /// The panel asks the camera itself, see [`Panel::midi_tick`]: its controller has to know too.
    /// This panel has no such button.
    fn set_volume(&self, _: u32) {}
    fn broke_off(&self) -> bool {
        false
    }
}
impl Moves for Rig {
    fn line(&self, _: &str) -> Result<(), String> {
        Err("nothing moves from here".into())
    }
    fn play(&self, _: Vec<Item>, _: u32) -> Result<(), String> {
        Moves::line(self, "")
    }
    fn play_if_free(&self, _: Vec<Item>, _: u32) -> Result<bool, String> {
        Ok(false)
    }
    fn hold(&self, _: &str, _: Vec<Item>, _: Duration, _: Option<Duration>) -> Result<u64, String> {
        Err("nothing moves from here".into())
    }
    fn release(&self) {}
    fn status(&self) -> ControlStatus {
        ControlStatus::default()
    }
    fn idle(&self) -> Duration {
        self.now().saturating_duration_since(*lock(&self.acted))
    }
}
impl Camera for Rig {
    fn latest(&self) -> Option<CameraFrame> {
        None
    }
}
impl Report for Rig {
    fn note(&self, line: String) {
        lock(&self.said).0 = Some(line);
    }
    fn input(&self, what: String) {
        self.row("input", what.into());
    }
    fn row(&self, kind: &str, what: Value) {
        lock(&self.said).1.push(json!({ kind: what }));
    }
}

impl Panel {
    /// The tab is opened: its pads know the macros as they are now.
    pub(super) fn open_midi(&mut self) {
        let music = &mut self.music;
        let sounds = sounds(&self.memory, &mut music.made);
        let on_pads = music.midi.sounds();
        let needed: Vec<Samples> =
            sounds.iter().filter(|sound| on_pads.contains(&sound.name.as_str())).filter_map(|sound| sound.samples.clone()).collect();
        // Those of the pads, beside the panel: a pattern can need all of them at once.
        std::thread::spawn(move || needed.iter().for_each(|sound| _ = sound.get()));
        *lock(&music.book) = Book::new(sounds);
        self.midi(Input::Open);
    }
    pub(super) fn midi(&mut self, input: Input<'_>) {
        self.aim();
        self.music.input(input);
        self.hear();
    }
    /// The pointer goes down on the tab.
    pub(super) fn midi_down(&mut self, (x, y): Point) {
        self.midi(Input::Down((x.saturating_sub(ORIGIN.0), y.saturating_sub(ORIGIN.1))));
    }
    /// Somebody clicked or pressed a key: what plays by itself goes on for another five minutes.
    pub(super) fn acted(&mut self) {
        *lock(&self.music.rig.acted) = self.music.rig.now();
    }
    /// Called in each turn of the panel. Plans what sounds next.
    pub(in crate::apps) fn midi_tick(&mut self) {
        self.aim();
        // Before anything more is planned: the controller of the panel, which comes after this, ends the rest.
        if self.music.camera().is_some_and(|camera| camera.broke_off()) {
            self.head.speaker.broke = true;
            self.stop_music(BROKE_OFF);
        }
        let music = &mut self.music;
        music.midi.tick(&music.host);
        if music.saved.is_none_or(|t| t.elapsed() >= SAVE_EVERY) {
            music.save();
        }
        self.hear();
    }
    /// Ends the music, and lets go of the keys. The announcement of a camera session plays to its end.
    pub(in crate::apps) fn stop_music(&mut self, why: &str) {
        if self.tab() != Tab::Midi {
            return; // The other tabs have no music, but sounds of their own.
        }
        let music = &mut self.music;
        music.midi.end(Some(why), &music.host);
        music.input(if self.head.announcing { Input::Close } else { Input::Stop });
        self.hear();
    }
    /// Shows what the tab said, and writes its rows down.
    fn hear(&mut self) {
        let (note, rows) = std::mem::take(&mut *lock(&self.music.rig.said));
        if let Some(note) = note {
            self.message = note;
        }
        for row in rows {
            self.head.trace.event(|| row);
        }
    }
    /// Lets the sound go where it is to go now: a camera can come and go.
    fn aim(&mut self) {
        if self.music.camera().is_none()
            && let Some(camera) = self.device.camera()
        {
            lock(&self.music.rig.out).1 = Some(Arc::new(self.head.speaker.desk(camera)));
        }
        let output = self.music.output();
        if lock(&self.music.rig.out).0 != output {
            self.stop_music("the output changed");
            lock(&self.music.rig.out).0 = output;
            self.acted();
        }
    }
    pub(super) fn choose_output(&mut self, i: usize) -> Result<(), Failure> {
        if self.head.announcing || matches!(self.device, Device::Ring(_)) && !self.head.started {
            return Err(Failure::usage("wait for camera startup"));
        }
        self.aim();
        if i != LOCAL && self.music.camera().is_none() {
            return Err(Failure::usage("open a live Ring or Roborock session first"));
        }
        if i != LOCAL && !self.music.camera_plays() {
            return Err(Failure::failed("Camera speaker unavailable"));
        }
        self.music.chosen = Some(i);
        self.aim();
        Ok(())
    }
    pub(super) fn draw_midi(&mut self) {
        let from = (ORIGIN.1 * W + ORIGIN.0) as usize * 4;
        let hits = self.music.midi.draw(&mut Canvas::new(&mut self.pixels[from..], W));
        self.hits.extend(hits.into_iter().map(|((x, y, w, h), _)| ((x + ORIGIN.0, y + ORIGIN.1, w, h), Command::Midi)));
        self.midi_controls();
        let alone = self.music.output() == CAMERA;
        let said = match (self.message.as_str(), self.music.midi.ended()) {
            ("", Some(ended)) => ended,
            ("", None) if alone => "",
            ("", None) => ONCE,
            (message, _) => message,
        };
        let mut canvas = Canvas::new(&mut self.pixels, W);
        for (i, (from, to)) in wrap(said, 20).into_iter().enumerate() {
            canvas.text((694, 336 + small(i) * 22), 2, MUTED, &said[from..to]);
        }
    }
}

/// The programs that play on this computer, each one file. On any other than a Mac the file is all there is.
#[derive(Default)]
pub(super) struct Players(Mutex<Vec<Player>>);
struct Player {
    key: Option<usize>,
    child: Child,
    since: Instant,
    released: bool,
}
impl Players {
    /// Plays a sound, for `key` when letting go of that ends it.
    pub(super) fn play(&self, samples: &[i16], dir: &Path, name: &str, key: Option<usize>) -> io::Result<()> {
        let path = dir.join(format!("{name}.wav"));
        files::write(&path, &skydive_roborock::portos::wav(samples))?;
        self.reap();
        let mut players = lock(&self.0);
        if players.len() < PLAYERS
            && let Some(child) = start(&path)?
        {
            players.push(Player { key, child, since: Instant::now(), released: false });
        }
        Ok(())
    }
    /// Forgets those that are through, and ends those that were let go. A key sounds for 140 ms at least.
    pub(super) fn reap(&self) {
        lock(&self.0).retain_mut(|p| {
            if p.released && p.since.elapsed() >= Duration::from_millis(140) {
                end(p);
                return false;
            }
            matches!(p.child.try_wait(), Ok(None))
        });
    }
    fn release(&self, key: usize) {
        lock(&self.0).iter_mut().filter(|p| p.key == Some(key)).for_each(|p| p.released = true);
    }
    pub(super) fn stop(&self) {
        lock(&self.0).drain(..).for_each(|mut p| end(&mut p));
    }
}
impl Drop for Players {
    fn drop(&mut self) {
        self.stop();
    }
}
fn end(p: &mut Player) {
    let _ = p.child.kill();
    let _ = p.child.wait();
}
#[cfg(all(target_os = "macos", not(test)))]
fn start(path: &Path) -> io::Result<Option<Child>> {
    std::process::Command::new("/usr/bin/afplay").arg(path).spawn().map(Some)
}
#[cfg(not(all(target_os = "macos", not(test))))]
#[allow(clippy::unnecessary_wraps)] // as on a Mac
fn start(_: &Path) -> io::Result<Option<Child>> {
    Ok(None)
}

#[cfg(test)]
impl Panel {
    /// Stands a speaker in for the one of a camera.
    pub(in crate::apps) fn use_camera(&mut self, camera: Arc<dyn Voices>) {
        lock(&self.music.rig.out).1 = Some(camera);
        self.aim();
    }
    pub(in crate::apps) fn output(&self) -> usize {
        self.music.output()
    }
    /// How many of the panel's sound macros the tab knows, and how many of them are made.
    pub(in crate::apps) fn midi_sounds(&self) -> (usize, usize) {
        let made = &self.music.made;
        (made.len(), made.values().filter(|sound| sound.is_made()).count())
    }
    pub(in crate::apps) fn midi_ended(&self) -> Option<&str> {
        self.music.midi.ended()
    }
    /// No button of the MIDI tab lies under one of the panel.
    #[track_caller]
    pub(in crate::apps) fn no_overlapping_buttons(&self) {
        let (tab, rest): (Vec<_>, Vec<_>) = self.hits.iter().partition(|(_, c)| *c == Command::Midi);
        assert!(tab.len() > 60 && rest.len() == 10, "{} and {}", tab.len(), rest.len());
        for &&((x, y, w, h), _) in &tab {
            for &&((ox, oy, ow, oh), _) in &rest {
                assert!(x + w <= ox || ox + ow <= x || y + h <= oy || oy + oh <= y, "{x} {y} and {ox} {oy}");
            }
        }
    }
    /// Where the button of that name is on the MIDI tab.
    pub(in crate::apps) fn midi_button(&self, name: &str) -> Option<Point> {
        let hits = self.music.midi.draw(&mut Canvas::new(&mut [], 0));
        let &(place, _) = hits.iter().rev().find(|(_, n)| n == name)?;
        let (x, y) = droid_apps::bench::spot(place);
        Some((x + ORIGIN.0, y + ORIGIN.1))
    }
}
