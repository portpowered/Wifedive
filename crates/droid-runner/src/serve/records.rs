//! What a run leaves for people who want to know what went wrong: its log and its trace, in pieces in
//! the agent's folder. What the model saw and heard is there too ([`super::recording`]).
//!
//! ```text
//! logs/{session}/00000031-0001.jsonl     the runner's log: warnings, errors, crashes and how it ended
//! traces/{session}/00000031-0001.jsonl   what the model was told and did, and each move (crate::timeline)
//! ```
//!
//! Every line has the time of day (`at`), as the events have. Every line has gone through the log's
//! redactor. Pieces are whole new files, so a run cut short loses only what came after the last one.
//!
//! None of this may hold up the run or the device. It is gathered in memory, no more than so much, and
//! written on a thread of its own: a folder that hangs costs the lines, not the run.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use droid_model::{Sent, Size, Stop};
use serde_json::{Value, json};

use super::env::RunEnv;
use super::folder::Folder;
use super::recording::{Heard, Recording};
use crate::log::{Log, day_stamp, wall_now};
use crate::timeline::Timeline;

const LOGS: &str = "logs";
const TRACES: &str = "traces";
const RECORDINGS: &str = "recordings";
/// How long the last lines and pictures are waited for, and how long after the container was told to stop
/// it is left all the same: it has ten seconds.
const LAST: Duration = Duration::from_secs(20);
const LEAVE_BY: Duration = Duration::from_secs(9);
/// How often that wait looks whether the container was told to stop.
const LOOK_EVERY: Duration = Duration::from_millis(20);

/// Writes a piece as [`Folder::write_piece`] does: what, its number, how the file's name ends, its bytes.
pub type Put = Arc<dyn Fn(&str, u32, &str, &[u8]) -> io::Result<()> + Send + Sync>;

enum Ask {
    /// Write what there is.
    Write,
    /// The same, and say when that is done and whether it worked.
    Last(Sender<bool>),
}

struct Inner {
    log: Log,
    trace: Arc<Timeline>,
    /// `None` when that is turned off.
    recording: Option<Recording>,
    put: Put,
    /// The thread that writes, from when the run may.
    writer: Mutex<Option<Sender<Ask>>>,
    /// A write was asked for and has not begun.
    asked: Arc<AtomicBool>,
    /// When the container was told to stop, as far as the run noticed.
    told_to_stop: Mutex<Option<Instant>>,
}

/// A run's log and trace on their way to the agent's folder. Clones share them.
#[derive(Clone)]
pub struct Records {
    inner: Arc<Inner>,
}

impl Records {
    /// Gathers what `log` says from now on, and a trace whose secrets `log` takes out. Nothing is written
    /// before [`Records::begin`].
    #[must_use]
    pub fn new(env: &RunEnv, log: &Log) -> Records {
        let folder = Folder::new(&env.folder, &env.model_runtime, &env.session, env.run_number);
        Records::through(Arc::new(move |what, part, ending, bytes| folder.write_piece(what, part, ending, bytes)), log, env.recording)
    }

    /// [`Records::new`] with another way to write.
    #[must_use]
    pub fn through(put: Put, log: &Log, recording: bool) -> Records {
        log.keep();
        Records {
            inner: Arc::new(Inner {
                log: log.clone(),
                trace: Arc::new(Timeline::memory().redacted_by(log)),
                recording: recording.then(Recording::new),
                put,
                writer: Mutex::new(None),
                asked: Arc::default(),
                told_to_stop: Mutex::new(None),
            }),
        }
    }

    /// The run's trace.
    #[must_use]
    pub fn trace(&self) -> &Arc<Timeline> {
        &self.inner.trace
    }

    /// Records the pictures of a call that is about to be made, if anything is recorded.
    #[must_use]
    pub fn pictures(&self) -> Option<Sent> {
        self.inner.recording.as_ref().map(Recording::pictures)
    }

    /// Records the sound the model hears, if anything is recorded.
    #[must_use]
    pub fn heard(&self) -> Option<Heard> {
        self.inner.recording.as_ref().map(Recording::heard)
    }

    /// The folder is this run's now: what was gathered may be written there. The model is sent pictures of
    /// `size`.
    pub fn begin(&self, size: Size) {
        let mut writer = self.inner.writer.lock().unwrap_or_else(PoisonError::into_inner);
        if writer.is_some() {
            return;
        }
        let (ask, asks) = channel();
        let (log, trace, asked) = (self.inner.log.clone(), Arc::clone(&self.inner.trace), Arc::clone(&self.inner.asked));
        let pieces = |what, ending| Pieces::new(Arc::clone(&self.inner.put), what, ending);
        if let Some(recording) = &self.inner.recording {
            recording.begin(size, Arc::clone(&trace), pieces(RECORDINGS, "mp4"));
        }
        let (logs, traces) = (pieces(LOGS, "jsonl"), pieces(TRACES, "jsonl"));
        match std::thread::Builder::new().name("droid-records".into()).spawn(move || write(&asks, &log, &trace, &asked, logs, traces)) {
            Ok(_) => *writer = Some(ask),
            Err(e) => tracing::error!(error = %e, "the log and the trace are not kept: a thread could not be started"),
        }
    }

    fn ask(&self, ask: Ask) -> bool {
        self.inner.writer.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|w| w.send(ask).is_ok())
    }

    /// Asks for what there is to be written, and does not wait for it.
    pub fn write(&self) {
        if !self.inner.asked.swap(true, Ordering::AcqRel) && !self.ask(Ask::Write) {
            self.inner.asked.store(false, Ordering::Release);
        }
    }

    /// Asks for the recording so far to be written, and does not wait for it.
    pub fn cut(&self) {
        if let Some(recording) = &self.inner.recording {
            recording.write(None);
        }
    }

    /// When `stop` was set, as far as anybody who asked here noticed.
    pub(super) fn told_to_stop(&self, stop: &Stop) -> Option<Instant> {
        let mut told = self.inner.told_to_stop.lock().unwrap_or_else(PoisonError::into_inner);
        if stop.is_stopped() {
            told.get_or_insert_with(Instant::now);
        }
        *told
    }

    /// Writes the rest, as long as there is time: less once `stop` is set, before or meanwhile. Whether all
    /// of it is in the folder; a run that never [began](Records::begin) leaves nothing there.
    #[must_use]
    pub fn finish(&self, stop: &Stop) -> bool {
        self.last(stop, LAST, LEAVE_BY)
    }

    fn last(&self, stop: &Stop, patience: Duration, leave_by: Duration) -> bool {
        let until = Instant::now() + patience;
        let wait = |told: &Receiver<bool>| {
            loop {
                let until = self.told_to_stop(stop).map_or(until, |told| until.min(told + leave_by));
                let left = until.saturating_duration_since(Instant::now());
                match told.recv_timeout(left.min(LOOK_EVERY)) {
                    Ok(written) => return written,
                    Err(RecvTimeoutError::Timeout) if left > LOOK_EVERY => {}
                    Err(_) => return false,
                }
            }
        };
        // The recording's thread does its part meanwhile. What the trace says of the last film may come
        // too late for the first write.
        let filmed = self.inner.recording.as_ref().map(|recording| {
            let (tell, filmed) = channel();
            recording.write(Some(tell));
            filmed
        });
        let last = || {
            let (tell, told) = channel();
            self.ask(Ask::Last(tell)) && wait(&told)
        };
        last() && filmed.is_none_or(|filmed| wait(&filmed) && last())
    }
}

fn write(asks: &Receiver<Ask>, log: &Log, trace: &Timeline, asked: &AtomicBool, mut logs: Pieces, mut traces: Pieces) {
    while let Ok(ask) = asks.recv() {
        asked.store(false, Ordering::Release);
        // The trace first: a warning about it is in the log then.
        let whole = traces.write(|| rows(trace)) & logs.write(|| log.take_kept());
        if let Ask::Last(tell) = ask {
            let _ = tell.send(whole);
        }
    }
}

/// The trace's new rows as lines, with the time of day.
fn rows(trace: &Timeline) -> Vec<u8> {
    let (day, now) = (wall_now(), trace.ms(Instant::now()));
    let mut text = Vec::new();
    for row in trace.take() {
        let ago = now.saturating_sub(row["t_ms"].as_u64().unwrap_or(now));
        let mut line = json!({ "at": day_stamp(day - Duration::from_millis(ago)) });
        if let (Some(line), Value::Object(row)) = (line.as_object_mut(), row) {
            line.extend(row);
        }
        text.extend_from_slice(line.to_string().as_bytes());
        text.push(b'\n');
    }
    text
}

/// One kind of file, written piece by piece.
pub(super) struct Pieces {
    put: Put,
    what: &'static str,
    ending: &'static str,
    part: u32,
    /// Taken, and not written yet.
    held: Vec<u8>,
    failing: bool,
}

impl Pieces {
    pub(super) fn new(put: Put, what: &'static str, ending: &'static str) -> Pieces {
        Pieces { put, what, ending, part: 0, held: Vec::new(), failing: false }
    }

    /// Writes what is held, then what `more` gives. What cannot be written is held for the next time.
    fn write(&mut self, more: impl Fn() -> Vec<u8>) -> bool {
        loop {
            if self.held.is_empty() {
                self.held = more();
            }
            if self.held.is_empty() {
                return true;
            }
            let held = std::mem::take(&mut self.held);
            if self.write_one(&held).is_none() {
                self.held = held;
                return false;
            }
        }
    }

    /// Writes `bytes` as the next piece; its number, or `None` when it cannot be written.
    pub(super) fn write_one(&mut self, bytes: &[u8]) -> Option<u32> {
        loop {
            self.part += 1;
            match (self.put)(self.what, self.part, self.ending, bytes) {
                Ok(()) => {
                    self.failing = false;
                    return Some(self.part);
                }
                // Another container was started for this run, and wrote it.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => {
                    self.part -= 1;
                    if !std::mem::replace(&mut self.failing, true) {
                        tracing::warn!(error = %e, what = self.what, "a piece could not be written");
                    }
                    return None;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::LogFormat;

    fn pieces(root: &std::path::Path) -> Pieces {
        let folder = Folder::new(root, "SKYDIVE", "port1/principals/p/agent-sessions/s1", 7);
        Pieces::new(Arc::new(move |what, part, ending, bytes| folder.write_piece(what, part, ending, bytes)), LOGS, "jsonl")
    }

    /// Gives `text` once.
    fn once(text: &str) -> impl Fn() -> Vec<u8> + use<> {
        let text = Mutex::new(text.as_bytes().to_vec());
        move || std::mem::take(&mut *text.lock().unwrap())
    }

    #[test]
    fn pieces_follow_each_other_and_never_replace_one() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut one, mut two) = (pieces(tmp.path()), pieces(tmp.path()));
        assert!(one.write(once("a\n")) && one.write(once("")) && one.write(once("b\n")));
        assert!(two.write(once("c\n")), "another container of the same run");
        let read = |part: u32| std::fs::read_to_string(tmp.path().join(format!("logs/s1/00000007-{part:04}.jsonl"))).unwrap();
        assert_eq!([read(1), read(2), read(3)], ["a\n", "b\n", "c\n"]);
    }

    #[test]
    fn the_last_wait_is_cut_short_when_the_container_is_told_to_stop_meanwhile() {
        let (hold, held) = channel::<()>();
        let held = Mutex::new(held);
        let put = Arc::new(move |_: &str, _: u32, _: &str, _: &[u8]| {
            let _ = held.lock().unwrap().recv();
            Ok(())
        });
        let log = Log::new(LogFormat::Json, Box::new(std::io::sink()));
        let records = Records::through(put, &log, true);
        records.begin(Size::new(1024, 576));
        log.say("exit", "the end");
        let (stop, began) = (Stop::new(), Instant::now());
        let stopping = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200)); // the wait has begun, or the stop comes before it
                stop.stop();
            })
        };
        assert!(!records.last(&stop, Duration::from_mins(5), Duration::from_millis(100)));
        assert!(began.elapsed() < Duration::from_mins(1), "{:?}", began.elapsed());
        stopping.join().unwrap();
        drop(hold);
    }

    #[test]
    fn nothing_is_recorded_when_that_is_turned_off() {
        let log = Log::new(LogFormat::Json, Box::new(std::io::sink()));
        let records = Records::through(Arc::new(|_: &str, _: u32, _: &str, _: &[u8]| Ok(())), &log, false);
        assert!(records.pictures().is_none() && records.heard().is_none());
    }

    #[test]
    fn what_cannot_be_written_is_written_later() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("agent");
        let mut logs = pieces(&root);
        // Where a folder should be: the agent's, or the one for its logs.
        for (n, in_the_way) in [root.clone(), root.join("logs")].iter().enumerate() {
            std::fs::create_dir_all(in_the_way.parent().unwrap()).unwrap();
            std::fs::write(in_the_way, "in the way").unwrap();
            assert!(!logs.write(once(if n == 0 { "a\n" } else { "not taken: a is still held\n" })));
            std::fs::remove_file(in_the_way).unwrap();
        }
        assert!(logs.write(once("b\n")));
        let read = |part: u32| std::fs::read_to_string(root.join(format!("logs/s1/00000007-{part:04}.jsonl"))).unwrap();
        assert_eq!([read(1), read(2)], ["a\n", "b\n"]);
    }
}
