//! Saved sessions (Skydive part 2, section 4): one named, saved agent per folder of a store, shared
//! by the command lines (`skydive`, `skydive-roborock`).
//!
//! ```text
//! <store>/<name>/
//!   store/          the engine's: state.json, state.log, state.lock (crate::Store)
//!   session.json    the CLI's: {name, created, runs, format: 1}
//!   runs.jsonl      the CLI's: one line per run {start, seconds, end_reason, moves, reaction_ms, recording}
//! ```
//!
//! An app may keep files of its own beside them (the robot's `macros.json`); this module leaves
//! them alone, and removes them with the session.
//!
//! `--session <name>` is the opt-in to write: without it nothing is read or written. The engine's
//! `state.lock` holds a session while a run has it; a second run is refused with "in use by
//! another run" before anything starts. This module adds no lock of its own. It never writes
//! tasks or history into a store: only the agent does (the server refuses an edited store). Steer
//! a session with `--instructions`.

use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::store::{self, Store, StoreNotice, Summary};
use crate::{Error, ErrorKind};

/// Why a session command was refused, for an exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Refusal {
    /// A bad name or a combination of flags that cannot work (`--new` on a name that exists).
    Invalid,
    /// No session of that name.
    NotFound,
    /// Another run holds the session.
    InUse,
    /// The store or a session's files cannot be written.
    Unwritable,
    /// Saved by a newer version.
    Newer,
}

/// A refused session command: why, and a message for people.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionError {
    pub refusal: Refusal,
    message: String,
}

impl SessionError {
    fn new(refusal: Refusal, message: impl Into<String>) -> Self {
        Self { refusal, message: message.into() }
    }
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SessionError {}

impl From<SessionError> for String {
    fn from(e: SessionError) -> String {
        e.message
    }
}

/// The version of `session.json` this build writes and reads.
pub const FORMAT: u64 = 1;
/// The CLI's record of a session.
pub const SESSION_FILE: &str = "session.json";
/// One line per run.
pub const RUNS_FILE: &str = "runs.jsonl";
/// The environment variable naming the store when `--store` does not.
pub const STORE_ENV: &str = "SKYDIVE_STORE";
/// The longest session name.
const NAME_MAX: usize = 40;

/// The wall clock, for the times a session notes (`created`, a run's `start`) and names a
/// `--new` session by. Not a deadline: those use `Instant`.
#[rustfmt::skip]
#[must_use]
pub fn wall_now() -> SystemTime { SystemTime::now() }

/// The platform's folder for saved sessions: `%LOCALAPPDATA%\Skydive\sessions`,
/// `~/.local/share/skydive/sessions` or `~/Library/Application Support/Skydive/sessions`.
#[must_use]
pub fn default_store() -> PathBuf {
    let app = if cfg!(any(windows, target_os = "macos")) { "Skydive" } else { "skydive" };
    dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(".")).join(app).join("sessions")
}

/// The store `--store` names, else `SKYDIVE_STORE`, else [`default_store`].
#[must_use]
pub fn store_root(flag: Option<&Path>) -> PathBuf {
    flag.map(Path::to_path_buf)
        .or_else(|| std::env::var_os(STORE_ENV).filter(|v| !v.is_empty()).map(PathBuf::from))
        .unwrap_or_else(default_store)
}

/// The folder of session `name` in `store`.
///
/// # Errors
/// A name that is not 1 to 40 lower-case letters, digits and `-`.
pub fn session_dir(store: &Path, name: &str) -> Result<PathBuf, SessionError> {
    let ok = (1..=NAME_MAX).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(store.join(name))
    } else {
        Err(SessionError::new(
            Refusal::Invalid,
            format!("a session name is 1 to {NAME_MAX} lower-case letters, digits and `-`, not {name:?}"),
        ))
    }
}

/// What the command line asked for.
#[derive(Debug, Clone, Default)]
pub struct Request {
    /// `--session <name>`.
    pub session: Option<String>,
    /// `--new`: a new session; refused if the name exists. Without `--session`, named
    /// `run-YYYYMMDD-HHMM`.
    pub new: bool,
    /// `--fresh`: keep the tasks and notes, forget the conversation.
    pub fresh: bool,
    /// `--store <dir>`, when given.
    pub store: Option<PathBuf>,
}

/// One run, for the run log.
#[derive(Debug, Clone, PartialEq)]
pub struct RunLine {
    pub start: SystemTime,
    pub seconds: f64,
    /// `user_stop`, `hangup`, `script_done`, `error`, ...
    pub end_reason: String,
    /// Moves the app counts as done (the robot's answered moves, the grid's steps).
    pub moves: u64,
    /// The call's last median reaction; `None` without a model.
    pub reaction_ms: Option<u64>,
    /// Where `--record` wrote, if it did.
    pub recording: Option<PathBuf>,
}

/// A session a run has open: its store is locked until the run ends.
pub struct Session {
    pub name: String,
    pub dir: PathBuf,
    store: Option<Store>,
    created: String,
    runs: u64,
    continuing: bool,
    fresh: bool,
    summary: Summary,
    last_run: Option<String>,
    /// This run made the session's folder and has not finished: if the run does not get as far
    /// as [`Session::finish`] (the app did not start), the folder goes again, so `--new` with
    /// the same name works next time.
    unused_new: bool,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session").field("name", &self.name).field("runs", &self.runs).finish_non_exhaustive()
    }
}

/// Opens the session the request names, locking its store; `None` when it names none (nothing
/// is read or written then).
///
/// # Errors
/// A bad name, `--new` on a name that exists, `--fresh` without `--session`, a session another
/// run holds ("in use by another run"), a store that cannot be written, or a `session.json` from a
/// newer version.
pub fn open(req: &Request, now: SystemTime) -> Result<Option<Session>, SessionError> {
    let root = || store_root(req.store.as_deref());
    let (name, dir) = match (&req.session, req.new) {
        (Some(name), _) => (name.clone(), session_dir(&root(), name)?),
        (None, true) => generated(&root(), now)?,
        (None, false) if req.fresh => return Err(SessionError::new(Refusal::Invalid, "--fresh needs --session <name>")),
        (None, false) => return Ok(None),
    };
    let exists = dir.join(SESSION_FILE).exists() || dir.join("store").exists();
    if req.new && exists {
        return Err(SessionError::new(
            Refusal::Invalid,
            format!("session \"{name}\" already exists: leave out --new to continue it, or pick another name"),
        ));
    }
    let meta = if exists { read_meta(&dir, &name)? } else { None };
    let made_here = !dir.exists();
    let mut store = match Store::on(&dir) {
        Ok(store) => store,
        Err(e) => {
            if made_here {
                let _ = fs::remove_dir_all(&dir);
            }
            return Err(store_error(&name, &e));
        }
    };
    if req.fresh {
        store.fresh_start().map_err(|e| store_error(&name, &e))?;
    }
    let summary = store.summary();
    let (created, runs) = meta.unwrap_or_else(|| (rfc3339(now), count_runs(&dir)));
    let session = Session {
        name,
        last_run: last_run(&dir),
        dir,
        store: Some(store),
        created,
        runs,
        continuing: exists,
        fresh: req.fresh,
        summary,
        unused_new: made_here,
    };
    if !exists {
        session
            .write_meta(session.runs)
            .map_err(|e| SessionError::new(Refusal::Unwritable, format!("cannot write session \"{}\": {e}", session.name)))?;
    }
    Ok(Some(session))
}

impl Session {
    /// The line a run starts with: `✓ continuing "kitchen-tour": 3 runs, last 2026-12-20 09:14 UTC,
    /// 2 open tasks`, or `✓ new session "hallway"`.
    #[must_use]
    pub fn banner(&self) -> String {
        let mut s = if self.continuing {
            let mut s = format!("✓ continuing \"{}\": {} runs", self.name, self.runs);
            if let Some(last) = &self.last_run {
                let _ = write!(s, ", last {}", short_time(last));
            }
            let _ = write!(s, ", {} open tasks", self.summary.tasks_open);
            s
        } else {
            format!("✓ new session \"{}\"", self.name)
        };
        if self.fresh {
            s.push_str(" (fresh: tasks and notes kept, the conversation forgotten)");
        }
        s
    }

    /// [`StoreNotice::Unreadable`] when the saved session could not be read (it is kept aside and
    /// this run starts fresh): shown at the start, with or without a model.
    #[must_use]
    pub fn notice(&self) -> Option<StoreNotice> {
        self.store.as_ref().and_then(Store::notice)
    }

    /// The store, for the call (which takes over its lock). A run without a model keeps it
    /// until [`Session::finish`].
    pub fn take_store(&mut self) -> Option<Store> {
        self.store.take()
    }

    /// Notes the run: a line in `runs.jsonl` and the run count in `session.json`, under the
    /// store's lock (taken again when the call had it), then lets the store go. If another run took
    /// the lock meanwhile, nothing is written and a warning is logged.
    ///
    /// # Errors
    /// The files could not be written.
    pub fn finish(mut self, run: &RunLine) -> Result<(), SessionError> {
        self.unused_new = false;
        let held = match self.store.take() {
            Some(store) => Some(store),
            None => match Store::on(&self.dir) {
                Ok(store) => Some(store),
                Err(e) if e.kind == ErrorKind::StoreInUse => {
                    tracing::warn!(session = %self.name, "another run holds the session: this run is not noted in its run log");
                    return Ok(());
                }
                Err(_) => None,
            },
        };
        let line = json!({
            "start": rfc3339(run.start),
            "seconds": (run.seconds * 10.0).round() / 10.0,
            "end_reason": run.end_reason,
            "moves": run.moves,
            "reaction_ms": run.reaction_ms,
            "recording": run.recording.as_ref().map(|p| p.display().to_string()),
        });
        let write = || -> std::io::Result<()> {
            let mut f = fs::OpenOptions::new().create(true).append(true).open(self.dir.join(RUNS_FILE))?;
            writeln!(f, "{line}")?;
            self.write_meta(self.runs + 1)
        };
        let written =
            write().map_err(|e| SessionError::new(Refusal::Unwritable, format!("cannot note the run in session \"{}\": {e}", self.name)));
        drop(held);
        written
    }

    fn write_meta(&self, runs: u64) -> std::io::Result<()> {
        let meta = json!({"name": self.name, "created": self.created, "runs": runs, "format": FORMAT});
        let tmp = self.dir.join("session.json.tmp");
        fs::write(&tmp, format!("{meta:#}\n"))?;
        fs::rename(&tmp, self.dir.join(SESSION_FILE))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.unused_new {
            drop(self.store.take());
            if let Err(e) = fs::remove_dir_all(&self.dir) {
                tracing::warn!(error = %e, "could not remove the session the run made but did not use");
            }
        }
    }
}

/// What to tell the owner about a call's store notice.
#[must_use]
pub fn notice_line(notice: StoreNotice) -> &'static str {
    match notice {
        StoreNotice::HistoryDropped => "the saved conversation was dropped; tasks and notes kept",
        StoreNotice::StartedFresh => "the saved tasks and notes were refused too; this run starts fresh (the old ones are kept aside)",
        StoreNotice::Unreadable => "the saved session could not be read; it is kept aside and this run starts fresh",
    }
}

/// `sessions`: every session in the store, one line each.
#[must_use]
pub fn list(root: &Path) -> String {
    let sessions = store::list(root);
    if sessions.is_empty() {
        return format!("no sessions in {}\n", root.display());
    }
    let mut out = format!("{:<20} {:>5}  {:<20} {:<18} {:>5} {:>6}\n", "NAME", "RUNS", "LAST RUN", "TASKS (open/done)", "NOTES", "ITEMS");
    for (name, s) in sessions {
        let dir = root.join(&name);
        let runs = read_meta(&dir, &name).ok().flatten().map_or_else(|| count_runs(&dir), |(_, runs)| runs);
        let last = last_run(&dir).map_or_else(|| "-".to_owned(), |t| short_time(&t));
        let tasks = format!("{}/{}", s.tasks_open, s.tasks_done);
        let _ = writeln!(out, "{name:<20} {runs:>5}  {last:<20} {tasks:<18} {:>5} {:>6}", s.notes, s.items);
    }
    out
}

/// `sessions show <name>`: its tasks, notes and run log.
///
/// # Errors
/// A bad name, or no such session.
pub fn show(root: &Path, name: &str) -> Result<String, SessionError> {
    let dir = existing(root, name)?;
    let c = store::contents(&dir);
    let (created, runs) = read_meta(&dir, name)?.unwrap_or_else(|| ("-".into(), count_runs(&dir)));
    let mut out = format!("session \"{name}\": {runs} runs, created {}\n", short_time(&created));
    let _ = writeln!(out, "\ntasks ({} open, {} done):", c.summary.tasks_open, c.summary.tasks_done);
    if c.tasks.is_empty() {
        out.push_str("  (none)\n");
    }
    for t in &c.tasks {
        let _ = writeln!(out, "  [{}] {}", t.state, t.title);
    }
    let _ = writeln!(out, "\nnotes ({}):", c.notes.len());
    if c.notes.is_empty() {
        out.push_str("  (none)\n");
    }
    for n in &c.notes {
        let _ = writeln!(out, "  {n}");
    }
    let _ = writeln!(out, "\nconversation: {} saved items", c.summary.items);
    out.push_str("\nruns:\n");
    let lines = run_lines(&dir);
    if lines.is_empty() {
        out.push_str("  (none)\n");
    }
    for r in lines {
        let start = r["start"].as_str().map_or_else(|| "-".to_owned(), short_time);
        let reaction = r["reaction_ms"].as_u64().map_or_else(|| "-".to_owned(), |ms| format!("{ms} ms"));
        let _ = write!(
            out,
            "  {start}  {} s  {}  moves {}  reaction {reaction}",
            r["seconds"],
            r["end_reason"].as_str().unwrap_or("-"),
            r["moves"].as_u64().unwrap_or(0)
        );
        if let Some(rec) = r["recording"].as_str() {
            let _ = write!(out, "  recording {rec}");
        }
        out.push('\n');
    }
    Ok(out)
}

/// `sessions rm <name>`: asks first (`ask` gets the question and says yes or
/// no) unless `yes`. Refused while a run holds the session.
///
/// # Errors
/// A bad name, no such session, one in use, or a folder that could not be removed.
pub fn remove(root: &Path, name: &str, yes: bool, ask: impl FnOnce(&str) -> bool) -> Result<String, SessionError> {
    let dir = existing(root, name)?;
    // Taken and let go: refused while a run holds it.
    drop(Store::on(&dir).map_err(|e| store_error(name, &e))?);
    if !yes {
        let s = store::contents(&dir).summary;
        let runs = read_meta(&dir, name).ok().flatten().map_or_else(|| count_runs(&dir), |(_, runs)| runs);
        let question = format!(
            "remove session \"{name}\" ({runs} runs, {} open and {} done tasks, {} notes)? This cannot be undone. [y/N] ",
            s.tasks_open, s.tasks_done, s.notes
        );
        if !ask(&question) {
            return Ok(format!("kept session \"{name}\"\n"));
        }
    }
    fs::remove_dir_all(&dir).map_err(|e| SessionError::new(Refusal::Unwritable, format!("cannot remove session \"{name}\": {e}")))?;
    Ok(format!("removed session \"{name}\"\n"))
}

fn existing(root: &Path, name: &str) -> Result<PathBuf, SessionError> {
    let dir = session_dir(root, name)?;
    if dir.join(SESSION_FILE).exists() || dir.join("store").exists() {
        Ok(dir)
    } else {
        Err(SessionError::new(Refusal::NotFound, format!("no session \"{name}\" in {}", root.display())))
    }
}

fn store_error(name: &str, e: &Error) -> SessionError {
    match e.kind {
        ErrorKind::StoreInUse => SessionError::new(Refusal::InUse, format!("session \"{name}\" is in use by another run")),
        _ => SessionError::new(Refusal::Unwritable, format!("session \"{name}\": {e}")),
    }
}

/// `run-YYYYMMDD-HHMM` (UTC), with `-2`, `-3`, ... when a run in the same minute has it.
fn generated(root: &Path, now: SystemTime) -> Result<(String, PathBuf), SessionError> {
    let t = rfc3339(now);
    let base = format!("run-{}{}{}-{}{}", &t[0..4], &t[5..7], &t[8..10], &t[11..13], &t[14..16]);
    for n in 1..100 {
        let name = if n == 1 { base.clone() } else { format!("{base}-{n}") };
        let dir = session_dir(root, &name)?;
        if !dir.exists() {
            return Ok((name, dir));
        }
    }
    Err(SessionError::new(Refusal::Invalid, format!("too many sessions named {base}: name this one with --session")))
}

/// `session.json`'s created time and run count; `None` when there is none, or it cannot be read
/// (it is written again at the end of the run).
fn read_meta(dir: &Path, name: &str) -> Result<Option<(String, u64)>, SessionError> {
    let Ok(text) = fs::read_to_string(dir.join(SESSION_FILE)) else { return Ok(None) };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        tracing::warn!("session.json of {name} cannot be read; it is written again");
        return Ok(None);
    };
    if v["format"].as_u64().is_some_and(|f| f > FORMAT) {
        return Err(SessionError::new(
            Refusal::Newer,
            format!("session \"{name}\" was saved by a newer version (format {}); update to use it", v["format"]),
        ));
    }
    Ok(Some((v["created"].as_str().unwrap_or("-").to_owned(), v["runs"].as_u64().unwrap_or_else(|| count_runs(dir)))))
}

fn run_lines(dir: &Path) -> Vec<Value> {
    fs::read_to_string(dir.join(RUNS_FILE))
        .map_or_else(|_| Vec::new(), |t| t.lines().filter_map(|l| serde_json::from_str(l).ok()).collect())
}

fn count_runs(dir: &Path) -> u64 {
    run_lines(dir).len() as u64
}

fn last_run(dir: &Path) -> Option<String> {
    run_lines(dir).last().and_then(|r| r["start"].as_str().map(str::to_owned))
}

/// `2026-12-20T09:14:05Z` as `2026-12-20 09:14 UTC`; anything else as it is.
fn short_time(t: &str) -> String {
    match (t.get(..10), t.get(11..16)) {
        (Some(day), Some(time)) if t.ends_with('Z') => format!("{day} {time} UTC"),
        _ => t.to_owned(),
    }
}

/// UTC, to the second: `2026-12-20T09:14:05Z`.
#[must_use]
pub fn rfc3339(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, rest) = (secs / 86_400, secs % 86_400);
    let (y, m, d) = civil(i64::try_from(days).unwrap_or(0));
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rest / 3600, rest % 3600 / 60, rest % 60)
}

/// The date `days` after 1970-01-01 (Howard Hinnant's `civil_from_days`).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let m = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn names_are_lower_case_letters_digits_and_dashes() {
        let root = Path::new("store");
        assert_eq!(session_dir(root, "kitchen-tour-2").unwrap_or_default(), root.join("kitchen-tour-2"));
        for bad in ["", "Kitchen", "a b", "../up", "a_b", "é", &"x".repeat(41)] {
            assert!(session_dir(root, bad).is_err(), "{bad:?}");
        }
        assert!(session_dir(root, &"x".repeat(40)).is_ok());
    }

    #[test]
    fn the_default_store_is_the_platforms_data_folder() {
        let d = default_store();
        assert!(
            d.ends_with(Path::new(if cfg!(any(windows, target_os = "macos")) { "Skydive" } else { "skydive" }).join("sessions")),
            "{d:?}"
        );
    }

    #[test]
    fn times_are_utc() {
        assert_eq!(rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        // 2026-12-20 09:14:05 UTC.
        let t = UNIX_EPOCH + Duration::from_secs(1_797_758_045);
        assert_eq!(rfc3339(t), "2026-12-20T09:14:05Z");
        assert_eq!(short_time("2026-12-20T09:14:05Z"), "2026-12-20 09:14 UTC");
        // A leap day.
        assert_eq!(rfc3339(UNIX_EPOCH + Duration::from_hours(474_768)), "2024-02-29T00:00:00Z");
    }

    #[test]
    fn generated_names_take_the_next_free_number() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let t = UNIX_EPOCH + Duration::from_secs(1_797_758_045);
        let (first, dir) = generated(tmp.path(), t).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(first, "run-20261220-0914");
        fs::create_dir_all(dir).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(generated(tmp.path(), t).map(|(n, _)| n), Ok("run-20261220-0914-2".to_owned()));
    }

    #[test]
    fn refusals_are_typed() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let refusal = |r: Result<Option<Session>, SessionError>| r.map(drop).map_err(|e| e.refusal);
        let req = |session: &str, new: bool| Request { session: Some(session.into()), new, fresh: false, store: Some(tmp.path().into()) };
        assert_eq!(refusal(open(&req("Bad Name", false), UNIX_EPOCH)), Err(Refusal::Invalid));
        assert_eq!(refusal(open(&Request { fresh: true, ..Request::default() }, UNIX_EPOCH)), Err(Refusal::Invalid));

        let held = Store::on(&tmp.path().join("held")).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(refusal(open(&req("held", false), UNIX_EPOCH)), Err(Refusal::InUse));
        drop(held);

        let newer = tmp.path().join("newer");
        fs::create_dir_all(&newer).unwrap_or_else(|e| unreachable!("{e}"));
        fs::write(newer.join(SESSION_FILE), r#"{"format": 99}"#).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(refusal(open(&req("newer", false), UNIX_EPOCH)), Err(Refusal::Newer));

        let file = tmp.path().join("a-file");
        fs::write(&file, b"x").unwrap_or_else(|e| unreachable!("{e}"));
        let in_file = Request { session: Some("t".into()), new: false, fresh: false, store: Some(file) };
        assert_eq!(refusal(open(&in_file, UNIX_EPOCH)), Err(Refusal::Unwritable));

        assert_eq!(show(tmp.path(), "nope").map_err(|e| e.refusal), Err(Refusal::NotFound));
    }

    #[test]
    fn a_run_line_is_not_written_under_another_runs_lock() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let req = Request { session: Some("t".into()), new: false, fresh: false, store: Some(tmp.path().into()) };
        let mut session = open(&req, UNIX_EPOCH).unwrap_or_else(|e| unreachable!("{e}")).unwrap_or_else(|| unreachable!());
        // The call took the store and let it go; another run took the lock meanwhile.
        drop(session.take_store());
        let other = Store::on(&session.dir).unwrap_or_else(|e| unreachable!("{e}"));
        let dir = session.dir.clone();
        let line =
            RunLine { start: UNIX_EPOCH, seconds: 1.0, end_reason: "user_stop".into(), moves: 0, reaction_ms: None, recording: None };
        assert_eq!(session.finish(&line), Ok(()), "a warning, not a failure");
        assert!(!dir.join(RUNS_FILE).exists(), "nothing written while the other run holds the lock");
        drop(other);
    }
}
