//! Skydive behind the model trait, against the fake server on loopback only.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::ErrorKind;
use std::sync::mpsc::{Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use droid_model::{
    Button, CallSetup, Effort, EndKind, Ended, Frame, InputError, InputSink, Key, Model, ModelCall, ModelError, Size, SkydiveAccess,
    SkydiveModel, Stop,
};
use portos_testkit::skydive::{FakeServer, FakeSkydive, Reply, Script, Step};
use serde_json::{Value, json};

const LIMIT: Duration = Duration::from_secs(30);

fn on_loopback(endpoint: String) -> SkydiveAccess {
    SkydiveAccess::Loopback { endpoint, address: std::net::Ipv4Addr::LOCALHOST.into() }
}

/// Tells each key press.
struct Presses(Sender<Key>);

impl InputSink for Presses {
    fn pointer(&mut self, _: u32, _: u32) -> Result<(), InputError> {
        Ok(())
    }
    fn button(&mut self, _: Button, _: bool) -> Result<(), InputError> {
        Ok(())
    }
    fn wheel(&mut self, _: i32, _: i32) -> Result<(), InputError> {
        Ok(())
    }
    fn key(&mut self, key: Key, down: bool) -> Result<(), InputError> {
        if down {
            self.0.send(key).ok();
        }
        Ok(())
    }
    fn text(&mut self, _: &str) -> Result<(), InputError> {
        Ok(())
    }
}

/// A call's setup whose surface keeps getting pictures until the returned stop is set.
fn setup(memory: Option<&std::path::Path>) -> (CallSetup, std::sync::mpsc::Receiver<Key>, Stop) {
    let (surface, frames) = droid_model::surface(Size::new(320, 192));
    let (tx, rx) = channel();
    let drawing = Stop::new();
    let done = drawing.clone();
    thread::spawn(move || {
        let pixels = vec![90u8; 320 * 192 * 4];
        while !done.is_stopped() {
            frames.push(Frame::Rgba { width: 320, height: 192, stride: 320 * 4, pixels: &pixels });
            thread::sleep(Duration::from_millis(33)); // the picture rate
        }
    });
    let setup = CallSetup {
        surface,
        hears: None,
        input: Box::new(Presses(tx)),
        writes: None,
        sent: None,
        speaker: None,
        end_call: None,
        voice_device: None,
        greeting: None,
        instructions: "press a".into(),
        effort: None,
        memory: memory.map(Into::into),
        stop: Stop::new(),
    };
    (setup, rx, drawing)
}

#[test]
fn a_call_sees_the_picture_hears_the_instruction_and_presses_a_key() {
    let fake = FakeSkydive::start(Script::press_a());
    let model = SkydiveModel::new(on_loopback(fake.endpoint()));
    let memory = tempfile::tempdir().unwrap();
    let (setup, presses, drawing) = setup(Some(memory.path()));
    let call = model.start(setup).unwrap();
    assert_eq!(presses.recv_timeout(LIMIT).unwrap(), Key::letter('a').unwrap());
    let deadline = Instant::now() + LIMIT;
    while call.state().actions == 0 {
        assert!(Instant::now() < deadline, "the action was never counted");
        thread::sleep(Duration::from_millis(10)); // a poll interval inside a deadline loop
    }
    assert_eq!(call.state().ended, None);
    call.end();
    drawing.stop();

    // What it remembered moves to another folder as bytes.
    let saved = model.export(memory.path()).unwrap().expect("the call saved its memory");
    let other = tempfile::tempdir().unwrap();
    model.import(other.path(), &saved).unwrap();
    assert_eq!(model.export(other.path()).unwrap().unwrap(), saved);
    assert_eq!(model.import(other.path(), &saved).unwrap_err().kind(), ErrorKind::AlreadyExists, "a save is never written over another");
}

#[test]
fn a_call_asks_for_the_effort_it_is_given() {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    for (effort, asked) in [(None, "xhigh"), (Some(Effort::Low), "low")] {
        let server = runtime.block_on(FakeServer::start(vec![Reply::Status(401, "{}".into())]));
        let (mut setup, _presses, drawing) = setup(None);
        setup.effort = effort;
        assert!(SkydiveModel::new(on_loopback(server.url.clone())).start(setup).is_err());
        drawing.stop();
        let request: Value = serde_json::from_slice(&server.requests()[0].body).unwrap();
        assert_eq!(request["session"]["computer"]["reasoning_effort"], asked);
    }
}

#[test]
fn a_call_hears_what_it_is_given() {
    let fake = FakeSkydive::start(Script::press_a());
    let model = SkydiveModel::new(on_loopback(fake.endpoint()));
    let (mut setup, _presses, drawing) = setup(None);
    let (microphone, samples) = droid_model::audio_in(48_000);
    setup.hears = Some(samples);
    let call = model.start(setup).unwrap();
    // A sawtooth: a packet of silence is only a few bytes.
    let block: Vec<i16> = (0..960).map(|i| (i % 120) * 100).collect();
    let deadline = Instant::now() + LIMIT;
    while fake.audio().iter().filter(|p| p.len > 50).count() < 5 {
        assert!(Instant::now() < deadline, "nothing was heard");
        microphone.push(&block);
        thread::sleep(Duration::from_millis(20)); // the microphone's pace
    }
    call.end();
    drawing.stop();
}

#[test]
fn what_the_model_writes_is_told_once_and_not_while_it_is_being_written() {
    let write = |text: &str| json!({"type": "computer.ink", "tool": "text1", "points": ["40,50"], "text": text});
    let ready = |id: &str, command: Value| json!({"op": "ready", "command_id": id, "command": command});
    let commands = json!({"type": "computer.commands", "event_id": "event_commands", "batch_seq": 1, "updates": [
        {"op": "begin", "command_id": "hi", "command_type": "computer.ink", "preview": write("Hi")},
        {"op": "delta", "command_id": "hi", "field": "text", "append": " the"},
        ready("hi", write("Hi there")),
        ready("nothing", write("")),
        ready("line", json!({"type": "computer.ink", "tool": "pen", "points": ["1,1", "9,9"], "text": "not a label"})),
        // The same words again are said again.
        ready("again", write("Hi there")),
        ready("last", write("Bye 👋")),
        ready("key", json!({"type": "computer.press", "character": "a"})),
    ]});
    let first_text = Step::AwaitClient { type_: "input.text.append".into(), timeout: LIMIT };
    let results = Step::AwaitClient { type_: "computer.command.results".into(), timeout: LIMIT };
    let steps = vec![Step::SessionCreated, first_text, Step::SendFresh(commands), results];
    let fake = FakeSkydive::start(Script { steps, accept_text: false });
    let model = SkydiveModel::new(on_loopback(fake.endpoint()));
    let (mut setup, presses, drawing) = setup(None);
    let (tx, written) = channel();
    setup.writes = Some(Box::new(move |text| drop(tx.send(text.to_owned()))));
    let call = model.start(setup).unwrap();
    let mut told = Vec::new();
    while told.last().is_none_or(|t| t != "Bye 👋") {
        told.push(written.recv_timeout(LIMIT).unwrap());
    }
    assert_eq!(told, ["Hi there", "Hi there", "Bye 👋"]);
    assert_eq!(presses.recv_timeout(LIMIT).unwrap(), Key::letter('a').unwrap(), "writing holds nothing up");
    call.end();
    drawing.stop();
    assert!(written.try_recv().is_err(), "nothing is told after the call");
}

#[test]
fn saying_something_to_a_call_the_service_ended_says_the_call_has_ended() {
    let first_text = Step::AwaitClient { type_: "input.text.append".into(), timeout: LIMIT };
    let fake = FakeSkydive::start(Script { steps: vec![Step::SessionCreated, first_text, Step::Close], accept_text: true });
    let model = SkydiveModel::new(on_loopback(fake.endpoint()));
    let (setup, _presses, drawing) = setup(None);
    let call = model.start(setup).unwrap();
    let deadline = Instant::now() + LIMIT;
    while call.state().ended.is_none() {
        assert!(Instant::now() < deadline, "the end was never seen");
        thread::sleep(Duration::from_millis(10)); // a poll interval inside a deadline loop
    }
    let error = call.say("go on").unwrap_err();
    assert!(matches!(error, ModelError::Ended) && !error.worth_retrying(), "{error:?}");
    call.end();
    drawing.stop();
}

fn hang_up() -> Value {
    json!({"type": "computer.commands", "event_id": "event_commands", "batch_seq": 1, "updates": [
        {"op": "ready", "command_id": "bye", "command": {"type": "computer.hangup"}}]})
}

/// Waits for the call to end.
fn end_of(call: &dyn ModelCall) -> Ended {
    let deadline = Instant::now() + LIMIT;
    loop {
        if let Some(ended) = call.state().ended {
            return ended;
        }
        assert!(Instant::now() < deadline, "the end was never seen");
        thread::sleep(Duration::from_millis(10)); // a poll interval inside a deadline loop
    }
}

/// How the call ends when, once it has been told something, the service does `last`.
fn ending(last: Step) -> Ended {
    let first_text = Step::AwaitClient { type_: "input.text.append".into(), timeout: LIMIT };
    let fake = FakeSkydive::start(Script { steps: vec![Step::SessionCreated, first_text, last], accept_text: true });
    let (setup, _presses, drawing) = setup(None);
    let call = SkydiveModel::new(on_loopback(fake.endpoint())).start(setup).unwrap();
    let ended = end_of(call.as_ref());
    call.end();
    drawing.stop();
    ended
}

#[test]
fn an_ended_call_says_who_ended_it_and_why() {
    let ended = |why, reason: &str| Ended { why, reason: reason.into() };
    assert_eq!(ending(Step::SendFresh(hang_up())), ended(EndKind::HungUp, "hangup"));
    for (said, why, reason) in [
        ("idle_timeout", EndKind::Idle, "server_idle_timeout"),
        ("session_expired", EndKind::Expired, "server_time_limit"),
        ("policy_violation", EndKind::Refused, "server_policy"),
        ("words of its own", EndKind::Refused, "server"),
        ("protocol_error", EndKind::Lost, "protocol_error"),
        ("history_unavailable", EndKind::Lost, "protocol_error"),
    ] {
        assert_eq!(ending(Step::CloseFor(said)), ended(why, reason), "{said}");
    }
}

#[test]
fn a_call_that_ends_as_it_opens_says_who_ended_it_too() {
    let memory = tempfile::tempdir().unwrap();
    let fake = FakeSkydive::start(Script::press_a());
    let (first, presses, drawing) = setup(Some(memory.path()));
    let call = SkydiveModel::new(on_loopback(fake.endpoint())).start(first).unwrap();
    presses.recv_timeout(LIMIT).unwrap();
    call.end();
    drawing.stop();
    // A call that goes on with a saved conversation waits a moment before it says anything.
    for (last, why, reason) in [
        (Step::SendFresh(hang_up()), EndKind::HungUp, "hangup"),
        (Step::CloseFor("idle_timeout"), EndKind::Idle, "server_idle_timeout"),
        (Step::CloseFor("policy_violation"), EndKind::Refused, "server_policy"),
    ] {
        let fake = FakeSkydive::start(Script { steps: vec![Step::SessionCreated, last], accept_text: true });
        let (setup, _presses, drawing) = setup(Some(memory.path()));
        let ended = match SkydiveModel::new(on_loopback(fake.endpoint())).start(setup) {
            Err(ModelError::Closed(ended)) => ended,
            Err(e) => panic!("{e:?}"),
            // On a slow machine the call has been told something before it ends.
            Ok(call) => end_of(call.as_ref()),
        };
        drawing.stop();
        assert_eq!(ended, Ended { why, reason: reason.into() });
    }
}

#[test]
fn a_long_text_arrives_whole_in_several_messages() {
    let fake = FakeSkydive::start(Script::input_text());
    let (mut setup, _presses, drawing) = setup(None);
    // One line that no message can hold, between others.
    let long = format!("first\n{}\nlast", "é1".repeat(33_000));
    setup.instructions = long.clone();
    let call = SkydiveModel::new(on_loopback(fake.endpoint())).start(setup).unwrap();
    call.say(&long).unwrap();
    let texts = || -> Vec<String> {
        let sent = fake.received().into_iter().filter(|m| m["type"] == "input.text.append");
        sent.map(|m| m["text"].as_str().unwrap().to_owned()).collect()
    };
    let deadline = Instant::now() + LIMIT;
    while texts().iter().filter(|t| t.ends_with("last")).count() < 2 {
        assert!(Instant::now() < deadline, "{:?}", texts().iter().map(String::len).collect::<Vec<_>>());
        thread::sleep(Duration::from_millis(10)); // a poll interval inside a deadline loop
    }
    let texts = texts();
    assert!(texts.len() > 24 && texts.len() % 2 == 0, "{}", texts.len());
    assert!(texts[0].starts_with("first\n") && texts[1].starts_with("(This goes on where the last message stopped."));
    let parts = texts[..texts.len() / 2].iter().map(|t| {
        let own = t.strip_prefix('(').map_or(t.as_str(), |t| t.split_once('\n').unwrap().1);
        own.strip_suffix("\n(This goes on in the next message.)").unwrap_or(own)
    });
    assert_eq!(parts.collect::<String>(), long);
    call.end();
    drawing.stop();
}

#[test]
fn an_unreadable_save_is_refused_and_writes_nothing() {
    let model = SkydiveModel::new(on_loopback("http://127.0.0.1:1/realtime/sd".into()));
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(model.export(dir.path()).unwrap(), None);
    assert_eq!(model.import(dir.path(), b"not a save").unwrap_err().kind(), ErrorKind::InvalidData);
    assert_eq!(model.export(dir.path()).unwrap(), None);
}

/// The error of a call the server answers with `status` and `code` (twice: a 401 is asked again).
fn refused(status: u16, code: &str) -> ModelError {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let body = json!({ "error": { "code": code } }).to_string();
    let server = runtime.block_on(FakeServer::start(vec![Reply::Status(status, body.clone()), Reply::Status(status, body)]));
    let model = SkydiveModel::new(on_loopback(server.url.clone()));
    let (setup, _presses, drawing) = setup(None);
    let error = model.start(setup).map(drop).unwrap_err();
    drawing.stop();
    error
}

#[test]
fn a_refused_call_says_what_would_help() {
    assert!(matches!(refused(401, "unauthorized"), ModelError::SignInRefused(_)));
    assert!(matches!(refused(403, "forbidden"), ModelError::Refused(_)));
    assert!(matches!(refused(429, "usage_limit_reached"), ModelError::UsageLimit(_)));
    let busy = refused(429, "slow_down");
    assert!(matches!(busy, ModelError::Unavailable(_)) && busy.worth_retrying(), "{busy:?}");
    let unknown = refused(500, "oops");
    assert!(matches!(unknown, ModelError::OutcomeUnknown(_)), "{unknown:?}");
}
