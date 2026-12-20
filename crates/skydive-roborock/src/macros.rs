//! The macro book (spec 3.4): named moves and sounds the robot remembers.
//!
//! A macro keeps both what was written (`text`, a move line of any length or a note line) and what
//! it compiles to (`moves`, `[velocity, omega, duration_ms]` as Port OS receives them; empty for a
//! sound). Built-in macros (the letter font and the droid sounds) cannot be changed or deleted;
//! macros read from `--macros <file>` are shared and read-only; the rest are the session's own.
//!
//! The session's macros live in `<session dir>/macros.json`
//! (`{"version":1,"pinned":[names],"macros":[...]}`), written atomically on save, delete and pin,
//! and only when a path was given (5.12). A file that cannot be read starts the book with the
//! built-ins only, names the problem, and is left alone until the next write (which first keeps a
//! copy as `macros.json.bad`).
//!
//! Names are letters, digits and `-`, up to 16, and compared without case (`@p` plays `P`). The
//! order never changes by itself: pinned macros first, in pin order, then the rest A to Z.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use skydive_sim::Bounds;

use crate::controls::Resolver;
use crate::line::{Item, Limits, LineError, compile_token, fit};
use crate::robot::MoveCmd;

/// Macro buttons on one page of the macro row.
pub const PAGE_SIZE: usize = 8;
/// The most pinned macros.
pub const MAX_PINS: usize = 8;
/// The most macros a session keeps.
pub const MAX_MACROS: usize = 200;
/// The longest name.
pub const MAX_NAME: usize = 16;
/// The most driving one macro may hold, in milliseconds.
pub const MAX_MOVES_MS: u32 = 60_000;
/// The most driving a macro built from other macros may hold, in milliseconds.
pub const MAX_NESTED_MS: u32 = 120_000;
/// How deep macros may nest: a macro playing one playing one playing one.
pub const MAX_DEPTH: usize = 4;
/// The longest sound, in milliseconds.
pub const MAX_SOUND_MS: u32 = 10_000;
/// The pins a book starts with when no file says otherwise.
pub const DEFAULT_PINS: [&str; 3] = ["happy", "sad", "alarm"];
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
            builtin: false,
        }
    }

    /// A sound macro from its note line.
    #[must_use]
    pub fn sound(name: &str, text: &str) -> Macro {
        Macro { name: name.to_owned(), kind: Kind::Sound, text: text.to_owned(), moves: Vec::new(), builtin: false }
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
        self.builtin && self.kind == Kind::Moves
    }

    /// The compiled moves as robot moves.
    #[must_use]
    pub fn move_cmds(&self) -> Vec<MoveCmd> {
        self.moves.iter().map(|[v, w, ms]| MoveCmd { velocity: *v, omega: *w, duration_ms: whole_ms(*ms) }).collect()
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
    /// The file at `path` could not be read: keep a copy before it is first overwritten.
    keep_bad: bool,
    limits: Limits,
}

impl Book {
    /// A book of built-ins only, written nowhere. Happy, sad and alarm start pinned when they are
    /// among the built-ins.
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
            keep_bad: false,
            limits: Limits::from(&Bounds::default()),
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
                            Ok(()) => book.shared.push(Macro { builtin: false, ..m }),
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
                        for m in file.macros {
                            match book.admit(&m) {
                                Ok(()) if book.own.len() < MAX_MACROS => book.own.push(Macro { builtin: false, ..m }),
                                Ok(()) => problems.push(format!("{}: skipped {}: {}", rw.display(), m.name, MacroError::Full)),
                                Err(e) => problems.push(format!("{}: skipped: {e}", rw.display())),
                            }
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
                        problems
                            .push(format!("{} {e}; starting with the built-in macros, the file is kept until the next save", rw.display()));
                        book.keep_bad = true;
                    }
                }
            }
        }
        (book, problems)
    }

    /// Whether `m` may join the book as read from a file: a good name, no built-in or earlier
    /// macro of that name.
    fn admit(&self, m: &Macro) -> Result<(), MacroError> {
        if !is_name(&m.name) {
            return Err(MacroError::BadName(m.name.clone()));
        }
        if self.builtins.iter().any(|b| same(&b.name, &m.name)) {
            return Err(MacroError::BuiltIn(m.name.clone()));
        }
        if self.shared.iter().chain(&self.own).any(|b| same(&b.name, &m.name)) {
            return Err(MacroError::Exists(m.name.clone()));
        }
        Ok(())
    }

    /// The robot's limits, for compiling and scaling moves (the simulator's until set).
    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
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

    /// Every name, in row order: pinned first, then A to Z.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.ordered(|_| true)
    }

    /// The page `page` (from 0, clamped to the last) of what `filter` shows.
    #[must_use]
    pub fn page(&self, filter: Filter, page: usize) -> Page {
        let pinned = |m: &Macro| self.is_pinned(&m.name);
        let names = self.ordered(|m| match filter {
            Filter::All => !m.is_letter() || pinned(m),
            Filter::Moves => m.kind == Kind::Moves && !m.is_letter(),
            Filter::Sounds => m.kind == Kind::Sound,
            Filter::Letters => m.is_letter(),
        });
        let total = names.len();
        let pages = total.div_ceil(PAGE_SIZE).max(1);
        let page = page.min(pages - 1);
        Page { items: names.into_iter().skip(page * PAGE_SIZE).take(PAGE_SIZE).collect(), page, pages, total }
    }

    fn ordered(&self, keep: impl Fn(&Macro) -> bool) -> Vec<String> {
        let all: Vec<&Macro> = self.own.iter().chain(&self.shared).chain(&self.builtins).filter(|m| keep(m)).collect();
        let mut out: Vec<String> =
            self.pinned.iter().filter_map(|p| all.iter().find(|m| same(&m.name, p))).map(|m| m.name.clone()).collect();
        let mut rest: Vec<&str> = all.iter().filter(|m| !self.is_pinned(&m.name)).map(|m| m.name.as_str()).collect();
        rest.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b)));
        out.extend(rest.into_iter().map(str::to_owned));
        out
    }

    /// Saves `m` as the session's own macro. A macro of that name is replaced only with
    /// `replace` (the writer's second Save click).
    ///
    /// # Errors
    /// A bad name, a built-in or shared name, an existing name without `replace`, a full book, too
    /// much driving (60 s, 120 s for one playing other macros), a sound longer than 10 s, a cycle
    /// or nesting deeper than 4, or the file could not be written (nothing changes then).
    pub fn save(&mut self, m: Macro, replace: bool) -> Result<(), MacroError> {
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
        let mut next = self.clone();
        let m = Macro { builtin: false, ..m };
        match existing {
            Some(i) => next.own[i] = m,
            None => next.own.push(m),
        }
        self.commit(next)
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

    /// Deletes the session's macro `name`; the macros that play it (they refuse with "name is
    /// missing" until it is made again) are returned A to Z.
    ///
    /// # Errors
    /// No such macro, a built-in or shared one, or the file could not be written.
    pub fn delete(&mut self, name: &str) -> Result<Vec<String>, MacroError> {
        if let Some(b) = self.builtins.iter().find(|b| same(&b.name, name)) {
            return Err(MacroError::BuiltIn(b.name.clone()));
        }
        if let Some(s) = self.shared.iter().find(|b| same(&b.name, name)) {
            return Err(MacroError::ReadOnly(s.name.clone()));
        }
        let Some(i) = self.own.iter().position(|m| same(&m.name, name)) else {
            return Err(MacroError::NotFound(name.to_owned()));
        };
        let mut next = self.clone();
        next.own.remove(i);
        next.pinned.retain(|p| !same(p, name));
        let mut users: Vec<String> =
            next.own.iter().chain(&next.shared).filter(|m| m.refs().iter().any(|r| same(r, name))).map(|m| m.name.clone()).collect();
        users.sort_by_key(|a| a.to_lowercase());
        self.commit(next)?;
        Ok(users)
    }

    /// Pins (`on`) or unpins `name`. Pinning a pinned macro changes nothing (it keeps its place).
    ///
    /// # Errors
    /// No such macro, a ninth pin, or the file could not be written.
    pub fn pin(&mut self, name: &str, on: bool) -> Result<(), MacroError> {
        let Some(m) = self.get(name) else {
            return Err(MacroError::NotFound(name.to_owned()));
        };
        let canonical = m.name.clone();
        if on == self.is_pinned(name) {
            return Ok(());
        }
        if on && self.pinned.len() >= MAX_PINS {
            return Err(MacroError::TooManyPins);
        }
        let mut next = self.clone();
        if on {
            next.pinned.push(canonical);
        } else {
            next.pinned.retain(|p| !same(p, name));
        }
        self.commit(next)
    }

    /// Writes `next` (when the book has a path), then becomes it.
    fn commit(&mut self, mut next: Book) -> Result<(), MacroError> {
        if let Some(path) = &next.path {
            if next.keep_bad && path.exists() {
                let mut bad = path.clone().into_os_string();
                bad.push(".bad");
                std::fs::copy(path, PathBuf::from(bad)).map_err(|e| MacroError::Io(e.to_string()))?;
            }
            next.keep_bad = false;
            let file = File { version: FORMAT, pinned: next.pinned.clone(), macros: next.own.clone() };
            let text = serde_json::to_string_pretty(&file).map_err(|e| MacroError::Io(e.to_string()))?;
            let mut tmp = path.clone().into_os_string();
            tmp.push(".tmp");
            let tmp = PathBuf::from(tmp);
            std::fs::write(&tmp, text + "\n").map_err(|e| MacroError::Io(e.to_string()))?;
            std::fs::rename(&tmp, path).map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                MacroError::Io(e.to_string())
            })?;
        }
        *self = next;
        Ok(())
    }

    /// A move line of any length as flat items (moves, waits and sounds), its macros looked up in
    /// this book and played at their scale, nested at most [`MAX_DEPTH`] deep.
    ///
    /// # Errors
    /// The first bad token, or a macro inside it that is missing or nests too deep.
    pub fn expand(&self, text: &str) -> Result<Vec<Item>, LineError> {
        let mut out = Vec::new();
        for (index, tok) in text.split_whitespace().enumerate() {
            let refuse = |reason: String| LineError { index, token: tok.to_owned(), reason };
            let items = compile_token(tok, &self.limits).map_err(refuse)?;
            self.flatten(items, 0, &mut out).map_err(refuse)?;
        }
        Ok(out)
    }

    fn flatten(&self, items: Vec<Item>, depth: usize, out: &mut Vec<Item>) -> Result<(), String> {
        for item in items {
            match item {
                Item::Macro { name, scale } => {
                    if depth >= MAX_DEPTH {
                        return Err(format!("macros nest more than {MAX_DEPTH} deep at @{name}"));
                    }
                    let inner = self.moves(&name, scale)?;
                    self.flatten(inner, depth + 1, out)?;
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
        let items: Vec<Item> = if m.text.trim().is_empty() {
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

/// The samples of a sound macro's note line.
fn sound_samples(text: &str) -> Result<Vec<i16>, String> {
    crate::sounds::notes(text)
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
mod tests {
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
}
