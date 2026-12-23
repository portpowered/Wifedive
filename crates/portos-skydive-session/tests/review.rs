//! Review on a loopback call with a recording surface, fake hooks and a fake input sink.
#![allow(clippy::unwrap_used)] // Fixture startup and access to the synthetic frame must succeed.
mod call;
mod support;

use std::sync::Mutex;
use std::time::Instant;

use portos_skydive_core::time::{NS_PER_MS, TICK_NS};
use portos_skydive_core::wire::types::{Out, ReviewOutcome};
use portos_skydive_input::classify::HookEvent;
use portos_skydive_input::fake::SinkLog;
use portos_skydive_session::edge::LoopClock;
use portos_skydive_session::edge::hooks::{FakeHooks, FakePhysical};
use portos_skydive_session::edge::overlay::FakeOverlay;
use portos_skydive_session::edge::overlay::Recorded;
use portos_skydive_session::session::{Session, SessionHandle, unjoined_threads};
use portos_testkit::skydive::{FakeSkydive, Script, Step};
use serde_json::{Value, json};

static SERIAL: Mutex<()> = Mutex::new(());
const TAB: u8 = 0x09;
const SHORT_MS: u64 = 400;

fn batch(ms: u64, work: bool) -> Value {
    let confirm = json!({"type":"computer.confirm","at":[35,45],"action":"Send the email","ms":ms});
    let mut updates = vec![json!({"op":"ready","command_id":"review","command":confirm})];
    if work {
        // Review does not occupy the execution slot. Keep this batch interruptible without typing.
        updates.push(json!({"op":"ready","command_id":"work","command":{"type":"computer.sleep","ms":10000}}));
    }
    json!({"type":"computer.commands","batch_seq":1,"updates":updates})
}

struct Call {
    session: SessionHandle,
    fake: FakeSkydive,
    surface: FakeOverlay,
    physical: FakePhysical,
    sink: SinkLog,
}

impl Call {
    fn start(ms: u64, work: bool) -> Self {
        let fake = FakeSkydive::start(Script { steps: vec![Step::SessionCreated, Step::SendFresh(batch(ms, work))], accept_text: false });
        let (mut deps, sink) = call::deps(&fake.endpoint());
        let surface = FakeOverlay::default();
        let (hooks, physical) = FakeHooks::new();
        deps.hooks = Box::new(hooks);
        deps.overlay = Some(Box::new(surface.clone()));
        let session = Session::start(deps).unwrap();
        let call = Self { session, fake, surface, physical, sink };
        call.wait(|| call.surface.messages().contains(&Recorded::Review(true)));
        assert_eq!(call.sink.events().len(), 0);
        call
    }

    fn wait(&self, ready: impl Fn() -> bool) {
        let end = Instant::now() + call::LIMIT;
        while !ready() {
            assert!(self.fake.script_error().is_none() && Instant::now() < end, "review deadline");
            std::thread::yield_now();
        }
    }

    fn result(&self, id: &str) -> Value {
        let find =
            || self.fake.received().into_iter().find(|v| v["type"] == "computer.command.results" && v["results"][0]["command_id"] == id);
        self.wait(|| find().is_some());
        find().unwrap()["results"][0].clone()
    }

    fn hidden(&self) {
        self.wait(|| self.surface.messages().contains(&Recorded::Review(false)) && self.surface.pixels().is_none());
    }

    fn finish(self) {
        let report = self.session.stop();
        assert_eq!(report.loop_report.unwrap().stats.route.overlay_dropped, 0);
        assert_eq!(self.sink.events().len(), 0);
        assert!(!self.physical.is_running());
        assert_eq!(unjoined_threads(), 0);
    }
}

#[test]
fn plain_tab_continues_without_input_or_nack() {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let call = Call::start(10000, false);
    assert!(call.physical.event(HookEvent::KeyDown(TAB)));
    let result = call.result("review");
    assert_eq!(result["status"], "succeeded");
    assert_eq!(result["output"], json!({"review":"continued"}));
    call.hidden();
    // The card can disappear while the person still holds Tab. Wait for later frames so a
    // spurious guard report on the repeat or release would reach the server.
    assert!(call.physical.event(HookEvent::KeyDown(TAB)));
    assert!(call.physical.event(HookEvent::KeyUp(TAB)));
    for _ in 0..2 {
        let before = call.fake.seen().newest_stime;
        call.wait(|| call.fake.seen().newest_stime > before);
    }
    assert!(!call.fake.received().iter().any(|v| v["type"] == "computer.input.nack"));
    call.finish();
}

#[test]
fn mouse_motion_interrupts_the_batch_and_nacks() {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let call = Call::start(10000, true);
    assert!(call.physical.event(HookEvent::MouseMove));
    let work = call.result("work");
    assert_eq!(work["status"], "interrupted");
    assert_eq!(work["code"], "user_input");
    call.wait(|| call.fake.received().iter().any(|v| v["nack"].as_str().is_some_and(|n| n.contains("scope=pointer"))));
    call.finish();
}

#[test]
fn cancel_hides_the_card_and_interrupts_the_review_without_output() {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let call = Call::start(10000, false);
    let frame = call.fake.seen().newest_stime.unwrap();
    call.fake.push(json!({"type":"computer.commands","batch_seq":2,"updates":[{
        "op":"ready","command_id":"cancel","input_video_capture_ntp_ms":frame,"command":{"type":"computer.confirm.cancel"}
    }]}));
    assert_eq!(call.result("cancel")["status"], "succeeded");
    let result = call.result("review");
    assert_eq!(result["status"], "interrupted");
    assert_eq!(result["code"], "review_cancelled");
    assert!(result.get("output").is_none());
    call.hidden();
    call.finish();
}

#[test]
fn countdown_elapses_and_hides_without_input() {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let call = Call::start(SHORT_MS, false);
    let result = call.result("review");
    assert_eq!(result["status"], "succeeded");
    assert_eq!(result["output"], json!({"review":"elapsed"}));
    call.hidden();
    call.finish();
}

/// Run the same batch through the worker loop with exact tick boundaries. Scheduling delays
/// and the loopback round trip must not be mistaken for time on the review countdown.
#[test]
fn elapsed_reaches_the_wire_within_one_tick_of_the_deadline() {
    let mut rig = support::rig(&[]);
    rig.open();
    let start = rig.clock.now();
    let mut command = batch(SHORT_MS, false);
    command["updates"][0]["input_video_capture_ntp_ms"] = json!(support::NTP0 + start.saturating_since(support::START) / NS_PER_MS);
    rig.tx().capture.send(support::mark(1, start)).unwrap();
    rig.text(&command.to_string());
    let deadline = start.saturating_add_ns(SHORT_MS * NS_PER_MS);
    let mut elapsed = Vec::new();
    while rig.clock.now() < deadline.saturating_add_ns(TICK_NS) {
        rig.step();
        let sent = rig.sent();
        assert!(!sent.iter().any(|(lane, _)| *lane == "executor"));
        for message in support::wires(&sent) {
            if let Out::ReviewResult { review, .. } = message {
                elapsed.push((rig.clock.now(), review));
            }
        }
    }
    let _ = rig.stop();
    assert_eq!(elapsed, [(deadline.saturating_add_ns(TICK_NS), ReviewOutcome::Elapsed)]);
}
