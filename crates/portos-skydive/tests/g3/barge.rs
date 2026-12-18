//! Wire Task 24c's verdicts over a client trace in the golden format ([`super::Recorder`]), so the
//! live barge-in tests decide nothing a unit test cannot check on a recorded or made-up trace.
//!
//! **Telling task A's commands from task B's** never reads the model's words. While a live run
//! drains the transport's tap, it notes which window was in front each time the client sent a
//! command result ([`Sample`]: the test's own Notepad, Calculator, or anything else). Then:
//!
//! - an **A command** is one that put text into the test's Notepad: a `computer.text`, a pressed
//!   character, Enter or Tab ([`typed_text`]) that succeeded with that Notepad in front. So only
//!   A's typing counts as A: an A command that types nothing (a click into Notepad) or types into
//!   another window is not seen as A, which is why task A is a list typed into the test's Notepad;
//! - **B's first command** is the first desktop command ([`on_desktop`]) that succeeded with
//!   something other than that Notepad in front, out of a batch that came after the second request
//!   began (the server cannot act on a request it has not been given); **B's batch** is the batch
//!   that brought it;
//! - **A stops** when no A command succeeds once B's batch has come, but for the one command that
//!   was already running then (core spec §5.4: a batch never preempts the running command). Every
//!   command a batch queued ahead of B's, typing on, fails this;
//! - the change of mind is **exercised** only when A was running when B was asked (desktop
//!   commands ready and not answered) and still had commands outstanding when B's batch came: a
//!   run where A finished first is a follow-up task, not a change of mind, and says so;
//! - the **server has the request** at the `input.accepted` answering its `input.text.append`'s
//!   `event_id` (typed), or at the first `memory.update` with a `spoken_summary` task whose id
//!   was not seen before the request (spoken: the server sends its tasks again on each change);
//! - **B completes** when a task first seen after the second request reaches `done`, and some
//!   command of B ran with Calculator in front.
#![allow(dead_code, unreachable_pub)]

use std::collections::BTreeMap;

use serde_json::Value;

/// What was in front when a command result went out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Front {
    /// The Notepad window the test opened.
    Notepad,
    /// A Calculator window.
    Calculator,
    Other,
}

/// When (trace time, as `dt_ms`) the window in front was looked at, and what it was.
pub type Sample = (f64, Front);

/// One command the client answered.
#[derive(Clone, Debug, PartialEq)]
pub struct Answered {
    /// When its batch arrived.
    pub ready_ms: f64,
    /// When its result went out.
    pub result_ms: f64,
    pub kind: String,
    pub status: String,
    pub code: Option<String>,
    pub front: Front,
    pub command: Value,
}

fn ms(l: &Value) -> f64 {
    l["dt_ms"].as_f64().unwrap_or(0.0)
}

fn is(l: &Value, signal: &str, ty: &str) -> bool {
    l["signal"] == signal && l["type"] == ty
}

/// What was in front when the result line at `t` went out: the sample the live run took as it
/// drained that line (stamped with the line's own time, so the first at or after `t`); `Other`
/// when there is none.
fn front_at(samples: &[Sample], t: f64) -> Front {
    samples.iter().find(|(at, _)| *at >= t).map_or(Front::Other, |(_, f)| *f)
}

/// Every command result the client sent, joined with its `ready` update and the window in front.
pub fn answered(trace: &[Value], samples: &[Sample]) -> Vec<Answered> {
    let mut ready: BTreeMap<String, (f64, Value)> = BTreeMap::new();
    let mut out = Vec::new();
    for l in trace {
        if is(l, "client_in", "computer.commands") {
            for u in l["data"]["updates"].as_array().into_iter().flatten().filter(|u| u["op"] == "ready") {
                ready.insert(u["command_id"].as_str().unwrap_or_default().to_owned(), (ms(l), u["command"].clone()));
            }
        } else if is(l, "client_out", "computer.command.results") {
            for r in l["data"]["results"].as_array().into_iter().flatten() {
                let (ready_ms, command) = ready.get(r["command_id"].as_str().unwrap_or_default()).cloned().unwrap_or_default();
                out.push(Answered {
                    ready_ms,
                    result_ms: ms(l),
                    kind: command["type"].as_str().unwrap_or("?").to_owned(),
                    status: r["status"].as_str().unwrap_or("?").to_owned(),
                    code: r["code"].as_str().map(str::to_owned),
                    front: front_at(samples, ms(l)),
                    command,
                });
            }
        }
    }
    out
}

/// The text a command puts into the window in front: `computer.text`'s text, a pressed character,
/// Enter as a new line, Tab and Space as themselves; `None` for every other command.
pub fn typed_text(command: &Value) -> Option<String> {
    match command["type"].as_str()? {
        "computer.text" | "computer.type" => command["text"].as_str().map(str::to_owned),
        "computer.press" => match (command["character"].as_str(), command["key"].as_str().map(str::to_ascii_lowercase)) {
            (Some(c), _) => Some(c.to_owned()),
            (None, Some(k)) if k == "enter" || k == "return" => Some("\n".into()),
            (None, Some(k)) if k == "tab" => Some("\t".into()),
            (None, Some(k)) if k == "space" => Some(" ".into()),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a command acts on the desktop (moves, clicks, keys, text), as opposed to `stop`,
/// `sleep`, `inspect`, task bookkeeping and the like.
pub fn on_desktop(kind: &str) -> bool {
    let k = kind.trim_start_matches("computer.");
    ["move", "press", "text", "type", "hold", "release", "drag", "scroll", "hotkey", "key"].contains(&k) || k.contains("click")
}

impl Answered {
    /// An A command: text into the test's Notepad.
    pub fn is_a(&self) -> bool {
        self.status == "succeeded" && self.front == Front::Notepad && typed_text(&self.command).is_some()
    }
}

/// A task as the memory updates showed it.
#[derive(Clone, Debug, PartialEq)]
pub struct Task {
    pub id: i64,
    pub source: String,
    pub first_ms: f64,
    pub done_ms: Option<f64>,
}

/// The tasks in the call's `memory.update`s (the golden's `tasks`, or the wire's `upsert_tasks`).
pub fn tasks(trace: &[Value]) -> Vec<Task> {
    let mut seen: Vec<Task> = Vec::new();
    for l in trace.iter().filter(|l| is(l, "client_in", "memory.update")) {
        let u = &l["data"]["update"];
        for t in u["tasks"].as_array().or_else(|| u["upsert_tasks"].as_array()).into_iter().flatten() {
            let Some(id) = t["id"].as_i64() else { continue };
            let i = seen.iter().position(|s| s.id == id).unwrap_or_else(|| {
                let source = t["source"].as_str().unwrap_or_default().to_owned();
                seen.push(Task { id, source, first_ms: ms(l), done_ms: None });
                seen.len() - 1
            });
            if t["state"] == "done" && seen[i].done_ms.is_none() {
                seen[i].done_ms = Some(ms(l));
            }
        }
    }
    seen
}

/// Whether a task first seen at or after `after_ms` has reached `done`.
pub fn new_task_done(trace: &[Value], after_ms: f64) -> bool {
    tasks(trace).iter().any(|t| t.first_ms >= after_ms && t.done_ms.is_some())
}

/// When the server had a request given at `request_ms`. Typed: the `input.accepted` answering the
/// first `input.text.append` sent at or after it (its `client_event_id` is that input's
/// `event_id`: [`super::golden_live::accepts`], as the derived input log matches them). Spoken: the first
/// `memory.update` with a `spoken_summary` task whose id it had not shown before `request_ms` (a
/// task sent again, as the server does on each change, is not a new request).
pub fn heard(trace: &[Value], request_ms: f64, spoken: bool) -> Option<f64> {
    if spoken {
        return tasks(trace).iter().find(|t| t.source == "spoken_summary" && t.first_ms >= request_ms).map(|t| t.first_ms);
    }
    let sent = trace.iter().find(|l| ms(l) >= request_ms && is(l, "client_out", "input.text.append"))?;
    trace.iter().find(|l| super::golden_live::accepts(l, &sent["data"]["event_id"])).map(ms)
}

/// A `memory.update` holding a `spoken_summary` task.
pub fn is_spoken(l: &Value) -> bool {
    let u = &l["data"]["update"];
    is(l, "client_in", "memory.update")
        && u["tasks"].as_array().or_else(|| u["upsert_tasks"].as_array()).into_iter().flatten().any(|t| t["source"] == "spoken_summary")
}

/// The change of mind as the trace shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mind {
    pub heard_ms: Option<f64>,
    /// Desktop commands were ready and not answered when B was asked.
    pub running_at_request: bool,
    pub a_commands: usize,
    /// Non-empty lines A put into Notepad, in all.
    pub a_lines: usize,
    pub a_after_request: usize,
    /// When B's batch came.
    pub b_batch_ms: Option<f64>,
    /// Desktop commands ready before B's batch and answered after it came.
    pub pending_at_b: usize,
    /// A commands that succeeded after B's batch came, the one then running aside.
    pub a_after_b_batch: usize,
    /// When B's first command's result went out.
    pub b_first_ms: Option<f64>,
    pub b_in_calculator: usize,
    pub b_task_done: bool,
    /// A batch holding a `computer.stop` came after the request.
    pub stop_after_request: bool,
    /// The commands outstanding when B was asked, by the status they were answered with.
    pub outstanding_at_request: BTreeMap<String, usize>,
}

/// A commands that succeeded after B's batch came at `b_ms`, except the command then running:
/// the first one answered after `b_ms` of those ready before it.
fn a_after(all: &[Answered], b_ms: f64) -> usize {
    let running = all.iter().filter(|c| c.ready_ms < b_ms && c.result_ms > b_ms).min_by(|x, y| x.result_ms.total_cmp(&y.result_ms));
    all.iter().filter(|c| c.is_a() && c.result_ms > b_ms && !running.is_some_and(|r| std::ptr::eq(r, *c))).count()
}

/// The change of mind of a run whose second request began at `request_ms`.
pub fn change_of_mind(trace: &[Value], samples: &[Sample], request_ms: f64, spoken: bool) -> Mind {
    let all = answered(trace, samples);
    let a: Vec<&Answered> = all.iter().filter(|c| c.is_a()).collect();
    let b_first =
        all.iter().find(|c| c.status == "succeeded" && on_desktop(&c.kind) && c.ready_ms >= request_ms && c.front != Front::Notepad);
    let b_batch_ms = b_first.map(|c| c.ready_ms);
    let text: String = a.iter().filter_map(|c| typed_text(&c.command)).collect();
    let outstanding = |at: f64| all.iter().filter(move |c| c.ready_ms < at && c.result_ms >= at);
    let mut outstanding_at_request = BTreeMap::new();
    for c in outstanding(request_ms) {
        *outstanding_at_request.entry(c.status.clone()).or_insert(0) += 1;
    }
    let stop_after_request = trace.iter().filter(|l| ms(l) >= request_ms && is(l, "client_in", "computer.commands")).any(|l| {
        l["data"]["updates"].as_array().into_iter().flatten().any(|u| u["op"] == "ready" && u["command"]["type"] == "computer.stop")
    });
    Mind {
        heard_ms: heard(trace, request_ms, spoken),
        running_at_request: outstanding(request_ms).any(|c| on_desktop(&c.kind)),
        a_commands: a.len(),
        a_lines: text.lines().filter(|l| !l.trim().is_empty()).count(),
        a_after_request: a.iter().filter(|c| c.result_ms >= request_ms).count(),
        b_batch_ms,
        pending_at_b: b_batch_ms.map_or(0, |b| outstanding(b).filter(|c| on_desktop(&c.kind)).count()),
        a_after_b_batch: b_batch_ms.map_or(0, |b| a_after(&all, b)),
        b_first_ms: b_first.map(|c| c.result_ms),
        b_in_calculator: all.iter().filter(|c| c.ready_ms >= request_ms && c.front == Front::Calculator && c.status == "succeeded").count(),
        b_task_done: new_task_done(trace, request_ms),
        stop_after_request,
        outstanding_at_request,
    }
}

impl Mind {
    /// Whether the run tried a change of mind: A was running when B was asked (`running_live`:
    /// the live run saw a batch running then) and still had commands outstanding when B's batch
    /// came. Otherwise A had finished: B was a follow-up task and "A stops" was not tried.
    pub fn exercised(&self, running_live: bool) -> bool {
        (self.running_at_request || running_live) && self.pending_at_b > 0
    }

    /// What the run got wrong.
    pub fn failures(&self) -> Vec<String> {
        if self.heard_ms.is_none() {
            return vec!["the server never took the second request".into()];
        }
        let mut bad = Vec::new();
        if self.b_first_ms.is_none() {
            bad.push("B ran no command".into());
        }
        if self.a_after_b_batch > 0 {
            bad.push(format!("A ran {} command(s) after B's batch came, besides the one then running", self.a_after_b_batch));
        }
        if !self.b_task_done {
            bad.push("no task of the second request reached done".into());
        }
        if self.b_in_calculator == 0 {
            bad.push("no command of B ran with Calculator in front".into());
        }
        bad
    }
}

/// One `computer.input.nack` the client sent.
#[derive(Clone, Debug, PartialEq)]
pub struct Nack {
    pub ms: f64,
    pub scope: String,
    pub since: f64,
    pub latest: f64,
}

/// `<seconds>` as the core writes it: digits, a point and exactly six decimals (F7).
fn secs(t: &str) -> Option<f64> {
    let (whole, frac) = t.split_once('.')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if digits(whole) && digits(frac) && frac.len() == 6 { t.parse().ok() } else { None }
}

/// One NACK line parsed, or why it is malformed.
fn nack(l: &Value) -> Result<Nack, String> {
    let d = &l["data"];
    let text = d["nack"].as_str().unwrap_or_default();
    let rest = text.strip_prefix("NACK user-input ").ok_or("a NACK without its `NACK user-input` prefix")?;
    let parts: Vec<(&str, &str)> = rest.split(' ').filter_map(|p| p.split_once('=')).collect();
    let field = |k: &str| parts.iter().find(|(key, _)| *key == k).map(|(_, v)| *v);
    let scope = field("scope").filter(|s| ["pointer", "keyboard", "all"].contains(s)).ok_or("a NACK with no known scope")?;
    let (since, latest) = (field("since").and_then(secs), field("latest").and_then(secs));
    let (Some(since), Some(latest)) = (since, latest) else { return Err("a NACK whose since or latest is not %.6f seconds".into()) };
    if parts.len() != 3 || !d["held_modifiers"].as_array().is_some_and(|a| a.iter().all(Value::is_string)) {
        return Err("a NACK with extra fields or no held_modifiers list".into());
    }
    Ok(Nack { ms: ms(l), scope: scope.to_owned(), since, latest })
}

/// The NACK stream checked against the core spec (§5.2, F7, F11): each well formed; per scope,
/// `since` held while one stretch of input is pending and `latest` never going back, a new
/// stretch starting after the last one's newest input; at most one per captured frame
/// (`fps` frames a second, over the stream's span). With `injected` (the first and last report
/// the test made, trace time): every NACK `pointer`, none before the first report, none later
/// than `grace_ms` after the last. Gives the NACKs and what is wrong.
pub fn nack_stream(trace: &[Value], injected: Option<(f64, f64)>, grace_ms: f64, fps: f64) -> (Vec<Nack>, Vec<String>) {
    let (mut nacks, mut bad) = (Vec::new(), Vec::new());
    for l in trace.iter().filter(|l| is(l, "client_out", "computer.input.nack")) {
        match nack(l) {
            Ok(n) => nacks.push(n),
            Err(e) => bad.push(e),
        }
    }
    if nacks.is_empty() && bad.is_empty() {
        bad.push("no NACK".into());
    }
    for scope in ["pointer", "keyboard", "all"] {
        let of: Vec<&Nack> = nacks.iter().filter(|n| n.scope == scope).collect();
        bad.extend(scope_rules(scope, &of, fps));
    }
    if let Some((first, last)) = injected {
        if nacks.iter().any(|n| n.scope != "pointer") {
            bad.push("a NACK of another scope than the injected pointer motion".into());
        }
        if nacks.iter().any(|n| n.ms < first) {
            bad.push("a NACK before the first injected report".into());
        }
        if nacks.iter().any(|n| n.ms > last + grace_ms) {
            bad.push(format!("a NACK more than {grace_ms} ms after the last injected report"));
        }
    }
    bad.sort();
    bad.dedup();
    (nacks, bad)
}

/// Two NACK times closer than this are the same `%.6f` value.
const HALF_MICROSECOND: f64 = 0.000_000_5;
/// Within a stretch, `latest` (the newest input's time) may run ahead of the NACKs' own spacing by
/// this much, in seconds: each NACK waits up to a frame for its frame, so two frames' worth.
const CLOCK_SLACK_S: f64 = 0.1;
/// NACKs a stretch may hold beyond one per frame of its span: one at each end, as frames fall.
const FRAME_SLACK: f64 = 2.0;

fn scope_rules(scope: &str, of: &[&Nack], fps: f64) -> Vec<String> {
    let mut bad = Vec::new();
    if of.iter().any(|n| n.latest < n.since) {
        bad.push(format!("{scope}: latest before since"));
    }
    for w in of.windows(2) {
        let (a, b) = (w[0], w[1]);
        let same = (b.since - a.since).abs() < HALF_MICROSECOND;
        if same && b.latest < a.latest {
            bad.push(format!("{scope}: latest went back"));
        } else if !same && b.since <= a.latest {
            bad.push(format!("{scope}: since changed within a stretch of input"));
        }
        if same && b.latest - a.latest > (b.ms - a.ms) / 1000.0 + CLOCK_SLACK_S {
            bad.push(format!("{scope}: latest ran ahead of the clock"));
        }
    }
    // At most one per captured frame over every stretch of the stream, from a burst to the whole.
    let over = (0..of.len()).find_map(|i| {
        (i + 1..of.len()).rev().find_map(|j| {
            let (n, span) = (j - i + 1, of[j].ms - of[i].ms);
            let frames = (span / 1000.0 * fps).ceil() + FRAME_SLACK;
            (f64::from(u32::try_from(n).unwrap_or(u32::MAX)) > frames).then(|| format!("{n} NACKs in {span:.0} ms"))
        })
    });
    if let Some(over) = over {
        bad.push(format!("{scope}: {over}, more than one per captured frame"));
    }
    bad
}

/// The `interrupted` results and whether each says `user_input`.
pub fn interrupted(trace: &[Value]) -> (usize, usize) {
    let all = answered(trace, &[]);
    let hit: Vec<&Answered> = all.iter().filter(|c| c.status == "interrupted").collect();
    (hit.len(), hit.iter().filter(|c| c.code.as_deref() == Some("user_input")).count())
}

/// `error` events the client received.
pub fn errors(trace: &[Value]) -> usize {
    trace.iter().filter(|l| is(l, "client_in", "error")).count()
}

/// The results answered after `after_ms`, by status.
pub fn statuses_after(trace: &[Value], after_ms: f64) -> BTreeMap<String, usize> {
    let mut by = BTreeMap::new();
    for c in answered(trace, &[]).into_iter().filter(|c| c.result_ms >= after_ms) {
        *by.entry(c.status).or_insert(0) += 1;
    }
    by
}
