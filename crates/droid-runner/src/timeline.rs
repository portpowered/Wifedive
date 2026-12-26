//! The timeline: what happened when, on one clock, so a run can be measured afterwards.
//!
//! Every row is one JSON object with `t_ms` (milliseconds since the run started) and `kind`:
//!
//! - `input`: the model's (or a script's) input on the panel: `seq`, `what`.
//! - `refused`: a move line or macro the controls refused (a bad token, a full queue): `by`, `what`, `why`.
//! - `move`: a finished move: `seq`, `motion` (the button, or the line's tokens), `pressed_ms`, `sent_ms`, `done_ms`, `queue_ms`
//!   (press to send), `robot_ms` (send to reply), `ok`, `error`, `distance_m`, `turned_deg`.
//! - `visible`: the first camera picture taken after a move finished: `seq`, `after_ms`.
//! - `call`: the call's timing, about once a second: `reaction_ms`, `agent_ms`, `action_ms`,
//!   `network_ms`, `model_ms` (estimated), `camera_rtt_ms`, `actions`, `clicks`.
//! - `sound`: a sound sent to the robot's speaker: `sound`, `ok`.
//!
//! and in a droid's run ([`crate::serve`]):
//!
//! - `model`: a call to the model: `what` (`calling`, `open`, `dropped`), the `instructions` it starts
//!   with, `why` it dropped.
//! - `told`: something said to the model: `text`, `ok`.
//! - `wrote`: what the model wrote on the picture: `text`.
//! - `recording`: a film that began then: its `piece` (none when it could not be written), `length_ms`.
//! - `hold`: something began (`on`) or stopped to keep the device from moving: `why`.
//!
//! Rows are kept in memory for [`Timeline::summary`] and, when a recording directory was given,
//! written to `timeline.jsonl` there. Nothing is written anywhere else. A run's timeline is
//! redacted by its log ([`Timeline::redacted_by`]): no token, PIN or ID reaches a row.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufWriter, Write as _};
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use serde_json::{Value, json};

use crate::controls::MoveRecord;
use crate::log::Log;

/// Rows kept in memory at most (a long run keeps its newest).
const KEPT: usize = 20_000;

/// One clock and the rows written against it.
pub struct Timeline {
    epoch: Instant,
    inner: Mutex<Inner>,
    /// Whose secrets and IDs are kept out of every row (`--record` writes them to disk).
    redact: Option<Log>,
}

struct Inner {
    rows: Vec<Value>,
    out: Option<BufWriter<File>>,
    failed: bool,
    /// Moves whose reply came (carried out or refused), however many rows are kept.
    moves: u64,
}

impl Timeline {
    /// A timeline kept in memory only.
    #[must_use]
    pub fn memory() -> Timeline {
        Timeline { epoch: Instant::now(), inner: Mutex::new(Inner { rows: Vec::new(), out: None, failed: false, moves: 0 }), redact: None }
    }

    /// This timeline with every row's strings redacted by `log` (the secrets and IDs it knows when
    /// the row is added): a robot's error may name an endpoint.
    #[must_use]
    pub fn redacted_by(mut self, log: &Log) -> Timeline {
        self.redact = Some(log.clone());
        self
    }

    /// A timeline also written to `dir/timeline.jsonl`.
    ///
    /// # Errors
    /// The file could not be created.
    pub fn recording(dir: &Path) -> io::Result<Timeline> {
        let file = File::create(dir.join("timeline.jsonl"))?;
        let t = Timeline::memory();
        t.inner.lock().unwrap_or_else(PoisonError::into_inner).out = Some(BufWriter::new(file));
        Ok(t)
    }

    /// The clock's start.
    #[must_use]
    pub fn epoch(&self) -> Instant {
        self.epoch
    }

    /// Milliseconds from the start to `at` (0 before it).
    #[must_use]
    pub fn ms(&self, at: Instant) -> u64 {
        u64::try_from(at.saturating_duration_since(self.epoch).as_millis()).unwrap_or(u64::MAX)
    }

    /// Adds a row of `kind` with `fields` (an object), stamped now.
    pub fn row(&self, kind: &str, fields: Value) {
        self.row_at(Instant::now(), kind, fields);
    }

    /// Adds a row of `kind` with `fields`, stamped `at`.
    pub fn row_at(&self, at: Instant, kind: &str, fields: Value) {
        let fields = match &self.redact {
            Some(log) => log.redacted(fields),
            None => fields,
        };
        let mut row = json!({ "t_ms": self.ms(at), "kind": kind });
        if let (Some(row), Value::Object(fields)) = (row.as_object_mut(), fields) {
            row.extend(fields);
        }
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(out) = inner.out.as_mut()
            && let Err(e) = writeln!(out, "{row}")
            && !inner.failed
        {
            inner.failed = true;
            tracing::warn!(error = %e, "could not write the timeline");
        }
        if inner.rows.len() >= KEPT {
            inner.rows.remove(0);
        }
        inner.rows.push(row);
    }

    /// Moves whose reply came (carried out or refused by the robot) since the start.
    #[must_use]
    pub fn moves_answered(&self) -> u64 {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner).moves
    }

    /// Adds a finished move.
    pub fn moved(&self, m: &MoveRecord) {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner).moves += 1;
        let (ok, error, distance, turned, tilted) = match &m.result {
            Ok(r) => (true, Value::Null, json!(r.distance_m), json!(r.turned_deg), json!(r.tilted_deg)),
            Err(e) => (false, json!(e.to_string()), Value::Null, Value::Null, Value::Null),
        };
        let ms = |a: Instant, b: Instant| u64::try_from(b.saturating_duration_since(a).as_millis()).unwrap_or(u64::MAX);
        self.row_at(
            m.done,
            "move",
            json!({
                "seq": m.seq,
                "motion": m.what,
                "pressed_ms": self.ms(m.pressed),
                "sent_ms": self.ms(m.sent),
                "done_ms": self.ms(m.done),
                "queue_ms": ms(m.pressed, m.sent),
                "robot_ms": ms(m.sent, m.done),
                "ok": ok,
                "error": error,
                "distance_m": distance,
                "turned_deg": turned,
                "tilted_deg": tilted,
            }),
        );
    }

    /// Flushes the file, if any.
    pub fn flush(&self) {
        if let Some(out) = self.inner.lock().unwrap_or_else(PoisonError::into_inner).out.as_mut()
            && let Err(e) = out.flush()
        {
            tracing::warn!(error = %e, "could not write the timeline");
        }
    }

    /// The rows of `kind`, oldest first.
    #[must_use]
    pub fn rows(&self, kind: &str) -> Vec<Value> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner).rows.iter().filter(|r| r["kind"] == kind).cloned().collect()
    }

    /// The rows since the last time, oldest first; they are not kept any longer.
    #[must_use]
    pub fn take(&self) -> Vec<Value> {
        std::mem::take(&mut self.inner.lock().unwrap_or_else(PoisonError::into_inner).rows)
    }

    /// The run in a few lines: moves, their times, what the call's timing said last.
    #[must_use]
    pub fn summary(&self) -> String {
        let moves = self.rows("move");
        let ok = moves.iter().filter(|m| m["ok"] == true).count();
        let median = |key: &str, rows: &[Value]| {
            let mut v: Vec<u64> = rows.iter().filter_map(|r| r[key].as_u64()).collect();
            v.sort_unstable();
            v.get(v.len() / 2).copied()
        };
        let show = |v: Option<u64>| v.map_or_else(|| "-".to_owned(), |v| format!("{v} ms"));
        let mut s = format!(
            "moves: {} ({ok} carried out) · press to send {} · robot {} · move to camera {}",
            moves.len(),
            show(median("queue_ms", &moves)),
            show(median("robot_ms", &moves)),
            show(median("after_ms", &self.rows("visible"))),
        );
        if let Some(call) = self.rows("call").last() {
            let field = |k: &str| show(call[k].as_u64());
            let _ = write!(
                s,
                "\ncall: reaction {} = model {} + network {} + ours {} · camera rtt {} · actions {} · clicks {}",
                field("reaction_ms"),
                field("model_ms"),
                field("network_ms"),
                field("action_ms"),
                field("camera_rtt_ms"),
                call["actions"],
                call["clicks"],
            );
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::moves::Motion;
    use crate::robot::{Moved, RobotError};

    #[test]
    fn rows_are_stamped_on_one_clock_and_written_when_recording() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let t = Timeline::recording(dir.path()).unwrap_or_else(|e| unreachable!("{e}"));
        let at = t.epoch() + Duration::from_millis(250);
        t.row_at(at, "input", json!({ "seq": 1, "what": "press forward" }));
        let rec = MoveRecord {
            seq: 1,
            motion: Some(Motion::Forward),
            steps: crate::moves::Steps::default(),
            held: false,
            what: Motion::Forward.label().to_owned(),
            pressed: at,
            sent: at + Duration::from_millis(2),
            done: at + Duration::from_millis(1002),
            result: Ok(Moved { seq: 1, distance_m: 0.3, turned_deg: 0.0, tilted_deg: 0.0, pose: None }),
        };
        t.moved(&rec);
        t.moved(&MoveRecord { seq: 2, result: Err(RobotError::MoveInProgress), ..rec });
        t.flush();
        let text = std::fs::read_to_string(dir.path().join("timeline.jsonl")).unwrap_or_default();
        let lines: Vec<Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["t_ms"], 250);
        assert_eq!(lines[1]["queue_ms"], 2);
        assert_eq!(lines[1]["robot_ms"], 1000);
        assert_eq!(lines[1]["ok"], true);
        assert_eq!(lines[2]["error"], "another move is in progress");
        assert!(t.summary().starts_with("moves: 2 (1 carried out) · press to send 2 ms · robot 1000 ms"), "{}", t.summary());
    }

    #[test]
    fn rows_are_redacted_with_the_runs_log() {
        const ID: &str = "port1/principals/p1/endpoints/11111111-2222-4333-8444-555555555555";
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let log = crate::log::Log::new(crate::log::LogFormat::Json, Box::new(io::sink()));
        let t = Timeline::recording(dir.path()).unwrap_or_else(|e| unreachable!("{e}")).redacted_by(&log);
        // An ID learnt after the timeline was made is still kept out.
        log.redact_id(ID);
        let at = t.epoch();
        t.moved(&MoveRecord {
            seq: 1,
            motion: Some(Motion::Forward),
            steps: crate::moves::Steps::default(),
            held: false,
            what: Motion::Forward.label().to_owned(),
            pressed: at,
            sent: at,
            done: at,
            result: Err(RobotError::NotCarriedOut(format!("{ID} is not in remote control"))),
        });
        t.row("session", json!({ "what": "remote control end failed", "error": format!("refused by {ID}") }));
        t.flush();
        let text = std::fs::read_to_string(dir.path().join("timeline.jsonl")).unwrap_or_default();
        assert_eq!(text.lines().count(), 2, "{text}");
        assert!(!text.contains("11111111-2222"), "{text}");
        assert!(text.contains(crate::log::REDACTED), "{text}");
        assert!(!t.rows("move")[0]["error"].as_str().unwrap_or_default().contains("11111111"), "the rows kept are redacted too");
    }
}
