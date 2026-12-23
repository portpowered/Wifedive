//! Wire Task 19, the release table's panic row: a panic on a skydive thread (here the real store
//! lane, made to panic at its next command) releases what the executor holds through the panic
//! hook, before anything unwinds, and stops the call; its threads are all joined. One test in this
//! binary: the hook, the store's panic knob and the log subscriber are per process. Its log line
//! says what happened and holds no secret (I13).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::significant_drop_tightening)]

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use portos_desktop_contract::keys::Key;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_input::coords::{DisplayRect, Mapper, ScreenPx};
use portos_skydive_input::edge::InputEpoch;
use portos_skydive_input::executor::{Config, FixedMap};
use portos_skydive_input::fake::{FakeSink, SinkEvent};
use portos_skydive_session::edge::input::SinkLane;
use portos_skydive_session::edge::store::panic_knob;
use portos_skydive_session::session::{Session, unjoined_threads};
use portos_testkit::skydive::{FAKE_SECRETS, FakeSkydive, Script, Step};
use serde_json::json;
use tracing_subscriber::util::SubscriberInitExt;

mod call;
use call::LIMIT;

const SHIFT: Key = Key { vk: 0x10, extended: false };
const POLL: Duration = Duration::from_millis(2);

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(POLL);
    }
}

#[test]
fn a_panicking_store_lane_releases_a_held_key_and_stops_the_call() {
    let capture = Capture::default();
    let writer = capture.clone();
    let spec = portos_skydive_transport::log::spec_from(None, Some("trace".into()));
    portos_skydive_transport::log::subscriber(&spec, move || writer.clone()).try_init().unwrap();
    let hold = json!({"type": "computer.commands", "event_id": "event_hold", "batch_seq": 1, "updates": [
        {"op": "ready", "command_id": "cmd_hold", "command": {"type": "computer.hold", "key": "shift"}}]});
    let script = Script {
        steps: vec![
            Step::SessionCreated,
            Step::AwaitClient { type_: "input.text.append".into(), timeout: LIMIT },
            Step::SendFresh(hold),
            Step::AwaitClient { type_: "computer.command.results".into(), timeout: LIMIT },
        ],
        accept_text: false,
    };
    let fake = FakeSkydive::start(script);
    let (mut deps, _) = call::deps(&fake.endpoint());
    let (sink, log) = FakeSink::new(ScreenPx { x: 100, y: 100 });
    let maps = Arc::new(FixedMap(Mapper::new(DisplayRect::new(0, 0, 2048, 1320, 96)).unwrap()));
    deps.input = Box::new(SinkLane { sink, maps, epoch: InputEpoch::new(), config: Config::default() });

    let session = Session::start(deps).unwrap();
    wait_until("the call to open", || session.status().phase == Phase::Open);
    session.say("hold shift".into(), TextSource::Typed).unwrap();
    wait_until("shift down", || log.input_events().contains(&SinkEvent::Key(SHIFT, true)));

    // The next store command panics on `skydive-store`: a memory update is one.
    panic_knob::arm();
    fake.push(
        json!({"type": "memory.update", "event_id": "event_upd", "update": {"update_id": "upd", "base_revision": 0, "next_task_id": 1,
            "tasks": [], "delete_task_ids": [], "items": [], "files": [], "delete_file_ids": []}}),
    );
    wait_until("shift up through the panic hook", || log.input_events().contains(&SinkEvent::Key(SHIFT, false)));
    wait_until("the call to stop by itself", || session.is_finished());
    let report = session.join();
    assert!(report.loop_report.is_some(), "the loop itself did not panic: it was stopped");
    let ups = log.input_events().iter().filter(|e| **e == SinkEvent::Key(SHIFT, false)).count();
    assert_eq!(ups, 1, "released once: {:?}", log.input_events());
    assert_eq!(unjoined_threads(), 0, "every thread of the session was joined");
    let text = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert_eq!(text.matches("a session thread panicked; held input released").count(), 1, "{text}");
    for secret in FAKE_SECRETS {
        assert!(!text.contains(secret), "a secret was logged");
    }
}
