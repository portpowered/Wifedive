//! Golden replay (Task 7): every recording of every scenario replays through the core on the
//! virtual clock, and its manifest checks are scored against what our core sent, with the golden
//! check evaluator (`support/checks.rs`; on the recordings themselves it gives the verdicts in the
//! private set's `reference-status.json`, all 282 passing).
//!
//! The recordings of real sessions are private (`support/private_goldens.rs`: the folder
//! `PORTOS_SKYDIVE_GOLDENS` names); the tests that need them print one line and skip when it is
//! absent. The public synthetic set (`tests/goldens-synthetic`) always replays, and every one of
//! its checks must be a core pass.
//!
//! One test per private scenario. Each prints a verdict per check: `pass` (the core alone), `stand-in` or
//! `probe` (passes only with the R7 capture or probe stand-in; the set is pinned in [`STANDINS`]),
//! `deviation` (a reference behaviour the spec rules against, listed with its exact detail in
//! `expected-deviations.json` in the private set), `skip` (G3) or `FAIL`. It fails on a `FAIL`, on a
//! listed deviation or stand-in whose verdict or detail changed, or that did not happen. Every replay also checks the wire-order guarantees O1, O2, O3, O4, O5, O6 and O7
//! (spec 8) and that every system's `check()` holds at the end; the scored replay is also run on
//! the fine grid (inputs and schedule every 0.1 ms, core pacing still 5 ms) and must send the same
//! messages apart from times (plan 4). `golden_score` prints the totals.
#![allow(clippy::disallowed_methods, clippy::unwrap_used, clippy::print_stdout)]

#[path = "support/checks.rs"]
mod checks;
#[path = "support/golden.rs"]
mod golden;
#[path = "support/norm.rs"]
mod norm;
#[path = "support/order.rs"]
mod order;
#[path = "support/pagination.rs"]
mod pagination;
#[path = "support/private_goldens.rs"]
mod private_goldens;
#[path = "support/timing.rs"]
mod timing;
#[path = "support/trace.rs"]
mod trace;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;

use checks::{Outcome, Traces};
use golden::{Opts, Recording, StandIn, TICK, TICK_FINE};
use serde_json::{Value, json};

/// Every matched submission starts Thinking until its first batch. Two receipts can share
/// that batch in active-session-submit, so compare the whole sequence of flag changes.
#[test]
fn thinking_between_each_accepted_submission_and_its_first_batch() {
    use portos_skydive_core::effects::Effect;
    use portos_skydive_core::sim::{Note, Sent};

    if private_goldens::require().is_none() {
        return;
    }

    for name in ["active-session-submit", "multi-turn"] {
        let recordings = golden::scenario(name);
        assert!(!recordings.is_empty());
        for rec in recordings {
            let run = golden::run(&rec, Opts::CORE);
            let sim = &run.replay.sim;
            let submitted = rec.lines.iter().filter(|l| l["signal"] == "client_out" && l["type"] == "input.text.append").count();
            let accepted: Vec<_> = run.replay.notes().iter().filter_map(|(t, n)| (*n == Note::TextAccepted).then_some(*t)).collect();
            assert!(submitted > 0);
            assert_eq!(accepted.len(), submitted);
            let mut expected = Vec::new();
            for start in accepted {
                let first = run.batches.iter().find(|&&t| t > start).unwrap();
                let end = sim.clock.align_up(*first);
                if expected.last() != Some(&(end, false)) {
                    expected.extend([(start, true), (end, false)]);
                }
            }
            let mut actual = Vec::new();
            let mut thinking = false;
            for (t, sent) in sim.sent() {
                if let Sent::Effect(Effect::UiState(ui)) = sent
                    && ui.thinking != thinking
                {
                    thinking = ui.thinking;
                    actual.push((*t, thinking));
                }
            }
            assert_eq!(actual, expected, "{name}");
        }
    }
}

#[test]
fn microphone_acceptance_starts_thinking_before_the_first_command() {
    use portos_skydive_core::effects::Effect;
    use portos_skydive_core::sim::Sent;

    if private_goldens::require().is_none() {
        return;
    }
    let recordings = golden::scenario("audio-input");
    let rec = recordings.iter().find(|rec| rec.id == "real-server-audio-replay-141").unwrap();
    assert!(!rec.lines.iter().any(|l| l["signal"] == "client_out" && l["type"] == "input.text.append"));
    let accepted = rec
        .lines
        .iter()
        .find(|l| {
            let update = &l["data"]["update"];
            l["signal"] == "client_in"
                && l["type"] == "memory.update"
                && update
                    .get("upsert_tasks")
                    .or_else(|| update.get("tasks"))
                    .and_then(Value::as_array)
                    .is_some_and(|tasks| tasks.iter().any(|t| t["source"] == "spoken_summary" && t["state"] == "active"))
        })
        .unwrap();
    let run = golden::run(rec, Opts::CORE);
    let sim = &run.replay.sim;
    let start = sim.clock.align_up(golden::at_dt(golden::dt(accepted)));
    let first = sim.clock.align_up(run.batches[0]);
    assert!(start < first);
    let thinking: Vec<_> =
        sim.sent().iter().filter_map(|(t, sent)| matches!(sent, Sent::Effect(Effect::UiState(ui)) if ui.thinking).then_some(*t)).collect();
    assert_eq!(thinking, [start], "repeated updates to the existing speech task do not restart Thinking");
    assert!(sim.sent().iter().any(|(t, sent)| *t == first && matches!(sent, Sent::Effect(Effect::UiState(ui)) if !ui.thinking)));
}

/// A recorded behaviour the spec rules against: the check, and what our core's failure of it
/// looks like, exactly. A `command_status_by_type` check lists each count that differs from the
/// recording with its own ruling; any other check pins the evaluator's detail.
struct Deviation {
    key: String,
    detail: Option<String>,
    /// `type:status` -> (recorded, ours).
    differences: BTreeMap<String, (u64, u64)>,
}

fn deviations() -> Vec<Deviation> {
    let text = fs::read_to_string(golden::goldens_dir().join("expected-deviations.json")).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    let words = |d: &Value, keys: &[&str]| {
        for key in keys {
            assert!(d[*key].as_str().is_some_and(|s| !s.is_empty()), "deviation without {key}: {d}");
        }
    };
    v["deviations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            words(d, &["scenario", "recording", "check"]);
            let mut differences = BTreeMap::new();
            for x in d["differences"].as_array().into_iter().flatten() {
                words(x, &["key", "spec", "why"]);
                differences.insert(x["key"].as_str().unwrap().to_owned(), (x["recorded"].as_u64().unwrap(), x["ours"].as_u64().unwrap()));
            }
            if differences.is_empty() {
                words(d, &["detail", "spec", "why"]);
            }
            Deviation {
                key: format!("{}/{}/{}", d["scenario"].as_str().unwrap(), d["recording"].as_str().unwrap(), d["check"].as_str().unwrap()),
                detail: d["detail"].as_str().map(str::to_owned),
                differences,
            }
        })
        .collect()
}

/// The checks that pass only with an R7 stand-in, and which one. A check that moves into or out of
/// this set fails its scenario's test.
///
/// The capture stand-in: recording 141 logged `inspect_started_no_highres` and its inspect timed
/// out; without the stand-in our capture sends the IDR and our inspect succeeds. The probe
/// stand-in: the recorder's NACK probe is not among the recorded inputs, so its motion is placed
/// from the recorded NACK times; only the label of this one check rests on it.
const STANDINS: &[(&str, StandIn)] = &[
    ("audio-input/real-server-audio-replay-141/roundtrip_commands", StandIn::Capture),
    ("failure-modes/malformed-nack-invalid-event/nack_sent_outbound", StandIn::Probe),
    ("image-inspection/real-server-audio-replay-141/inspect_timeout_result", StandIn::Capture),
    ("ink/real-server-audio-replay-141/ink_results", StandIn::Capture),
    ("keyboard-mouse/real-server-audio-replay-141/desktop_results", StandIn::Capture),
];

/// Per scenario: checks the core passes alone, passes only with the capture stand-in, passes only
/// with the probe stand-in, fails as listed deviations, skips (G3), and fails.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
struct Tally {
    total: usize,
    pass: usize,
    standin: usize,
    probe: usize,
    deviation: usize,
    skip: usize,
    fail: usize,
}

/// What the pinned lists say about one check.
#[derive(Clone, Copy)]
struct Listed<'a> {
    dev: Option<&'a Deviation>,
    standin: Option<StandIn>,
}

impl Listed<'_> {
    /// The problem when the check is not what it is listed as, given what it is.
    fn unless(self, key: &str, is: &str) -> Option<String> {
        match (self.dev, self.standin) {
            (Some(_), _) if is != "deviation" => Some(format!("{key}: listed as a deviation but is a {is}")),
            (_, Some(s)) if is != "stand-in" => Some(format!("{key}: listed as a {s:?} stand-in but is a {is}")),
            _ => None,
        }
    }
}

/// Our traces and metrics for one replay.
struct Scored {
    client: Vec<Value>,
    server: Vec<Value>,
    metrics: Value,
}

impl Scored {
    fn new(run: &golden::Run) -> Self {
        let client = trace::trace(run);
        let server = trace::server_trace(&client);
        let metrics = trace::metrics(run, &client);
        Self { client, server, metrics }
    }

    fn eval(&self, check: &Value) -> Outcome {
        checks::eval(check, Traces { client: &self.client, server: &self.server }, &self.metrics)
    }
}

/// `type:status` counts that differ between a `command_status_by_type` check and our trace.
fn status_differences(check: &Value, client: &[Value]) -> BTreeMap<String, (u64, u64)> {
    let ours: BTreeMap<String, u64> = checks::status_counts(client).into_iter().collect();
    let expect = check["expect"].as_object().cloned().unwrap_or_default();
    let keys: Vec<&String> = expect.keys().chain(ours.keys()).collect();
    keys.into_iter()
        .filter_map(|k| {
            let (e, o) = (expect.get(k).and_then(Value::as_u64).unwrap_or(0), ours.get(k).copied().unwrap_or(0));
            (e != o).then(|| (k.clone(), (e, o)))
        })
        .collect()
}

/// Whether our failure of `check` is exactly the listed deviation; the difference if not.
fn matches_deviation(d: &Deviation, check: &Value, detail: &str, core: &Scored) -> Result<(), String> {
    if d.differences.is_empty() {
        let want = d.detail.as_deref().unwrap_or_default();
        return if want == detail { Ok(()) } else { Err(format!("deviation detail changed: listed `{want}`, now `{detail}`")) };
    }
    let got = status_differences(check, &core.client);
    if got == d.differences { Ok(()) } else { Err(format!("deviation counts changed: listed {:?}, now {got:?}", d.differences)) }
}

/// One check's verdict: its word, detail, and a problem if any. `applied` is the stand-ins the
/// scored replay applied.
fn verdict(
    check: &Value,
    key: &str,
    (core, with): (&Scored, &Scored),
    applied: &[StandIn],
    listed: Listed<'_>,
    t: &mut Tally,
) -> (&'static str, String, Option<String>) {
    t.total += 1;
    match (core.eval(check), with.eval(check)) {
        (Outcome::Skip(d), _) => {
            t.skip += 1;
            ("skip", d, listed.unless(key, "skip"))
        }
        (Outcome::Pass(d), _) => {
            t.pass += 1;
            ("pass", d, listed.unless(key, "core pass"))
        }
        (Outcome::Fail(c), Outcome::Pass(d)) => {
            let detail = format!("{d} (without stand-ins: {c})");
            let problem = match (applied, listed.standin) {
                _ if listed.dev.is_some() => listed.unless(key, "stand-in pass"),
                ([kind], Some(l)) if *kind == l => None,
                (_, l) => Some(format!("{key}: a stand-in pass with {applied:?}, listed as {l:?}")),
            };
            if applied == [StandIn::Probe] {
                t.probe += 1;
                ("probe", detail, problem)
            } else {
                t.standin += 1;
                ("stand-in", detail, problem)
            }
        }
        (Outcome::Fail(d), _) => {
            if let Some(dv) = listed.dev {
                t.deviation += 1;
                let p = matches_deviation(dv, check, &d, core).err().map(|e| format!("{key}: {e}"));
                ("deviation", d, p.or_else(|| listed.unless(key, "deviation")))
            } else {
                t.fail += 1;
                ("FAIL", d.clone(), Some(format!("{key}: {d}")))
            }
        }
    }
}

/// Replays one recording; returns its tally, its report lines, and its problems.
fn replay(rec: &Recording, devs: &[Deviation], used: &mut Vec<String>) -> (Tally, String, Vec<String>) {
    let core_run = golden::run(rec, Opts::CORE);
    let run = golden::run(rec, Opts::SCORED);
    let (core, with) = (Scored::new(&core_run), Scored::new(&run));
    let (mut t, mut out, mut problems) = (Tally::default(), String::new(), Vec::new());
    for check in &rec.checks {
        let key = format!("{}/{}/{}", rec.scenario, rec.id, check["id"].as_str().unwrap());
        let listed = Listed { dev: devs.iter().find(|d| d.key == key), standin: STANDINS.iter().find(|(k, _)| *k == key).map(|(_, s)| *s) };
        if listed.dev.is_some() || listed.standin.is_some() {
            used.push(key.clone());
        }
        let (word, detail, problem) = verdict(check, &key, (&core, &with), &run.standins, listed, &mut t);
        problems.extend(problem);
        writeln!(out, "  {word:9} {}: {detail}", check["id"].as_str().unwrap()).unwrap();
    }
    let fine = golden::run(rec, Opts { tick_ns: TICK_FINE, ..Opts::SCORED });
    let mut runs = vec![(&core_run, "core"), (&run, "5 ms"), (&fine, "0.1 ms grid")];
    let hangup = hangup_at(rec);
    let variant = hangup.as_ref().map(|_| golden::run(rec, Opts { ignore_hangup: true, ..Opts::SCORED }));
    if let (Some(v), Some(h)) = (&variant, &hangup) {
        runs.push((v, "ignoring hangup"));
        match past_hangup(v, h) {
            Ok(note) => writeln!(out, "  {note}").unwrap(),
            Err(e) => problems.push(format!("{}/{}: {e}", rec.scenario, rec.id)),
        }
    }
    for (r, name) in runs {
        // O1 startup telemetry first (tests/support/order.rs `o1`), on every replay of every scenario.
        // O2 `memory.updated` in update order, each after its commit (`o2`).
        // O3 each result immediately followed by its command telemetry (`o3`).
        // O4 results in command order, except inspect and confirm (`o4`).
        // O5 history frames in (page, chunk) order, contiguous (`o5`; runs where the sim has a history store).
        // O6 at most one NACK per frame and none without real input pending (`o6`).
        // O7 nothing after `session.close` (`o7`).
        if let Err(e) = order::check(r) {
            problems.push(format!("{}/{} {name}: {e}", rec.scenario, rec.id));
        }
        if let Err(v) = r.replay.sim.schedule().check() {
            problems.push(format!("{}/{} {name}: check() {v:?}", rec.scenario, rec.id));
        }
    }
    problems.extend(same_messages(&run, &fine, hangup.is_some()).map(|d| format!("{}/{}: {d}", rec.scenario, rec.id)));
    (t, out, problems)
}

/// The first `computer.hangup`'s command id and arrival, if one arrives.
fn hangup_at(rec: &Recording) -> Option<(Value, f64)> {
    rec.lines.iter().filter(|l| l["signal"] == "client_in").find_map(|l| {
        let u = l["data"]["updates"].as_array()?.iter().find(|u| u["command"]["type"] == "computer.hangup")?;
        Some((u["command_id"].clone(), golden::dt(l)))
    })
}

/// The commands fed before our `session.close` that got no result, and the updates fed before it
/// that got no acknowledgement (a chunked one counts at its last chunk), skipping preview updates.
fn unanswered(run: &golden::Run) -> Vec<String> {
    let client = trace::trace(run);
    let close = client.iter().find(|l| l["signal"] == "client_out" && l["type"] == "session.close").map_or(f64::MAX, golden::dt);
    let out_ids = |ty: &str, list: &str, key: &str| -> Vec<Value> {
        let lines = client.iter().filter(|l| l["signal"] == "client_out" && l["type"] == ty);
        lines
            .flat_map(
                |l| if list.is_empty() { vec![l["data"][key].clone()] } else { l["data"][list].as_array().cloned().unwrap_or_default() },
            )
            .collect()
    };
    let results: Vec<Value> = out_ids("computer.command.results", "results", "").iter().map(|r| r["command_id"].clone()).collect();
    let acks = out_ids("memory.updated", "", "update_id");
    let mut missing = Vec::new();
    for l in client.iter().filter(|l| l["signal"] == "client_in" && golden::dt(l) < close) {
        let d = &l["data"];
        for u in d["updates"].as_array().into_iter().flatten().filter(|u| u["op"] == "ready" && !results.contains(&u["command_id"])) {
            missing.push(format!("result for {}", u["command_id"]));
        }
        let last_chunk = d["chunk"]["index"].as_u64().zip(d["chunk"]["count"].as_u64()).is_some_and(|(i, n)| i + 1 == n);
        let uid = if last_chunk { &d["chunk"]["update_id"] } else { &d["update"]["update_id"] };
        if l["type"] == "memory.update" && !uid.is_null() && !acks.contains(uid) {
            missing.push(format!("ack for {uid}"));
        }
    }
    missing
}

/// R10: the variant that ignores the hangup gets past it: every command fed before the user's
/// close gets a result and every update an acknowledgement, those after the hangup included.
fn past_hangup(variant: &golden::Run, (id, at): &(Value, f64)) -> Result<String, String> {
    let missing = unanswered(variant);
    if !missing.is_empty() {
        return Err(format!("ignoring the hangup still leaves {} unanswered: {:?}", missing.len(), &missing[..missing.len().min(4)]));
    }
    let ups: Vec<&Value> = variant.fed.iter().flat_map(|l| l["data"]["updates"].as_array().into_iter().flatten()).collect();
    let commands = ups.iter().skip_while(|u| u["command_id"] != *id).filter(|u| u["op"] == "ready").count();
    let updates = variant.fed.iter().filter(|l| golden::dt(l) > *at && l["type"] == "memory.update").count();
    let counts: Vec<String> = checks::status_counts(&trace::trace(variant)).iter().map(|(k, n)| format!("{k} {n}")).collect();
    Ok(format!(
        "ignoring the hangup: {commands} later commands and {updates} later update messages answered, O1-O7 and check() hold; results: {}",
        counts.join(", ")
    ))
}

/// Plan 4: the replay on the 0.1 ms grid sends the same messages as at 5 ms apart from times, type
/// by type (the order across types is not guaranteed, spec 8). The first difference, if any.
///
/// With a hangup, the acknowledgements are left out: an update that lands in the hangup's own
/// tick is applied before the close and acknowledged before it (follow-up Q7), while on the fine
/// grid the hangup's tick comes first and routing drops that update.
fn same_messages(run: &golden::Run, fine: &golden::Run, hangup: bool) -> Option<String> {
    let (mut a, mut b) = (order::by_type(run), order::by_type(fine));
    if hangup {
        a.remove("memory.updated");
        b.remove("memory.updated");
    }
    let ty = a.keys().chain(b.keys()).find(|k| a.get(*k) != b.get(*k))?;
    let (x, y) = (a.get(ty).cloned().unwrap_or_default(), b.get(ty).cloned().unwrap_or_default());
    let at = x.iter().zip(&y).position(|(p, q)| p != q).unwrap_or(x.len().min(y.len()));
    Some(format!(
        "5 ms and the 0.1 ms grid send different {ty} ({} and {}), first at {at}: {:?} / {:?}",
        x.len(),
        y.len(),
        x.get(at),
        y.get(at)
    ))
}

fn add(a: Tally, b: Tally) -> Tally {
    Tally {
        total: a.total + b.total,
        pass: a.pass + b.pass,
        standin: a.standin + b.standin,
        probe: a.probe + b.probe,
        deviation: a.deviation + b.deviation,
        skip: a.skip + b.skip,
        fail: a.fail + b.fail,
    }
}

fn scenario_tally(name: &str) -> (Tally, String, Vec<String>) {
    scenario_tally_in(&golden::goldens_dir(), name, &deviations())
}

fn scenario_tally_in(root: &std::path::Path, name: &str, devs: &[Deviation]) -> (Tally, String, Vec<String>) {
    let (mut tally, mut out, mut problems, mut used) = (Tally::default(), String::new(), Vec::new(), Vec::new());
    for rec in golden::scenario_in(root, name) {
        let (t, lines, p) = replay(&rec, devs, &mut used);
        let line = format!(
            "{} pass, {} stand-in, {} probe stand-in, {} deviation, {} skip, {} fail of {}",
            t.pass, t.standin, t.probe, t.deviation, t.skip, t.fail, t.total
        );
        writeln!(out, "{name}/{}: {line}", rec.id).unwrap();
        out.push_str(&lines);
        tally = add(tally, t);
        problems.extend(p);
    }
    let prefix = format!("{name}/");
    for key in devs.iter().map(|d| d.key.as_str()).chain(STANDINS.iter().map(|(k, _)| *k)).filter(|k| k.starts_with(&prefix)) {
        if !used.iter().any(|u| u == key) {
            problems.push(format!("listed check never scored: {key}"));
        }
    }
    (tally, out, problems)
}

fn scenario_test(name: &str) {
    if private_goldens::require().is_none() {
        return;
    }
    let (_, out, problems) = scenario_tally(name);
    println!("{out}");
    assert!(problems.is_empty(), "{name}:\n{}", problems.join("\n"));
}

macro_rules! scenarios {
    ($($f:ident => $name:literal),* $(,)?) => {
        $(#[test] fn $f() { scenario_test($name); })*
        const SCENARIOS: &[&str] = &[$($name),*];
    };
}

scenarios! {
    active_session_submit => "active-session-submit",
    audio_active_action => "audio-active-action",
    audio_input => "audio-input",
    failure_modes => "failure-modes",
    full_tool_calls => "full-tool-calls",
    game_2048 => "game-2048",
    image_inspection => "image-inspection",
    ink => "ink",
    input_text => "input-text",
    keyboard_mouse => "keyboard-mouse",
    model_tools => "model-tools",
    multi_turn => "multi-turn",
    piano => "piano",
    sentinel => "sentinel",
    session_close => "session-close",
    session_continuation => "session-continuation",
    session_new => "session-new",
    time_sensitive_reaction => "time-sensitive-reaction",
}

/// Every scenario directory has its test.
#[test]
fn every_scenario_has_a_test() {
    let Some(dir) = private_goldens::require() else { return };
    assert_eq!(golden::scenario_names(&dir), SCENARIOS);
}

/// The overall score, per scenario: checks the core passes alone, passes only with the capture
/// stand-in, passes only with the probe stand-in, fails as listed deviations, skips (G3), and
/// fails. Every column is pinned.
#[test]
fn golden_score() {
    if private_goldens::require().is_none() {
        return;
    }
    let mut total = Tally::default();
    let mut table = String::from(
        "| scenario | core pass | stand-in pass | probe stand-in | deviations | skipped (G3) | failed | total |\n|---|---|---|---|---|---|---|---|\n",
    );
    let row = |name: &str, t: Tally| {
        format!("| {name} | {} | {} | {} | {} | {} | {} | {} |\n", t.pass, t.standin, t.probe, t.deviation, t.skip, t.fail, t.total)
    };
    for name in SCENARIOS {
        let (t, _, _) = scenario_tally(name);
        table.push_str(&row(name, t));
        total = add(total, t);
    }
    table.push_str(&row("**all**", total));
    println!("{table}");
    let want = Tally { total: 282, pass: 243, standin: 4, probe: 1, deviation: 11, skip: 23, fail: 0 };
    assert_eq!(total, want);
}

/// On the recordings themselves (client trace, server trace and metrics) the evaluator gives every
/// check the verdict and detail of the private set's `reference-status.json` (all 282 pass), over
/// the same lines.
#[test]
fn the_evaluator_scores_the_recordings_as_the_reference_does() {
    let Some(text) = private_goldens::read("reference-status.json") else { return };
    let status: Value = serde_json::from_str(&text).unwrap();
    let (mut total, mut wrong) = (0, Vec::new());
    for name in SCENARIOS {
        for rec in golden::scenario(name) {
            let published = &status["scenarios"][*name]["recordings"][&rec.id];
            let lines = (published["files"]["client_lines"].as_u64(), published["files"]["server_lines"].as_u64());
            if lines != (Some(rec.lines.len() as u64), Some(rec.server.len() as u64)) {
                wrong.push(format!("{name}/{}: lines {lines:?}, ours ({}, {})", rec.id, rec.lines.len(), rec.server.len()));
            }
            let traces = Traces { client: &rec.lines, server: &rec.server };
            for check in &rec.checks {
                total += 1;
                let id = check["id"].as_str().unwrap();
                let ours = checks::eval_raw(check, traces, &rec.metrics);
                let theirs = &published["checks"][id];
                let same = json!(ours.passed()) == theirs["ok"] && theirs["detail"].as_str() == Some(ours.detail());
                if !same {
                    wrong.push(format!("{name}/{}/{id}: ours {ours:?}, reference {theirs}", rec.id));
                }
            }
        }
    }
    assert_eq!(total, 282);
    assert_eq!(status["passed"], 18);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// History's flow control runs in the replays (carry 5): the fake transport takes every frame
/// History sends, exactly once, and reports `DcBuffered` back.
#[test]
fn history_flow_control_runs_in_the_replays() {
    if private_goldens::require().is_none() {
        return;
    }
    let mut reports = 0;
    for name in SCENARIOS {
        for rec in golden::scenario(name) {
            let run = golden::run(&rec, Opts { tick_ns: TICK, ..Opts::SCORED });
            let frames = run
                .replay
                .sim
                .sent()
                .iter()
                .filter(|(_, s)| matches!(s, portos_skydive_core::sim::Sent::Effect(portos_skydive_core::effects::Effect::WireHistory(_))))
                .count();
            let tr = run.replay.sim.transport().unwrap();
            assert_eq!(tr.taken() as usize, frames, "{name}/{}", rec.id);
            reports += tr.reports;
        }
    }
    assert!(reports > 0);
}

// ---------------------------------------------------------------------------------------------
// The public synthetic set
// ---------------------------------------------------------------------------------------------

/// The synthetic scenarios (`tests/goldens-synthetic`): hand-written traces in the recordings'
/// format, so the replay, the evaluator and O1-O7 run without the private set.
const SYNTHETIC: &[&str] = &["synthetic-click", "synthetic-key-press", "synthetic-memory-ack"];

#[test]
fn the_synthetic_set_is_the_listed_scenarios() {
    assert_eq!(golden::scenario_names(&golden::synthetic_dir()), SYNTHETIC);
}

/// Every synthetic check passes on the trace itself, and on the core's replay with no stand-in and
/// no deviation; O1-O7, every system's `check()` and the fine grid hold as for the private set.
#[test]
fn synthetic_goldens_replay_and_every_check_is_a_core_pass() {
    let mut total = Tally::default();
    for name in SYNTHETIC {
        for rec in golden::scenario_in(&golden::synthetic_dir(), name) {
            let traces = Traces { client: &rec.lines, server: &rec.server };
            for check in &rec.checks {
                let own = checks::eval_raw(check, traces, &rec.metrics);
                assert!(own.passed(), "{name}/{}/{}: the trace fails its own check: {own:?}", rec.id, check["id"]);
            }
        }
        let (t, out, problems) = scenario_tally_in(&golden::synthetic_dir(), name, &[]);
        println!("{out}");
        assert!(problems.is_empty(), "{name}:\n{}", problems.join("\n"));
        assert!(t.total > 0 && t.pass == t.total, "{name}: {t:?}\n{out}");
        total = add(total, t);
    }
    println!("synthetic goldens: {} checks, all core passes", total.total);
}
