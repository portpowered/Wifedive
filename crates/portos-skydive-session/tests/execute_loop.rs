//! The input edge through the `Loop` (wire Task 10): a `computer.press` batch from the model runs on
//! `FakeSink` and its result goes back to the server; a session that ends with a key held lets it go.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Instant;

use portos_desktop_contract::keys::Key;
use portos_skydive_core::wire::types::{Out, ResultStatus};
use portos_skydive_input::coords::{DisplayRect, Mapper, ScreenPx};
use portos_skydive_input::edge::InputEpoch;
use portos_skydive_input::executor::{Config, FixedMap};
use portos_skydive_input::fake::{FakeSink, SinkEvent, SinkLog};
use portos_skydive_session::edge::input::{InputLane, InstantMap};
use portos_skydive_session::edge::{LoopClock, UiIn};
use serde_json::json;
use support::{LIMIT, NTP0, Rig, START, mark, rig_exec, wires};

const A: Key = Key { vk: 0x41, extended: false };
const SHIFT: Key = Key { vk: 0x10, extended: false };

type Slot = Arc<Mutex<Option<InputLane>>>;

/// A loop whose executor lane runs on a `FakeSink`; the lane stays with the test, which ends it
/// after the loop (it joins, so never on the loop thread).
fn rig() -> (Rig, Slot, SinkLog) {
    let slot: Slot = Arc::default();
    let (fake, log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    let put = Arc::clone(&slot);
    let r = rig_exec(Box::new(move |senders, clock: &Arc<dyn LoopClock>| {
        let maps = Arc::new(FixedMap(Mapper::new(DisplayRect::new(0, 0, 2048, 1320, 96)).unwrap()));
        let origin = InstantMap::sample(clock.as_ref());
        let lane = InputLane::spawn(fake, maps, InputEpoch::new(), Config::default(), senders.executor.clone(), origin).unwrap();
        let sink = lane.sink();
        *put.lock().unwrap() = Some(lane);
        Box::new(sink)
    }));
    (r, slot, log)
}

/// Sends one command as a ready batch, on a fresh capture mark.
fn send_command(r: &Rig, n: u32, command: serde_json::Value) {
    let ntp = NTP0 + r.clock.now().saturating_since(START) / 1_000_000;
    r.tx().capture.send(mark(u64::from(n) * 2, r.clock.now())).unwrap();
    let batch = json!({"type":"computer.commands","event_id":format!("b{n}"),"batch_seq":n,"updates":[
        {"op":"ready","command_id":format!("c{n}"),"command":command,"input_video_capture_ntp_ms":ntp}]});
    r.text(&batch.to_string());
}

/// Steps the loop until `done`, within the deadline.
fn step_until(r: &Rig, what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < end, "never: {what}");
        r.step();
    }
}

fn results(r: &Rig, seen: &mut Vec<Out>) -> Vec<ResultStatus> {
    seen.extend(wires(&r.sent()));
    seen.iter().filter_map(|o| if let Out::CommandResult(c) = o { Some(c.status) } else { None }).collect()
}

#[test]
fn a_press_batch_runs_on_the_fake_desktop_and_succeeds() {
    let (mut r, slot, log) = rig();
    r.open();
    send_command(&r, 1, json!({"type":"computer.press","key":"a"}));
    let mut seen = Vec::new();
    step_until(&r, "the press result", || !results(&r, &mut seen).is_empty());
    assert_eq!(log.input_events(), [SinkEvent::Key(A, true), SinkEvent::Key(A, false)]);
    assert_eq!(results(&r, &mut seen), [ResultStatus::Succeeded]);
    let report = r.stop();
    assert_eq!(report.stats.route.execute_refused, 0);
    slot.lock().unwrap().take().unwrap().end();
}

#[test]
fn ending_the_session_through_the_loop_lets_a_held_shift_go() {
    let (mut r, slot, log) = rig();
    r.open();
    send_command(&r, 1, json!({"type":"computer.hold","key":"shift"}));
    let mut seen = Vec::new();
    step_until(&r, "the hold result", || !results(&r, &mut seen).is_empty());
    assert_eq!(log.input_events(), [SinkEvent::Key(SHIFT, true)]);
    // The user ends the call: the core closes, the server confirms, the loop ends.
    r.tx().ui.send(UiIn::Stop).unwrap();
    r.step();
    r.text(r#"{"type":"session.closed","event_id":"evt:c"}"#);
    let report = r.run_out();
    assert!(report.close_reason.is_some(), "the session ended through the loop");
    // The lane is still up: the core's `ReleaseAll` (the stop sequence, I9) let the shift go.
    let end = Instant::now() + LIMIT;
    while !log.input_events().contains(&SinkEvent::Key(SHIFT, false)) {
        assert!(Instant::now() < end, "the core's ReleaseAll never released the shift: {:?}", log.input_events());
        std::thread::yield_now();
    }
    slot.lock().unwrap().take().unwrap().end(); // the worker's end: whatever the loop sent
    let ups = log.input_events().iter().filter(|e| **e == SinkEvent::Key(SHIFT, false)).count();
    assert_eq!(ups, 1, "shift came up once: {:?}", log.input_events());
}
