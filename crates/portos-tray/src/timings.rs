//! The Call timings window's data (`assets/timings.html`): the calls recorded on this computer and,
//! for one, where its time went. Every number comes from `portos wifedive timeline --json`; the tray
//! reads only the recordings folder's names, file sizes and times (and whether a recording's audio
//! header was finished), never what a recording holds, and does no maths of its own.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use portos_config::Home;
use serde_json::{Value, json};

use crate::portos::Portos;

/// Recordings, under Wifedive's data folder.
pub const DIR: &str = "recordings";
const INDEX: &str = "index.jsonl";
const MIC: &str = "mic.wav";
/// The page `portos wifedive timeline` writes beside the recording.
pub const PAGE: &str = "timeline.html";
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

/// The timeline answers by recording, each kept while its rows stay the same size and time.
#[derive(Debug, Default)]
pub struct Cache {
    answers: Mutex<HashMap<String, (Version, Value)>>,
    /// One `portos wifedive timeline` at a time: two would write the same page.
    running: Mutex<()>,
}

impl Cache {
    /// The answer for `r` if one is cached and still current.
    #[must_use]
    pub fn cached(&self, r: &Recording) -> Option<Value> {
        let answers = self.answers.lock().ok()?;
        answers.get(&r.name).filter(|(v, _)| *v == r.version).map(|(_, a)| a.clone())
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
        let Ok(_one) = self.running.lock() else { return problem(&r.name, "TIMINGS_FAILED", "the timings reader stopped") };
        // Worked out while this one waited.
        if let Some(answer) = self.cached(r) {
            return answer;
        }
        let answer = timeline(portos, &dir.join(&r.name), &r.name);
        if answer["status"] == "ready"
            && let Ok(mut answers) = self.answers.lock()
        {
            answers.insert(r.name.clone(), (r.version, answer.clone()));
        }
        answer
    }
}

fn timeline(portos: &dyn Portos, path: &Path, name: &str) -> Value {
    let path = path.to_string_lossy();
    let o = match portos.run(&["--json", "wifedive", "timeline", &path]) {
        Ok(o) => o,
        Err(e) => return problem(name, "PORTOS_FAILED", &format!("cannot run portos: {e}")),
    };
    if o.code != 0 {
        return problem(name, "TIMELINE_FAILED", &o.message());
    }
    let mut timeline = o.json();
    let Some(fields) = timeline.as_object_mut() else {
        return problem(name, "PORTOS_FAILED", "`portos wifedive timeline` printed something unexpected");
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

/// The page to open for recording `name`: its timeline page, once `portos wifedive timeline` wrote it.
#[must_use]
pub fn page(dir: &Path, name: &str, now: SystemTime) -> Option<PathBuf> {
    let r = find(dir, name, now)?;
    Some(dir.join(r.name).join(PAGE)).filter(|p| p.is_file())
}

#[cfg(test)]
mod tests;
