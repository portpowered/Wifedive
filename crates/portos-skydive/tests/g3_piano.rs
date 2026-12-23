//! Wire Task 21, the M3 gate (G3): the real Skydive model plays the golden piano page on the real
//! desktop, and the run is scored with the `real-server-piano-151` checks: the prompt went once,
//! at least two notes in the page's own log, no `error`, command to result median at most 100 ms,
//! memory ack at most 50 ms. Run three times in a row; and the interrupt check, automated (the test
//! reports a mouse move into the hooks' channel while a command runs, `g3::Trigger`: the hooks skip
//! injected `SendInput` by design, so a synthetic move cannot stand in) or by hand
//! (`PORTOS_SKYDIVE_HUMAN=1`: the tester moves the mouse).
//!
//! **The live tests drive this computer's real desktop and send its screen to the server**, so
//! the owner runs them by hand (commands and what a pass looks like: `docs/development/TESTING.md`,
//! "The G3 piano gate"). They are `#[ignore]` and return at once unless `PORTOS_SKYDIVE_LIVE=1`
//! and `PORTOS_SKYDIVE_DESKTOP=1`.
//!
//! Everything else here runs offline in every `cargo test`: the recorded golden trace passes its
//! checks with our evaluator and timing; a call to the fake server records a trace in the golden
//! format with no secret in it; and the injected input interrupts a batch in flight and leaves no
//! key down. The loopback page server's own tests are in `portos-testkit` (`app_log`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;
mod g3;

use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use call::LIMIT;
#[cfg(windows)]
use g3::live;
use g3::{Injectable, PROMPT, Recorder, TAP_CAP, Trigger, manifest_checks, metrics, recorded, result_statuses, score, scrub};
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_input::coords::{DisplayRect, Mapper, ScreenPx};
use portos_skydive_input::edge::{InputEpoch, Kind, PhysicalInput, Scope};
use portos_skydive_input::executor::{Config, FixedMap};
use portos_skydive_input::fake::{FakeSink, SinkEvent, SinkLog};
use portos_skydive_session::edge::hooks::NoHooks;
use portos_skydive_session::edge::input::SinkLane;
use portos_skydive_session::edge::transport::tap;
use portos_skydive_session::session::{Session, SessionHandle, unjoined_threads};
use portos_testkit::skydive::{FAKE_SECRETS, FakeSkydive, Script, Step};
use serde_json::{Value, json};

/// A poll interval inside a deadline loop.
const POLL: Duration = Duration::from_millis(2);

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(POLL);
    }
}

fn wait_open(session: &SessionHandle) {
    wait_until("the session to open", || {
        let s = session.status();
        assert!(!s.ended, "the session ended before it opened: {s:?}");
        s.phase == Phase::Open
    });
}

/// The tap's copies so far, into the recorder.
fn drain(rx: &Receiver<tap::Tapped>, rec: &mut Recorder) {
    while let Ok(t) = rx.try_recv() {
        rec.push(t);
    }
}

// --- Offline: the evaluator and timing on the recorded golden -------------------------------

#[test]
fn the_recorded_piano_run_passes_its_checks_with_our_timing() {
    if g3::private_goldens::require().is_none() {
        return;
    }
    let (trace, recorded_metrics) = recorded();
    let ours = g3::timing::derived(&trace);
    let theirs = &recorded_metrics["derived"];
    for key in ["ack_count", "command_result_count"] {
        assert_eq!(ours[key], theirs[key], "{key}");
    }
    // The recording's times are rounded to 0.1 ms; the reference took them before rounding.
    for key in ["ack_latency_ms_median", "ack_latency_ms_max", "command_result_latency_ms_median", "command_result_latency_ms_max"] {
        let (a, b) = (ours[key].as_f64().unwrap(), theirs[key].as_f64().unwrap());
        assert!((a - b).abs() <= 0.21, "{key}: ours {a}, recorded {b}");
    }
    // Our derived timing with the recorded app log, as the live gate scores itself.
    let m = json!({"derived": ours, "app_log": recorded_metrics["app_log"]});
    let checks = manifest_checks();
    assert_eq!(checks.len(), 5, "the gate's five checks");
    for (id, outcome) in score(&checks, &trace, &m) {
        assert!(outcome.passed(), "{id}: {}", outcome.detail());
    }
}

#[test]
fn the_checks_fail_without_notes_or_over_budget() {
    if g3::private_goldens::require().is_none() {
        return;
    }
    let (trace, _) = recorded();
    let one_note = [json!({"app": "piano", "event": "note", "note": "C"})];
    let mut m = metrics(&trace, &one_note);
    m["derived"]["ack_latency_ms_max"] = json!(50.1);
    m["derived"]["command_result_latency_ms_median"] = json!(100.1);
    let failed: Vec<String> = score(&manifest_checks(), &trace, &m).into_iter().filter(|(_, o)| !o.passed()).map(|(id, _)| id).collect();
    assert_eq!(failed, ["notes_played", "command_latency_median_budget", "ack_latency_budget"]);
}

#[test]
fn the_scrub_takes_out_every_id() {
    let mut v = json!({"type": "session.created", "session": {"id": "rtc_u1_abc", "history": {"id": "hist_9", "number": 3}},
        "item": {"ciphertext": "abcd"}, "other": ["rtc_u2_x", "keep"]});
    scrub(&mut v);
    assert_eq!(
        v,
        json!({"type": "session.created", "session": {"id": "<session>", "history": {"id": "hist:1", "number": 3}},
            "item": {"ciphertext_len": 4}, "other": ["<session>", "keep"]})
    );
}

// --- Offline: a call to the fake server through the tap --------------------------------------

#[test]
fn a_fake_call_is_recorded_in_the_golden_format_with_no_secret() {
    let _tap = g3::tap_lock();
    let fake = FakeSkydive::start(Script::press_a());
    let (deps, _log) = call::deps(&fake.endpoint());
    let rx = tap::install(TAP_CAP);
    let mut rec = Recorder::starting(Instant::now());
    let session = Session::start(deps).unwrap();
    wait_open(&session);
    session.say(PROMPT.into(), TextSource::Typed).unwrap();
    wait_until("the press's result", || {
        drain(&rx, &mut rec);
        !result_statuses(&rec.lines).is_empty() && rec.lines.iter().filter(|l| l["type"] == "memory.updated").count() == 2
    });
    let _ = session.stop();
    drain(&rx, &mut rec);
    tap::remove();
    assert_eq!(tap::dropped(), 0);
    assert!(fake.script_error().is_none(), "{:?}", fake.script_error());

    let lines = &rec.lines;
    assert!(lines.windows(2).all(|w| w[0]["dt_ms"].as_f64() <= w[1]["dt_ms"].as_f64()), "in order");
    for l in lines {
        let keys: Vec<&str> = l.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["data", "dt_ms", "signal", "type"], "{l}");
        assert!(l["data"].get("type").is_none(), "the type is lifted out: {l}");
    }
    let created = lines.iter().find(|l| l["type"] == "session.created").unwrap();
    assert_eq!((created["signal"].as_str(), created["data"]["session"]["id"].as_str()), (Some("client_in"), Some("<session>")));
    let sent = lines.iter().rfind(|l| l["signal"] == "client_out").unwrap();
    assert_eq!(sent["type"], "session.close", "the close is the last thing sent");
    let jsonl = rec.jsonl();
    assert!(jsonl.lines().all(|l| l.starts_with("{\"dt_ms\":") && l.contains(",\"signal\":")), "the golden's key order");
    assert!(jsonl.lines().map(serde_json::from_str::<Value>).all(|l| l.is_ok_and(|l| lines.contains(&l))), "the lines as recorded");
    // Ids numbered as the golden's, the command's id the same in its batch and its result.
    let batch = lines.iter().find(|l| l["type"] == "computer.commands").unwrap();
    let result = lines.iter().find(|l| l["type"] == "computer.command.results").unwrap();
    assert_eq!(batch["data"]["updates"][0]["command_id"], "cmd:1");
    assert_eq!(result["data"]["results"][0]["command_id"], "cmd:1");
    assert_eq!(lines.iter().find(|l| l["type"] == "memory.update").unwrap()["data"]["update"]["update_id"], "upd:1");
    assert_eq!(created["data"]["event_id"], "evt:1");
    assert_eq!(created["data"]["session"]["history"]["id"], "hist:1");
    for secret in FAKE_SECRETS {
        assert!(!jsonl.contains(secret), "a fake secret is in the trace");
    }
    assert_eq!(result_statuses(lines), ["succeeded"]);

    let two_notes = [json!({"app": "piano", "event": "note", "note": "C"}), json!({"app": "piano", "event": "note", "note": "E"})];
    let m = metrics(lines, &two_notes);
    assert_eq!((m["derived"]["ack_count"].as_u64(), m["derived"]["command_result_count"].as_u64()), (Some(2), Some(1)));
    // The gate's checks are in the private piano recording's manifest.
    let checks = if g3::private_goldens::require().is_some() { manifest_checks() } else { Vec::new() };
    for (id, outcome) in score(&checks, lines, &m) {
        match id.as_str() {
            // Wall-clock times on a shared machine: scored, not held to the budget here.
            "command_latency_median_budget" | "ack_latency_budget" => {
                let d = outcome.detail();
                assert!(d.starts_with("derived.") && !d.ends_with("=None"), "{id}: {outcome:?}");
            }
            _ => assert!(outcome.passed(), "{id}: {}", outcome.detail()),
        }
    }
    assert_eq!(unjoined_threads(), 0);
}

// --- Offline: the injected interrupt ---------------------------------------------------------

/// A sink that stops at its event `n` until the test says go (as `guard.rs`'s: at 3 the second
/// press has its key down).
fn paused_at(n: usize) -> (FakeSink, SinkLog, Receiver<()>, SyncSender<()>) {
    let (sink, log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    let (at_tx, at_rx) = sync_channel(1);
    let (go_tx, go_rx) = sync_channel::<()>(1);
    let sink = sink.on_event(move |i, _| {
        if i == n {
            let _ = at_tx.try_send(());
            let _ = go_rx.recv_timeout(LIMIT);
        }
    });
    (sink, log, at_rx, go_tx)
}

/// Every key and button the sink put down came up after it.
fn every_key_released(events: &[SinkEvent]) -> bool {
    events.iter().enumerate().all(|(i, e)| match e {
        SinkEvent::Key(k, true) => events[i + 1..].contains(&SinkEvent::Key(*k, false)),
        SinkEvent::Button(b, true) => events[i + 1..].contains(&SinkEvent::Button(*b, false)),
        _ => true,
    })
}

/// Five piano keys in one batch; the client's results awaited.
fn tune() -> Script {
    let updates: Vec<Value> = ["a", "d", "g", "k", "a"]
        .iter()
        .enumerate()
        .map(|(i, k)| json!({"op": "ready", "command_id": format!("cmd_{i}"), "command": {"type": "computer.press", "key": k}}))
        .collect();
    let batch = json!({"type": "computer.commands", "event_id": "event_tune", "batch_seq": 1, "updates": updates});
    let await_client = |t: &str| Step::AwaitClient { type_: t.into(), timeout: LIMIT };
    Script {
        steps: vec![
            Step::SessionCreated,
            await_client("input.text.append"),
            Step::SendFresh(batch),
            await_client("computer.command.results"),
        ],
        accept_text: false,
    }
}

#[test]
fn injected_input_mid_batch_interrupts_it_and_leaves_no_key_down() {
    let _tap = g3::tap_lock();
    let fake = FakeSkydive::start(tune());
    let (mut deps, _) = call::deps(&fake.endpoint());
    let (sink, log, at, go) = paused_at(3);
    let maps = Arc::new(FixedMap(Mapper::new(DisplayRect::new(0, 0, 2048, 1320, 96)).unwrap()));
    deps.input = Box::new(SinkLane { sink, maps, epoch: InputEpoch::new(), config: Config::default() });
    let (hooks, injector) = Injectable::wrap(Box::new(NoHooks));
    deps.hooks = Box::new(hooks);
    let rx = tap::install(TAP_CAP);
    let mut rec = Recorder::starting(Instant::now());
    let session = Session::start(deps).unwrap();
    wait_open(&session);
    session.say(PROMPT.into(), TextSource::Typed).unwrap();
    wait_until("the second press holding its key", || at.try_recv().is_ok());
    assert!(injector.inject(PhysicalInput { scope: Scope::Pointer, kind: Kind::Motion, at: Instant::now() }), "the channel took it");
    go.send(()).unwrap();
    wait_until("all five results", || {
        drain(&rx, &mut rec);
        result_statuses(&rec.lines).len() == 5
    });
    let _ = session.stop();
    drain(&rx, &mut rec);
    tap::remove();
    assert!(!injector.inject(PhysicalInput { scope: Scope::Pointer, kind: Kind::Motion, at: Instant::now() }), "the source let go");

    assert_eq!(result_statuses(&rec.lines), ["succeeded", "interrupted", "interrupted", "interrupted", "interrupted"]);
    let events = log.input_events();
    assert!(every_key_released(&events), "a key is still down: {events:?}");
    assert_eq!(events.len(), 4, "a down and up, then d down and released, nothing more: {events:?}");
    assert_eq!(unjoined_threads(), 0);
}

/// The live interrupt's move starts only once a command is running: never on a batch's arrival
/// (its commands would be answered `interrupted` unrun), and it stops at the first `interrupted`.
#[test]
fn the_live_move_waits_for_a_command_to_run() {
    let batch = |ids: &[&str]| {
        let updates: Vec<Value> =
            ids.iter().map(|id| json!({"op": "ready", "command_id": id, "command": {"type": "computer.press", "key": "a"}})).collect();
        json!({"signal": "client_in", "type": "computer.commands", "data": {"updates": updates}})
    };
    let results = |rows: &[(&str, &str)]| {
        let rows: Vec<Value> = rows.iter().map(|(id, status)| json!({"command_id": id, "status": status})).collect();
        json!({"signal": "client_out", "type": "computer.command.results", "data": {"results": rows}})
    };
    let mut t = Trigger::default();
    t.line(&batch(&["cmd:1", "cmd:2", "cmd:3"]));
    assert!(!t.fire(), "not on the batch's arrival");
    t.held(true);
    assert!(t.fire(), "a key is down: the first command runs");
    t.held(false);
    assert!(!t.fire());
    t.line(&results(&[("cmd:1", "succeeded")]));
    assert!(t.fire(), "the first succeeded, two still to come");
    t.line(&results(&[("cmd:2", "interrupted"), ("cmd:3", "interrupted")]));
    assert!(t.interrupted && !t.fire(), "stops at the first interrupted");

    let mut t = Trigger::default();
    t.line(&batch(&["cmd:4"]));
    t.line(&results(&[("cmd:4", "succeeded")]));
    assert!(!t.fire(), "a batch done: nothing left to interrupt");

    let mut t = Trigger::default();
    let mut b = batch(&["cmd:5"]);
    b["data"]["updates"].as_array_mut().unwrap().push(json!({"op": "ready", "command_id": "cmd:6", "command": {"type": "computer.stop"}}));
    t.line(&b);
    assert!(t.running(), "a desktop command is to come");
    t.line(&results(&[("cmd:5", "succeeded")]));
    assert!(!t.fire() && !t.running(), "only the trailing stop is left: it touches nothing");
    t.held(true);
    assert!(t.fire() && t.fire_held(), "a key down still fires");
}

// --- Live (ignored, gated): the owner runs these by hand --------------------------------------

#[cfg(windows)]
fn live_enabled() -> bool {
    let on = |k: &str| std::env::var(k).as_deref() == Ok("1");
    if on("PORTOS_SKYDIVE_LIVE") && on("PORTOS_SKYDIVE_DESKTOP") {
        return true;
    }
    eprintln!("skipped: set PORTOS_SKYDIVE_LIVE=1 and PORTOS_SKYDIVE_DESKTOP=1 to drive the real desktop");
    false
}

#[cfg(windows)]
#[test]
#[ignore = "the real model on the real desktop: PORTOS_SKYDIVE_LIVE=1 PORTOS_SKYDIVE_DESKTOP=1"]
fn live_g3_piano() {
    if !live_enabled() {
        return;
    }
    let page = live::open_page();
    let mut failed = Vec::new();
    for n in 1..=3 {
        let ran = live::run(&page, &format!("run{n}"), live::Interrupt::Off);
        let bad: Vec<&str> = ran.checks.iter().filter(|(_, ok)| !ok).map(|(id, _)| id.as_str()).collect();
        if !bad.is_empty() || ran.stuck_keys > 0 || ran.left_held || ran.dropped > 0 {
            failed.push(format!(
                "run{n}: checks failed {bad:?}, keys left down {}, held file left {}, tap dropped {}",
                ran.stuck_keys, ran.left_held, ran.dropped
            ));
        }
    }
    println!("[g3] close the Golden Piano tab when done");
    assert!(failed.is_empty(), "{failed:?}");
}

#[cfg(windows)]
#[test]
#[ignore = "the real model on the real desktop: PORTOS_SKYDIVE_LIVE=1 PORTOS_SKYDIVE_DESKTOP=1"]
fn live_g3_interrupt() {
    if !live_enabled() {
        return;
    }
    let human = std::env::var("PORTOS_SKYDIVE_HUMAN").as_deref() == Ok("1");
    let page = live::open_page();
    let ran =
        live::run(&page, if human { "human" } else { "inject" }, if human { live::Interrupt::Human } else { live::Interrupt::Inject });
    println!("[g3] close the Golden Piano tab when done");
    assert!(ran.statuses.iter().any(|s| s == "interrupted"), "an interrupted result: {:?}", ran.statuses);
    if !human {
        assert_eq!(ran.down_before_interrupt, Some(true), "the held-input file showed a key down before the injected move");
    }
    assert_eq!((ran.stuck_keys, ran.left_held), (0, false), "no key left down ({} the ledger held)", ran.ledger_keys);
    assert_eq!(ran.dropped, 0);
}
