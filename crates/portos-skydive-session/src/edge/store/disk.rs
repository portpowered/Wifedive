//! The store on disk (plan W14): `<data>/store/state.json` under the instance's data directory,
//! the plugin's private directory in the portos home (Open question 8), so everything wifedive
//! keeps of the model's is in one folder that Delete my data removes ([`delete_store`], Task 53).
//!
//! - **One writer:** the store thread owns the [`DiskStore`]; nothing else writes the folder during
//!   a call.
//! - **Atomic:** a full write puts `state.json.tmp` on the disk, then replaces `state.json` with it
//!   in one step (`MoveFileEx` with `MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH` on
//!   Windows). A crash leaves the last revision or the new one, never half of one. A temp file left
//!   by a crash is dropped at the next open.
//! - **Fast acks:** during a call a commit appends the updates applied since the last one (one, or
//!   the lane's group) to `state.log` ([`super::log`]) in one write, written through to the disk,
//!   then the lane sends their `StoreCommitted`, so `memory.updated` (I6).
//!   The server ends a call whose acks lag, and rewriting a large store per update did. The next
//!   open replays the log onto `state.json`, rewrites it, and removes the log.
//! - **Read at a call's start:** a file that cannot be read (not JSON, another version, a field
//!   missing, or the read fails) is renamed `state.json.unreadable-<n>` and kept; the call starts
//!   fresh and reports `SKYDIVE_STORE_UNREADABLE` as its notice, and goes on (CX C11, Open
//!   question 11). A failure to write during a call is `StoreFailed`, which ends it.
//! - **Bounded:** the file is at most [`STORE_BYTES`]; an update that would take it past is refused
//!   (`StoreFull`, so `StoreFailed`) and nothing of it is kept.
//! - **Frozen for snapshots:** the opening archive and the state are shared by `Arc`, so a
//!   snapshot's pages are built on the encoder thread from the state as it was selected
//!   ([`Store::page_source`]). The opening archive never changes during a call; an update applied
//!   while the encoder still reads the state copies the state first (copy on write).
//!
//! Nothing here logs the file's content: an item's ciphertext is opaque bytes, and the one warning
//! names the error's kind only (I13).

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use portos_skydive_core::ids::Revision;

use super::format::{Malformed, StoreState};
use super::{PageSource, STORE_BYTES, Store, StoreError, history, log, retention};

/// Tries of a write (a virus scanner or an indexer may hold the file a moment), and the wait between.
const TRIES: u32 = 3;
const TRY_GAP: Duration = Duration::from_millis(10);

/// Runs `f` up to [`TRIES`] times, [`TRY_GAP`] apart (about 30 ms in all), until it succeeds.
///
/// # Errors
/// The last try's error.
pub fn retried<T>(mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut tries = 1;
    loop {
        match f() {
            Err(_) if tries < TRIES => {
                tries += 1;
                std::thread::sleep(TRY_GAP);
            }
            done => return done,
        }
    }
}

/// The store's folder in the instance's data directory: all of it is the store's.
pub const STORE_DIR: &str = "store";
/// The file the state is in.
pub const STATE_FILE: &str = "state.json";
/// An older version's backup, removed with the rest of the store on Delete my data.
pub const PREVIOUS_FILE: &str = "state.previous.json";
/// The file a commit writes before it replaces [`STATE_FILE`] with it.
pub const TEMP_FILE: &str = "state.json.tmp";
/// An unreadable file is kept as this, followed by the first unused number from 1.
pub const UNREADABLE_PREFIX: &str = "state.json.unreadable-";
/// A file whose tasks the server refused as well as its items is kept as this, numbered the same
/// way ([`super::fallback`]).
pub const REFUSED_PREFIX: &str = "state.json.refused-";
/// The notice of a call whose saved tasks could not be read at its start (CX C11): it goes on fresh.
pub const STORE_UNREADABLE: &str = "SKYDIVE_STORE_UNREADABLE";
/// Unreadable copies kept at most; past them the store refuses writes.
const KEPT_MAX: u32 = 100;

/// The file operations a commit makes: the OS's ([`OsDisk`]), or a test's with faults in it.
pub trait Disk: Send + 'static {
    /// Writes `bytes` as the whole of `path` and flushes them to the disk.
    ///
    /// # Errors
    /// The file could not be written or flushed.
    fn write_flushed(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()>;

    /// Replaces `to` with `from` in one step.
    ///
    /// # Errors
    /// Nothing was replaced.
    fn replace(&mut self, from: &Path, to: &Path) -> io::Result<()>;

    /// Appends `bytes` to `path` (making it), returning once they are on the disk.
    ///
    /// On Windows the file is opened write-through (`FILE_FLAG_WRITE_THROUGH`): the write itself
    /// returns once the data and the file's new length are on the disk, so there is no separate
    /// flush. A flush (`FlushFileBuffers`) writes out the whole volume's cache for the file and
    /// cost 3 to 4 ms an update on the development machine, against about 0.3 ms for the write
    /// through, open and close included: most of what a `memory.updated` waited for.
    ///
    /// # Errors
    /// The bytes could not be appended or flushed; some of them may be there.
    fn append_flushed(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut file = append_through(path)?;
        file.write_all(bytes)?;
        #[cfg(not(windows))]
        file.sync_data()?;
        Ok(())
    }
}

/// `path` opened to append (made if missing), written through to the disk on Windows.
fn append_through(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.append(true).create(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_WRITE_THROUGH);
    }
    options.open(path)
}

/// This computer's disk.
#[derive(Debug, Default, Clone, Copy)]
pub struct OsDisk;

impl Disk for OsDisk {
    fn write_flushed(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut file = File::create(path)?;
        file.write_all(bytes)?;
        file.sync_all()
    }

    fn replace(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        super::super::platform::replace_file(from, to)
    }
}

/// What opening the store found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opened {
    /// No file yet: a first run, or after Delete my data.
    Empty,
    /// The file was read.
    Loaded,
    /// The file could not be read; it is kept at this path.
    Unreadable(PathBuf),
}

/// What `state.json` holds relative to the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Base {
    /// Not the state the store continues from: the next commit writes the whole file.
    Unwritten,
    /// The state as of the last commit, with no log after it.
    Written,
    /// The state the log continues from: the log has updates the file does not.
    Logged,
}

/// The store on disk.
#[derive(Debug)]
pub struct DiskStore<D: Disk = OsDisk> {
    dir: PathBuf,
    disk: D,
    /// Opening snapshot after any call-start pruning.
    on_disk: Option<Arc<StoreState>>,
    /// Opening archive for a fresh call without a loaded snapshot.
    initial: Option<Arc<StoreState>>,
    /// Only the opening revision can have items already delivered in the request.
    inline_revision: Option<Revision>,
    /// Shared with the snapshots being built from it; changed copy on write.
    state: Arc<StoreState>,
    /// At least the encoded state's length: the last commit's, plus the bodies applied since (an
    /// update's object is never shorter than what it adds to the file).
    bound: usize,
    dirty: bool,
    /// Log records of the updates applied since the last commit.
    unlogged: Vec<u8>,
    /// Whether `state.json` holds the state the log continues from, and the log has more.
    base: Base,
    /// A commit failed: nothing more is taken (the call is ending).
    broken: bool,
    /// Persist this call's history key after the server has accepted the session.
    session_pending: bool,
    /// A second call must not read, quarantine, or clear the temp file during this writer's work.
    _lock: File,
}

impl<D: Disk> DiskStore<D> {
    /// Opens the store under `data_dir` (making its folder), reading the file there; an unreadable
    /// one is renamed and kept (see the module's notes).
    ///
    /// # Errors
    /// The folder could not be opened or locked, or an unreadable file could not be kept aside.
    pub fn open(data_dir: &Path, disk: D) -> io::Result<(Self, Opened)> {
        let dir = data_dir.join(STORE_DIR);
        fs::create_dir_all(&dir)?;
        let lock = File::options().read(true).write(true).create(true).truncate(false).open(dir.join("state.lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let mut loaded = retried(|| read_state(&dir.join(STATE_FILE)));
        let mut replayed = false;
        if let Ok(Some(Ok(state))) = &mut loaded {
            replayed = log::replay(&dir, state)?;
        }
        if let Ok(Some(Ok(state))) = &loaded
            && !history::fits(state, state.encode().len())
        {
            loaded = Ok(Some(Err(super::format::Unreadable)));
        }
        let (on_disk, opened) = match loaded {
            Ok(None) => (None, Opened::Empty),
            Ok(Some(Ok(state))) => (Some(state), Opened::Loaded),
            Ok(Some(Err(_))) | Err(_) => (None, Opened::Unreadable(keep_aside(&dir, UNREADABLE_PREFIX)?)),
        };
        // A crash between the write and the replace leaves it; it is not the state.
        let _ = fs::remove_file(dir.join(TEMP_FILE));
        // A copy, so updates do not copy the opening archive's state on write.
        let state = on_disk.clone().unwrap_or_default();
        let bound = state.encode().len();
        let mut store = Self {
            dir,
            disk,
            on_disk: on_disk.map(Arc::new),
            initial: None,
            inline_revision: None,
            state: Arc::new(state),
            bound,
            dirty: false,
            unlogged: Vec::new(),
            base: Base::Unwritten,
            broken: false,
            session_pending: false,
            _lock: lock,
        };
        if replayed && store.on_disk.is_some() {
            store.write_state().map_err(|_| io::Error::other("the replayed store could not be written"))?;
        }
        if store.on_disk.is_none() {
            log::remove(&store.dir)?;
        }
        if store.on_disk.is_some() {
            store.base = Base::Written;
        }
        Ok((store, opened))
    }

    /// Writes the whole state as `state.json` and removes the log it now includes.
    fn write_state(&mut self) -> Result<(), StoreError> {
        let bytes = self.state.encode();
        if !history::fits(&self.state, bytes.len()) {
            self.broken = true;
            return Err(StoreError::Full);
        }
        let (tmp, file) = (self.dir.join(TEMP_FILE), self.dir.join(STATE_FILE));
        let disk = &mut self.disk;
        let written = retried(|| disk.write_flushed(&tmp, &bytes))
            .and_then(|()| retried(|| disk.replace(&tmp, &file)))
            .and_then(|()| log::remove(&self.dir));
        self.written(written)?;
        (self.bound, self.dirty, self.session_pending) = (bytes.len(), false, false);
        self.base = Base::Written;
        self.unlogged.clear();
        Ok(())
    }

    fn written(&mut self, result: io::Result<()>) -> Result<(), StoreError> {
        result.map_err(|e| {
            tracing::warn!("skydive store: the saved tasks could not be written ({:?}); the call ends", e.kind());
            self.broken = true;
            StoreError::Unwritable
        })
    }

    /// Opening snapshot after any call-start pruning (`None`: no file, or an unreadable one).
    #[must_use]
    pub fn on_disk(&self) -> Option<&StoreState> {
        self.on_disk.as_deref()
    }

    /// What the store holds now.
    #[must_use]
    pub fn state(&self) -> &StoreState {
        &self.state
    }

    /// The file the state is written to.
    #[must_use]
    pub fn file(&self) -> PathBuf {
        self.dir.join(STATE_FILE)
    }

    /// The state this call starts from: the snapshot its request sends.
    pub fn begin(&mut self, start: StoreState) {
        self.bound = start.encode().len();
        self.initial = Some(Arc::new(start.clone()));
        self.state = Arc::new(start);
        self.dirty = false;
        self.base = Base::Unwritten;
    }

    /// Stages the session metadata alongside the current snapshot for the next commit.
    pub(super) fn stage_session(&mut self) -> Option<&[serde_json::Value]> {
        self.bound = self.state.encode().len();
        self.session_pending = true;
        self.base = Base::Unwritten;
        let inline = !self.state.items.is_empty() && history::fits_bound(self.bound) && self.state.can_inline_items();
        self.inline_revision = inline.then_some(Revision(self.state.revision));
        inline.then_some(&self.state.items)
    }

    pub(super) fn state_mut(&mut self) -> &mut StoreState {
        Arc::make_mut(&mut self.state)
    }

    /// Drops the saved items, keeping the tasks and files, and rewrites the file, so no later call
    /// offers them: after the server refused them, or when the host asks for a fresh conversation
    /// ([`super::fallback`]).
    pub(super) fn drop_items(&mut self) -> Result<(), StoreError> {
        Arc::make_mut(&mut self.state).items.clear();
        self.write_state()
    }

    /// The server refused the saved tasks too: keeps the file aside as `state.json.refused-<n>`
    /// and removes the log, so the next call starts as a first install's.
    pub(super) fn set_aside(&mut self) -> io::Result<PathBuf> {
        let kept = keep_aside(&self.dir, REFUSED_PREFIX)?;
        log::remove(&self.dir)?;
        (self.on_disk, self.state, self.base, self.dirty) = (None, Arc::default(), Base::Unwritten, false);
        Ok(kept)
    }
}

impl<D: Disk> Store for DiskStore<D> {
    fn session_opened(&mut self) -> Result<(), StoreError> {
        self.dirty |= std::mem::take(&mut self.session_pending);
        self.commit()
    }

    fn apply(&mut self, revision: Revision, body: Arc<[u8]>) -> Result<(), StoreError> {
        if self.broken {
            return Err(StoreError::Unwritable);
        }
        let bound = self.bound.saturating_add(body.len());
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs_f64();
        if history::fits_bound(bound) {
            let state = Arc::make_mut(&mut self.state);
            state.apply(revision.0, &body).map_err(|Malformed| StoreError::Malformed)?;
            retention::after_update(state, now);
            self.bound = bound;
        } else {
            // Near the cap: measure what the file would be, keeping the state if it does not fit.
            let mut next = StoreState::clone(&self.state);
            next.apply(revision.0, &body).map_err(|Malformed| StoreError::Malformed)?;
            retention::after_update(&mut next, now);
            let len = next.encode().len();
            if !history::fits(&next, len) {
                return Err(StoreError::Full);
            }
            (self.state, self.bound) = (Arc::new(next), len);
        }
        log::encode(&log::Record { revision: revision.0, at: now, update: &body }, &mut self.unlogged);
        self.dirty = true;
        Ok(())
    }

    fn commit(&mut self) -> Result<(), StoreError> {
        if self.broken {
            return Err(StoreError::Unwritable);
        }
        if !self.dirty {
            return Ok(());
        }
        if self.session_pending || self.base == Base::Unwritten {
            return self.write_state();
        }
        // An append that failed part way is not retried: the torn record ends the next replay.
        let path = self.dir.join(log::LOG_FILE);
        let appended = self.disk.append_flushed(&path, &self.unlogged);
        self.written(appended)?;
        self.unlogged.clear();
        (self.dirty, self.base) = (false, Base::Logged);
        Ok(())
    }

    fn data_dir(&self) -> Option<&Path> {
        self.dir.parent()
    }

    fn pages(&self, origin: Revision) -> Option<Vec<Vec<u8>>> {
        self.page_source(origin).map(|build| build())
    }

    /// The opening archive, or the committed state, frozen by sharing it: building its pages (the
    /// whole history, up to the session body's 8 MiB and more) is the encoder thread's work.
    fn page_source(&self, origin: Revision) -> Option<PageSource> {
        let opening = self.initial.as_ref().or(self.on_disk.as_ref());
        if let Some(state) = opening.filter(|s| s.revision == origin.0) {
            let state = Arc::clone(state);
            let include_items = self.inline_revision != Some(origin);
            return Some(Box::new(move || state.opening_pages(include_items)));
        }
        if self.state.revision != origin.0 || self.dirty {
            return None;
        }
        let state = Arc::clone(&self.state);
        Some(Box::new(move || state.pages(true)))
    }
}

impl<D: Disk> Drop for DiskStore<D> {
    /// The call is over: fold the log into `state.json`, so the file alone is the saved state. A
    /// failure leaves the log for the next open to replay.
    fn drop(&mut self) {
        if self.base == Base::Logged && !self.broken && !self.dirty {
            let _ = self.write_state();
        }
    }
}

/// The file's state: `None` when there is no file, `Some(Err)` when it is not one this version reads.
fn read_state(file: &Path) -> io::Result<Option<Result<StoreState, super::format::Unreadable>>> {
    let file = match File::open(file) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.take(STORE_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    let state = if bytes.len() > STORE_BYTES { Err(super::format::Unreadable) } else { StoreState::decode(&bytes) };
    Ok(Some(state))
}

/// The saved state as the next call would read it: `state.json` with the update log folded in,
/// encoded as the file is. `None` when there is no file. For tests and support tools.
///
/// # Errors
/// The file or the log could not be read, or the file is not one this version reads.
pub fn saved_state(data_dir: &Path) -> io::Result<Option<Vec<u8>>> {
    let dir = data_dir.join(STORE_DIR);
    let Some(state) = read_state(&dir.join(STATE_FILE))? else { return Ok(None) };
    let mut state = state.map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "the saved state is not readable"))?;
    log::replay(&dir, &mut state)?;
    Ok(Some(state.encode()))
}

/// Renames the state file to the first unused `<prefix><n>`; returns that path.
fn keep_aside(dir: &Path, prefix: &str) -> io::Result<PathBuf> {
    let file = dir.join(STATE_FILE);
    for n in 1..=KEPT_MAX {
        let kept = dir.join(format!("{prefix}{n}"));
        if !kept.try_exists()? {
            retried(|| fs::rename(&file, &kept))?;
            return Ok(kept);
        }
    }
    Err(io::Error::other("too many copies are kept aside"))
}

pub(super) struct UnavailableStore;

impl Store for UnavailableStore {
    fn apply(&mut self, _revision: Revision, _body: Arc<[u8]>) -> Result<(), StoreError> {
        Err(StoreError::Unwritable)
    }

    fn commit(&mut self) -> Result<(), StoreError> {
        Err(StoreError::Unwritable)
    }

    fn pages(&self, origin: Revision) -> Option<Vec<Vec<u8>>> {
        (origin.0 == portos_skydive_transport::profile::FIRST_RUN_REVISION).then(|| StoreState::default().opening_pages(true))
    }
}

/// Removes everything the store keeps under `data_dir` (Delete my data, Task 53; Open question
/// 14). Call after the writer has been joined. No folder is fine.
///
/// # Errors
/// The folder is there and could not be removed.
pub fn delete_store(data_dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(data_dir.join(STORE_DIR)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}
