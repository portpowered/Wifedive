//! A saved store: the agent's tasks, notes and conversation kept on disk between calls.
//!
//! [`Store::on`] opens the engine's own disk store in `dir/store` (`state.json`, its append log
//! `state.log` and its lock `state.lock`; 64 MiB at most) and holds its lock until the store is
//! dropped or a call has used it, so a second run on the same folder is refused with
//! [`ErrorKind::StoreInUse`]. Pass it to [`crate::ConfigBuilder::store`]; without one a call keeps
//! everything in memory and writes nothing.
//!
//! Only the agent writes tasks and history into a store: the server checks an offered state
//! against the states its own updates produced, so an edited store is refused. To steer a session,
//! use the instructions. When the server refuses the saved conversation, the call starts again
//! without it and keeps the tasks and notes ([`StoreNotice::HistoryDropped`]); refused again, it
//! starts fresh and keeps the old file aside ([`StoreNotice::StartedFresh`]).

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use portos_skydive_session::edge::StoreStart;
use portos_skydive_session::edge::store::disk::{self, DiskStore, Opened, OsDisk, STATE_FILE, STORE_DIR};
use portos_skydive_session::edge::store::format::StoreState;
use portos_skydive_session::edge::store::{STORE_BYTES, fallback, history};
use portos_skydive_transport::Profile;
use portos_skydive_transport::profile::SessionInit;

use crate::error::{Error, ErrorKind};

/// Where an import is written until all of it is on disk.
const IMPORT_FILE: &str = "state.json.import";

/// The history number a store's first call starts at.
const FIRST_HISTORY: u64 = 1;
/// The engine's append log next to `state.json`.
const LOG_FILE: &str = "state.log";

/// What a store holds, counted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    /// Tasks the agent has not finished (`active` or `queued`).
    pub tasks_open: usize,
    pub tasks_done: usize,
    /// The agent's notes (the engine's "files").
    pub notes: usize,
    /// Items of the saved conversation (opaque: the server encrypts them).
    pub items: usize,
    /// When the store was last written; `None` when nothing has been saved yet.
    pub last_saved: Option<SystemTime>,
}

/// A task as the agent left it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    /// `active`, `queued` or `done`.
    pub state: String,
    pub title: String,
}

/// What a store holds, for showing: the tasks, the notes' titles and the counts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Contents {
    pub tasks: Vec<Task>,
    pub notes: Vec<String>,
    pub summary: Summary,
}

/// Something a call found about its store at the start and went on despite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StoreNotice {
    /// The saved state could not be read; it is kept aside and the call started fresh.
    Unreadable,
    /// The server refused the saved conversation: the call started again without it, with the
    /// tasks and notes.
    HistoryDropped,
    /// The server refused the saved tasks too: the call started fresh; the old file is kept aside.
    StartedFresh,
}

/// A saved store, open and locked (see the module's notes).
pub struct Store {
    dir: PathBuf,
    /// The engine's store, holding its lock until a call takes over, and what opening it found.
    held: Option<(DiskStore, Opened)>,
    unreadable: bool,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").field("held", &self.held.is_some()).finish_non_exhaustive()
    }
}

impl Store {
    /// Opens (making it) the engine's disk store in `dir/store` and takes its lock.
    ///
    /// # Errors
    /// `StoreInUse` while another run holds it; `StoreUnwritable` when the folder cannot be made
    /// or opened.
    pub fn on(dir: &Path) -> Result<Store, Error> {
        let (held, opened) = open(dir)?;
        let unreadable = matches!(opened, Opened::Unreadable(_));
        Ok(Store { dir: dir.to_path_buf(), held: Some((held, opened)), unreadable })
    }

    /// [`StoreNotice::Unreadable`] when the saved state could not be read: it was kept aside and
    /// the store starts empty. A call on the store reports it too ([`crate::Call::notice`]); a host
    /// that runs without a call can show it from here.
    #[must_use]
    pub fn notice(&self) -> Option<StoreNotice> {
        self.unreadable.then_some(StoreNotice::Unreadable)
    }

    /// The folder the store was opened on (its files are in `store/` under it).
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// What the store holds now.
    #[must_use]
    pub fn summary(&self) -> Summary {
        match &self.held {
            Some((store, _)) => summarize(store.state(), last_saved(&self.dir)),
            None => read(&self.dir).summary,
        }
    }

    /// Keeps the tasks and notes and forgets the conversation: the next call offers no saved items.
    ///
    /// # Errors
    /// `StoreUnwritable` when the store could not be rewritten; `Ended` once a call has used it.
    pub fn fresh_start(&mut self) -> Result<(), Error> {
        let (store, _) = self.held.as_mut().ok_or_else(|| Error::new(ErrorKind::Ended, "a call has already used this store"))?;
        fallback::forget_conversation(store).map_err(|e| unwritable(&format!("the store could not be rewritten ({:?})", e.kind())))
    }

    /// The call request and the engine's store for a call. The first call takes the held store
    /// over, lock and all; a later attempt (after the server refused the history) opens it again,
    /// refused as [`Store::on`] is.
    pub(crate) fn for_call(&mut self, profile: &Profile) -> Result<(SessionInit, StoreStart), Error> {
        let (store, opened) = match self.held.take() {
            Some(held) => held,
            None => open(&self.dir)?,
        };
        history::for_store(store, &opened, profile, FIRST_HISTORY).map_err(Error::from)
    }
}

fn in_use() -> Error {
    let mut e = Error::new(ErrorKind::StoreInUse, "the session is in use by another run");
    e.reason = Some("SKYDIVE_STORE_IN_USE".into());
    e
}

fn open(dir: &Path) -> Result<(DiskStore, Opened), Error> {
    DiskStore::open(dir, OsDisk).map_err(|e| {
        if e.kind() == io::ErrorKind::WouldBlock {
            in_use()
        } else {
            unwritable(&format!("the store folder cannot be written ({:?})", e.kind()))
        }
    })
}

fn unwritable(message: &str) -> Error {
    let mut err = Error::new(ErrorKind::StoreUnwritable, message);
    err.reason = Some("SKYDIVE_STORE_UNWRITABLE".into());
    err
}

/// Every session folder under `dir` (a folder with a `store/` in it), by name, with what its
/// store holds. Reads without taking any lock, so a session a run holds is listed too.
#[must_use]
pub fn list(dir: &Path) -> Vec<(String, Summary)> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<(String, Summary)> = entries
        .filter_map(Result::ok)
        .filter(|e| e.path().join(STORE_DIR).is_dir())
        .filter_map(|e| Some((e.file_name().into_string().ok()?, read(&e.path()).summary)))
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The tasks, notes and counts saved in the store on `dir`, without taking its lock. Nothing
/// saved, or a state this version cannot read, is empty.
#[must_use]
pub fn contents(dir: &Path) -> Contents {
    read(dir)
}

/// The store on `dir` as one block of bytes, for a host that keeps copies of it elsewhere; `None`
/// when nothing has been saved. Takes no lock, so a call may be using the store: the copy is what
/// the next call would have read then, which may miss a change the running call is saving at that
/// moment. The bytes are opaque; [`import`] reads them.
///
/// # Errors
/// The store cannot be read.
pub fn export(dir: &Path) -> io::Result<Option<Vec<u8>>> {
    disk::saved_state(dir)
}

/// Puts what [`export`] returned into the empty store on `dir`, before a call opens it. The store
/// gets all of it or nothing: an import cut short can be done again.
///
/// # Errors
/// `InvalidData` for bytes this version cannot read or more than a store holds, `AlreadyExists` when
/// the store holds something, or the folder cannot be written.
pub fn import(dir: &Path, saved: &[u8]) -> io::Result<()> {
    if saved.len() > STORE_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "the saved conversation is larger than a store holds"));
    }
    StoreState::decode(saved).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "the saved conversation is not readable"))?;
    let store = dir.join(STORE_DIR);
    if store.join(STATE_FILE).try_exists()? || store.join(LOG_FILE).try_exists()? {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "the store already holds a conversation"));
    }
    fs::create_dir_all(&store)?;
    let partial = store.join(IMPORT_FILE);
    let mut file = fs::File::create(&partial)?;
    file.write_all(saved)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&partial, store.join(STATE_FILE))
}

fn read(dir: &Path) -> Contents {
    let state = disk::saved_state(dir).ok().flatten().and_then(|bytes| StoreState::decode(&bytes).ok()).unwrap_or_default();
    let tasks = state.tasks.iter().filter_map(|t| Some(Task { state: t["state"].as_str()?.to_owned(), title: task_title(t) })).collect();
    let notes = state.files.iter().map(|f| note_label(f, &state.tasks)).collect();
    Contents { tasks, notes, summary: summarize(&state, last_saved(dir)) }
}

/// The most characters a task or note shows on its one line.
const LABEL_CHARS: usize = 100;

/// A task's title, or the request it was made from when it has none (a task the server made from
/// the instructions), on one line.
fn task_title(task: &serde_json::Value) -> String {
    let title = task["title"].as_str().filter(|s| !s.is_empty()).or_else(|| task["request"].as_str()).unwrap_or_default();
    one_line(title)
}

/// A note's title, or the task it belongs to when the server sealed it: an encrypted note has no
/// title anyone but the model can read.
fn note_label(note: &serde_json::Value, tasks: &[serde_json::Value]) -> String {
    if let Some(title) = note["title"].as_str().filter(|s| !s.is_empty()) {
        return one_line(title);
    }
    let owner = tasks.iter().find(|t| t["id"].as_u64().is_some_and(|id| Some(id) == note["owner_task_id"].as_u64()));
    match owner.map(task_title).filter(|t| !t.is_empty()) {
        Some(task) => format!("(encrypted) on task \"{task}\""),
        None => "(encrypted)".to_owned(),
    }
}

/// `text` with its whitespace runs made single spaces, cut to [`LABEL_CHARS`] with `…`.
fn one_line(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= LABEL_CHARS {
        return flat;
    }
    let mut cut: String = flat.chars().take(LABEL_CHARS - 1).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    cut
}

fn summarize(state: &StoreState, last_saved: Option<SystemTime>) -> Summary {
    let count = |states: &[&str]| state.tasks.iter().filter(|t| t["state"].as_str().is_some_and(|s| states.contains(&s))).count();
    Summary {
        tasks_open: count(&["active", "queued"]),
        tasks_done: count(&["done"]),
        notes: state.files.len(),
        items: state.items.len(),
        last_saved,
    }
}

/// The newest of `state.json` and its log, by modification time.
fn last_saved(dir: &Path) -> Option<SystemTime> {
    let store = dir.join(STORE_DIR);
    [STATE_FILE, LOG_FILE].iter().filter_map(|f| fs::metadata(store.join(f)).and_then(|m| m.modified()).ok()).max()
}
