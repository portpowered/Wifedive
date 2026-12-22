//! The held-input file (wire Task 19, release table "worker process killed/crashed"): what the real
//! desktop holds down because of this worker, mirrored to `<data>/skydive-held.json`, so a worker
//! that was killed (where no `Drop` or panic hook runs) has it released by the next one, when it
//! starts and before its first call. The call itself is not resumed (CX C9).
//!
//! [`LedgerSink`] wraps the real sink and tracks what is down at the OS level: keys, characters
//! held by their key, mouse buttons. It writes the file when that changes (before a down is sent,
//! after an up), in place through a handle it keeps open: a click's down waits about 2 µs for it.
//! A new file and a rename per change took 0.8 to 1 ms on the development machine, and a live
//! call's clicks waited about 16 ms more than its moves before their first input (a scanner may
//! look at each new file). When nothing is down the file lists nothing; the sink removes it when
//! it ends. [`release_stale`] sends the ups the file lists and removes it. The file holds virtual-key
//! codes, characters and button names only.

use std::fs;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use portos_desktop_contract::keys::Key;
use portos_skydive_input::command::Button;
use portos_skydive_input::coords::ScreenPx;
use portos_skydive_input::sink::{Axis, InputSink, KeyPhase, SinkError};
use serde_json::{Value, json};

/// The file's name in the instance's data directory.
pub const FILE_NAME: &str = "skydive-held.json";
/// The file a call writes and removes at its start, to learn whether the data directory can be written.
const PROBE_NAME: &str = "skydive-probe.tmp";
/// Tries of a write (a virus scanner or an indexer may hold the file a moment), and the wait between.
const TRIES: u32 = 3;
const TRY_GAP: Duration = Duration::from_millis(10);

/// Runs `f` up to [`TRIES`] times, [`TRY_GAP`] apart (about 30 ms in all), until it succeeds.
///
/// # Errors
/// The last try's error.
pub(crate) fn retried<T>(mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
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

/// Whether files can be written in `data_dir`: one is written and removed. A call on the real
/// desktop checks this first, so the held-input file never fails mid-call.
///
/// # Errors
/// The directory cannot be written.
pub fn check_dir(data_dir: &Path) -> io::Result<()> {
    let probe = data_dir.join(PROBE_NAME);
    retried(|| fs::write(&probe, b"probe"))?;
    retried(|| fs::remove_file(&probe))
}

/// Where the held-input file of one instance lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldFile {
    path: PathBuf,
}

/// What is down: keys by virtual-key code, characters held by their key, buttons.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Held {
    pub keys: Vec<Key>,
    pub chars: Vec<char>,
    pub buttons: Vec<Button>,
}

impl Held {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.chars.is_empty() && self.buttons.is_empty()
    }

    fn to_json(&self) -> Value {
        json!({
            "keys": self.keys.iter().map(|k| json!({"vk": k.vk, "extended": k.extended})).collect::<Vec<_>>(),
            "chars": self.chars.iter().map(char::to_string).collect::<Vec<_>>(),
            "buttons": self.buttons.iter().map(|b| button_name(*b)).collect::<Vec<_>>(),
        })
    }

    /// Reads what a file lists; what it cannot read is left out.
    fn from_json(v: &Value) -> Self {
        let list = |k: &str| v.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
        let keys = list("keys")
            .iter()
            .filter_map(|k| {
                let vk = u16::try_from(k.get("vk")?.as_u64()?).ok()?;
                Some(Key { vk, extended: k.get("extended").and_then(Value::as_bool).unwrap_or(false) })
            })
            .collect();
        let chars = list("chars").iter().filter_map(|c| one_char(c.as_str()?)).collect();
        let buttons = list("buttons").iter().filter_map(|b| Button::from_name(b.as_str()?)).collect();
        Self { keys, chars, buttons }
    }
}

fn one_char(s: &str) -> Option<char> {
    let mut it = s.chars();
    let c = it.next()?;
    it.next().is_none().then_some(c)
}

const fn button_name(b: Button) -> &'static str {
    match b {
        Button::Left => "left",
        Button::Right => "right",
        Button::Middle => "middle",
    }
}

impl HeldFile {
    /// The file in `data_dir`.
    #[must_use]
    pub fn in_dir(data_dir: &Path) -> Self {
        Self { path: data_dir.join(FILE_NAME) }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// What the file lists; `None` when there is no file. A file that cannot be read as JSON lists
    /// nothing.
    #[must_use]
    pub fn read(&self) -> Option<Held> {
        let text = fs::read_to_string(&self.path).ok()?;
        Some(serde_json::from_str::<Value>(&text).map_or_default(|v| Held::from_json(&v)))
    }

    /// Writes `held` (through a temporary file renamed over it, so a reader never sees half of
    /// it), or removes the file when nothing is held.
    ///
    /// # Errors
    /// The file could not be written or removed.
    pub fn write(&self, held: &Held) -> io::Result<()> {
        if held.is_empty() {
            return self.remove();
        }
        let tmp = self.path.with_extension("json.tmp");
        let text = held.to_json().to_string();
        retried(|| {
            fs::write(&tmp, &text)?;
            fs::rename(&tmp, &self.path)
        })
    }

    /// Removes the file; one that is not there is fine.
    ///
    /// # Errors
    /// It is there and could not be removed.
    pub fn remove(&self) -> io::Result<()> {
        match fs::remove_file(&self.path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// Releases what a killed worker left held: the ups for every button, character and key the file
/// lists (in that order), then removes the file. Returns how many ups were sent; 0 when there was
/// no file. An up the sink refuses is skipped: the file goes either way, so a desktop that cannot
/// take input (a secure desktop) does not keep it for ever.
pub fn release_stale(file: &HeldFile, sink: &mut dyn InputSink) -> usize {
    let Some(held) = file.read() else { return 0 };
    let mut sent = 0;
    for b in held.buttons.iter().rev() {
        sent += usize::from(sink.button(*b, false).is_ok());
    }
    for c in held.chars.iter().rev() {
        sent += usize::from(sink.char_key(*c, KeyPhase::Up).is_ok());
    }
    for k in held.keys.iter().rev() {
        sent += usize::from(sink.key(*k, false).is_ok());
    }
    if file.remove().is_err() {
        tracing::warn!("skydive: the held-input file could not be removed after its release");
    }
    tracing::info!("skydive: released {sent} held inputs a previous worker left");
    sent
}

/// The held-input file, open for writing in place. A write never shortens it: a shorter list is
/// padded with spaces, which JSON allows after the value, so the file is always one whole list
/// (the last one written) and no write has to truncate.
struct Live {
    file: fs::File,
    /// The longest text written so far.
    len: usize,
}

impl Live {
    fn open(path: &Path) -> io::Result<Self> {
        let file = fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
        let len = usize::try_from(file.metadata()?.len()).unwrap_or(usize::MAX);
        Ok(Self { file, len })
    }

    fn overwrite(&mut self, text: &str) -> io::Result<()> {
        let mut bytes = text.as_bytes().to_vec();
        if bytes.len() < self.len {
            bytes.resize(self.len, b' ');
        }
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&bytes)?;
        self.len = bytes.len();
        Ok(())
    }
}

/// A sink whose downs are mirrored to the held-input file.
pub struct LedgerSink<S> {
    inner: S,
    file: HeldFile,
    held: Held,
    persisted: Duration,
    /// The file, once a down has written it.
    live: Option<Live>,
}

impl<S: InputSink> LedgerSink<S> {
    /// Wraps `inner`. Whatever `file` still lists (a worker killed before this one) is released
    /// first.
    pub fn new(mut inner: S, file: HeldFile) -> Self {
        release_stale(&file, &mut inner);
        Self { inner, file, held: Held::default(), persisted: Duration::ZERO, live: None }
    }

    /// What is down now, as the file says it.
    #[must_use]
    pub fn held(&self) -> &Held {
        &self.held
    }

    /// Writes what is held in place. A failed write drops the handle and tries again on a fresh
    /// one ([`retried`]), so an error costs time only when there is one.
    fn write_live(&mut self) -> io::Result<()> {
        let text = self.held.to_json().to_string();
        if let Some(live) = self.live.as_mut()
            && live.overwrite(&text).is_ok()
        {
            return Ok(());
        }
        self.live = None;
        let path = self.file.path().to_owned();
        let live = retried(|| {
            let mut live = Live::open(&path)?;
            live.overwrite(&text)?;
            Ok(live)
        })?;
        self.live = Some(live);
        Ok(())
    }

    fn save(&mut self) -> Result<(), SinkError> {
        let started = std::time::Instant::now();
        let written = self.write_live();
        self.persisted += started.elapsed();
        written.map_err(|_| {
            tracing::warn!("skydive: the held-input file could not be written");
            SinkError("the held-input file could not be written, so nothing was pressed".to_owned())
        })
    }

    /// Records `item` down (`true`) or up, saving the file when that changes what is held. A down
    /// is saved before it is sent, an up after: the file never misses something down. A down the
    /// file cannot record is not sent (fail closed: a crash then could leave it held for good).
    fn track<T: PartialEq + Copy>(
        &mut self,
        pick: fn(&mut Held) -> &mut Vec<T>,
        item: T,
        down: bool,
        send: impl FnOnce(&mut S) -> Result<(), SinkError>,
    ) -> Result<(), SinkError> {
        let list = pick(&mut self.held);
        let had = list.contains(&item);
        if down && !had {
            list.push(item);
            if let Err(e) = self.save() {
                pick(&mut self.held).retain(|x| *x != item);
                return Err(e);
            }
        }
        let sent = send(&mut self.inner);
        let gone = !down || (sent.is_err() && !had);
        let list = pick(&mut self.held);
        if gone && let Some(i) = list.iter().position(|x| *x == item) {
            list.remove(i);
            // An up is sent whatever the file says; a stale entry only sends a spare up next start.
            let _ = self.save();
        }
        sent
    }
}

impl<S> Drop for LedgerSink<S> {
    /// Nothing held: the file it wrote goes. Something still held (the sink ends without its ups):
    /// the file stays, so the next start lets it go.
    fn drop(&mut self) {
        let wrote = self.live.take().is_some();
        if wrote && self.held.is_empty() && self.file.remove().is_err() {
            tracing::warn!("skydive: the held-input file could not be removed");
        }
    }
}

impl<S: InputSink> InputSink for LedgerSink<S> {
    fn native_timing(&self) -> bool {
        self.inner.native_timing()
    }

    fn take_ledger_time(&mut self) -> Duration {
        std::mem::take(&mut self.persisted)
    }

    fn cursor(&mut self) -> Option<ScreenPx> {
        self.inner.cursor()
    }

    fn move_to(&mut self, p: ScreenPx) -> Result<(), SinkError> {
        self.inner.move_to(p)
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), SinkError> {
        self.track(|h| &mut h.buttons, button, down, |s| s.button(button, down))
    }

    fn wheel(&mut self, axis: Axis, delta: i32) -> Result<(), SinkError> {
        self.inner.wheel(axis, delta)
    }

    fn key(&mut self, key: Key, down: bool) -> Result<(), SinkError> {
        self.track(|h| &mut h.keys, key, down, |s| s.key(key, down))
    }

    fn char_key(&mut self, ch: char, phase: KeyPhase) -> Result<(), SinkError> {
        match phase {
            KeyPhase::Tap => self.inner.char_key(ch, phase),
            KeyPhase::Down => self.track(|h| &mut h.chars, ch, true, |s| s.char_key(ch, phase)),
            KeyPhase::Up => self.track(|h| &mut h.chars, ch, false, |s| s.char_key(ch, phase)),
        }
    }

    fn text(&mut self, text: &str) -> Result<(), SinkError> {
        self.inner.text(text)
    }

    fn pause(&mut self, d: Duration) {
        self.inner.pause(d);
    }
}
