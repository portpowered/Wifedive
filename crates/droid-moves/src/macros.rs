//! The macro book (spec 3.4): named moves and sounds the robot remembers.
//!
//! A macro keeps both what was written (`text`, a move line of any length or a note line) and what
//! it compiles to (`moves`, `[velocity, omega, duration_ms]` as Port OS receives them; empty for a
//! sound). Built-in macros (the letter font, the droid sounds and the gestures) cannot be changed or
//! deleted, but a gesture gives way to a macro of its name read from a file;
//! macros read from `--macros <file>` are shared and read-only; the rest are the session's own.
//!
//! The session's macros live in `<session dir>/macros.json`
//! (`{"version":1,"pinned":[names],"macros":[...]}`), written atomically on save, delete and pin,
//! and only when a path was given (5.12). A file that cannot be read starts the book with the
//! built-ins only, names the problem, and is left alone until the next write, which first keeps a
//! copy as `macros.json.bad` (or `.bad.1`, `.bad.2`... when an earlier copy is there). So does a
//! readable file with entries the book could not take (a name `--macros` also has, a second macro
//! of one name, more than 200): nothing the book did not load is lost.
//!
//! A change happens in memory under the book's lock and returns a [`Snapshot`] of the file; the
//! caller writes it after letting the lock go, so a slow disk never holds up the queue or the
//! panel. Snapshots are written in order: an older one never overwrites a newer one.
//!
//! Names are letters, digits and `-`, up to 16, and compared without case (`@p` plays `P`). The
//! order never changes by itself: pinned macros first, in pin order, then the saved ones A to Z, then
//! the built-in ones A to Z.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use skydive_sim::Bounds;

use crate::controls::{MACRO_CAP_MS, NESTED_MACRO_CAP_MS, Resolver};
use crate::gestures::gives_way;
use crate::line::{Item, Limits, LineError, MAX_EXPANDED, compile_token, fit, too_long_expanded};
use crate::robot::MoveCmd;

/// Macro buttons on one page of the macro row.
pub const PAGE_SIZE: usize = 8;
/// The most pinned macros.
pub const MAX_PINS: usize = 8;
/// The most macros a session keeps.
pub const MAX_MACROS: usize = 200;
/// The longest name.
pub const MAX_NAME: usize = 16;
/// The most driving one macro may hold, in milliseconds (also what its button may queue).
pub const MAX_MOVES_MS: u32 = MACRO_CAP_MS;
/// The most driving a macro built from other macros may hold, in milliseconds (a word: also what
/// its button may queue).
pub const MAX_NESTED_MS: u32 = NESTED_MACRO_CAP_MS;
/// How deep macros may nest: a macro playing one playing one playing one.
pub const MAX_DEPTH: usize = 4;
pub use crate::sounds::{MAX_SAVED_NOTES, MAX_SOUND_MS};
/// The pins a book starts with when no file says otherwise.
pub const DEFAULT_PINS: [&str; 5] = ["happy", "sad", "alarm", "nod", "shake"];
/// The `version` of `macros.json` this code reads and writes.
pub const FORMAT: u64 = 1;

/// What a macro plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A move line.
    #[default]
    Moves,
    /// A note line.
    Sound,
}

impl Kind {
    /// The writer's tab label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Kind::Moves => "Moves",
            Kind::Sound => "Sound",
        }
    }
}

type Made = Result<Vec<i16>, String>;

/// A sound that is made when it is first needed, and kept: 48 kHz mono.
#[derive(Clone, Debug)]
pub struct Samples(Arc<LazyLock<Made, Box<dyn FnOnce() -> Made + Send>>>);

impl Samples {
    #[must_use]
    pub fn new(make: impl FnOnce() -> Made + Send + 'static) -> Samples {
        Samples(Arc::new(LazyLock::new(Box::new(make))))
    }

    /// The sound. This waits until it is made.
    ///
    /// # Errors
    /// Why there is none.
    pub fn get(&self) -> Result<&[i16], String> {
        LazyLock::force(&self.0).as_deref().map_err(Clone::clone)
    }

    /// Whether it was needed before.
    #[must_use]
    pub fn is_made(&self) -> bool {
        LazyLock::get(&self.0).is_some()
    }
}

impl PartialEq for Samples {
    fn eq(&self, other: &Samples) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// One macro, as `macros.json` holds it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Macro {
    pub name: String,
    pub kind: Kind,
    /// What was written: a move line or a note line.
    pub text: String,
    /// What a move macro compiles to, `[velocity, omega, duration_ms]` (with nested macros
    /// expanded when it was saved); empty for a sound.
    #[serde(default)]
    pub moves: Vec<[f64; 3]>,
    /// A sound that is there as samples, not as text. Never in a file.
    #[serde(skip)]
    pub samples: Option<Samples>,
    /// Shipped with the app: it cannot be changed or deleted. Never in a file.
    #[serde(skip)]
    pub builtin: bool,
}

impl Macro {
    /// A move macro from its text and compiled moves.
    #[must_use]
    pub fn moves(name: &str, text: &str, moves: &[MoveCmd]) -> Macro {
        Macro {
            name: name.to_owned(),
            kind: Kind::Moves,
            text: text.to_owned(),
            moves: moves.iter().map(|m| [m.velocity, m.omega, f64::from(m.duration_ms)]).collect(),
            samples: None,
            builtin: false,
        }
    }

    /// A sound macro from its note line.
    #[must_use]
    pub fn sound(name: &str, text: &str) -> Macro {
        Macro { name: name.to_owned(), kind: Kind::Sound, text: text.to_owned(), moves: Vec::new(), samples: None, builtin: false }
    }

    /// A sound macro from its samples, for a program that writes its sounds down in its own way.
    #[must_use]
    pub fn recorded(name: &str, samples: Samples) -> Macro {
        Macro { samples: Some(samples), ..Macro::sound(name, "") }
    }

    /// The same macro, marked built in.
    #[must_use]
    pub fn built_in(mut self) -> Macro {
        self.builtin = true;
        self
    }

    /// A letter or digit of the shipped font: a built-in move macro.
    #[must_use]
    pub fn is_letter(&self) -> bool {
        self.builtin && self.kind == Kind::Moves && crate::letters::is_glyph(&self.name)
    }

    /// The compiled moves as robot moves.
    #[must_use]
    pub fn move_cmds(&self) -> Vec<MoveCmd> {
        self.moves.iter().map(|[v, w, ms]| MoveCmd { velocity: *v, omega: *w, duration_ms: whole_ms(*ms) }).collect()
    }

    /// The most this macro may drive, and so queue when played on its own: 60 s, or 120 s for one
    /// built from other macros (a word).
    #[must_use]
    pub fn cap_ms(&self) -> u32 {
        if self.refs().is_empty() { MAX_MOVES_MS } else { MAX_NESTED_MS }
    }

    /// The driving its moves hold, in milliseconds.
    #[must_use]
    pub fn moves_ms(&self) -> u32 {
        self.moves.iter().map(|m| whole_ms(m[2])).fold(0, u32::saturating_add)
    }

    /// The macros its text plays (`@name` and `@name*scale`), in order, each once.
    #[must_use]
    pub fn refs(&self) -> Vec<String> {
        if self.kind != Kind::Moves {
            return Vec::new();
        }
        let mut out: Vec<String> = Vec::new();
        for tok in self.text.split_whitespace() {
            if let Some(rest) = tok.strip_prefix('@') {
                let name = rest.split_once('*').map_or(rest, |(n, _)| n);
                if !name.is_empty() && !out.iter().any(|o| same(o, name)) {
                    out.push(name.to_owned());
                }
            }
        }
        out
    }
}

/// Which macros the row shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Filter {
    /// Everything but the letters (a pinned letter shows too).
    #[default]
    All,
    /// Move macros, not the letters.
    Moves,
    /// Sound macros.
    Sounds,
    /// The built-in letters and digits.
    Letters,
}

impl Filter {
    /// Every filter, in row order.
    pub const ALL: [Filter; 4] = [Filter::All, Filter::Moves, Filter::Sounds, Filter::Letters];

    /// The filter button's label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Filter::All => "All",
            Filter::Moves => "Moves",
            Filter::Sounds => "Sounds",
            Filter::Letters => "Letters",
        }
    }
}

/// One page of the macro row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    /// The names on this page, at most [`PAGE_SIZE`].
    pub items: Vec<String>,
    /// This page, counting from 0 (shown counting from 1).
    pub page: usize,
    /// How many pages there are (at least 1).
    pub pages: usize,
    /// How many macros the filter shows.
    pub total: usize,
}

impl Page {
    /// `page 1 of 3 · 21 macros`.
    #[must_use]
    pub fn label(&self) -> String {
        let what = if self.total == 1 { "macro" } else { "macros" };
        format!("page {} of {} · {} {what}", self.page + 1, self.pages, self.total)
    }
}

/// Why the book refused a change.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MacroError {
    #[error("\"{0}\" is not a name: use letters, digits and -, up to 16")]
    BadName(String),
    #[error("{0} is built in: save a copy under a new name")]
    BuiltIn(String),
    #[error("{0} is shared (--macros): save a copy under a new name")]
    ReadOnly(String),
    #[error("replace {0}? Save again to replace it")]
    Exists(String),
    #[error("{0} is also in --macros, which wins")]
    InShared(String),
    #[error("{0} is in the file twice; the first is kept")]
    Twice(String),
    #[error("no macro named {0}")]
    NotFound(String),
    #[error("{MAX_MACROS} macros already: delete one first")]
    Full,
    #[error("at most {MAX_PINS} pins: unpin one first")]
    TooManyPins,
    #[error("{name} drives {} s: at most {cap} s", f64::from(*ms) / 1000.0)]
    TooLong { name: String, ms: u32, cap: u32 },
    #[error("{0}")]
    BadSound(String),
    #[error("{0} plays itself: {1}")]
    Cycle(String, String),
    #[error("{0} nests more than {MAX_DEPTH} deep: {1}")]
    TooDeep(String, String),
    #[error("cannot write the macros: {0}")]
    Io(String),
}

/// `macros.json`.
#[derive(Serialize, Deserialize)]
struct File {
    version: u64,
    #[serde(default)]
    pinned: Vec<String>,
    #[serde(default)]
    macros: Vec<Macro>,
}

/// The macros a run knows.
#[derive(Clone, Debug)]
pub struct Book {
    builtins: Vec<Macro>,
    /// Read from `--macros`: playable, not changeable.
    shared: Vec<Macro>,
    /// The session's own.
    own: Vec<Macro>,
    pinned: Vec<String>,
    /// Where the session's macros are written; `None` writes nothing.
    path: Option<PathBuf>,
    /// Bumped by every change; a snapshot older than what is on disk is not written.
    generation: u64,
    disk: Arc<Disk>,
    limits: Limits,
    pan_tilts: bool,
}

/// The file's side of the book, shared by its clones and snapshots.
#[derive(Debug, Default)]
struct Disk {
    /// The generation last written; held while writing, so writes go one at a time.
    written: Mutex<u64>,
    /// The file holds what the book did not load: copy it aside before it is first overwritten.
    keep_bad: AtomicBool,
}

/// The session's file after a change, to be written once the book's lock is let go.
#[derive(Debug)]
#[must_use = "a snapshot does nothing until it is written"]
pub struct Snapshot {
    path: PathBuf,
    text: Result<String, String>,
    generation: u64,
    disk: Arc<Disk>,
}

impl Snapshot {
    /// Writes the file (atomically: a temp file renamed over it), after keeping a copy of a file
    /// that held what the book did not load. A snapshot older than what is on disk is skipped.
    ///
    /// # Errors
    /// The file or its copy could not be written.
    pub fn write(self) -> Result<(), MacroError> {
        let io = |e: std::io::Error| MacroError::Io(e.to_string());
        let mut written = self.disk.written.lock().unwrap_or_else(PoisonError::into_inner);
        if self.generation <= *written {
            return Ok(());
        }
        let text = self.text.map_err(MacroError::Io)?;
        if self.disk.keep_bad.load(Ordering::SeqCst) && self.path.exists() {
            std::fs::copy(&self.path, free_backup(&self.path)?).map_err(io)?;
        }
        let mut tmp = self.path.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        std::fs::write(&tmp, text + "\n").map_err(io)?;
        std::fs::rename(&tmp, &self.path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            io(e)
        })?;
        self.disk.keep_bad.store(false, Ordering::SeqCst);
        *written = self.generation;
        Ok(())
    }
}

/// `macros.json.bad`, or the first of `.bad.1`, `.bad.2`... not there yet: an earlier copy is
/// never overwritten.
fn free_backup(path: &Path) -> Result<PathBuf, MacroError> {
    (0..1000)
        .map(|i| {
            let mut bad = path.as_os_str().to_owned();
            bad.push(if i == 0 { ".bad".to_owned() } else { format!(".bad.{i}") });
            PathBuf::from(bad)
        })
        .find(|p| !p.exists())
        .ok_or_else(|| MacroError::Io(format!("{}.bad to .bad.999 are all there: move some away", path.display())))
}

/// The name of the copy [`free_backup`] would make of `path` now (`macros.json.bad`, `.bad.1`...).
fn backup_name(path: &Path) -> String {
    free_backup(path).ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_else(|| "macros.json.bad".into())
}

impl Book {
    /// A book of built-ins only, written nowhere. The [`DEFAULT_PINS`] among the built-ins start
    /// pinned.
    #[must_use]
    pub fn new(builtins: Vec<Macro>) -> Book {
        let builtins: Vec<Macro> = builtins.into_iter().map(Macro::built_in).collect();
        let pinned = DEFAULT_PINS.iter().filter_map(|p| builtins.iter().find(|m| same(&m.name, p)).map(|m| m.name.clone())).collect();
        Book {
            builtins,
            shared: Vec::new(),
            own: Vec::new(),
            pinned,
            path: None,
            generation: 0,
            disk: Arc::default(),
            limits: Limits::from(&Bounds::default()),
            pan_tilts: false,
        }
    }

    /// A book of `builtins`, the session's macros from `rw` (written back there) and shared ones
    /// from `ro`. Never fails: a file that cannot be read is listed in the problems and the book
    /// goes on without it. A missing `rw` is a new session (no problem); a missing `ro` is one.
    #[must_use]
    pub fn load(builtins: Vec<Macro>, rw: Option<&Path>, ro: Option<&Path>) -> (Book, Vec<String>) {
        let mut book = Book::new(builtins);
        let mut problems = Vec::new();
        if let Some(ro) = ro {
            match read_file(ro) {
                Ok(file) => {
                    for m in file.macros {
                        match book.admit(&m) {
                            Ok(()) => {
                                book.give_way(&m.name);
                                book.shared.push(Macro { builtin: false, ..m });
                            }
                            Err(e) => problems.push(format!("{}: skipped: {e}", ro.display())),
                        }
                    }
                }
                Err(e) => problems.push(format!("{} {e}; going on without its macros", ro.display())),
            }
        }
        if let Some(rw) = rw {
            book.path = Some(rw.to_path_buf());
            if rw.exists() {
                match read_file(rw) {
                    Ok(file) => {
                        let mut skipped = false;
                        for m in file.macros {
                            let why = match book.admit(&m) {
                                Ok(()) if book.own.len() < MAX_MACROS => {
                                    book.give_way(&m.name);
                                    book.own.push(Macro { builtin: false, ..m });
                                    continue;
                                }
                                Ok(()) => format!("skipped {}: {}", m.name, MacroError::Full),
                                Err(e) => format!("skipped: {e}"),
                            };
                            skipped = true;
                            problems.push(format!("{}: {why}", rw.display()));
                        }
                        if skipped {
                            problems.push(format!("{}: a copy is kept as {} at the next save", rw.display(), backup_name(rw)));
                            book.disk.keep_bad.store(true, Ordering::SeqCst);
                        }
                        let mut pinned: Vec<String> = Vec::new();
                        for p in file.pinned {
                            if let Some(m) = book.get(&p)
                                && pinned.len() < MAX_PINS
                                && !pinned.iter().any(|q| same(q, &p))
                            {
                                pinned.push(m.name.clone());
                            }
                        }
                        book.pinned = pinned;
                    }
                    Err(e) => {
                        problems.push(format!(
                            "{} {e}; starting with the built-in macros, the file is kept until the next save and then copied to {}",
                            rw.display(),
                            backup_name(rw)
                        ));
                        book.disk.keep_bad.store(true, Ordering::SeqCst);
                    }
                }
            }
        }
        (book, problems)
    }

    /// Drops the built-in gesture of this name, if there is one: a macro from a file takes its place.
    fn give_way(&mut self, name: &str) {
        self.builtins.retain(|b| !(same(&b.name, name) && gives_way(&b.name)));
    }

    /// Whether `m` may join the book as read from a file: a good name, no built-in (but for a
    /// gesture, which gives way) or earlier macro of that name.
    fn admit(&self, m: &Macro) -> Result<(), MacroError> {
        if !is_name(&m.name) {
            return Err(MacroError::BadName(m.name.clone()));
        }
        if self.builtins.iter().any(|b| same(&b.name, &m.name) && !gives_way(&b.name)) {
            return Err(MacroError::BuiltIn(m.name.clone()));
        }
        if self.shared.iter().any(|b| same(&b.name, &m.name)) {
            return Err(MacroError::InShared(m.name.clone()));
        }
        if self.own.iter().any(|b| same(&b.name, &m.name)) {
            return Err(MacroError::Twice(m.name.clone()));
        }
        Ok(())
    }

    /// The robot's limits, for compiling and scaling moves (the simulator's until set).
    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
    }

    /// The macros are for a pan-tilt camera: what counts is how long it turns.
    pub fn set_pan_tilts(&mut self, pan_tilts: bool) {
        self.pan_tilts = pan_tilts;
    }

    #[must_use]
    pub fn pan_tilts(&self) -> bool {
        self.pan_tilts
    }

    #[must_use]
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// The macro named `name` (any case).
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Macro> {
        self.own.iter().chain(&self.shared).chain(&self.builtins).find(|m| same(&m.name, name))
    }

    /// Whether `name` is the session's own macro (so it can be deleted or replaced).
    #[must_use]
    pub fn is_own(&self, name: &str) -> bool {
        self.own.iter().any(|m| same(&m.name, name))
    }

    /// Whether `name` is pinned.
    #[must_use]
    pub fn is_pinned(&self, name: &str) -> bool {
        self.pinned.iter().any(|p| same(p, name))
    }

    /// The pinned names, in pin order.
    #[must_use]
    pub fn pinned(&self) -> &[String] {
        &self.pinned
    }

    /// Every name, in row order: pinned first, then the saved ones and then the built-in ones, each A to Z.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.ordered(|_| true)
    }

    /// Every name `filter` shows, in row order.
    #[must_use]
    pub fn filtered(&self, filter: Filter) -> Vec<String> {
        let pinned = |m: &Macro| self.is_pinned(&m.name);
        self.ordered(|m| match filter {
            Filter::All => !m.is_letter() || pinned(m),
            Filter::Moves => m.kind == Kind::Moves && !m.is_letter(),
            Filter::Sounds => m.kind == Kind::Sound,
            Filter::Letters => m.is_letter(),
        })
    }

    /// The page `page` (from 0, clamped to the last) of what `filter` shows.
    #[must_use]
    pub fn page(&self, filter: Filter, page: usize) -> Page {
        let names = self.filtered(filter);
        let total = names.len();
        let pages = total.div_ceil(PAGE_SIZE).max(1);
        let page = page.min(pages - 1);
        Page { items: names.into_iter().skip(page * PAGE_SIZE).take(PAGE_SIZE).collect(), page, pages, total }
    }

    fn ordered(&self, keep: impl Fn(&Macro) -> bool) -> Vec<String> {
        let all: Vec<&Macro> = self.own.iter().chain(&self.shared).chain(&self.builtins).filter(|m| keep(m)).collect();
        let mut out: Vec<String> =
            self.pinned.iter().filter_map(|p| all.iter().find(|m| same(&m.name, p))).map(|m| m.name.clone()).collect();
        // The built-in ones last: a macro just saved is not hidden behind them.
        let mut rest: Vec<&Macro> = all.into_iter().filter(|m| !self.is_pinned(&m.name)).collect();
        rest.sort_by_cached_key(|m| (m.builtin, m.name.to_lowercase(), m.name.clone()));
        out.extend(rest.into_iter().map(|m| m.name.clone()));
        out
    }

    /// Saves `m` as the session's own macro and writes the file. A macro of that name is replaced
    /// only with `replace` (the writer's second Save click).
    ///
    /// # Errors
    /// As [`Book::save_staged`], or the file could not be written (nothing changes then).
    pub fn save(&mut self, m: Macro, replace: bool) -> Result<(), MacroError> {
        self.write_through(|next| next.save_staged(m, replace).map(|s| ((), s)))
    }

    /// Changes a copy of the book with `change`, writes it, then becomes it.
    fn write_through<T>(&mut self, change: impl FnOnce(&mut Book) -> Result<(T, Option<Snapshot>), MacroError>) -> Result<T, MacroError> {
        let mut next = self.clone();
        let (out, snapshot) = change(&mut next)?;
        if let Some(s) = snapshot {
            s.write()?;
        }
        *self = next;
        Ok(out)
    }

    /// Saves `m` in memory; the file is the returned snapshot's to write.
    ///
    /// # Errors
    /// A bad name, a built-in or shared name, an existing name without `replace`, a full book, too
    /// much driving (60 s, 120 s for one playing other macros), a bad sound or one longer than
    /// 10 s, a cycle or nesting deeper than 4 (nothing changes then).
    pub fn save_staged(&mut self, m: Macro, replace: bool) -> Result<Option<Snapshot>, MacroError> {
        let name = m.name.clone();
        if !is_name(&name) {
            return Err(MacroError::BadName(name));
        }
        if self.builtins.iter().any(|b| same(&b.name, &name)) {
            return Err(MacroError::BuiltIn(name));
        }
        if self.shared.iter().any(|b| same(&b.name, &name)) {
            return Err(MacroError::ReadOnly(name));
        }
        let existing = self.own.iter().position(|o| same(&o.name, &name));
        match existing {
            Some(_) if !replace => return Err(MacroError::Exists(name)),
            None if self.own.len() >= MAX_MACROS => return Err(MacroError::Full),
            _ => {}
        }
        match m.kind {
            Kind::Moves => {
                let cap = if m.refs().is_empty() { MAX_MOVES_MS } else { MAX_NESTED_MS };
                let ms = m.moves_ms();
                if ms > cap {
                    return Err(MacroError::TooLong { name, ms, cap: cap / 1000 });
                }
            }
            Kind::Sound => {
                let samples = sound_samples(&m.text).map_err(MacroError::BadSound)?;
                let ms = u32::try_from(samples.len() as u64 * 1000 / u64::from(crate::sounds::SAMPLE_RATE)).unwrap_or(u32::MAX);
                if ms > MAX_SOUND_MS {
                    return Err(MacroError::BadSound(format!("{name} lasts {:.1} s: at most 10 s", f64::from(ms) / 1000.0)));
                }
            }
        }
        self.check_nesting(&m)?;
        let m = Macro { builtin: false, ..m };
        match existing {
            Some(i) => self.own[i] = m,
            None => self.own.push(m),
        }
        Ok(self.snapshot())
    }

    /// Refuses a macro that would play itself, or nest more than [`MAX_DEPTH`] deep, once saved.
    fn check_nesting(&self, m: &Macro) -> Result<(), MacroError> {
        fn walk(book: &Book, m: &Macro, top: &Macro, path: &mut Vec<String>) -> Result<usize, MacroError> {
            let mut deepest = 0;
            for r in m.refs() {
                if path.iter().any(|p| same(p, &r)) {
                    path.push(r);
                    return Err(MacroError::Cycle(top.name.clone(), path.join(" > ")));
                }
                let child = if same(&r, &top.name) { Some(top) } else { book.get(&r) };
                let Some(child) = child else { continue }; // made later: a leaf for now
                path.push(child.name.clone());
                deepest = deepest.max(walk(book, child, top, path)?);
                path.pop();
            }
            Ok(deepest + 1)
        }
        let mut path = vec![m.name.clone()];
        let depth = walk(self, m, m, &mut path)?;
        if depth > MAX_DEPTH {
            return Err(MacroError::TooDeep(m.name.clone(), format!("{depth} levels")));
        }
        Ok(())
    }

    /// Deletes the session's macro `name` and writes the file; the macros that play it (they
    /// refuse with "name is missing" until it is made again) are returned A to Z.
    ///
    /// # Errors
    /// No such macro, a built-in or shared one, or the file could not be written.
    pub fn delete(&mut self, name: &str) -> Result<Vec<String>, MacroError> {
        self.write_through(|next| next.delete_staged(name))
    }

    /// Deletes in memory (see [`Book::delete`]); the file is the returned snapshot's to write.
    ///
    /// # Errors
    /// No such macro, or a built-in or shared one.
    pub fn delete_staged(&mut self, name: &str) -> Result<(Vec<String>, Option<Snapshot>), MacroError> {
        if let Some(b) = self.builtins.iter().find(|b| same(&b.name, name)) {
            return Err(MacroError::BuiltIn(b.name.clone()));
        }
        if let Some(s) = self.shared.iter().find(|b| same(&b.name, name)) {
            return Err(MacroError::ReadOnly(s.name.clone()));
        }
        let Some(i) = self.own.iter().position(|m| same(&m.name, name)) else {
            return Err(MacroError::NotFound(name.to_owned()));
        };
        self.own.remove(i);
        self.pinned.retain(|p| !same(p, name));
        let mut users: Vec<String> =
            self.own.iter().chain(&self.shared).filter(|m| m.refs().iter().any(|r| same(r, name))).map(|m| m.name.clone()).collect();
        users.sort_by_key(|a| a.to_lowercase());
        Ok((users, self.snapshot()))
    }

    /// Pins (`on`) or unpins `name` and writes the file. Pinning a pinned macro changes nothing
    /// (it keeps its place).
    ///
    /// # Errors
    /// No such macro, a ninth pin, or the file could not be written.
    pub fn pin(&mut self, name: &str, on: bool) -> Result<(), MacroError> {
        self.write_through(|next| next.pin_staged(name, on).map(|s| ((), s)))
    }

    /// Pins or unpins in memory (see [`Book::pin`]); the file is the returned snapshot's to write.
    ///
    /// # Errors
    /// No such macro, or a ninth pin.
    pub fn pin_staged(&mut self, name: &str, on: bool) -> Result<Option<Snapshot>, MacroError> {
        let Some(m) = self.get(name) else {
            return Err(MacroError::NotFound(name.to_owned()));
        };
        let canonical = m.name.clone();
        if on == self.is_pinned(name) {
            return Ok(None);
        }
        if on && self.pinned.len() >= MAX_PINS {
            return Err(MacroError::TooManyPins);
        }
        if on {
            self.pinned.push(canonical);
        } else {
            self.pinned.retain(|p| !same(p, name));
        }
        Ok(self.snapshot())
    }

    /// The file as the book now is (when it has a path), for writing after the lock is let go.
    fn snapshot(&mut self) -> Option<Snapshot> {
        self.generation += 1;
        let path = self.path.clone()?;
        let file = File { version: FORMAT, pinned: self.pinned.clone(), macros: self.own.clone() };
        let text = serde_json::to_string_pretty(&file).map_err(|e| e.to_string());
        Some(Snapshot { path, text, generation: self.generation, disk: Arc::clone(&self.disk) })
    }

    /// A move line of any length as flat items (moves, waits and sounds), its macros looked up in
    /// this book and played at their scale, nested at most [`MAX_DEPTH`] deep and coming to at most
    /// [`MAX_EXPANDED`] items.
    ///
    /// # Errors
    /// The first bad token, a macro inside it that is missing or nests too deep, or too many items.
    pub fn expand(&self, text: &str) -> Result<Vec<Item>, LineError> {
        let (mut out, mut budget) = (Vec::new(), MAX_EXPANDED);
        for (index, tok) in text.split_whitespace().enumerate() {
            let refuse = |reason: String| LineError { index, token: tok.to_owned(), reason };
            let items = compile_token(tok, &self.limits).map_err(refuse)?;
            self.flatten(items, 0, &mut budget, &mut out).map_err(refuse)?;
        }
        Ok(out)
    }

    /// Each item looked at takes one from `budget`: none left is too long.
    fn flatten(&self, items: Vec<Item>, depth: usize, budget: &mut usize, out: &mut Vec<Item>) -> Result<(), String> {
        for item in items {
            *budget = budget.checked_sub(1).ok_or_else(too_long_expanded)?;
            match item {
                Item::Macro { name, scale } => {
                    if depth >= MAX_DEPTH {
                        return Err(format!("macros nest more than {MAX_DEPTH} deep at @{name}"));
                    }
                    let inner = self.moves(&name, scale)?;
                    self.flatten(inner, depth + 1, budget, out)?;
                }
                other => out.push(other),
            }
        }
        Ok(())
    }

    /// A move macro made from `text`: compiled (nested macros expanded) within the limits.
    ///
    /// # Errors
    /// The first bad token, a missing macro, or nesting too deep.
    pub fn draft_moves(&self, name: &str, text: &str) -> Result<Macro, LineError> {
        let moves: Vec<MoveCmd> =
            self.expand(text)?.into_iter().filter_map(|i| if let Item::Move(m) = i { Some(m) } else { None }).collect();
        Ok(Macro::moves(name, text.trim(), &moves))
    }
}

impl Resolver for Book {
    /// A move macro's items at `scale` (distances scaled, angles not, times fitted again); a sound
    /// macro plays its sound.
    fn moves(&self, name: &str, scale: f64) -> Result<Vec<Item>, String> {
        let m = self.get(name).ok_or_else(|| format!("{name} is missing"))?;
        if m.kind == Kind::Sound {
            return Ok(vec![Item::Sound(m.name.clone())]);
        }
        // A built-in (a letter) plays the moves it was compiled to for this robot; the rest are
        // compiled from their text, so the macros they play are looked up when played.
        let items: Vec<Item> = if m.is_letter() || m.text.trim().is_empty() {
            m.move_cmds().into_iter().map(Item::Move).collect()
        } else {
            let mut items = Vec::new();
            for tok in m.text.split_whitespace() {
                items.extend(compile_token(tok, &self.limits).map_err(|e| format!("{}: {tok}: {e}", m.name))?);
            }
            items
        };
        if (scale - 1.0).abs() < 1e-12 {
            return Ok(items);
        }
        Ok(items
            .into_iter()
            .flat_map(|item| match item {
                Item::Move(mv) => {
                    let secs = f64::from(mv.duration_ms) / 1000.0;
                    fit(mv.velocity * secs * scale, mv.omega * secs, &self.limits).into_iter().map(Item::Move).collect()
                }
                Item::Macro { name, scale: s } => vec![Item::Macro { name, scale: s * scale }],
                other => vec![other],
            })
            .collect())
    }

    fn sound(&self, name: &str) -> Result<Vec<i16>, String> {
        let m = self.get(name).ok_or_else(|| format!("{name} is missing"))?;
        if m.kind != Kind::Sound {
            return Err(format!("{} is a move macro: play it with @{}", m.name, m.name));
        }
        if let Some(samples) = &m.samples {
            return samples.get().map(<[i16]>::to_vec);
        }
        sound_samples(&m.text).map_err(|e| format!("{}: {e}", m.name))
    }
}

impl Resolver for Mutex<Book> {
    fn moves(&self, name: &str, scale: f64) -> Result<Vec<Item>, String> {
        self.lock().unwrap_or_else(PoisonError::into_inner).moves(name, scale)
    }

    fn sound(&self, name: &str) -> Result<Vec<i16>, String> {
        self.lock().unwrap_or_else(PoisonError::into_inner).sound(name)
    }
}

/// The samples of a sound macro's note line (up to 64 notes and 10 s).
fn sound_samples(text: &str) -> Result<Vec<i16>, String> {
    droid_sound::tune::saved_sound(text)
}

/// Reads `macros.json`, or says what is wrong with it (worded to follow the path).
fn read_file(path: &Path) -> Result<File, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { "is missing".to_owned() } else { format!("cannot be read: {e}") })?;
    if text.trim().is_empty() {
        return Err("is empty".into());
    }
    let value: Value = serde_json::from_str(&text).map_err(|e| format!("is not valid JSON (cut short?): {e}"))?;
    match value.get("version").and_then(Value::as_u64) {
        Some(FORMAT) => {}
        Some(v) if v > FORMAT => return Err(format!("is format {v}, newer than this app reads ({FORMAT})")),
        Some(v) => return Err(format!("is format {v}, which this app does not read")),
        None => return Err("has no format version".into()),
    }
    serde_json::from_value(value).map_err(|e| format!("does not hold macros: {e}"))
}

/// Letters, digits and `-`, 1 to [`MAX_NAME`] characters.
#[must_use]
pub fn is_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_NAME && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Names compare without case.
fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// A non-negative number of milliseconds as a `u32`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn whole_ms(ms: f64) -> u32 {
    if ms.is_finite() { ms.round().clamp(0.0, f64::from(u32::MAX)) as u32 } else { 0 }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn limits() -> Limits {
        Limits::from(&Bounds::default())
    }

    fn book() -> Book {
        Book::new(vec![
            Macro::sound("happy", "C5 E5 G5 /fast"),
            Macro::sound("sad", "G5 E5 C5 /slow"),
            Macro::sound("alarm", "C6 G5 C6 G5 /fast"),
            Macro::moves("A", "F0.6", &fit(0.6, 0.0, &limits())),
            Macro::moves("B", "F0.3", &fit(0.3, 0.0, &limits())),
        ])
    }

    fn moves(b: &Book, name: &str, text: &str) -> Macro {
        b.draft_moves(name, text).unwrap()
    }

    #[test]
    fn save_play_delete_round_trip() {
        let mut b = book();
        let square = moves(&b, "square", "F0.6 L90 F0.6 L90 F0.6 L90 F0.6 L90");
        assert_eq!(square.moves.len(), 8);
        b.save(square.clone(), false).unwrap();
        assert_eq!(b.get("square"), Some(&square));
        assert_eq!(b.get("SQUARE").map(|m| m.name.as_str()), Some("square"), "names compare without case");
        let played = b.moves("square", 1.0).unwrap();
        let sent: Vec<MoveCmd> = played.iter().filter_map(|i| if let Item::Move(m) = i { Some(*m) } else { None }).collect();
        assert_eq!(sent, square.move_cmds(), "it plays what it compiled to");
        assert_eq!(b.delete("square").unwrap(), Vec::<String>::new());
        assert_eq!(b.get("square"), None);
        assert_eq!(b.moves("square", 1.0), Err("square is missing".into()));
    }

    #[test]
    fn reading_back_gives_the_same_moves() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("macros.json");
        let (mut b, problems) = Book::load(Vec::new(), Some(&path), None);
        assert!(problems.is_empty(), "{problems:?}");
        let zigzag = moves(&b, "zigzag", "L45 F0.4 R90 F0.4 L90 F0.4 R90 F0.4 L45 AL0.5 M0.2,0,0.5 W1");
        b.save(zigzag.clone(), false).unwrap();
        b.save(Macro::sound("twinkle", "C5 C5 G5 G5 A5 A5 G5 /normal"), false).unwrap();
        b.pin("zigzag", true).unwrap();
        let (again, problems) = Book::load(Vec::new(), Some(&path), None);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(again.get("zigzag"), Some(&zigzag));
        assert_eq!(again.get("twinkle").map(|m| m.kind), Some(Kind::Sound));
        assert_eq!(again.pinned(), ["zigzag"]);
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["version"], 1);
        assert_eq!(v["pinned"], serde_json::json!(["zigzag"]));
        assert_eq!(v["macros"][0]["kind"], "moves");
        assert_eq!(
            v["macros"][0]["moves"][0],
            serde_json::json!([0.0, 1.308_996_938_995_747_2, 600.0]),
            "L45 on the simulator: 1.31 rad/s for 0.6 s"
        );
        assert!(v["macros"][0].get("builtin").is_none(), "built-in is never written");
        assert!(!dir.path().join("macros.json.tmp").exists(), "the temp file is renamed");
    }

    #[test]
    fn replace_needs_the_flag() {
        let mut b = book();
        b.save(moves(&b, "wig", "F0.1"), false).unwrap();
        let again = moves(&b, "WIG", "F0.2");
        assert_eq!(b.save(again.clone(), false), Err(MacroError::Exists("WIG".into())));
        assert_eq!(b.get("wig").map(|m| m.text.as_str()), Some("F0.1"));
        assert_eq!(MacroError::Exists("WIG".into()).to_string(), "replace WIG? Save again to replace it");
        b.save(again, true).unwrap();
        assert_eq!(b.get("wig").map(|m| m.text.as_str()), Some("F0.2"));
        assert_eq!(b.names().iter().filter(|n| n.eq_ignore_ascii_case("wig")).count(), 1);
    }

    #[test]
    fn names_are_checked() {
        let mut b = book();
        for bad in ["", "has space", "under_score", "dot.", "seventeen-chars-x", "ü", "@x"] {
            assert_eq!(b.save(Macro::moves(bad, "F0.1", &[]), false), Err(MacroError::BadName(bad.into())), "{bad:?}");
        }
        for good in ["q", "Z9", "s-curve", "sixteen-chars-xx"] {
            b.save(moves(&b, good, "F0.1"), false).unwrap_or_else(|e| panic!("{good}: {e}"));
        }
    }

    #[test]
    fn order_is_pins_then_a_to_z_and_stable() {
        let mut b = book();
        for n in ["zeta", "Alpha", "beta", "gamma"] {
            b.save(moves(&b, n, "F0.1"), false).unwrap();
        }
        assert_eq!(b.page(Filter::All, 0).items, ["happy", "sad", "alarm", "Alpha", "beta", "gamma", "zeta"]);
        b.pin("zeta", true).unwrap();
        b.pin("beta", true).unwrap();
        let first = b.page(Filter::All, 0).items;
        assert_eq!(first, ["happy", "sad", "alarm", "zeta", "beta", "Alpha", "gamma"]);
        let _ = b.moves("gamma", 1.0);
        let _ = b.moves("Alpha", 1.0);
        assert_eq!(b.page(Filter::All, 0).items, first, "playing does not reorder");
        b.pin("happy", false).unwrap();
        assert_eq!(b.page(Filter::All, 0).items, ["sad", "alarm", "zeta", "beta", "Alpha", "gamma", "happy"]);
    }

    #[test]
    fn letters_only_under_their_filter() {
        let mut b = book();
        b.save(moves(&b, "wiggle", "F0.1 B0.1"), false).unwrap();
        assert_eq!(b.page(Filter::All, 0).items, ["happy", "sad", "alarm", "wiggle"]);
        assert_eq!(b.page(Filter::Moves, 0).items, ["wiggle"]);
        assert_eq!(b.page(Filter::Sounds, 0).items, ["happy", "sad", "alarm"]);
        assert_eq!(b.page(Filter::Letters, 0).items, ["A", "B"]);
        b.pin("B", true).unwrap();
        assert_eq!(b.page(Filter::All, 0).items, ["happy", "sad", "alarm", "B", "wiggle"], "a pinned letter shows under All");
        assert_eq!(b.page(Filter::Letters, 0).items, ["B", "A"]);
    }

    #[test]
    fn pages_of_eight_and_a_filter_resets_to_page_one() {
        let mut b = book();
        for i in 0..18 {
            b.save(moves(&b, &format!("m{i:02}"), "F0.1"), false).unwrap();
        }
        let p = b.page(Filter::All, 0);
        assert_eq!((p.items.len(), p.page, p.pages, p.total), (8, 0, 3, 21));
        assert_eq!(p.label(), "page 1 of 3 · 21 macros");
        let last = b.page(Filter::All, 2);
        assert_eq!((last.items.len(), last.page), (5, 2));
        assert_eq!(last.items.last().map(String::as_str), Some("m17"));
        assert_eq!(b.page(Filter::All, 99).page, 2, "past the end is the last page");
        let moves_only = b.page(Filter::Moves, 0);
        assert_eq!((moves_only.page, moves_only.pages, moves_only.total), (0, 3, 18));
        let none = Book::new(Vec::new()).page(Filter::Sounds, 4);
        assert_eq!((none.items.len(), none.page, none.pages, none.total), (0, 0, 1, 0));
        assert_eq!(none.label(), "page 1 of 1 · 0 macros");
    }

    #[test]
    fn nine_pins_refused() {
        let mut b = book();
        for i in 0..6 {
            b.save(moves(&b, &format!("p{i}"), "F0.1"), false).unwrap();
        }
        for i in 0..5 {
            b.pin(&format!("p{i}"), true).unwrap();
        }
        assert_eq!(b.pinned().len(), MAX_PINS);
        assert_eq!(b.pin("p5", true), Err(MacroError::TooManyPins));
        b.pin("p0", true).unwrap();
        assert_eq!(b.pin("nothing", true), Err(MacroError::NotFound("nothing".into())));
        assert_eq!(b.page(Filter::All, 0).items.len(), 8);
        assert!(b.page(Filter::All, 0).items.iter().all(|n| b.is_pinned(n)), "page 1 under All is the pinned set");
    }

    #[test]
    fn cycles_and_depth_over_four_refused_on_save() {
        let mut b = book();
        b.save(moves(&b, "d1", "F0.1"), false).unwrap();
        b.save(moves(&b, "d2", "@d1"), false).unwrap();
        b.save(moves(&b, "d3", "@d2*0.5"), false).unwrap();
        b.save(moves(&b, "d4", "@d3"), false).unwrap();
        let d5 = moves(&b, "d5", "F0.1");
        let d5 = Macro { text: "@d4".into(), ..d5 };
        assert!(matches!(b.save(d5, false), Err(MacroError::TooDeep(..))));
        // d1 playing d4 closes a loop.
        let looped = Macro::moves("d1", "@d4", &[]);
        let e = b.save(looped, true);
        assert!(matches!(&e, Err(MacroError::Cycle(name, path)) if name == "d1" && path == "d1 > d4 > d3 > d2 > d1"), "{e:?}");
        let selfish = Macro::moves("me", "F0.1 @me", &[]);
        assert!(matches!(b.save(selfish, false), Err(MacroError::Cycle(..))));
        assert_eq!(b.get("d1").map(|m| m.text.as_str()), Some("F0.1"), "nothing changed");
    }

    #[test]
    fn deleting_p_names_portos_and_portos_then_refuses_with_p_is_missing() {
        let mut b = Book::new(Vec::new());
        for (n, t) in [("P", "F0.6 R90 F0.1"), ("O", "F0.2"), ("R", "F0.3"), ("T", "F0.1"), ("S", "F0.1"), ("gap", "F0.2")] {
            b.save(moves(&b, n, t), false).unwrap();
        }
        let word = moves(&b, "PORTOS", "@P @O @R @T @gap @O @S");
        assert_eq!(word.moves.len(), 9, "P has 3 moves, the rest 1 each");
        b.save(word, false).unwrap();
        b.save(moves(&b, "half", "@PORTOS*0.5"), false).unwrap();
        b.save(moves(&b, "pp", "@p"), false).unwrap();
        assert_eq!(b.delete("p").unwrap(), ["PORTOS", "pp"]);
        let e = b.expand("@PORTOS");
        assert!(e.as_ref().is_err_and(|e| e.reason == "P is missing"), "{e:?}");
        assert_eq!(b.moves("PORTOS", 1.0).map(|i| i.len()), Ok(7), "the macro itself is still there");
    }

    #[test]
    fn builtins_cannot_be_deleted_or_changed() {
        let mut b = book();
        assert_eq!(b.delete("happy"), Err(MacroError::BuiltIn("happy".into())));
        assert_eq!(b.save(Macro::sound("Happy", "C5"), true), Err(MacroError::BuiltIn("Happy".into())));
        assert_eq!(b.save(Macro::moves("a", "F0.1", &[]), true), Err(MacroError::BuiltIn("a".into())));
        assert_eq!(b.delete("nothing"), Err(MacroError::NotFound("nothing".into())));
        assert!(b.get("happy").is_some_and(|m| m.builtin));
        // Shared macros from --macros are read-only too.
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("owner.json");
        std::fs::write(&shared, r#"{"version":1,"macros":[{"name":"peek","kind":"moves","text":"L90 R90"}]}"#).unwrap();
        let (mut b, problems) = Book::load(Vec::new(), None, Some(&shared));
        assert!(problems.is_empty(), "{problems:?}");
        assert!(b.get("peek").is_some());
        assert_eq!(b.delete("peek"), Err(MacroError::ReadOnly("peek".into())));
        assert_eq!(b.save(Macro::moves("peek", "F0.1", &[]), true), Err(MacroError::ReadOnly("peek".into())));
        assert_eq!(b.moves("peek", 1.0).map(|i| i.len()), Ok(2), "played from its text");
    }

    #[test]
    fn a_saved_macro_keeps_its_name_when_a_gesture_has_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("macros.json");
        std::fs::write(&path, r#"{"version":1,"pinned":["Nod"],"macros":[{"name":"Nod","kind":"moves","text":"R10 L10"}]}"#).unwrap();
        let (mut b, problems) = Book::load(crate::gestures::gestures(true), Some(&path), None);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(b.get("nod").map(|m| m.text.as_str()), Some("R10 L10"));
        assert_eq!(b.names().iter().filter(|n| same(n, "nod")).count(), 1);
        assert_eq!(b.pinned(), ["Nod"], "the pins stay as they were saved");
        b.save(moves(&b, "nod", "R20 L20"), true).unwrap();
        assert_eq!(b.save(moves(&b, "shake", "R20 L20"), true), Err(MacroError::BuiltIn("shake".into())), "the others stay built in");
        // The built-in nod is back once the droid's own is gone.
        b.delete("nod").unwrap();
        let (b, _) = Book::load(crate::gestures::gestures(true), Some(&path), None);
        assert_eq!(b.moves("nod", 1.0), Ok(vec![Item::Tilt(20.0), Item::Tilt(-20.0)]));
    }

    #[test]
    fn nothing_written_without_a_path() {
        let dir = tempfile::tempdir().unwrap();
        let cwd_before: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        let mut b = book();
        b.save(moves(&b, "x", "F0.1"), false).unwrap();
        b.pin("x", true).unwrap();
        b.delete("x").unwrap();
        assert!(cwd_before.is_empty());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        // A missing session file is a new session: no problem, and nothing written until a save.
        let path = dir.path().join("macros.json");
        let (mut b, problems) = Book::load(Vec::new(), Some(&path), None);
        assert!(problems.is_empty() && !path.exists(), "{problems:?}");
        b.save(moves(&b, "x", "F0.1"), false).unwrap();
        assert!(path.exists());
    }

    #[test]
    fn a_bad_file_starts_with_builtins_and_is_not_overwritten_until_save() {
        let cases: [(&str, Option<&str>, &str); 4] = [
            ("missing --macros", None, "is missing"),
            ("empty", Some(""), "is empty"),
            ("truncated", Some(r#"{"version":1,"pinned":["x"],"macros":[{"name":"x","kind":"mo"#), "not valid JSON"),
            ("newer", Some(r#"{"version":99,"macros":[]}"#), "format 99, newer"),
        ];
        for (what, content, says) in cases {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("macros.json");
            if let Some(c) = content {
                std::fs::write(&path, c).unwrap();
            }
            let (rw, ro) = if content.is_some() { (Some(path.as_path()), None) } else { (None, Some(path.as_path())) };
            let builtins = vec![Macro::sound("happy", "C5")];
            let (mut b, problems) = Book::load(builtins, rw, ro);
            assert_eq!(problems.len(), 1, "{what}: {problems:?}");
            assert!(problems[0].contains(says), "{what}: {problems:?}");
            assert_eq!(b.names(), ["happy"], "{what}: built-ins only");
            if let Some(c) = content {
                assert_eq!(std::fs::read_to_string(&path).unwrap(), c, "{what}: not touched on start");
                b.pin("happy", false).unwrap();
                let kept = std::fs::read_to_string(dir.path().join("macros.json.bad")).unwrap();
                assert_eq!(kept, c, "{what}: a copy is kept");
                let (again, problems) = Book::load(Vec::new(), Some(&path), None);
                assert!(problems.is_empty(), "{what}: the next save wrote a good file: {problems:?}");
                assert_eq!(again.pinned(), Vec::<String>::new());
            }
        }
    }

    /// A session file of `n` macros named m000.., plus `extra` entries.
    fn file_of(n: usize, extra: &str) -> String {
        let mut macros: Vec<String> = (0..n).map(|i| format!(r#"{{"name":"m{i:03}","kind":"moves","text":"F0.1"}}"#)).collect();
        if !extra.is_empty() {
            macros.push(extra.to_owned());
        }
        format!(r#"{{"version":1,"pinned":[],"macros":[{}]}}"#, macros.join(","))
    }

    #[test]
    fn a_name_also_in_shared_macros_is_skipped_and_kept_in_a_copy() {
        let dir = tempfile::tempdir().unwrap();
        let (path, shared) = (dir.path().join("macros.json"), dir.path().join("owner.json"));
        std::fs::write(&shared, r#"{"version":1,"macros":[{"name":"peek","kind":"moves","text":"L90 R90"}]}"#).unwrap();
        let original = file_of(2, r#"{"name":"PEEK","kind":"moves","text":"L45 R45"}"#);
        std::fs::write(&path, &original).unwrap();
        let (mut b, problems) = Book::load(Vec::new(), Some(&path), Some(&shared));
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].contains("skipped: PEEK is also in --macros, which wins"), "{problems:?}");
        assert!(problems.iter().all(|p| !p.contains("Save again")), "not the writer's words: {problems:?}");
        assert!(problems[1].contains("macros.json.bad"), "{problems:?}");
        assert_eq!(b.get("peek").map(|m| m.text.as_str()), Some("L90 R90"), "the shared one wins");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original, "not touched on start");
        b.save(moves(&b, "new", "F0.1"), false).unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join("macros.json.bad")).unwrap(), original, "nothing is lost");
        b.save(moves(&b, "newer", "F0.1"), false).unwrap();
        assert!(!dir.path().join("macros.json.bad.1").exists(), "one copy, before the first overwrite only");
        // Twice in one file: the first is kept, the second goes to the copy.
        let twice = file_of(1, r#"{"name":"M000","kind":"moves","text":"F0.2"}"#);
        std::fs::write(&path, &twice).unwrap();
        let (mut b, problems) = Book::load(Vec::new(), Some(&path), None);
        assert!(problems[0].contains("skipped: M000 is in the file twice; the first is kept"), "{problems:?}");
        assert!(problems[1].contains("kept as macros.json.bad.1 at the next save"), "the real file name: {problems:?}");
        b.pin("m000", true).unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join("macros.json.bad.1")).unwrap(), twice, "the earlier copy is kept too");
        assert_eq!(std::fs::read_to_string(dir.path().join("macros.json.bad")).unwrap(), original);
    }

    #[test]
    fn more_than_200_macros_are_kept_in_a_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("macros.json");
        let original = file_of(MAX_MACROS + 2, "");
        std::fs::write(&path, &original).unwrap();
        let (mut b, problems) = Book::load(Vec::new(), Some(&path), None);
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems[0].contains("skipped m200: 200 macros already"), "{problems:?}");
        assert_eq!(b.names().len(), MAX_MACROS);
        b.delete("m000").unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join("macros.json.bad")).unwrap(), original, "m200 and m201 are not lost");
    }

    #[test]
    fn a_change_is_written_by_its_snapshot_and_an_old_snapshot_never_overwrites_a_newer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("macros.json");
        let (mut b, _) = Book::load(Vec::new(), Some(&path), None);
        let first = b.save_staged(moves(&b, "one", "F0.1"), false).unwrap();
        assert!(b.get("one").is_some() && !path.exists(), "in memory, not yet on disk");
        let second = b.save_staged(moves(&b, "two", "F0.1"), false).unwrap();
        second.unwrap().write().unwrap();
        first.unwrap().write().unwrap();
        let (again, _) = Book::load(Vec::new(), Some(&path), None);
        assert!(again.get("one").is_some() && again.get("two").is_some(), "the newer file stays");
        let none = Book::new(Vec::new()).save_staged(Macro::sound("s", "C5"), false).unwrap();
        assert!(none.is_none(), "nothing to write without a path");
    }

    #[test]
    fn a_saved_sound_may_last_10_s() {
        let mut b = book();
        b.save(Macro::sound("long", &["C5"; 40].join(" ")), false).unwrap();
        assert_eq!(b.sound("long").map(|s| s.len()), Ok(crate::sounds::SAMPLE_RATE as usize * 10));
        let e = b.save(Macro::sound("longer", &["C5"; 41].join(" ")), false);
        assert!(matches!(&e, Err(MacroError::BadSound(m)) if m.contains("at most 10 s")), "{e:?}");
    }

    #[test]
    fn a_word_may_play_120_s_and_a_plain_macro_60_s() {
        let b = book();
        assert_eq!(moves(&b, "plain", "F0.1").cap_ms(), MAX_MOVES_MS);
        assert_eq!(moves(&b, "word", "@A @B").cap_ms(), MAX_NESTED_MS);
        assert_eq!(Macro::sound("s", "C5").cap_ms(), MAX_MOVES_MS);
    }

    #[test]
    fn scale_changes_distances_not_angles() {
        let mut b = book();
        b.save(moves(&b, "sq", "F0.6 L90"), false).unwrap();
        let half = b.moves("sq", 0.5).unwrap();
        let (mut d, mut a) = (0.0, 0.0);
        for i in &half {
            if let Item::Move(m) = i {
                let s = f64::from(m.duration_ms) / 1000.0;
                d += m.velocity * s;
                a += m.omega * s;
                assert!(m.velocity.abs() <= 0.3 + 1e-9 && m.duration_ms % 100 == 0);
            }
        }
        assert!((d - 0.3).abs() < 1e-9 && (a - std::f64::consts::FRAC_PI_2).abs() < 1e-9, "{d} {a}");
        // Nested macros carry the scale down.
        b.save(moves(&b, "two", "@sq*0.5"), false).unwrap();
        assert_eq!(b.moves("two", 0.5), Ok(vec![Item::Macro { name: "sq".into(), scale: 0.25 }]));
    }

    #[test]
    fn too_long_is_refused() {
        let mut b = book();
        let long = moves(&b, "long", "F9 F9 F2");
        assert!(matches!(b.save(long, false), Err(MacroError::TooLong { cap: 60, .. })));
        b.save(moves(&b, "half", "F9"), false).unwrap();
        let nested = moves(&b, "nested", "@half @half @half");
        assert!(nested.moves_ms() > MAX_MOVES_MS);
        b.save(nested, false).unwrap();
    }

    /// Twenty of `token`, as one macro's text.
    fn wide(token: &str) -> String {
        vec![token; 20].join(" ")
    }

    /// Four levels of twenty: `l1` plays 20^4 zero-length sounds.
    pub(crate) fn wide_nest(b: &mut Book) {
        b.save(Macro::moves("l4", &wide("♪happy"), &[]), false).unwrap();
        b.save(Macro::moves("l3", &wide("@l4"), &[]), false).unwrap();
        b.save(Macro::moves("l2", &wide("@l3"), &[]), false).unwrap();
        b.save(Macro::moves("l1", &wide("@l2"), &[]), false).unwrap();
    }

    #[test]
    fn a_wide_nest_of_zero_length_macros_is_refused_before_it_fans_out() {
        let mut b = book();
        wide_nest(&mut b);
        let started = std::time::Instant::now();
        let e = b.expand("@l1");
        assert!(e.as_ref().is_err_and(|e| e.reason.contains("too long") && e.reason.contains("4096")), "{:?}", e.map(|i| i.len()));
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "refused early: {:?}", started.elapsed());
        assert_eq!(b.expand("@l3").map(|i| i.len()), Ok(400), "twenty by twenty is fine");
        let draft = b.draft_moves("l0", "@l1");
        assert!(draft.is_err_and(|e| e.reason.contains("too long")), "the writer refuses it too");
    }
}
