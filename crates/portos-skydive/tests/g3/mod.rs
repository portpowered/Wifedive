//! The G3 gate's parts (wire Task 21), shared by its live and offline tests in `g3_piano.rs`:
//! the client trace recorder (the call's data-channel texts, through the transport's test tap,
//! as lines in the golden format), the scoring of the `real-server-piano-151` checks with the core's
//! golden evaluator, and a hooks source the test can feed real input into. Wire Task 24c's
//! barge-in tests (`live_barge_in.rs`, `barge_in.rs`) share it: their verdicts (`barge`), the live
//! form of the audio goldens (`golden_live`), and, on Windows, the desktop helpers (`desk`), the
//! synthesised voice (`voice`) and the live desktop call (`rig`). Wire Task 23's Marketplace demo
//! (`live_marketplace.rs`, `marketplace.rs`) adds its read-only guard (`readonly`), its listing
//! parser and scoring (`listings`) and, on Windows, its live run (`market`). Wave 3 Task 38's
//! calibration (`g3_calibrate.rs`) adds the inspect verdict (`inspect`), the scroll arithmetic
//! (`scroll`) and, on Windows, their live runs (`calibrate`).
#![allow(dead_code, unreachable_pub)]

pub mod barge;
/// Task 38's live calibration runs (Windows).
#[cfg(windows)]
pub mod calibrate;
pub mod calibration_output;
#[path = "../../../portos-skydive-core/tests/support/checks.rs"]
pub mod checks;
/// The desktop helpers the live runs share (Windows).
#[cfg(windows)]
pub mod desk;
pub mod golden_live;
pub mod inspect;
pub mod listings;
/// The live run (Windows: the real desktop).
#[cfg(windows)]
pub mod live;
/// The Marketplace demo's live run (Windows).
#[cfg(windows)]
pub mod market;
#[path = "../../../portos-skydive-core/tests/support/norm.rs"]
pub(crate) mod norm;
#[path = "../../../portos-skydive-core/tests/support/private_goldens.rs"]
pub mod private_goldens;
pub mod readonly;
/// A live desktop call (Windows).
#[cfg(windows)]
pub mod rig;
pub mod scroll;
#[path = "../../../portos-skydive-core/tests/support/timing.rs"]
pub mod timing;
/// A spoken voice for the up lane (Windows).
#[cfg(windows)]
pub mod voice;

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use checks::{Outcome, Traces};
use portos_skydive_input::edge::{InputEpoch, PhysicalInput};
use portos_skydive_session::edge::hooks::{HookSource, HookStart, SourceStats};
use portos_skydive_session::edge::transport::tap::{Dir, Tapped};
use serde_json::{Map, Value, json};

/// The golden recording the gate scores itself against.
pub const RECORDING: &str = "real-server-piano-151";
/// The recording's prompt, as its `prompt_sent` check wants it.
pub const PROMPT: &str = "Play a short tune on the piano, for example C E G C, using the letter keys or clicking the piano keys.";
/// The Golden Piano page the piano recording was made on (`docs/development/TESTING.md`).
pub const PIANO: &[u8] = include_bytes!("../fixtures/piano.html");
/// Room for the tap's copies: a whole call's texts, so none is dropped.
pub const TAP_CAP: usize = 16_384;

static TAP_LOCK: Mutex<()> = Mutex::new(());

/// The transport tap is one per process: a test that installs it holds this.
pub fn tap_lock() -> MutexGuard<'static, ()> {
    TAP_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The piano scenario's golden folder, in the private goldens (`private_goldens`).
pub fn golden_dir() -> PathBuf {
    private_goldens::dir().join("piano")
}

/// The recording's checks, from the scenario's manifest (private: a test that runs without the
/// private goldens checks `private_goldens::require()` first).
pub fn manifest_checks() -> Vec<Value> {
    let path = golden_dir().join("manifest.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e} (set {})", path.display(), private_goldens::ENV));
    let m: Value = serde_json::from_str(&text).unwrap();
    m["recordings"][RECORDING]["checks"].as_array().unwrap().clone()
}

/// The recorded trace and metrics.
pub fn recorded() -> (Vec<Value>, Value) {
    let dir = golden_dir().join("recordings").join(RECORDING);
    let text = std::fs::read_to_string(dir.join("client-trace.jsonl")).unwrap();
    let trace = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let metrics = serde_json::from_str(&std::fs::read_to_string(dir.join("metrics.json")).unwrap()).unwrap();
    (trace, metrics)
}

/// The metrics the checks read: `derived` from the trace, `app_log` from the page's log.
pub fn metrics(trace: &[Value], app_log: &[Value]) -> Value {
    json!({"derived": timing::derived(trace), "app_log": portos_testkit::app_log::app_log_metrics(app_log)})
}

/// Every check's outcome, as the reference evaluates it (none skipped: the gate has the app's log).
pub fn score(checks: &[Value], trace: &[Value], metrics: &Value) -> Vec<(String, Outcome)> {
    checks
        .iter()
        .map(|c| (c["id"].as_str().unwrap_or("?").to_owned(), checks::eval_raw(c, Traces { client: trace, server: &[] }, metrics)))
        .collect()
}

/// Ids, and whatever else names the session or the conversation, out of a message: the session's
/// and the history's ids (`<session>`, `hist:1`: a call has one history), any `rtc_…` value;
/// ciphertext as its length, as the golden normaliser does.
pub fn scrub(v: &mut Value) {
    match v {
        Value::Object(o) => {
            for (key, mark) in [("session", "<session>"), ("history", "hist:1")] {
                if let Some(id) = o.get_mut(key).and_then(Value::as_object_mut).and_then(|s| s.get_mut("id")) {
                    *id = json!(mark);
                }
            }
            if let Some(Value::String(c)) = o.remove("ciphertext") {
                o.insert("ciphertext_len".into(), json!(c.len()));
            }
            o.values_mut().for_each(scrub);
        }
        Value::Array(a) => a.iter_mut().for_each(scrub),
        Value::String(s) if s.starts_with("rtc_") => *v = json!("<session>"),
        _ => {}
    }
}

/// The wire's list names in a `memory.update`, and the golden normaliser's for them.
const LISTS: [(&str, &str); 3] = [("upsert_tasks", "tasks"), ("upsert_items", "items"), ("upsert_files", "files")];

/// A received `memory.update`'s lists under the golden's names (`upsert_tasks` as `tasks`), so
/// the goldens' `data.update.tasks[]` checks read a live trace.
pub fn golden_lists(msg: &mut Value) {
    if msg["type"] != "memory.update" {
        return;
    }
    if let Some(u) = msg.get_mut("update").and_then(Value::as_object_mut) {
        for (wire, golden) in LISTS {
            if !u.contains_key(golden)
                && let Some(v) = u.remove(wire)
            {
                u.insert(golden.into(), v);
            }
        }
    }
}

/// The id fields the golden normaliser numbers in order of first appearance, and their prefix.
const NUMBERED: [(&str, &str); 5] =
    [("event_id", "evt"), ("submission_id", "evt"), ("client_event_id", "evt"), ("command_id", "cmd"), ("update_id", "upd")];

/// The call's texts as a client trace in the golden format: `{"dt_ms", "signal", "type", "data"}`,
/// `dt_ms` from the session's start (0.1 ms), `data` the message without its `type`, scrubbed,
/// its event, command and update ids numbered as the golden's (`evt:N`, `cmd:N`, `upd:N`), a
/// received `memory.update`'s lists under the golden's names ([`golden_lists`]); what
/// the client sent also normalised as the golden normaliser does (NTP clocks, result timestamps).
/// The rest of that normaliser (capture-time classes, previews, point and tool counts) is not
/// applied: the gate's checks read none of it.
pub struct Recorder {
    origin: Instant,
    pub lines: Vec<Value>,
    ids: BTreeMap<String, String>,
    next: BTreeMap<&'static str, u64>,
}

impl Recorder {
    /// A trace whose times count from `origin` (just before the session starts).
    pub const fn starting(origin: Instant) -> Self {
        Self { origin, lines: Vec::new(), ids: BTreeMap::new(), next: BTreeMap::new() }
    }

    /// Numbers the ids in `v`, the same raw id always getting the same number.
    fn number(&mut self, v: &mut Value) {
        match v {
            Value::Object(o) => {
                for (key, prefix) in NUMBERED {
                    if let Some(Value::String(id)) = o.get_mut(key) {
                        let raw = format!("{prefix}|{id}");
                        let n = self.ids.get(&raw).cloned().unwrap_or_else(|| {
                            let n = self.next.entry(prefix).or_insert(0);
                            *n += 1;
                            format!("{prefix}:{n}")
                        });
                        self.ids.insert(raw, n.clone());
                        *id = n;
                    }
                }
                o.values_mut().for_each(|v| self.number(v));
            }
            Value::Array(a) => a.iter_mut().for_each(|v| self.number(v)),
            _ => {}
        }
    }

    /// `at` as trace time: ms from the origin, to 0.1 ms.
    pub fn ms(&self, at: Instant) -> f64 {
        let ms = at.saturating_duration_since(self.origin).as_secs_f64() * 1_000.0;
        (ms * 10.0).round() / 10.0
    }

    pub fn push(&mut self, t: Tapped) {
        let dt_ms = self.ms(t.at);
        let signal = match t.dir {
            Dir::In => "client_in",
            Dir::Out => "client_out",
            Dir::Observation => "observation",
        };
        let mut msg = serde_json::from_str::<Value>(&t.text).unwrap_or_else(|_| json!({"unparsed_len": t.text.len()}));
        scrub(&mut msg);
        self.number(&mut msg);
        if t.dir == Dir::Out {
            norm::normalize_out(&mut msg);
        } else {
            golden_lists(&mut msg);
        }
        let mut data: Map<String, Value> = msg.as_object().cloned().unwrap_or_default();
        let ty = data.remove("type").unwrap_or(Value::Null);
        self.lines.push(json!({"dt_ms": dt_ms, "signal": signal, "type": ty, "data": data}));
    }

    /// The trace as JSON lines, each in the golden's key order (`dt_ms`, `signal`, `type`, `data`).
    pub fn jsonl(&self) -> String {
        jsonl(&self.lines)
    }
}

/// Trace lines as JSON lines, each in the golden's key order (`dt_ms`, `signal`, `type`, `data`).
pub fn jsonl(lines: &[Value]) -> String {
    lines
        .iter()
        .map(|l| {
            let field = |k: &str| l.get(k).map_or_else(|| "null".to_owned(), Value::to_string);
            [
                "{\"dt_ms\":",
                &field("dt_ms"),
                ",\"signal\":",
                &field("signal"),
                ",\"type\":",
                &field("type"),
                ",\"data\":",
                &field("data"),
                "}\n",
            ]
            .concat()
        })
        .collect()
}

/// Excludes earlier submissions, including a delayed POST from before the prompt.
pub fn page_events_since(log: Vec<Value>, from: usize, since_ms: u64) -> Vec<Value> {
    log.into_iter().skip(from).filter(|l| l["at"].as_u64().is_some_and(|at| at >= since_ms)).collect()
}

/// The `status` of every command result the client sent, in order.
pub fn result_statuses(trace: &[Value]) -> Vec<String> {
    trace
        .iter()
        .filter(|l| l["signal"] == "client_out" && l["type"] == "computer.command.results")
        .flat_map(|l| l["data"]["results"].as_array().cloned().unwrap_or_default())
        .map(|r| r["status"].as_str().unwrap_or("?").to_owned())
        .collect()
}

/// When the live interrupt check reports its mouse move: only while a command is running on the
/// desktop. A command dispatched while real input is already pending is answered `interrupted`
/// without running, which would leave the release path untried; so the move starts once the
/// held-input file shows something down, or once a command of a batch has succeeded with more of
/// the batch's desktop commands still to come (a trailing `computer.stop` is not one: it never
/// touches the desktop, so a batch whose last desktop command is done has nothing to interrupt),
/// and stops at the first `interrupted` result.
#[derive(Default)]
pub struct Trigger {
    /// Commands ready and not yet answered, and their types.
    outstanding: BTreeMap<String, String>,
    /// A desktop command of the batch now running has succeeded, with desktop commands to come.
    ran_in_batch: bool,
    /// The held-input file holds something now.
    held_now: bool,
    pub interrupted: bool,
}

/// Whether a command of type `t` puts input on the desktop.
fn touches_input(t: &str) -> bool {
    ["press", "click", "type", "text", "hold", "drag", "scroll", "key"].iter().any(|k| t.contains(k))
}

impl Trigger {
    /// Takes in one trace line.
    pub fn line(&mut self, l: &Value) {
        let rows = |k: &str| -> Vec<Value> {
            l["data"][k].as_array().cloned().unwrap_or_default().into_iter().filter(|r| r["command_id"].is_string()).collect()
        };
        match (l["signal"].as_str(), l["type"].as_str()) {
            (Some("client_in"), Some("computer.commands")) => {
                for u in rows("updates").into_iter().filter(|u| u["op"] == "ready") {
                    let t = u["command"]["type"].as_str().unwrap_or("?").to_owned();
                    self.outstanding.insert(u["command_id"].as_str().unwrap_or_default().to_owned(), t);
                }
            }
            (Some("client_out"), Some("computer.command.results")) => {
                for r in rows("results") {
                    let kind = self.outstanding.remove(r["command_id"].as_str().unwrap_or_default()).unwrap_or_default();
                    if r["status"] == "succeeded" && touches_input(&kind) {
                        self.ran_in_batch = self.running();
                    }
                    self.interrupted |= r["status"] == "interrupted";
                }
                if !self.running() {
                    self.ran_in_batch = false;
                }
            }
            _ => {}
        }
    }

    /// Whether the held-input file holds anything now.
    pub fn held(&mut self, now: bool) {
        self.held_now = now;
    }

    /// Whether desktop commands ([`barge::on_desktop`]) are ready and not yet answered: a batch is
    /// running on the desktop.
    pub fn running(&self) -> bool {
        self.outstanding.values().any(|k| barge::on_desktop(k))
    }

    /// Whether to report a move now.
    pub const fn fire(&self) -> bool {
        !self.interrupted && (self.held_now || self.ran_in_batch)
    }

    /// Whether to report a move now, held input only: the held-input file holds something now, so
    /// a command is mid-way through on the desktop (the barge-in hand interrupt, wire Task 24c).
    pub const fn fire_held(&self) -> bool {
        !self.interrupted && self.held_now
    }
}

type End = Arc<Mutex<Option<(InputEpoch, portos_skydive_session::edge::hooks::HookReports)>>>;

/// A hooks source (the real hooks, or none) whose channel the test can also feed, as the monitor
/// does: bump the executor's epoch, then queue the report without blocking. The low-level hooks
/// skip injected `SendInput` events by design, so a synthetic mouse move cannot stand in for this.
pub struct Injectable {
    inner: Box<dyn HookStart>,
    end: End,
}

/// The test's end of an [`Injectable`].
#[derive(Clone)]
pub struct Injector {
    end: End,
}

impl Injectable {
    pub fn wrap(inner: Box<dyn HookStart>) -> (Self, Injector) {
        let end = End::default();
        (Self { inner, end: Arc::clone(&end) }, Injector { end })
    }
}

impl Injector {
    /// Reports `p` into the monitor's channel; false when the source is not running or the
    /// channel is full.
    pub fn inject(&self, p: PhysicalInput) -> bool {
        let end = self.end.lock().unwrap_or_else(PoisonError::into_inner);
        end.as_ref().is_some_and(|(epoch, tx)| {
            epoch.bump();
            tx.try_send(p).is_ok()
        })
    }
}

struct Source {
    inner: Box<dyn HookSource>,
    end: End,
}

impl HookSource for Source {
    fn stats(&self) -> SourceStats {
        self.inner.stats()
    }

    fn shutdown(self: Box<Self>) {
        // The test's copy of the sender goes first, so the hooks pump ends once the source's does.
        self.end.lock().unwrap_or_else(PoisonError::into_inner).take();
        self.inner.shutdown();
    }
}

impl HookStart for Injectable {
    fn start(self: Box<Self>, epoch: InputEpoch, tx: portos_skydive_session::edge::hooks::HookReports) -> io::Result<Box<dyn HookSource>> {
        *self.end.lock().unwrap_or_else(PoisonError::into_inner) = Some((epoch.clone(), tx.clone()));
        match self.inner.start(epoch, tx) {
            Ok(inner) => Ok(Box::new(Source { inner, end: self.end })),
            Err(e) => {
                self.end.lock().unwrap_or_else(PoisonError::into_inner).take();
                Err(e)
            }
        }
    }
}
