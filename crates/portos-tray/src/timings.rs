//! The Call timings window's data (`assets/timings.html`): the calls recorded on this computer and,
//! for one, where its time went. Every number comes from `portos wifedive timeline --json`; the tray
//! reads only the recordings folder's names, file sizes and times (and whether a recording's audio
//! header was finished), never what a recording holds, and does no maths of its own. It writes
//! nothing beside a recording: each answer and its timeline page go to the tray's own cache folder
//! ([`cache_dir`]), kept for the recording's rows' size and time, so a restart reuses them.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use portos_config::Home;
use serde_json::{Value, json};

use crate::portos::{Output, Portos};

/// Recordings, under Wifedive's data folder.
pub const DIR: &str = "recordings";
const INDEX: &str = "index.jsonl";
const MIC: &str = "mic.wav";
/// The page `portos wifedive timeline --out` writes, in the recording's cache folder.
pub const PAGE: &str = "timeline.html";
/// The tray's cache of answers and pages, under the home's cache folder.
pub const CACHE: &str = "tray-timings";
/// A recording's cached answer, beside its page: `{key, answer}`.
const ANSWER: &str = "timings.json";
/// The longest one `portos wifedive timeline` may take; then it is stopped and the call failed.
pub const TIMELINE_WAIT: Duration = Duration::from_secs(60);
/// The command, before the recording's path: errors come as JSON lines too (`PORTOS_ERROR_FORMAT`).
pub(crate) const TIMELINE_ARGS: [&str; 3] = ["--json", "wifedive", "timeline"];
/// A recording whose rows changed this recently and whose audio is not finished is still being
/// written: the recorder writes about once a second, and finishes the audio's header when it stops.
pub const IN_PROGRESS: Duration = Duration::from_secs(30);
/// Where a WAV header holds its data's length, and that header's length.
const WAV_DATA_LEN: usize = 40;
const WAV_HEADER: usize = 44;

/// Wifedive's recordings folder in `home`.
#[must_use]
pub fn dir(home: &Home) -> PathBuf {
    home.instance_data_dir("wifedive").join(DIR)
}

/// The tray's cache of timings in `home`: one folder per recording, named like it.
#[must_use]
pub fn cache_dir(home: &Home) -> PathBuf {
    home.cache_dir().join(CACHE)
}

/// One recording: its folder's name (the UTC time it started, as seconds since 1970), when it started,
/// whether it is still being written, and its rows' size and time, which say when a cached answer is old.
#[derive(Debug, Clone, PartialEq)]
pub struct Recording {
    pub name: String,
    pub start_unix: Option<f64>,
    pub in_progress: bool,
    version: Version,
}

/// A recording's rows' size and time: a cached answer is for one of these.
type Version = (u64, Option<SystemTime>);

/// How a [`Version`] is kept on disk.
fn key(v: &Version) -> Value {
    let modified_ns = v.1.and_then(|m| m.duration_since(UNIX_EPOCH).ok()).and_then(|d| u64::try_from(d.as_nanos()).ok());
    json!({"len": v.0, "modified_ns": modified_ns})
}

impl Recording {
    fn read(path: &Path, now: SystemTime) -> Option<Self> {
        let name = path.file_name()?.to_str()?.to_owned();
        let meta = std::fs::metadata(path.join(INDEX)).ok().filter(std::fs::Metadata::is_file)?;
        let modified = meta.modified().ok();
        let recent = modified.is_some_and(|m| now.duration_since(m).map_or(true, |age| age < IN_PROGRESS));
        let start_unix = name.trim_end_matches('Z').parse::<f64>().ok().filter(|s| s.is_finite());
        Some(Self { name, start_unix, in_progress: recent && !audio_finished(path), version: (meta.len(), modified) })
    }

    #[must_use]
    pub fn state(&self) -> Value {
        json!({"name": self.name, "start_unix": self.start_unix, "in_progress": self.in_progress})
    }
}

/// The recording's microphone audio has its length in its header: the recorder writes it when it stops.
fn audio_finished(dir: &Path) -> bool {
    let mut header = [0u8; WAV_HEADER];
    let read = std::fs::File::open(dir.join(MIC)).and_then(|mut f| f.read_exact(&mut header));
    read.is_ok() && header.get(WAV_DATA_LEN..WAV_HEADER).is_some_and(|len| len != [0; 4])
}

/// The recordings in `dir`, newest first; folders without rows are not recordings.
#[must_use]
pub fn list(dir: &Path, now: SystemTime) -> Vec<Recording> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<Recording> = entries.filter_map(Result::ok).filter_map(|e| Recording::read(&e.path(), now)).collect();
    // Zero-padded seconds: the names sort by time.
    out.sort_by(|a, b| b.name.cmp(&a.name));
    out
}

/// The recording called `name` in `dir`, only if it is one of [`list`]'s: the page names a recording,
/// never a path.
#[must_use]
pub fn find(dir: &Path, name: &str, now: SystemTime) -> Option<Recording> {
    list(dir, now).into_iter().find(|r| r.name == name)
}

fn problem(name: &str, reason: &str, message: &str) -> Value {
    json!({"name": name, "status": "failed", "error": {"reason": reason, "message": message}})
}

/// Why `portos wifedive timeline` failed, for the page: its typed reason and a fixed message, never
/// what it printed (that can name paths).
fn failure(name: &str, o: &Output) -> Value {
    let reason = o
        .stderr
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find_map(|l| l["error"]["reason"].as_str().map(str::to_owned));
    let (reason, message) = match reason.as_deref() {
        Some(r @ "WIFEDIVE_RECORDING_UNREADABLE") => (r, "This recording can’t be read: its rows are missing or damaged."),
        Some(r @ "WIFEDIVE_TIMELINE_UNWRITABLE") => (r, "The timeline page couldn’t be written to the tray’s cache folder."),
        _ => ("TIMELINE_FAILED", "Port OS couldn’t work out this call’s timings."),
    };
    problem(name, reason, message)
}

/// The timeline answers by recording, each kept while its rows stay the same size and time: in memory
/// and in `root` (one folder per recording, with its page and its answer).
#[derive(Debug)]
pub struct Cache {
    root: PathBuf,
    answers: Mutex<HashMap<String, (Version, Value)>>,
    /// One `portos wifedive timeline` at a time: two would write the same page.
    running: Mutex<()>,
    /// The recording being worked out now, which [`Cache::prune`] leaves alone.
    working: Mutex<Option<String>>,
}

impl Cache {
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self { root, answers: Mutex::default(), running: Mutex::default(), working: Mutex::default() }
    }

    /// The answer for `r` if one is cached and still current, in memory or on disk.
    #[must_use]
    pub fn cached(&self, r: &Recording) -> Option<Value> {
        let mut answers = self.answers.lock().ok()?;
        if let Some((_, answer)) = answers.get(&r.name).filter(|(v, _)| *v == r.version) {
            return Some(answer.clone());
        }
        let folder = self.root.join(&r.name);
        let kept: Value = serde_json::from_slice(&std::fs::read(folder.join(ANSWER)).ok()?).ok()?;
        let answer = kept.get("answer").filter(|a| a["status"] == "ready" && kept["key"] == key(&r.version))?.clone();
        if !folder.join(PAGE).is_file() {
            return None;
        }
        answers.insert(r.name.clone(), (r.version, answer.clone()));
        Some(answer)
    }

    /// `{name, status, timeline}` for the page: `status` is `ready` (with `timeline`, the JSON
    /// `portos wifedive timeline --json` printed, less its path), `in_progress` (still being written:
    /// not read), or `failed` (with `error: {reason, message}`).
    pub fn call(&self, portos: &dyn Portos, dir: &Path, r: &Recording) -> Value {
        if r.in_progress {
            return json!({"name": r.name, "status": "in_progress"});
        }
        if let Some(answer) = self.cached(r) {
            return answer;
        }
        let Ok(_one) = self.running.lock() else { return problem(&r.name, "TIMINGS_FAILED", "The timings reader stopped.") };
        // Worked out while this one waited.
        if let Some(answer) = self.cached(r) {
            return answer;
        }
        // Gone while this one waited (Delete my data): no cache folder for it.
        if !dir.join(&r.name).join(INDEX).is_file() {
            return problem(&r.name, "RECORDING_GONE", "This recording is no longer on this computer.");
        }
        let folder = self.root.join(&r.name);
        let _working = Working::start(&self.working, &r.name);
        if std::fs::create_dir_all(&folder).is_err() {
            return problem(&r.name, "TIMINGS_CACHE_UNWRITABLE", "The tray’s cache folder can’t be written.");
        }
        let answer = timeline(portos, &dir.join(&r.name), &folder.join(PAGE), &r.name);
        if answer["status"] == "ready" {
            // Kept for the next start too; a write that fails only means working it out again then.
            let kept = json!({"key": key(&r.version), "answer": answer});
            let part = folder.join(format!("{ANSWER}.part"));
            if std::fs::write(&part, kept.to_string()).and_then(|()| std::fs::rename(&part, folder.join(ANSWER))).is_err() {
                let _ = std::fs::remove_file(&part);
            }
            if let Ok(mut answers) = self.answers.lock() {
                answers.insert(r.name.clone(), (r.version, answer.clone()));
            }
        }
        answer
    }

    /// The timeline page for recording `name` in `dir`, once worked out for its rows as they are.
    #[must_use]
    pub fn page(&self, dir: &Path, name: &str, now: SystemTime) -> Option<PathBuf> {
        let r = find(dir, name, now)?;
        self.cached(&r)?;
        Some(self.root.join(r.name).join(PAGE)).filter(|p| p.is_file())
    }

    /// Drops what is cached for recordings no longer in `recordings` (deleted since), except the one
    /// being worked out now. Never waits for a run.
    pub fn prune(&self, recordings: &[Recording]) {
        let working = self.working.lock().ok().and_then(|w| w.clone());
        let keep = |name: &str| recordings.iter().any(|r| r.name == name) || working.as_deref() == Some(name);
        if let Ok(mut answers) = self.answers.lock() {
            answers.retain(|name, _| keep(name));
        }
        for entry in std::fs::read_dir(&self.root).into_iter().flatten().filter_map(Result::ok) {
            if !entry.file_name().to_str().is_some_and(keep) {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }

    /// Drops everything cached (Delete my data).
    pub fn forget(&self) {
        if let Ok(mut answers) = self.answers.lock() {
            answers.clear();
        }
        let Ok(_one) = self.running.lock() else { return };
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Marks a recording as being worked out until dropped.
struct Working<'a>(&'a Mutex<Option<String>>);

impl<'a> Working<'a> {
    fn start(slot: &'a Mutex<Option<String>>, name: &str) -> Self {
        if let Ok(mut w) = slot.lock() {
            *w = Some(name.to_owned());
        }
        Self(slot)
    }
}

impl Drop for Working<'_> {
    fn drop(&mut self) {
        if let Ok(mut w) = self.0.lock() {
            *w = None;
        }
    }
}

fn timeline(portos: &dyn Portos, path: &Path, page: &Path, name: &str) -> Value {
    let (path, page) = (path.to_string_lossy(), page.to_string_lossy());
    let [json, wifedive, timeline] = TIMELINE_ARGS;
    let o = match portos.run_within(&[json, wifedive, timeline, &path, "--out", &page], TIMELINE_WAIT) {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
            return problem(name, "TIMELINE_TIMED_OUT", "Working out this call’s timings took longer than a minute.");
        }
        Err(_) => return problem(name, "PORTOS_FAILED", "Port OS couldn’t be started to work out the timings."),
    };
    if o.code != 0 {
        return failure(name, &o);
    }
    let mut timeline = o.json();
    let Some(fields) = timeline.as_object_mut() else {
        return problem(name, "PORTOS_FAILED", "`portos wifedive timeline` printed something unexpected.");
    };
    // The page names recordings, never paths.
    fields.remove("path");
    json!({"name": name, "status": "ready", "timeline": timeline})
}

/// What the page asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// The recordings, then each one's timings, newest first.
    Load,
    /// One recording's timings, first.
    Select(String),
    /// Open the recording's full timeline page in the browser.
    Open(String),
}

impl Command {
    #[must_use]
    pub fn parse(body: &str) -> Option<Self> {
        if body == "load" {
            return Some(Self::Load);
        }
        let msg = serde_json::from_str::<Value>(body).ok()?;
        let name = msg["name"].as_str()?.to_owned();
        match msg["cmd"].as_str()? {
            "select" => Some(Self::Select(name)),
            "open" => Some(Self::Open(name)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
