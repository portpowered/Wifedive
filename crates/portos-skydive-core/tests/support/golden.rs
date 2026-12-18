//! Golden replay, test side: reads a recording, feeds it to a [`Replay`] at its times, and builds
//! our trace in the recorder's shape (`dt_ms`, `signal`, `type`/`kind`, `data`).
//!
//! Replay rules (each is logged as a ruling in the Task 7 report):
//!
//! * R1. Times: `dt_ms` 0 is the replay's origin, one hour after boot on the monotonic clock (the
//!   model clock of `computer.wait` and the NACK is local monotonic seconds, F7).
//! * R2. `DcOpen` is synthesised at the recorded `session.created` time less the recorded startup
//!   telemetry's `data_channel_open_to_session_created_ms`; the offer is the recorded
//!   `offer_to_data_channel_open_ms` before that. The expected session is the one created.
//! * R3. Every `client_in` line is fed at its time through the codec (`push_text`), the trace
//!   normaliser undone (`norm::denormalize`).
//! * R4. Every command with `has_capture_ts` gets the newest frame's NTP, nothing else: the
//!   normaliser removed the server's capture time, and no recorded answer is consulted.
//! * R5. User actions the recording shows as client output (`input.text.append`, `session.close`)
//!   are handed to the core 5 ms (one shipped tick) before the recorded send, so our message
//!   leaves by the time the reference's did. The lead is the same at every tick, so the fine
//!   replay gets the same inputs as the 5 ms one.
//! * R6. Ids the server echoes (`client_event_id`, `submission_id`) are mapped from the recorded
//!   message to ours by type and ordinal.
//! * R7. Stand-ins: inputs from the environment that the recording shows only through the
//!   client's own output. Two kinds, scored apart and never as a core pass:
//!   - capture (`Opts::capture`): the capture does not send the inspect IDR where the recording
//!     logged `inspect_started_no_highres` (its high-res path was not wired);
//!   - probe (`Opts::probe`): the recorder's NACK probe is not among the recorded inputs, so real
//!     pointer or keyboard motion is placed 5 ms before each recorded NACK. Its input is placed
//!     from our expected output's times; the check it passes is labelled a probe stand-in. The
//!     core's NACK logic is covered by unit tests and the TLA walks (C8).
//! * R8. Normalised server timestamps use the newest frame on the replay's 30 fps grid
//!   at message arrival, independent of the simulated inspect encoder's capture clock.
//! * R9. A chunked `memory.update` lost its payload to the normaliser (only `data_len` is kept),
//!   so its chunks carry a synthesised update: the chunks' `update_id`, based on the revision the
//!   server's updates fed so far lead to (the session's `state_revision`, plus one per update),
//!   with no changes, split over `count` chunks.
//! * R10. `Opts::ignore_hangup` (a test-only variant) feeds each `computer.hangup` as a preview
//!   `cancelled` update instead, so the commands and updates after it reach the core and run
//!   against O1-O7 and every system's `check()`. It scores no manifest check.
#![allow(dead_code, unreachable_pub)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use portos_skydive_core::ids::{Epoch, Revision};
use portos_skydive_core::input::{InputKind, PhysicalInput, PhysicalKind, Scope};
use portos_skydive_core::schedule::SessionConfig;
use portos_skydive_core::sim::{Replay, Sent};
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_core::systems::lifecycle::{HistoryEcho, LifecycleConfig, SessionExpect};
use portos_skydive_core::time::{MonoTime, NtpMs};
use portos_skydive_core::wire::types::{ResultCode, ResultStatus, TextSource};
use serde_json::{Value, json};

use crate::norm::{NTP, denormalize};

/// R1: one hour after boot.
pub const ORIGIN_MS: u64 = 3_600_000;
/// NTP at the origin.
pub const NTP0: u64 = 4_006_385_000_000;
/// The shipped tick.
pub const TICK: u64 = 5_000_000;
/// The fine grid of plan 4: inputs and the schedule run on a 0.1 ms grid, while the core's own
/// pacing (command retry, history pacing, owed deadlines) stays at `TICK_NS`, 5 ms.
pub const TICK_FINE: u64 = 100_000;
/// R5: how far ahead of the recorded send a user action is handed over.
const LEAD_NS: u64 = TICK;

pub struct Recording {
    pub scenario: String,
    pub id: String,
    pub lines: Vec<Value>,
    pub checks: Vec<Value>,
    /// The recording's own `metrics.json` (empty if none), for scoring the recording itself.
    pub metrics: Value,
    /// The recording's `server-trace.jsonl` (empty if none), for scoring the recording itself.
    pub server: Vec<Value>,
}

/// How a recording is replayed.
#[derive(Debug, Clone, Copy)]
pub struct Opts {
    pub tick_ns: u64,
    /// R7, the capture stand-in.
    pub capture: bool,
    /// R7, the probe stand-in.
    pub probe: bool,
    /// R10.
    pub ignore_hangup: bool,
}

impl Opts {
    /// The core alone: the shipped tick, no stand-ins.
    pub const CORE: Self = Self { tick_ns: TICK, capture: false, probe: false, ignore_hangup: false };
    /// The scored replay: the shipped tick, with stand-ins.
    pub const SCORED: Self = Self { tick_ns: TICK, capture: true, probe: true, ignore_hangup: false };
}

/// An R7 stand-in kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StandIn {
    Capture,
    Probe,
}

fn jsonl(path: &std::path::Path) -> Vec<Value> {
    let text = fs::read_to_string(path).unwrap_or_default();
    let mut lines: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    lines.sort_by(|a, b| dt(a).total_cmp(&dt(b)));
    lines
}

/// The private goldens folder (`support/private_goldens.rs`), present or not.
pub fn goldens_dir() -> PathBuf {
    crate::private_goldens::dir()
}

/// The public synthetic goldens folder.
pub fn synthetic_dir() -> PathBuf {
    crate::private_goldens::synthetic_dir()
}

/// The scenario folders (those with a `manifest.json`) under `root`, sorted.
pub fn scenario_names(root: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root)
        .unwrap()
        .flatten()
        .filter(|e| e.path().join("manifest.json").is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The recordings of private scenario `name`, in manifest order, with their checks.
pub fn scenario(name: &str) -> Vec<Recording> {
    scenario_in(&goldens_dir(), name)
}

/// The recordings of scenario `name` under `root`, in manifest order, with their checks.
pub fn scenario_in(root: &std::path::Path, name: &str) -> Vec<Recording> {
    let dir = root.join(name);
    let text = fs::read_to_string(dir.join("manifest.json")).unwrap();
    let manifest: Value = serde_json::from_str(&text).unwrap();
    // The manifest as Python reads it, for the reprs the reference prints in manifest key order.
    let py: crate::checks::Py = serde_json::from_str(&text).unwrap();
    manifest["recordings"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(id, r)| {
            let rdir = dir.join("recordings").join(id);
            let lines = jsonl(&rdir.join("client-trace.jsonl"));
            assert!(!lines.is_empty(), "{name}/{id}: no client trace");
            let server = jsonl(&rdir.join("server-trace.jsonl"));
            let metrics = fs::read_to_string(rdir.join("metrics.json")).map_or_else(|_| json!({}), |m| serde_json::from_str(&m).unwrap());
            let mut checks = r["checks"].as_array().unwrap().clone();
            let py_checks = py.get("recordings").and_then(|r| r.get(id)).and_then(|r| r.get("checks"));
            let py_checks = match py_checks {
                Some(crate::checks::Py::List(l)) => l.as_slice(),
                _ => &[],
            };
            assert_eq!(py_checks.len(), checks.len(), "{name}/{id}: the manifest read two ways");
            for (check, p) in checks.iter_mut().zip(py_checks) {
                if let Some(reprs) = crate::checks::steps_repr(p) {
                    check[crate::checks::STEPS_REPR] = reprs;
                }
            }
            Recording { scenario: name.to_owned(), id: id.clone(), lines, checks, metrics, server }
        })
        .collect()
}

pub fn dt(l: &Value) -> f64 {
    l["dt_ms"].as_f64().unwrap()
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// What the replay reads from the recording before it starts.
struct Facts {
    /// Recorded client-out event ids: (type, ordinal among that type).
    out_ids: BTreeMap<String, (String, usize)>,
    sends_inspect: bool,
    offer_to_dc: f64,
    dc_to_created: f64,
}

fn facts(lines: &[Value]) -> Facts {
    let mut f = Facts { out_ids: BTreeMap::new(), sends_inspect: true, offer_to_dc: 0.0, dc_to_created: 0.0 };
    let mut per_type: BTreeMap<String, usize> = BTreeMap::new();
    for l in lines {
        let (signal, ty, d) = (str_of(l, "signal"), str_of(l, "type"), &l["data"]);
        if signal == "client_log" && str_of(l, "kind") == "inspect_started_no_highres" {
            f.sends_inspect = false;
        }
        if signal != "client_out" {
            continue;
        }
        let n = per_type.entry(ty.to_owned()).or_default();
        if let Some(id) = d["event_id"].as_str() {
            f.out_ids.insert(id.to_owned(), (ty.to_owned(), *n));
        }
        *n += 1;
        let rec = &d["records"][0];
        if ty == "telemetry.report" && rec["type"] == "startup" && f.offer_to_dc == 0.0 {
            f.offer_to_dc = rec["data"]["offer_to_data_channel_open_ms"].as_f64().unwrap_or(0.0);
            f.dc_to_created = rec["data"]["data_channel_open_to_session_created_ms"].as_f64().unwrap_or(0.0);
        }
    }
    f
}

pub fn status(s: &str) -> Option<ResultStatus> {
    [ResultStatus::Succeeded, ResultStatus::Failed, ResultStatus::Skipped, ResultStatus::Interrupted].into_iter().find(|x| x.as_str() == s)
}

pub fn code(s: &str) -> Option<ResultCode> {
    [
        ResultCode::StaleContext,
        ResultCode::UserInput,
        ResultCode::InvalidCommand,
        ResultCode::ExecutionFailed,
        ResultCode::InspectionTimeout,
        ResultCode::InspectionPending,
        ResultCode::ReviewCancelled,
        ResultCode::NoMoreDetail,
    ]
    .into_iter()
    .find(|x| x.as_str() == s)
}

/// A replayed recording: the sim, and the client-in lines as fed (ids mapped), with their times.
pub struct Run {
    pub replay: Replay,
    pub fed: Vec<Value>,
    /// Physical inputs pushed (R5), for O6.
    pub physical: Vec<MonoTime>,
    /// `memory.history.request` times, for the history log lines.
    pub history_requests: Vec<(MonoTime, Value)>,
    /// `inspect.started` times.
    pub inspect_started: Vec<MonoTime>,
    /// Times a `computer.commands` was fed.
    pub batches: Vec<MonoTime>,
    pub tick_ns: u64,
    pub opts: Opts,
    /// The stand-ins this replay applied.
    pub standins: Vec<StandIn>,
}

struct Feeder {
    r: Replay,
    f: Facts,
    /// Our wire messages so far: (type, event id).
    ours: Vec<(String, String)>,
    seen: usize,
    run_fed: Vec<Value>,
    physical: Vec<MonoTime>,
    history_requests: Vec<(MonoTime, Value)>,
    inspect_started: Vec<MonoTime>,
    batches: Vec<MonoTime>,
    opts: Opts,
    /// R9: the revision the server's updates fed so far lead to.
    next_base: u64,
    /// R9: the base given to each chunked update, at its first chunk.
    chunk_base: BTreeMap<String, u64>,
    /// The time of the last server message fed.
    last_in: MonoTime,
}

fn ns(dt_ms: f64) -> u64 {
    // Recorded times have 0.1 ms resolution; round to whole nanoseconds.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let n = (dt_ms.max(0.0) * 1e6).round() as u64;
    n
}

fn config(lines: &[Value], f: &Facts) -> (SessionConfig, MonoTime) {
    let origin = MonoTime::from_ms(ORIGIN_MS);
    let created = lines.iter().find(|l| str_of(l, "type") == "session.created" && str_of(l, "signal") == "client_in");
    let created_dt = created.map_or(0.0, dt);
    let dc_open = origin.saturating_add_ns(ns(created_dt - f.dc_to_created));
    let t_offer = dc_open.saturating_sub_ns(ns(f.offer_to_dc));
    let s = created.map(|l| &l["data"]["session"]);
    let expect = SessionExpect {
        ids: None,
        window_index: s.and_then(|s| s["window_index"].as_u64()).map_or(0, |w| u32::try_from(w).unwrap()),
        revision: s.and_then(|s| s["state_revision"].as_u64()).map(Revision),
        history_number: s.and_then(|s| s["history"]["number"].as_u64()),
        // The recording's own echo: the decoder must read every field back.
        history: s.and_then(|s| {
            let h = &s["history"];
            Some(HistoryEcho {
                resume: h["resume"].as_bool()?,
                retention_days: h["retention_days"].as_u64()?,
                remaining_items: h["remaining_items"].as_u64()?,
                last_item_sequence: h["last_item_sequence"].as_u64(),
            })
        }),
    };
    let cfg = SessionConfig {
        seed: 7,
        epoch: Epoch(1),
        lifecycle: LifecycleConfig { t_offer, t_answer: t_offer, expect },
        quiet: QuietPeriods::default(),
    };
    (cfg, dc_open)
}

/// Replays `rec` as `opts` says.
pub fn run(rec: &Recording, opts: Opts) -> Run {
    run_with(rec, opts, |_| {})
}

/// As [`run`], with `setup` applied to the replay before the first line is fed: a tick probe, a
/// slower store, or inputs of the test's own (queued at their stamps).
pub fn run_with(rec: &Recording, opts: Opts, setup: impl FnOnce(&mut Replay)) -> Run {
    let f = facts(&rec.lines);
    let mut standins: Vec<StandIn> = (opts.capture && !f.sends_inspect).then_some(StandIn::Capture).into_iter().collect();
    let (cfg, dc_open) = config(&rec.lines, &f);
    let next_base = cfg.lifecycle.expect.revision.map_or(0, |r| r.0);
    let mut r = Replay::new(cfg, MonoTime::from_ms(ORIGIN_MS), NtpMs(NTP0), opts.tick_ns);
    if let Some(c) = r.sim.capture.as_mut() {
        c.sends_inspect = f.sends_inspect || !opts.capture;
    }
    r.sim.push(dc_open, InputKind::DcOpen);
    setup(&mut r);
    let mut fd = Feeder {
        r,
        f,
        ours: Vec::new(),
        seen: 0,
        run_fed: Vec::new(),
        physical: Vec::new(),
        history_requests: Vec::new(),
        inspect_started: Vec::new(),
        batches: Vec::new(),
        opts,
        next_base,
        chunk_base: BTreeMap::new(),
        last_in: MonoTime(0),
    };
    for l in &rec.lines {
        fd.line(l);
    }
    let last = fd.r.at(ns(rec.lines.last().map_or(0.0, dt)));
    fd.r.run_until(last.saturating_add_ns(2_000_000_000));
    // A close under way gets its answer or its timeout.
    let phase = fd.r.sim.schedule().phase();
    if phase == portos_skydive_core::input::views::Phase::Closing {
        fd.r.run_until(last.saturating_add_ns(5_000_000_000));
    }
    if !fd.physical.is_empty() {
        standins.push(StandIn::Probe);
    }
    Run {
        replay: fd.r,
        fed: fd.run_fed,
        physical: fd.physical,
        history_requests: fd.history_requests,
        inspect_started: fd.inspect_started,
        batches: fd.batches,
        tick_ns: opts.tick_ns,
        opts,
        standins,
    }
}

impl Feeder {
    fn line(&mut self, l: &Value) {
        let t = self.r.at(ns(dt(l)));
        let early = t.saturating_sub_ns(LEAD_NS).max(self.r.origin());
        match (str_of(l, "signal"), str_of(l, "type")) {
            ("client_in", _) => {
                self.r.run_before(t);
                self.client_in(t, l);
                self.last_in = t;
            }
            ("client_out", "input.text.append") => {
                // Not ahead of the server message recorded before it: a client that answers
                // within a tick (an extra tick on input, core spec 3.3) can send text typed before
                // the session opened less than a lead after `session.created`.
                let early = early.max(self.last_in.saturating_add_ns(1));
                self.r.run_before(early);
                let source = if str_of(&l["data"], "source") == "spoken_summary" { TextSource::SpokenSummary } else { TextSource::Typed };
                self.r.sim.push_user_text(early, str_of(&l["data"], "text"), source);
            }
            ("client_out", "session.close") => {
                self.r.run_before(early);
                self.r.sim.push(early, InputKind::UserStop);
            }
            ("client_out", "computer.input.nack") if self.opts.probe => {
                self.r.run_before(early);
                let text = str_of(&l["data"], "nack");
                // The event class the hooks would have seen: a key for `keyboard`, a mouse button
                // click (down and up) for `all`, a movement for `pointer` (spec 5.2).
                let events: &[(Scope, PhysicalKind)] = if text.contains("scope=all") {
                    &[(Scope::All, PhysicalKind::Down), (Scope::All, PhysicalKind::Up)]
                } else if text.contains("scope=keyboard") {
                    &[(Scope::Keyboard, PhysicalKind::Motion)]
                } else {
                    &[(Scope::Pointer, PhysicalKind::Motion)]
                };
                for &(scope, kind) in events {
                    self.r.sim.push(early, InputKind::Physical(PhysicalInput { scope, kind, at: early }));
                }
                self.physical.push(early);
            }
            _ => {}
        }
    }

    /// Our wire messages so far, by type, in order.
    fn refresh(&mut self) {
        let sent = self.r.sim.sent();
        for (_, s) in sent.get(self.seen..).unwrap_or_default() {
            if let Sent::Wire { text, .. } = s {
                let v: Value = serde_json::from_str(text).unwrap();
                self.ours.push((str_of(&v, "type").to_owned(), str_of(&v, "event_id").to_owned()));
            }
        }
        self.seen = sent.len();
    }

    /// R6: the recorded client-out id `id` as ours.
    fn map_id(&mut self, id: &Value) -> Value {
        let Some(s) = id.as_str() else { return id.clone() };
        let Some((ty, k)) = self.f.out_ids.get(s).cloned() else { return id.clone() };
        self.refresh();
        self.ours.iter().filter(|(t, _)| *t == ty).nth(k).map_or_else(|| id.clone(), |(_, e)| json!(e))
    }

    fn client_in(&mut self, t: MonoTime, l: &Value) {
        let ty = str_of(l, "type").to_owned();
        let mut fed = l.clone();
        for key in ["client_event_id", "submission_id"] {
            if let Some(id) = l["data"].get(key) {
                fed["data"][key] = self.map_id(id);
            }
        }
        if self.opts.ignore_hangup
            && let Some(ups) = fed["data"]["updates"].as_array_mut()
        {
            for u in ups.iter_mut().filter(|u| u["command"]["type"] == "computer.hangup") {
                *u = json!({"op": "cancelled", "command_id": u["command_id"]});
            }
        }
        let mut msg = fed["data"].clone();
        denormalize(&mut msg);
        msg["type"] = json!(ty);
        match ty.as_str() {
            "computer.commands" => {
                self.captures(t, &mut msg);
                self.batches.push(t);
            }
            "computer.inspect.started" | "telemetry.frame" => {
                if msg["input_video_capture_ntp_ms"] == json!(NTP) {
                    let at = self.r.newest_frame(t).map_or(NTP0, |n| n.0);
                    msg["input_video_capture_ntp_ms"] = json!(at);
                }
                if ty == "computer.inspect.started" {
                    self.inspect_started.push(t);
                }
            }
            "memory.history.request" => self.history_requests.push((t, l["data"].clone())),
            "memory.update" if msg.get("chunk").is_some() && l["data"]["chunk"]["data"].is_null() => self.chunk(&mut msg["chunk"]),
            "memory.update" => {
                if let Some(tasks) = msg.get_mut("update").and_then(|u| u.get_mut("upsert_tasks")).and_then(Value::as_array_mut) {
                    for task in tasks {
                        if let Some(id) = task.get_mut("submission_id") {
                            *id = self.map_id(id);
                        }
                    }
                }
                if let Some(b) = msg["update"]["base_revision"].as_u64() {
                    self.next_base = b + 1;
                }
            }
            _ => {}
        }
        if ty == "session.created" {
            // Wire JSON carries no `dt_ms`; the session id stays the normalised one.
            msg["session"]["id"] = json!("sess_replay");
        }
        self.r.sim.push_text(t, &msg.to_string());
        self.run_fed.push(fed);
    }

    /// R9: chunk `index` of `count` of a synthesised update.
    fn chunk(&mut self, c: &mut Value) {
        let uid = str_of(c, "update_id").to_owned();
        let base = *self.chunk_base.entry(uid.clone()).or_insert_with(|| {
            let b = self.next_base;
            self.next_base += 1;
            b
        });
        let body = json!({"update_id": uid, "base_revision": base, "next_task_id": 1, "upsert_tasks": [], "delete_task_ids": [],
            "upsert_items": [], "delete_item_ids": [], "upsert_files": [], "delete_file_ids": []})
        .to_string();
        let (i, n) = (c["index"].as_u64().unwrap_or(0), c["count"].as_u64().unwrap_or(1).max(1));
        let size = body.len().div_ceil(usize::try_from(n).unwrap());
        let part = body.as_bytes().chunks(size).nth(usize::try_from(i).unwrap()).unwrap_or_default();
        c["data"] = json!(b64(part));
    }

    /// R4 for one `computer.commands`.
    fn captures(&self, t: MonoTime, msg: &mut Value) {
        let fresh = self.r.newest_frame(t).map_or(NTP0, |n| n.0);
        for u in msg["updates"].as_array_mut().into_iter().flatten().filter(|u| u.get("input_video_capture_ntp_ms").is_some()) {
            u["input_video_capture_ntp_ms"] = json!(fresh);
        }
    }
}

/// The replay's time at recorded `dt_ms` (R1).
pub fn at_dt(dt_ms: f64) -> MonoTime {
    MonoTime::from_ms(ORIGIN_MS).saturating_add_ns(ns(dt_ms))
}

/// `t` as recorded `dt_ms` (ms after the origin, to 0.1 ms like the recorder).
pub fn dt_of(t: MonoTime) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let ms = t.saturating_since(MonoTime::from_ms(ORIGIN_MS)) as f64 / 1e6;
    (ms * 10.0).round() / 10.0
}

/// Standard base64 with padding.
pub(crate) fn b64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = c.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= c.len() { char::from(ABC[(n >> (18 - 6 * i) & 63) as usize]) } else { '=' });
        }
    }
    out
}
