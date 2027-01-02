//! The agent's folder: what it remembers and the log of what happened, as files that outlive the
//! container.
//!
//! ```text
//! history/{model}/00000031-000007/conversation.gz   what the model remembers: run 31, its 7th save
//! history/{model}/00000031-000007/runner.json       tasks, name, last event, checksum
//! history/{model}/00000031-000007/state.json        what the save is, for Port OS; written last
//! events/{session}/00000031-1-40.jsonl              what happened, in order
//! apps/midi/state.json                               the pads and patterns of its MIDI tab
//! apps/messages/state.json                           whom it wrote to last
//! apps/devices/state.json                            the devices it has pinned
//! apps/own/0001-guitar/0003.json and data.json       an app it had made for itself, and what that keeps (super::own)
//! apps/own/uses.json                                 how many were made today, and what they asked this hour
//! notebook/notebook.json and its pictures           what the agent wrote on its Notes tab
//! devices/{endpoint}/macros.json                    the moves and sounds the agent saved for this device
//! devices/{endpoint}/volume.json                    how loud the agent is on it
//! logs/ and traces/                                 for finding out what went wrong (super::records)
//! ```
//!
//! The folder is a mounted storage bucket: it has no locks, the last writer of a file wins, and a
//! file is stored when it is closed. So a run writes only names that start with its own number, always
//! new files, and a save counts only once its `state.json` is there. Port OS deletes old saves,
//! events and records; a run deletes nothing.
//!
//! What a tab keeps and what belongs to a device are the exception: they are kept for good, so their one file
//! is replaced, and a picture that is no longer in the notebook is deleted. The
//! new one is written whole under another name first (see [`crate::macros`]), so a run cut short
//! leaves the old one or the new one, and a file that cannot be read is copied aside, not lost.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use droid_apps::home::Marks;
use droid_apps::midi::{State as Pads, Unread};
use droid_apps::notebook::{Notebook, readable};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use portos_cloud::agent_runs::TaskStatus;
use serde::{Deserialize, Serialize};

use crate::app::MacroFiles;

/// The format this version writes. It reads this one and the one before, once there is one.
const FORMAT: u32 = 1;
/// The longest conversation read back: the model's own store holds no more.
const CONVERSATION_MAX: u64 = 64 * 1024 * 1024;
/// The most events told to a run that carries on.
const RECENT_EVENTS: usize = 30;

const CONVERSATION: &str = "conversation.gz";
const RUNNER: &str = "runner.json";
const STATE: &str = "state.json";
const APPS: &str = "apps";
const MIDI: &str = "apps/midi";
const NOTEBOOK: &str = "notebook";
const NOTEBOOK_FILE: &str = "notebook.json";
/// How the name of a damaged file of a tab starts, before the number of the run that set it aside.
const DAMAGED: &str = "damaged-";

/// `state.json`: what Port OS says about a save (`AgentHistoryEntry`), and nothing else.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry<'a> {
    model_runtime: &'a str,
    run_number: u64,
    number: u64,
    session_id: &'a str,
    size_bytes: u64,
    created_at: &'a str,
}

/// `runner.json`: what a save says besides the conversation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedState {
    pub format_version: u32,
    /// The CRC-32C of the conversation file as it lies there, as cloud storage writes it: big-endian
    /// in base64.
    pub conversation_crc32c: String,
    /// The last event of this run the save covers.
    pub last_event: u64,
    pub tasks: Vec<SavedTask>,
    /// The device was driven and not sent back to its dock.
    #[serde(default)]
    pub away_from_dock: bool,
    /// What the agent wrote about the visit when it hung up. Port OS copies it to the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedTask {
    pub id: String,
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// One thing that happened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub session_id: String,
    pub run_number: u64,
    /// From 1 in each run.
    pub sequence: u64,
    pub occurred_at: String,
    #[serde(rename = "type")]
    pub kind: EventKind,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Command>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EventKind {
    StatusChanged,
    TaskChanged,
    DeviceCommand,
    AgentMessage,
    PersonTookOver,
    HistorySaved,
    HistoryLost,
    Error,
}

/// A message sent to the device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    pub namespace: String,
    pub name: String,
    pub outcome: Outcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Outcome {
    Succeeded,
    Failed,
    Refused,
    OutcomeUnknown,
}

/// The newest save that can be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Save {
    pub run: u64,
    pub state: SavedState,
    /// What the model remembered; `None` when it had not saved anything.
    pub conversation: Option<Vec<u8>>,
}

/// What a run finds in the folder.
#[derive(Debug, Default)]
pub struct Found {
    pub save: Option<Save>,
    /// There are saves, and the newest of them could not be read.
    pub damaged: bool,
}

/// One agent's folder, as one run writes it.
#[derive(Clone)]
pub struct Folder {
    root: PathBuf,
    model: String,
    session: String,
    run: u64,
    /// Saves written so far.
    saves: u64,
}

/// `volume.json`, in percent.
#[derive(Serialize, Deserialize)]
struct Volume {
    volume: u32,
}

impl Folder {
    /// Where it is.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The folder at `root`, for run `run` of the session with ID `session`, on `model`.
    #[must_use]
    pub fn new(root: &Path, model: &str, session: &str, run: u64) -> Folder {
        Folder { root: root.to_owned(), model: model.to_owned(), session: session.to_owned(), run, saves: 0 }
    }

    fn history(&self) -> PathBuf {
        self.root.join("history").join(&self.model)
    }

    /// The newest save another run left that is whole, trying `usable` on each: one it refuses is
    /// passed over as a damaged one is. A save that was never finished is no save.
    pub fn newest(&self, usable: impl Fn(&Save) -> bool) -> Found {
        let mut saves: Vec<(u64, u64, PathBuf)> = entries(&self.history())
            .filter_map(|(name, path)| {
                let (run, number) = name.split_once('-')?;
                Some((run.parse().ok()?, number.parse().ok()?, path))
            })
            .filter(|(run, _, path)| *run != self.run && path.join(STATE).exists())
            .collect();
        saves.sort_unstable();
        let mut found = Found::default();
        for (run, number, path) in saves.into_iter().rev() {
            match read_save(&path, run) {
                Ok(save) if usable(&save) => {
                    found.save = Some(save);
                    break;
                }
                Ok(_) => tracing::warn!(run, number, "a save cannot be used"),
                Err(e) => tracing::warn!(run, number, error = %e, "a save cannot be read"),
            }
            found.damaged = true;
        }
        found
    }

    /// The last events after `save` (or the last of all), oldest first, without the many commands sent to
    /// the device; that a macro was held is told. Files that cannot be read are left out.
    #[must_use]
    pub fn events_after(&self, save: Option<&Save>) -> Vec<Event> {
        let after = save.map_or((0, 0), |s| (s.run, s.state.last_event));
        // Its run and last event are in a file's name.
        let place = |name: &str| {
            let mut parts = name.strip_suffix(".jsonl")?.split('-').map(str::parse::<u64>);
            let (run, _, last) = (parts.next()?.ok()?, parts.next()?.ok()?, parts.next()?.ok()?);
            Some((run, last))
        };
        let mut files: Vec<((u64, u64), PathBuf)> = entries(&self.root.join("events"))
            .flat_map(|(_, session)| entries(&session).collect::<Vec<_>>())
            .filter_map(|(name, file)| Some((place(&name)?, file)))
            .filter(|(place, _)| *place > after && place.0 != self.run)
            .collect();
        files.sort_unstable();
        // From the newest back, and no further than it takes: a day leaves thousands.
        let mut events: Vec<Event> = Vec::new();
        for (_, file) in files.into_iter().rev() {
            if events.len() >= RECENT_EVENTS {
                break;
            }
            let text = fs::read_to_string(file).unwrap_or_default();
            events.extend(
                text.lines()
                    .filter_map(|l| serde_json::from_str::<Event>(l).ok())
                    .filter(|e| (e.run_number, e.sequence) > after && e.command.is_none() && e.kind != EventKind::HistorySaved),
            );
        }
        events.sort_by_key(|e| (e.run_number, e.sequence));
        events.split_off(events.len().saturating_sub(RECENT_EVENTS))
    }

    /// Writes a save made at `created_at`: the file that makes it count comes last.
    ///
    /// # Errors
    /// A file could not be written. The save does not count, and the next one uses another number.
    pub fn save(&mut self, mut state: SavedState, conversation: Option<&[u8]>, created_at: &str) -> io::Result<()> {
        self.saves += 1;
        let dir = self.history().join(format!("{:08}-{:06}", self.run, self.saves));
        fs::create_dir_all(&dir)?;
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(conversation.unwrap_or_default())?;
        let gz = gz.finish()?;
        state.format_version = FORMAT;
        state.conversation_crc32c = checksum(&gz);
        let entry = Entry {
            model_runtime: &self.model,
            run_number: self.run,
            number: self.saves,
            session_id: &self.session,
            size_bytes: gz.len() as u64,
            created_at,
        };
        write_new(&dir.join(CONVERSATION), &gz)?;
        write_new(&dir.join(RUNNER), &serde_json::to_vec(&state)?)?;
        write_new(&dir.join(STATE), &serde_json::to_vec(&entry)?)
    }

    /// Where what belongs to the device with ID `endpoint` is kept, whichever agent session drives
    /// it: the macros. Makes the folder; without it a macro lasts for the run and the panel says it
    /// could not be saved.
    #[must_use]
    pub fn device(&self, endpoint: &str) -> MacroFiles {
        let dir = self.root.join("devices").join(last_part(endpoint));
        if let Err(e) = fs::create_dir_all(&dir) {
            tracing::warn!(error = %e, "the device's folder could not be made");
        }
        MacroFiles { own: Some(dir.join("macros.json")), shared: None }
    }

    fn volume_file(&self, endpoint: &str) -> PathBuf {
        self.root.join("devices").join(last_part(endpoint)).join("volume.json")
    }

    /// How loud the agent is on the device with ID `endpoint`, in percent: all there is when nothing readable says so.
    #[must_use]
    pub fn volume(&self, endpoint: &str) -> u32 {
        let kept = fs::read(self.volume_file(endpoint)).ok().and_then(|text| serde_json::from_slice::<Volume>(&text).ok());
        kept.map_or(100, |kept| kept.volume.min(100))
    }

    /// Writes it.
    ///
    /// # Errors
    /// The file could not be written. The one that was there stands.
    pub fn save_volume(&self, endpoint: &str, volume: u32) -> io::Result<()> {
        droid_apps::files::write(&self.volume_file(endpoint), &serde_json::to_vec(&Volume { volume })?)
    }

    /// When this session wrote its first event, in an earlier run; `None` in its first.
    #[must_use]
    pub fn session_began(&self) -> Option<String> {
        let place = |name: &str| {
            let mut parts = name.strip_suffix(".jsonl")?.split('-').map(str::parse::<u64>);
            Some((parts.next()?.ok()?, parts.next()?.ok()?))
        };
        let dir = self.root.join("events").join(last_part(&self.session));
        let (first, file) = entries(&dir).filter_map(|(name, file)| Some((place(&name)?, file))).min()?;
        let text = fs::read_to_string(file).ok().filter(|_| first.0 != self.run)?;
        serde_json::from_str::<Event>(text.lines().next()?).ok().map(|e| e.occurred_at)
    }

    fn set_aside(&self, file: &Path) -> io::Result<()> {
        fs::rename(file, file.with_file_name(format!("{DAMAGED}{:08}.json", self.run)))
    }

    /// The pads and patterns of the MIDI tab. A damaged file is set aside and the kit taken that every droid
    /// begins with; `true` then.
    ///
    /// # Errors
    /// The folder cannot be read, or a newer version wrote the file. Nothing is to be written in this run: it
    /// would replace what is there.
    pub fn midi(&self) -> io::Result<(Pads, bool)> {
        let file = self.root.join(MIDI).join(STATE);
        let text = match fs::read(&file) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Pads::default(), false)),
            Err(e) => return Err(e),
        };
        match Pads::read(&text) {
            Ok(pads) => Ok((pads, false)),
            Err(Unread::Newer) => Err(io::Error::other("a newer version wrote it")),
            Err(Unread::Damaged) => self.set_aside(&file).map(|()| (Pads::default(), true)),
        }
    }

    /// Writes them.
    ///
    /// # Errors
    /// The file could not be written. The one that was there stands.
    pub fn save_midi(&self, pads: &Pads) -> io::Result<()> {
        let dir = self.root.join(MIDI);
        fs::create_dir_all(&dir)?;
        droid_apps::files::write(&dir.join(STATE), &pads.write())
    }

    /// What the tab `app` keeps: `messages` or `devices`. A damaged file is set aside.
    ///
    /// # Errors
    /// As [`Folder::midi`].
    pub fn marks(&self, app: &str) -> io::Result<Marks> {
        let file = self.root.join(APPS).join(app).join(STATE);
        let text = match fs::read(&file) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Marks::default()),
            Err(e) => return Err(e),
        };
        match Marks::read(&text) {
            Ok(marks) => Ok(marks),
            Err(Unread::Newer) => Err(io::Error::other("a newer version wrote it")),
            Err(Unread::Damaged) => self.set_aside(&file).map(|()| Marks::default()),
        }
    }

    /// Writes it.
    ///
    /// # Errors
    /// The file could not be written. The one that was there stands.
    pub fn save_marks(&self, app: &str, marks: &Marks) -> io::Result<()> {
        let dir = self.root.join(APPS).join(app);
        fs::create_dir_all(&dir)?;
        droid_apps::files::write(&dir.join(STATE), &marks.write()?)
    }

    /// The agent's notebook, with its pictures copied to `local`. One that is damaged is set aside and an
    /// empty one taken; `true` then.
    ///
    /// # Errors
    /// The folder cannot be read. There is to be no notebook in this run: writing an empty one would
    /// replace what is there.
    pub fn notebook(&self, local: &Path) -> io::Result<(Notebook, bool)> {
        fs::create_dir_all(local)?;
        let dir = self.root.join(NOTEBOOK);
        let file = dir.join(NOTEBOOK_FILE);
        let text = match fs::read(&file) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Notebook::default(), false)),
            Err(e) => return Err(e),
        };
        let Some(mut book) = serde_json::from_slice::<Notebook>(&text).ok().filter(|b| b.page_index < b.pages()) else {
            self.set_aside(&file)?;
            return Ok((Notebook::default(), true));
        };
        for name in book.pictures.iter().filter(|name| is_picture(name)) {
            match fs::read(dir.join(name)) {
                Ok(bytes) => fs::write(local.join(name), bytes)?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        book.tidy(|name, _| !readable(local, name));
        Ok((book, false))
    }

    /// Writes the agent's notebook, whose pictures are in `local`, and deletes the pictures it no longer
    /// has: not while there is a damaged notebook, which may have them.
    ///
    /// # Errors
    /// A file could not be written. The notebook that was there stands.
    pub fn save_notebook(&self, book: &Notebook, local: &Path) -> io::Result<()> {
        let dir = self.root.join(NOTEBOOK);
        fs::create_dir_all(&dir)?;
        let there: Vec<(String, PathBuf)> = entries(&dir).collect();
        for name in book.pictures.iter().filter(|name| there.iter().all(|(n, _)| n != *name)) {
            write_new(&dir.join(name), &fs::read(local.join(name))?)?;
        }
        droid_apps::files::write(&dir.join(NOTEBOOK_FILE), &serde_json::to_vec(book)?)?;
        if there.iter().any(|(name, _)| name.starts_with(DAMAGED)) {
            return Ok(());
        }
        for (name, path) in there {
            if is_picture(&name)
                && !book.pictures.contains(&name)
                && let Err(e) = fs::remove_file(path)
            {
                tracing::warn!(error = %e, "a picture of the notebook could not be deleted");
            }
        }
        Ok(())
    }

    /// Writes `events`, which follow each other, as one file.
    ///
    /// # Errors
    /// The file could not be written.
    pub fn write_events(&self, events: &[Event]) -> io::Result<()> {
        let (Some(first), Some(last)) = (events.first(), events.last()) else { return Ok(()) };
        let mut text = Vec::new();
        for event in events {
            serde_json::to_writer(&mut text, event)?;
            text.push(b'\n');
        }
        let dir = self.root.join("events").join(last_part(&self.session));
        fs::create_dir_all(&dir)?;
        write_new(&dir.join(format!("{:08}-{}-{}.jsonl", self.run, first.sequence, last.sequence)), &text)
    }

    /// Writes `bytes` as piece `part` of this run's `what` in this session, a file that ends in `ending`.
    ///
    /// # Errors
    /// The file could not be written; `AlreadyExists` when it is there.
    pub fn write_piece(&self, what: &str, part: u32, ending: &str, bytes: &[u8]) -> io::Result<()> {
        let dir = self.root.join(what).join(last_part(&self.session));
        // A file in its place is `AlreadyExists` too, on Windows at any level, and is not the piece.
        fs::create_dir_all(&dir).map_err(io::Error::other)?;
        write_new(&dir.join(format!("{:08}-{part:04}.{ending}", self.run)), bytes)
    }
}

/// Whether `name` is a picture file's, and nothing that leads elsewhere.
fn is_picture(name: &str) -> bool {
    let path = Path::new(name);
    path.extension() == Some("png".as_ref()) && path.file_name() == Some(name.as_ref())
}

/// The last part of an ID, which a folder is named after.
pub(super) fn last_part(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or_default()
}

/// Writes a file that was not there, and closes it: only then has the bucket got it. One that fails
/// half way is taken away again if possible, so the same name can be tried again.
fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if written.is_err() {
        let _ = fs::remove_file(path);
    }
    written
}

/// What `dir` holds, by name; nothing when it is not there.
fn entries(dir: &Path) -> impl Iterator<Item = (String, PathBuf)> {
    fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| Some((e.file_name().into_string().ok()?, e.path())))
}

fn read_save(dir: &Path, run: u64) -> io::Result<Save> {
    let bad = |why: &'static str| io::Error::new(io::ErrorKind::InvalidData, why);
    let state: SavedState = serde_json::from_slice(&fs::read(dir.join(RUNNER))?)?;
    if state.format_version != FORMAT {
        return Err(bad("another format"));
    }
    let mut gz = Vec::new();
    File::open(dir.join(CONVERSATION))?.take(CONVERSATION_MAX).read_to_end(&mut gz)?;
    if checksum(&gz) != state.conversation_crc32c {
        return Err(bad("the checksum does not match"));
    }
    let mut conversation = Vec::new();
    GzDecoder::new(gz.as_slice()).take(CONVERSATION_MAX + 1).read_to_end(&mut conversation)?;
    if conversation.len() as u64 > CONVERSATION_MAX {
        return Err(bad("too long"));
    }
    Ok(Save { run, state, conversation: (!conversation.is_empty()).then_some(conversation) })
}

/// A CRC-32C as cloud storage writes it.
fn checksum(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(crc32c(bytes).to_be_bytes())
}

/// CRC-32C (Castagnoli), a byte at a time.
fn crc32c(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            #[allow(clippy::cast_possible_truncation)] // below 256
            let mut c = i as u32;
            let mut bit = 0;
            while bit < 8 {
                c = if c & 1 == 1 { (c >> 1) ^ 0x82F6_3B78 } else { c >> 1 };
                bit += 1;
            }
            table[i] = c;
            i += 1;
        }
        table
    };
    !bytes.iter().fold(!0u32, |crc, b| (crc >> 8) ^ TABLE[usize::from(crc.to_le_bytes()[0] ^ b)])
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "port1/principals/p/agent-sessions/s1";
    const AT: &str = "2026-12-24T18:05:00Z";

    fn folder(root: &Path, run: u64) -> Folder {
        Folder::new(root, "SKYDIVE", SESSION, run)
    }

    fn state(last_event: u64) -> SavedState {
        SavedState {
            last_event,
            tasks: vec![SavedTask { id: "t-88".into(), status: TaskStatus::Done, note: Some("Cleaned it.".into()) }],
            ..SavedState::default()
        }
    }

    fn event(run: u64, sequence: u64, kind: EventKind) -> Event {
        Event {
            session_id: SESSION.into(),
            run_number: run,
            sequence,
            occurred_at: AT.into(),
            kind,
            summary: format!("{run}.{sequence}"),
            task_id: None,
            command: None,
        }
    }

    #[test]
    fn the_checksum_is_the_one_cloud_storage_gives() {
        assert_eq!(crc32c(b"123456789"), 0xE306_9283, "the standard check value");
        assert_eq!(checksum(b"123456789"), "4waSgw==");
    }

    #[test]
    fn a_save_is_read_back_by_the_next_run_and_lies_where_the_api_looks() {
        let tmp = tempfile::tempdir().unwrap();
        let mut first = folder(tmp.path(), 30);
        first.save(state(3), Some(b"old"), AT).unwrap();
        first.save(state(97), Some(b"the conversation"), AT).unwrap();
        let dir = tmp.path().join("history/SKYDIVE/00000030-000002");
        let read = |name: &str| serde_json::from_slice::<serde_json::Value>(&fs::read(dir.join(name)).unwrap()).unwrap();
        let size = fs::metadata(dir.join("conversation.gz")).unwrap().len();
        assert_eq!(
            read("state.json"),
            serde_json::json!({"modelRuntime": "SKYDIVE", "runNumber": 30, "number": 2, "sessionId": SESSION, "sizeBytes": size, "createdAt": AT}),
            "Port OS takes these and no others"
        );
        let json = read("runner.json");
        assert_eq!((json["formatVersion"].as_u64(), json["lastEvent"].as_u64()), (Some(1), Some(97)));
        assert_eq!(json["tasks"][0], serde_json::json!({"id": "t-88", "status": "DONE", "note": "Cleaned it."}));

        let found = folder(tmp.path(), 31).newest(|_| true);
        let save = found.save.unwrap();
        assert_eq!((save.run, save.state.last_event, save.conversation.as_deref()), (30, 97, Some(b"the conversation".as_slice())));
        assert!(!found.damaged);
    }

    #[test]
    fn the_volume_is_kept_for_each_device_and_one_that_cannot_be_read_is_full() {
        let tmp = tempfile::tempdir().unwrap();
        let run = folder(tmp.path(), 5);
        let there = |endpoint: &str| run.volume(endpoint);
        assert_eq!(there("port1/endpoints/e1"), 100);
        assert!(run.device("port1/endpoints/e1").own.is_some());
        run.save_volume("port1/endpoints/e1", 30).unwrap();
        assert_eq!((there("port1/endpoints/e1"), there("port1/endpoints/e2")), (30, 100));
        fs::write(tmp.path().join("devices/e1/volume.json"), "{\"volume\":").unwrap();
        assert_eq!(there("port1/endpoints/e1"), 100);
    }

    #[test]
    fn what_a_tab_marks_is_kept_and_a_file_that_cannot_be_read_is_not_lost() {
        let tmp = tempfile::tempdir().unwrap();
        let run = folder(tmp.path(), 5);
        let mut marks = run.marks("devices").unwrap();
        assert_eq!(marks, Marks::default());
        marks.marked = vec!["lamp".into()];
        run.save_marks("devices", &marks).unwrap();
        assert_eq!((run.marks("devices").unwrap(), run.marks("messages").unwrap()), (marks, Marks::default()));
        let file = tmp.path().join("apps/devices/state.json");
        fs::write(&file, r#"{"version": 2, "marked": []}"#).unwrap();
        assert!(run.marks("devices").is_err() && file.exists(), "a newer version wrote it");
        fs::write(&file, "{").unwrap();
        assert_eq!(run.marks("devices").unwrap(), Marks::default());
        assert!(tmp.path().join("apps/devices/damaged-00000005.json").exists());
    }

    #[test]
    fn a_session_began_with_its_first_event_whichever_run_wrote_it() {
        let tmp = tempfile::tempdir().unwrap();
        let event = |run, sequence, at: &str| Event { occurred_at: at.into(), ..event(run, sequence, EventKind::Error) };
        let first = folder(tmp.path(), 9);
        assert_eq!(first.session_began(), None);
        first.write_events(&[event(9, 1, "first"), event(9, 2, "second")]).unwrap();
        first.write_events(&[event(9, 3, "third")]).unwrap();
        assert_eq!(first.session_began(), None, "this run began it");
        folder(tmp.path(), 10).write_events(&[event(10, 1, "later")]).unwrap();
        assert_eq!(folder(tmp.path(), 11).session_began().as_deref(), Some("first"));
    }

    #[test]
    fn a_damaged_or_half_written_save_gives_way_to_the_one_before() {
        let tmp = tempfile::tempdir().unwrap();
        let mut run = folder(tmp.path(), 5);
        run.save(state(1), Some(b"good"), AT).unwrap();
        run.save(state(2), Some(b"flipped"), AT).unwrap();
        run.save(state(3), Some(b"no state"), AT).unwrap();
        let file = |save: u32, name: &str| tmp.path().join(format!("history/SKYDIVE/00000005-00000{save}")).join(name);
        let mut gz = fs::read(file(2, "conversation.gz")).unwrap();
        gz[12] ^= 1;
        fs::write(file(2, "conversation.gz"), gz).unwrap();
        fs::remove_file(file(3, "state.json")).unwrap();
        let found = folder(tmp.path(), 6).newest(|_| true);
        assert_eq!(found.save.unwrap().state.last_event, 1);
        assert!(found.damaged);

        let none = folder(tmp.path(), 6).newest(|_| false);
        assert!(none.save.is_none() && none.damaged, "a model that takes none of them has lost its memory");
        assert!(!folder(&tmp.path().join("new"), 1).newest(|_| true).damaged, "a new agent has not");
    }

    #[test]
    fn a_save_without_a_conversation_still_carries_the_tasks() {
        let tmp = tempfile::tempdir().unwrap();
        folder(tmp.path(), 1).save(state(4), None, AT).unwrap();
        let save = folder(tmp.path(), 2).newest(|_| true).save.unwrap();
        assert_eq!((save.conversation, save.state.tasks.len()), (None, 1));
    }

    #[test]
    fn events_go_in_files_named_by_their_numbers_and_the_next_run_reads_those_after_the_save() {
        let tmp = tempfile::tempdir().unwrap();
        let mut old = folder(tmp.path(), 7);
        old.write_events(&[event(7, 1, EventKind::StatusChanged), event(7, 2, EventKind::TaskChanged)]).unwrap();
        old.save(state(2), None, AT).unwrap();
        let command = Command { namespace: "camera".into(), name: "step-ptz".into(), outcome: Outcome::Succeeded, code: None };
        let sent = Event { command: Some(command), ..event(7, 3, EventKind::DeviceCommand) };
        old.write_events(&[sent, event(7, 4, EventKind::DeviceCommand)]).unwrap();
        old.write_events(&[]).unwrap();
        assert!(tmp.path().join("events/s1/00000007-3-4.jsonl").exists());
        assert!(old.write_events(&[event(7, 3, EventKind::Error), event(7, 4, EventKind::Error)]).is_err(), "never written over");
        folder(tmp.path(), 8).write_events(&[event(8, 1, EventKind::Error)]).unwrap();
        let new = folder(tmp.path(), 9);
        let save = new.newest(|_| true).save;
        let told: Vec<String> = new.events_after(save.as_ref()).into_iter().map(|e| e.summary).collect();
        assert_eq!(told, ["7.4", "8.1"], "the end of a hold, and no single command");
    }
}
