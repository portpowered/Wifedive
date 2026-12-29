//! Runs a [`Script`] against what the peer receives.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::history::OpeningArchive;
use super::peer::Seen;
use super::{FAKE_SESSION_ID, Script, Step};

/// Turns the steps of a [`Script`] into messages for the client.
pub struct Driver {
    steps: VecDeque<Step>,
    /// When the front step became the front, for its timeout.
    front_since: Option<Instant>,
    /// The next received text an `AwaitClient` looks at.
    cursor: usize,
    /// The next received text `input.text.append` is looked for in.
    accept_cursor: usize,
    accept_text: bool,
    /// The `history` the client offered; `session.created` echoes it.
    history: Value,
    revision: u64,
    // Keep the offer result off the driver for scripts that never request history.
    archive: Option<Box<Result<OpeningArchive, &'static str>>>,
    /// The newest STIME when `session.created` went.
    created_stime: Option<u64>,
    /// The newest STIME when the last `AwaitClient` was met.
    awaited_stime: Option<u64>,
}

impl Driver {
    pub fn new(script: Script, history: Value, revision: u64, snapshot: &Value) -> Driver {
        let archive = script
            .steps
            .iter()
            .any(|step| matches!(step, Step::AwaitHistory { .. }))
            .then(|| Box::new(OpeningArchive::new(&history, snapshot)));
        Driver {
            steps: script.steps.into(),
            front_since: None,
            cursor: 0,
            accept_cursor: 0,
            accept_text: script.accept_text,
            archive,
            history,
            revision,
            created_stime: None,
            awaited_stime: None,
        }
    }

    /// Advances as far as what was seen allows, queueing messages in `outbox`.
    pub fn tick(&mut self, seen: &mut Seen, outbox: &mut Vec<String>) {
        if self.accept_text {
            self.accept_typed_text(seen, outbox);
        }
        while let Some(step) = self.steps.front().cloned() {
            let since = *self.front_since.get_or_insert_with(Instant::now);
            let done = match &step {
                Step::SessionCreated | Step::SessionCreatedBeforeVideo => {
                    let ready = seen.channel_open && (seen.video_frames > 0 || matches!(step, Step::SessionCreatedBeforeVideo));
                    if ready {
                        outbox.push(self.session_created().to_string());
                        seen.created_sent = true;
                        seen.created_stime = seen.newest_stime;
                        self.created_stime = seen.newest_stime;
                    }
                    ready
                }
                Step::Send(value) => {
                    outbox.push(value.to_string());
                    true
                }
                Step::SendForSubmission(value) => send_for_submission(value, seen, outbox),
                // Only a frame newer than the one `session.created` went on or an `AwaitClient` was
                // met, and one whose mark the client's loop has (`Seen::settled_stime`).
                Step::SendFresh(batch) => {
                    let after = self.awaited_stime.or(self.created_stime);
                    seen.settled_stime
                        .filter(|s| after.is_none_or(|after| *s > after))
                        .is_some_and(|stime| send_stamped(batch, stime, seen, outbox))
                }
                Step::SendStampedBeforeClient(batch) => {
                    if let Some(stime) = self.awaited_stime.filter(|s| self.created_stime.is_none_or(|created| *s > created)) {
                        send_stamped(batch, stime, seen, outbox)
                    } else {
                        seen.script_error = Some("no frame arrived between session.created and the client's last message".into());
                        self.steps.clear();
                        false
                    }
                }
                Step::Close => {
                    outbox.push(json!({"type": "session.closed", "reason": "server_closed"}).to_string());
                    true
                }
                Step::CloseFor(reason) => {
                    outbox.push(json!({"type": "session.closed", "reason": reason}).to_string());
                    true
                }
                Step::AwaitClient { type_, timeout } => self.await_client(type_, *timeout, since, seen),
                Step::AwaitHistory { inflate } => self.await_history(*inflate, since, seen, outbox),
                Step::RefuseHistory => self.refuse_history(true, since, seen, outbox),
                Step::CloseAfterHistory => self.refuse_history(false, since, seen, outbox),
            };
            if !done {
                break;
            }
            self.steps.pop_front();
            self.front_since = None;
        }
        if self.steps.is_empty() && seen.script_error.is_none() {
            seen.script_finished = true;
        }
    }

    fn await_history(&mut self, inflate: super::InflatePage, since: Instant, seen: &mut Seen, outbox: &mut Vec<String>) -> bool {
        let received = match self.archive.as_deref_mut() {
            Some(Ok(archive)) => archive.receive(&seen.binaries, self.revision, inflate),
            Some(Err(reason)) => Err(*reason),
            None => Err("missing opening archive"),
        };
        let error = match received {
            Ok(false) if since.elapsed() < DEFAULT_AWAIT => return false,
            Ok(true) => return true,
            Ok(false) => "incomplete history response",
            Err(reason) => reason,
        };
        seen.script_error = Some(error.into());
        outbox.push(json!({"type":"session.closed","reason":"protocol_error"}).to_string());
        self.steps.clear();
        false
    }

    /// Asks for the history and, once a frame of it has come, closes: as the live server refuses it
    /// (`refuse`), or with a bare `session.closed`.
    fn refuse_history(&mut self, refuse: bool, since: Instant, seen: &mut Seen, outbox: &mut Vec<String>) -> bool {
        let Some(asked) = seen.history_asked else {
            seen.history_asked = Some(seen.binaries.len());
            outbox.push(
                json!({"type": "memory.history.request", "event_id": "event_history_request_00001", "origin_revision": self.revision,
                    "page_index": 0, "stream": "gzip-binary-v1"})
                .to_string(),
            );
            return false;
        };
        if seen.binaries.len() > asked && !refuse {
            // A reason longer than an id is kept as none: a close with no code.
            let reason = "a server reason that is too long to be kept as an id, so the client has none";
            outbox.push(json!({"type": "session.closed", "event_id": "event_bare_closed_000000001", "reason": reason}).to_string());
            return true;
        }
        if seen.binaries.len() > asked {
            outbox.push(
                json!({"type": "error", "event_id": "event_refused_history_000001", "error": {"type": "server_error",
                    "code": "protocol_error", "message": "Invalid session stream."}})
                .to_string(),
            );
            outbox.push(
                json!({"type": "session.closed", "event_id": "event_refused_closed_0000001", "reason": "protocol_error"}).to_string(),
            );
            return true;
        }
        if since.elapsed() > DEFAULT_AWAIT {
            seen.script_error = Some("no history frame came after the history request".into());
            self.steps.clear();
        }
        false
    }

    /// Whether a `type_` message has arrived; stops the script on timeout.
    fn await_client(&mut self, type_: &str, timeout: Duration, since: Instant, seen: &mut Seen) -> bool {
        if let Some(next) = self.find(&seen.texts, type_) {
            self.cursor = next;
            self.awaited_stime = seen.newest_stime;
            return true;
        }
        if since.elapsed() > timeout {
            seen.script_error = Some(format!("no `{type_}` from the client within {timeout:?}"));
            self.steps.clear();
        }
        false
    }

    /// The index after the first text of `type_` at or past the cursor.
    fn find(&self, texts: &[String], type_: &str) -> Option<usize> {
        texts.iter().enumerate().skip(self.cursor).find(|(_, t)| type_of(t).as_deref() == Some(type_)).map(|(i, _)| i + 1)
    }

    fn accept_typed_text(&mut self, seen: &Seen, outbox: &mut Vec<String>) {
        for text in &seen.texts[self.accept_cursor.min(seen.texts.len())..] {
            let Ok(message) = serde_json::from_str::<Value>(text) else { continue };
            if message["type"] == "input.text.append" {
                let id = message["event_id"].clone();
                outbox.push(
                    json!({"type": "input.accepted", "client_event_id": id, "submission_id": id, "delivery": "inference_transport"})
                        .to_string(),
                );
            }
        }
        self.accept_cursor = seen.texts.len();
    }

    fn session_created(&self) -> Value {
        json!({"type": "session.created", "event_id": "event_abcdefghijklmnopqrstu", "session": {
            "id": FAKE_SESSION_ID, "state_revision": self.revision, "window_index": 0,
            "history": self.history, "computer": {"platform": "macos"}}})
    }
}

fn send_for_submission(value: &Value, seen: &Seen, outbox: &mut Vec<String>) -> bool {
    let mut prompts = seen.texts.iter().rev().filter_map(|t| serde_json::from_str::<Value>(t).ok());
    let Some(prompt) = prompts.find(|v| v["type"] == "input.text.append") else {
        return false;
    };
    let mut update = value.clone();
    update["update"]["tasks"][0]["submission_id"] = prompt["submission_id"].clone();
    outbox.push(update.to_string());
    true
}

/// Queues `batch` stamped with `stime` and records the stamp; the step is done.
fn send_stamped(batch: &Value, stime: u64, seen: &mut Seen, outbox: &mut Vec<String>) -> bool {
    outbox.push(stamped(batch, stime).to_string());
    seen.stamped.push(stime);
    true
}

/// `batch` with every update's `input_video_capture_ntp_ms` set to `stime`.
fn stamped(batch: &Value, stime: u64) -> Value {
    let mut batch = batch.clone();
    for update in batch["updates"].as_array_mut().into_iter().flatten() {
        update["input_video_capture_ntp_ms"] = json!(stime);
    }
    batch
}

fn type_of(text: &str) -> Option<String> {
    serde_json::from_str::<Value>(text).ok()?["type"].as_str().map(str::to_owned)
}

/// A timeout long enough that only a broken test reaches it.
pub const DEFAULT_AWAIT: Duration = Duration::from_secs(60);
