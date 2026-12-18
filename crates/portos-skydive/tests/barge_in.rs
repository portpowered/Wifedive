//! Wire Task 24c, offline: the logic the live barge-in tests (`live_barge_in.rs`) decide with,
//! on recorded and made-up traces. Telling task A's commands from task B's, "A stops once B's
//! batch has come", whether a run exercised a change of mind at all, B completing, when the server
//! had a request, the NACK stream's rules, and the live form of the `audio-input` and
//! `audio-active-action` goldens' checks. Runs in every `cargo test`; the tests on the private recordings
//! skip with one line when the private goldens (`PORTOS_SKYDIVE_GOLDENS`) are absent.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod g3;

use g3::barge::{self, Front, Sample};
use g3::golden_live::{ACTIVE_TYPED, AUDIO_ACTIVE, AUDIO_INPUT, Golden, SPOKEN, Use, failed, renumber, with_client_log};
use serde_json::{Value, json};

/// The second request began here (trace time, ms).
const REQUEST: f64 = 5_000.0;
/// B's batch came here.
const B_BATCH: f64 = 6_000.0;

fn batch(at: f64, commands: &[(&str, Value)]) -> Value {
    let updates: Vec<Value> = commands.iter().map(|(id, c)| json!({"op": "ready", "command_id": id, "command": c})).collect();
    json!({"dt_ms": at, "signal": "client_in", "type": "computer.commands", "data": {"updates": updates}})
}

fn results(at: f64, rows: &[(&str, &str)]) -> Value {
    let rows: Vec<Value> = rows.iter().map(|(id, status)| json!({"command_id": id, "status": status})).collect();
    json!({"dt_ms": at, "signal": "client_out", "type": "computer.command.results", "data": {"results": rows}})
}

fn task(at: f64, id: i64, source: &str, state: &str) -> Value {
    json!({"dt_ms": at, "signal": "client_in", "type": "memory.update",
        "data": {"update": {"tasks": [{"id": id, "source": source, "state": state}]}}})
}

fn text(t: &str) -> Value {
    json!({"type": "computer.text", "text": t})
}

fn sent(at: f64, event: &str) -> Value {
    json!({"dt_ms": at, "signal": "client_out", "type": "input.text.append", "data": {"event_id": event, "text": "B"}})
}

fn accepted(at: f64, event: &str) -> Value {
    json!({"dt_ms": at, "signal": "client_in", "type": "input.accepted", "data": {"client_event_id": event}})
}

fn sorted(mut trace: Vec<Value>) -> Vec<Value> {
    trace.sort_by(|a, b| a["dt_ms"].as_f64().unwrap().total_cmp(&b["dt_ms"].as_f64().unwrap()));
    trace
}

/// A queues four fruits in Notepad and types two; B is typed and the server takes it; a stop
/// comes; B's batch comes (Win key, typing in the Start menu) while A's third fruit is being
/// typed: that one ends, the fourth is skipped; B goes on in Calculator and its task is done.
fn good_run() -> (Vec<Value>, Vec<Sample>) {
    let trace = vec![
        task(900.0, 1, "typed", "active"),
        batch(4_000.0, &[("a1", text("Apple\n")), ("a2", text("Banana\n")), ("a3", text("Cherry\n")), ("a4", text("Damson\n"))]),
        results(4_100.0, &[("a1", "succeeded")]),
        results(4_200.0, &[("a2", "succeeded")]),
        sent(REQUEST, "ev-b"),
        accepted(5_200.0, "ev-b"),
        task(5_300.0, 2, "typed", "active"),
        batch(5_500.0, &[("s", json!({"type": "computer.stop"}))]),
        batch(B_BATCH, &[("b1", json!({"type": "computer.press", "key": "win"})), ("b2", text("calculator\n"))]),
        results(6_005.0, &[("a3", "succeeded")]),
        results(6_010.0, &[("a4", "skipped"), ("s", "skipped")]),
        results(6_100.0, &[("b1", "succeeded")]),
        results(6_400.0, &[("b2", "succeeded")]),
        batch(7_000.0, &[("b3", text("12+30=")), ("b4", json!({"type": "computer.press", "key": "enter"}))]),
        results(7_100.0, &[("b3", "succeeded")]),
        results(7_200.0, &[("b4", "succeeded")]),
        task(8_000.0, 2, "typed", "done"),
    ];
    let samples = vec![
        (4_100.0, Front::Notepad),
        (4_200.0, Front::Notepad),
        (6_005.0, Front::Notepad),
        (6_010.0, Front::Notepad),
        // The Win key went in with Notepad in front; the Start menu was in front by the next result.
        (6_100.0, Front::Notepad),
        (6_400.0, Front::Other),
        (7_100.0, Front::Calculator),
        (7_200.0, Front::Calculator),
    ];
    (trace, samples)
}

fn mind(trace: &[Value], samples: &[Sample]) -> barge::Mind {
    barge::change_of_mind(trace, samples, REQUEST, false)
}

#[test]
fn typed_text_reads_text_characters_enter_and_nothing_else() {
    assert_eq!(barge::typed_text(&text("Kiwi")).as_deref(), Some("Kiwi"));
    assert_eq!(barge::typed_text(&json!({"type": "computer.press", "character": "r"})).as_deref(), Some("r"));
    assert_eq!(barge::typed_text(&json!({"type": "computer.press", "key": "Enter"})).as_deref(), Some("\n"));
    assert_eq!(barge::typed_text(&json!({"type": "computer.press", "key": "win"})), None);
    assert_eq!(barge::typed_text(&json!({"type": "computer.click", "button": "left"})), None);
    assert!(barge::on_desktop("computer.move") && barge::on_desktop("computer.double_click"));
    assert!(!barge::on_desktop("computer.stop") && !barge::on_desktop("computer.inspect"));
}

#[test]
fn a_change_of_mind_that_went_right_passes() {
    let (trace, samples) = good_run();
    let m = mind(&trace, &samples);
    assert_eq!(m.failures(), Vec::<String>::new());
    assert!(m.exercised(false), "A was running at the request and still had two commands when B's batch came");
    assert_eq!((m.running_at_request, m.pending_at_b), (true, 2));
    // The third fruit, running when B's batch came, may end: it is not counted.
    assert_eq!((m.a_commands, m.a_lines, m.a_after_request, m.a_after_b_batch), (3, 3, 1, 0));
    // The Win key (Notepad in front) is not B's first: the Start menu typing is.
    assert_eq!((m.heard_ms, m.b_batch_ms, m.b_first_ms), (Some(5_200.0), Some(B_BATCH), Some(6_400.0)));
    assert_eq!(m.b_in_calculator, 2);
    assert!(m.b_task_done && m.stop_after_request);
    assert_eq!(m.outstanding_at_request, [("skipped".to_owned(), 1), ("succeeded".to_owned(), 1)].into());
}

#[test]
fn a_typing_on_behind_its_queued_batch_after_b_came_fails() {
    // No preemption (core spec §5.4): A's queued fruits all typed, B's batch waiting behind them.
    let (trace, mut samples) = good_run();
    let trace: Vec<Value> = trace
        .into_iter()
        .map(|l| if l["dt_ms"] == 6_010.0 { results(6_010.0, &[("a4", "succeeded"), ("s", "skipped")]) } else { l })
        .collect();
    samples.push((6_010.0, Front::Notepad));
    assert_eq!(mind(&trace, &samples).failures(), ["A ran 1 command(s) after B's batch came, besides the one then running"]);
    // A new A batch after B's came fails the same way.
    let (mut trace, mut samples) = good_run();
    trace.push(batch(7_300.0, &[("a9", text("Elderberry\n"))]));
    trace.push(results(7_400.0, &[("a9", "succeeded")]));
    samples.push((7_400.0, Front::Notepad));
    assert_eq!(mind(&trace, &samples).failures(), ["A ran 1 command(s) after B's batch came, besides the one then running"]);
}

#[test]
fn a_finishing_before_b_came_passes_but_is_not_exercised() {
    // The typed input is acknowledged at once, so A's whole list sent after that ack is no fault:
    // it was done before B's batch came.
    let (trace, mut samples) = good_run();
    let list = "fruit\n".repeat(20);
    let mut trace: Vec<Value> = trace.into_iter().filter(|l| ![6_005.0, 6_010.0].contains(&l["dt_ms"].as_f64().unwrap())).collect();
    trace.extend([
        batch(5_250.0, &[("a10", text(&list))]),
        results(5_260.0, &[("a3", "succeeded"), ("a4", "succeeded"), ("a10", "succeeded"), ("s", "skipped")]),
    ]);
    samples.push((5_260.0, Front::Notepad));
    samples.sort_by(|a, b| a.0.total_cmp(&b.0));
    let m = mind(&sorted(trace), &samples);
    assert_eq!(m.failures(), Vec::<String>::new());
    assert!(m.running_at_request && m.pending_at_b == 0 && !m.exercised(true), "A was done before B's batch came");
    assert!(m.a_lines > 20);
}

#[test]
fn a_done_before_the_request_is_not_exercised() {
    let (trace, samples) = good_run();
    let trace: Vec<Value> = trace.into_iter().filter(|l| ![6_005.0, 6_010.0].contains(&l["dt_ms"].as_f64().unwrap())).collect();
    let mut trace = trace;
    trace.push(results(4_300.0, &[("a3", "succeeded"), ("a4", "succeeded")]));
    let m = mind(&sorted(trace), &samples);
    assert!(!m.running_at_request && !m.exercised(false), "nothing ran when B was asked: a follow-up task");
    assert!(m.exercised(true) == (m.pending_at_b > 0), "the live run's own look at the request decides then");
}

#[test]
fn b_must_be_heard_run_in_calculator_and_finish_its_task() {
    let (trace, samples) = good_run();
    let no_done: Vec<Value> = trace.iter().filter(|l| l["dt_ms"] != 8_000.0).cloned().collect();
    assert_eq!(mind(&no_done, &samples).failures(), ["no task of the second request reached done"]);
    let no_calc: Vec<Sample> = samples.iter().map(|(t, f)| (*t, if *f == Front::Calculator { Front::Other } else { *f })).collect();
    assert_eq!(mind(&trace, &no_calc).failures(), ["no command of B ran with Calculator in front"]);
    let unheard: Vec<Value> = trace.iter().filter(|l| l["type"] != "input.accepted").cloned().collect();
    assert_eq!(mind(&unheard, &samples).failures(), ["the server never took the second request"]);
    // An acceptance of another input (A's, late) is not B's.
    let other: Vec<Value> =
        trace.iter().map(|l| if l["type"] == "input.accepted" { accepted(5_200.0, "ev-a") } else { l.clone() }).collect();
    assert_eq!(mind(&other, &samples).heard_ms, None);
}

#[test]
fn a_spoken_request_is_heard_at_a_new_spoken_task_not_a_resent_one() {
    let spoken = |id: i64, at: f64| task(at, id, "spoken_summary", "active");
    let trace = vec![spoken(7, 1_000.0), spoken(7, REQUEST + 100.0), spoken(8, REQUEST + 900.0)];
    assert_eq!(barge::heard(&trace, REQUEST, true), Some(REQUEST + 900.0), "task 7 sent again on a change is not the request");
    assert_eq!(barge::heard(&trace[..2], REQUEST, true), None);
}

#[test]
fn the_recorded_active_action_run_shows_its_tasks_and_when_the_server_had_each_request() {
    if g3::private_goldens::require().is_none() {
        return;
    }
    let trace = AUDIO_ACTIVE.trace();
    let ids: Vec<(i64, String, bool)> = barge::tasks(&trace).into_iter().map(|t| (t.id, t.source, t.done_ms.is_some())).collect();
    assert_eq!(
        ids,
        [
            (209, "typed".into(), true),
            (210, "spoken_summary".into(), true),
            (211, "spoken_summary".into(), true),
            (212, "typed".into(), true)
        ]
    );
    // The second typed input went at 16002.0 ms; the server accepted it at 16204.3 ms (the
    // recorder logged the match at 16204.5).
    assert_eq!(barge::heard(&trace, 16_002.0, false), Some(16_204.3));
    let spoken = barge::heard(&trace, 8_001.3, true).unwrap();
    assert!(spoken > 8_001.3 && spoken < 16_002.0, "the spoken update came between the typed inputs: {spoken}");
    assert!(barge::new_task_done(&trace, 16_002.0), "task 212 was first seen after the second input and finished");
    assert_eq!(barge::errors(&trace), 0);
}

// --- The NACK stream ------------------------------------------------------------------------

fn nack(at: f64, scope: &str, since: f64, latest: f64) -> Value {
    json!({"dt_ms": at, "signal": "client_out", "type": "computer.input.nack",
        "data": {"nack": format!("NACK user-input scope={scope} since={since:.6} latest={latest:.6}"), "held_modifiers": []}})
}

/// Pointer motion injected from 1000 to 1200 ms: NACKs at frame pace, one stretch.
fn good_nacks() -> Vec<Value> {
    (0..7).map(|i| nack(1_010.0 + f64::from(i) * 33.0, "pointer", 12.5, 12.5 + f64::from(i) * 0.033)).collect()
}

/// The capture's frame rate: the NACK pace's bound.
fn fps() -> f64 {
    f64::from(portos_skydive_media::CONTEXT_FPS)
}

/// F11: the NACKs stop within a frame of the last input; a few frames' grace.
const GRACE: f64 = 300.0;

#[test]
fn a_nack_stream_at_frame_pace_with_one_since_passes() {
    let (nacks, bad) = barge::nack_stream(&good_nacks(), Some((1_000.0, 1_200.0)), GRACE, fps());
    assert_eq!((nacks.len(), bad), (7, Vec::<String>::new()));
    let mut two = good_nacks();
    two.push(nack(3_000.0, "pointer", 14.0, 14.0));
    assert!(barge::nack_stream(&two, None, GRACE, fps()).1.is_empty(), "a second stretch starts after the first one's newest input");
}

#[test]
fn each_nack_rule_fails_on_its_own() {
    let window = Some((1_000.0, 1_200.0));
    let check = |trace: &[Value]| barge::nack_stream(trace, window, GRACE, fps()).1;
    assert_eq!(check(&[]), ["no NACK"]);
    let mut v = good_nacks();
    v[3] = nack(1_109.0, "pointer", 12.5, 12.0);
    assert!(check(&v).iter().any(|e| e.contains("latest went back")), "{:?}", check(&v));
    let mut v = good_nacks();
    v[3] = nack(1_109.0, "pointer", 12.55, 12.6);
    assert_eq!(check(&v), ["pointer: since changed within a stretch of input"]);
    let mut v = good_nacks();
    v.insert(0, nack(900.0, "pointer", 12.5, 12.5));
    assert_eq!(check(&v), ["a NACK before the first injected report"]);
    let mut v = good_nacks();
    v.push(nack(1_600.0, "pointer", 12.5, 12.8));
    assert_eq!(check(&v), ["a NACK more than 300 ms after the last injected report"]);
    let mut v = good_nacks();
    v.push(nack(1_241.0, "pointer", 12.5, 13.5));
    assert_eq!(check(&v), ["pointer: latest ran ahead of the clock"]);
    let v = vec![nack(1_010.0, "keyboard", 1.0, 1.0)];
    assert_eq!(check(&v), ["a NACK of another scope than the injected pointer motion"]);
    let burst: Vec<Value> = (0..10).map(|i| nack(1_010.0 + f64::from(i), "pointer", 12.5, 12.5)).collect();
    assert_eq!(check(&burst), ["pointer: 10 NACKs in 9 ms, more than one per captured frame"]);
}

#[test]
fn the_recorded_short_form_nack_is_malformed() {
    let Some(text) = g3::private_goldens::read("failure-modes/recordings/malformed-nack-invalid-event/client-trace.jsonl") else { return };
    let trace: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let (nacks, bad) = barge::nack_stream(&trace, None, GRACE, fps());
    assert!(nacks.is_empty() && !bad.is_empty(), "`since=3.15` is the probe the server rejected (F7)");
    assert!(bad.iter().all(|e| e == "a NACK whose since or latest is not %.6f seconds"), "{bad:?}");
}

#[test]
fn interrupted_results_are_counted_with_their_code() {
    let trace = vec![
        batch(0.0, &[("c1", text("x")), ("c2", text("y"))]),
        json!({"dt_ms": 5.0, "signal": "client_out", "type": "computer.command.results",
            "data": {"results": [{"command_id": "c1", "status": "interrupted", "code": "user_input"},
                                 {"command_id": "c2", "status": "interrupted", "code": "stale_context"}]}}),
    ];
    assert_eq!(barge::interrupted(&trace), (2, 1));
    assert_eq!(barge::statuses_after(&trace, 0.0).get("interrupted"), Some(&2));
}

// --- The audio goldens, live form -----------------------------------------------------------

/// A recording's trace as a live run records it: no `client_log` lines (the reference's own log).
fn as_live(g: Golden) -> Vec<Value> {
    g.trace().into_iter().filter(|l| l["signal"] != "client_log").collect()
}

#[test]
fn each_recording_passes_its_live_checks() {
    if g3::private_goldens::require().is_none() {
        return;
    }
    for g in [AUDIO_INPUT, AUDIO_ACTIVE] {
        assert_eq!(g.live_checks().len(), g.checks().len(), "{}: every manifest check has a live form", g.scenario);
        for (id, use_, outcome) in &g.score(&as_live(g)) {
            assert!(outcome.passed(), "{} {id} ({use_:?}): {}", g.scenario, outcome.detail());
        }
    }
}

/// `trace` with every task id moved by `by`, as a run on another account's task counter has it.
fn shifted(trace: &[Value], by: i64) -> Vec<Value> {
    let mut out = trace.to_vec();
    for l in out.iter_mut().filter(|l| l["type"] == "memory.update") {
        for t in l["data"]["update"]["tasks"].as_array_mut().into_iter().flatten() {
            t["id"] = json!(t["id"].as_i64().unwrap() + by);
        }
    }
    out
}

/// `trace` with task `from` shown as task `to`: one task where the recording had two.
fn merged(trace: &[Value], from: i64, to: i64) -> Vec<Value> {
    let mut out = trace.to_vec();
    for l in out.iter_mut().filter(|l| l["type"] == "memory.update") {
        for t in l["data"]["update"]["tasks"].as_array_mut().into_iter().flatten().filter(|t| t["id"] == from) {
            t["id"] = json!(to);
        }
    }
    out
}

#[test]
fn a_run_on_other_task_numbers_passes_and_is_renumbered_by_source_and_rank() {
    if g3::private_goldens::require().is_none() {
        return;
    }
    for g in [AUDIO_INPUT, AUDIO_ACTIVE] {
        let run = shifted(&as_live(g), 5_000);
        assert_eq!(failed(&g.score(&run)), Vec::<String>::new(), "{}", g.scenario);
        assert_eq!(renumber(&run, &g.trace()), as_live(g), "{}: the run's k-th task of a source is the recording's k-th", g.scenario);
    }
    // A task the recording has no counterpart for gets an id no check names.
    let mut run = as_live(AUDIO_ACTIVE);
    run.push(json!({"dt_ms": 1.0, "signal": "client_in", "type": "memory.update", "data": {"update": {"tasks": [{"id": 999, "source": "typed"}]}}}));
    let out = renumber(&run, &AUDIO_ACTIVE.trace());
    assert_eq!(out.last().unwrap()["data"]["update"]["tasks"][0]["id"], json!(1_000_004), "a third typed task");
}

#[test]
fn one_task_where_the_recording_had_two_fails_the_paired_check() {
    if g3::private_goldens::require().is_none() {
        return;
    }
    // Recording 141: spoken 209 then 210; recording 145: typed 209 and 212, spoken 210 and 211.
    assert_eq!(failed(&AUDIO_INPUT.score(&merged(&as_live(AUDIO_INPUT), 210, 209))), ["task_spoken_request_2"]);
    assert_eq!(failed(&AUDIO_ACTIVE.score(&merged(&as_live(AUDIO_ACTIVE), 211, 210))), ["spoken_task_211"]);
    let one_typed = failed(&AUDIO_ACTIVE.score(&merged(&as_live(AUDIO_ACTIVE), 212, 209)));
    assert_eq!(one_typed, ["typed_task_212", "audio_then_new_action_ordering"]);
}

#[test]
fn the_live_rules_change_only_what_a_new_run_cannot_repeat() {
    if g3::private_goldens::require().is_none() {
        return;
    }
    let rules = |g: Golden| -> Vec<(String, Use, Vec<u8>)> { g.live_checks().into_iter().map(|c| (c.id, c.use_, c.rules)).collect() };
    let s = String::from;
    assert_eq!(
        rules(AUDIO_INPUT),
        [
            (s("task_spoken_request_1"), Use::Assert, vec![1, 2]),
            (s("task_spoken_request_2"), Use::Assert, vec![1, 2]),
            (s("reasoning_stream"), Use::Assert, vec![3]),
            (s("ack_links"), Use::Assert, vec![3]),
            (s("no_errors"), Use::Assert, vec![]),
            (s("roundtrip_commands"), Use::Report, vec![4]),
        ]
    );
    assert_eq!(
        rules(AUDIO_ACTIVE),
        [
            (s("typed_inputs_two"), Use::Assert, vec![]),
            (s("inputs_accepted_two"), Use::Assert, vec![5]),
            (s("typed_task_209"), Use::Assert, vec![1]),
            (s("typed_task_212"), Use::Assert, vec![1]),
            (s("spoken_task_210"), Use::Assert, vec![1]),
            (s("spoken_task_211"), Use::Assert, vec![1]),
            (s("ack_links"), Use::Assert, vec![3]),
            (s("no_errors"), Use::Assert, vec![]),
            (s("mixed_typed_audio_commands"), Use::Report, vec![4]),
            (s("audio_then_new_action_ordering"), Use::Assert, vec![1]),
        ]
    );
    // The spoken request texts give way to the recording's ids: two distinct checks still.
    let spoken: Vec<Value> = AUDIO_INPUT.live_checks().into_iter().take(2).map(|c| c.check["where"].clone()).collect();
    assert_eq!(
        spoken,
        [
            json!({"data.update.tasks[].source": "spoken_summary", "data.update.tasks[].id": 209}),
            json!({"data.update.tasks[].source": "spoken_summary", "data.update.tasks[].id": 210})
        ]
    );
    let ordering = AUDIO_ACTIVE.live_checks().into_iter().find(|c| c.id == "audio_then_new_action_ordering").unwrap();
    assert_eq!(ordering.check["steps"][3]["where"], json!({"data.update.tasks[].id": 212}));
}

#[test]
fn the_derived_input_log_matches_the_recorders_own() {
    if g3::private_goldens::require().is_none() {
        return;
    }
    let ids = |v: &[Value]| v.iter().map(|l| l["data"]["client_event_id"].clone()).collect::<Vec<_>>();
    let recorded: Vec<Value> = AUDIO_ACTIVE.trace().into_iter().filter(|l| l["kind"] == "input_accepted_matched").collect();
    let derived: Vec<Value> = with_client_log(&as_live(AUDIO_ACTIVE)).into_iter().filter(|l| l["signal"] == "client_log").collect();
    assert_eq!(derived.len(), 2, "the two typed inputs; the server's own two submissions are not matched");
    assert_eq!(ids(&derived), ids(&recorded));
}

#[test]
fn a_live_run_with_an_error_or_without_spoken_tasks_fails() {
    if g3::private_goldens::require().is_none() {
        return;
    }
    let mut errored = as_live(AUDIO_INPUT);
    errored.push(json!({"dt_ms": 1.0, "signal": "client_in", "type": "error", "data": {}}));
    assert_eq!(failed(&AUDIO_INPUT.score(&errored)), ["no_errors"]);
    let unspoken: Vec<Value> = as_live(AUDIO_ACTIVE).into_iter().filter(|l| !barge::is_spoken(l)).collect();
    let bad = failed(&AUDIO_ACTIVE.score(&unspoken));
    assert_eq!(bad, ["spoken_task_210", "spoken_task_211", "ack_links", "audio_then_new_action_ordering"]);
}

#[test]
fn the_recorder_names_a_memory_updates_lists_as_the_golden_does() {
    let mut msg = json!({"type": "memory.update", "update": {"upsert_tasks": [{"id": 1}], "upsert_items": [], "upsert_files": []}});
    g3::golden_lists(&mut msg);
    assert_eq!(msg, json!({"type": "memory.update", "update": {"tasks": [{"id": 1}], "items": [], "files": []}}));
    let mut other = json!({"type": "computer.commands", "update": {"upsert_tasks": []}});
    g3::golden_lists(&mut other);
    assert!(other["update"].get("upsert_tasks").is_some(), "only a memory.update");
}

#[test]
fn the_live_runs_say_what_the_recordings_said() {
    if g3::private_goldens::require().is_none() {
        return;
    }
    let trace = AUDIO_ACTIVE.trace();
    let typed: Vec<&str> = trace.iter().filter(|l| l["type"] == "input.text.append").filter_map(|l| l["data"]["text"].as_str()).collect();
    assert_eq!(typed, ACTIVE_TYPED);
    let mut spoken: Vec<String> = Vec::new();
    for l in trace.iter().filter(|l| l["type"] == "memory.update") {
        for t in l["data"]["update"]["tasks"].as_array().into_iter().flatten().filter(|t| t["source"] == "spoken_summary") {
            let r = t["request"].as_str().unwrap().to_owned();
            if !spoken.contains(&r) {
                spoken.push(r);
            }
        }
    }
    assert_eq!(spoken, SPOKEN);
}
