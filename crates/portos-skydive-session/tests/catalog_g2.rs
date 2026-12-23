//! G2 uses a fresh worker session per case, loopback RTC and synthetic media only.
//! G1 is here too because only the driver links both desktop components.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "offline test assertions")]
#[path = "catalog/cadence.rs"]
mod cadence;
mod call;
#[path = "../../portos-skydive-core/tests/catalog/cases.rs"]
mod cases;
#[path = "../../portos-skydive-input/tests/catalog/desktop.rs"]
mod desktop;
#[path = "catalog/events.rs"]
mod events;
#[path = "catalog/g1.rs"]
mod g1;
mod support;

use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_input::edge::{InputEpoch, Kind, PhysicalInput, Scope};
use portos_skydive_input::executor::Config;
use portos_skydive_session::clock;
use portos_skydive_session::edge::capture::{CaptureLane, fake};
use portos_skydive_session::edge::hooks::{FakeHooks, FakePhysical};
use portos_skydive_session::edge::input::SinkLane;
use portos_skydive_session::edge::overlay::FakeOverlay;
use portos_skydive_session::session::{Session, SessionHandle};
use portos_testkit::skydive::{FakeSkydive, Script};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[track_caller]
fn until<T>(mut read: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + call::LIMIT;
    loop {
        if let Some(value) = read() {
            return value;
        }
        assert!(Instant::now() < end, "loopback deadline");
        std::thread::yield_now();
    }
}

fn physical(peer: &FakeSkydive, hooks: &FakePhysical, scope: &str) {
    let scope = scope_for(scope);
    assert!(hooks.send(PhysicalInput { scope, kind: Kind::Down, at: Instant::now() }));
    until(|| peer.received().iter().any(|m| m["type"] == "computer.input.nack").then_some(()));
}

fn scope_for(scope: &str) -> Scope {
    match scope {
        "keyboard" => Scope::Keyboard,
        "pointer" => Scope::Pointer,
        "all" => Scope::All,
        _ => unreachable!(),
    }
}

fn send_commands(
    peer: &FakeSkydive,
    opened: Option<u64>,
    c: &mut Value,
    script: &fake::Shared,
    hooks: &FakePhysical,
    surface: &FakeOverlay,
) {
    // The initial IDR can precede the open handshake. Use an ordinary context
    // frame for inspect so the first PLI cannot be mistaken for an inspect. Either is a frame
    // whose mark the loop has (see `call::marked_stime`) and newer than the session's opening,
    // or the command could be skipped as stale.
    let stamp = if c["desktop"]["inspect"].is_string() {
        until(|| call::marked_stime(peer, true, opened))
    } else {
        until(|| call::marked_stime(peer, false, opened))
    };
    cases::resolve_wait(c, clock::now().0);
    peer.push(cases::batch(c, Some(stamp)));
    if c["desktop"]["tab"] == true {
        use portos_skydive_input::classify::HookEvent;
        use portos_skydive_session::edge::overlay::Recorded;
        until(|| surface.messages().contains(&Recorded::Review(true)).then_some(()));
        assert!(hooks.event(HookEvent::KeyDown(0x09)));
        assert!(hooks.event(HookEvent::KeyUp(0x09)));
    }
    if let Some(after) = c["desktop"]["interrupt_after"].as_str() {
        until(|| {
            peer.received().iter().any(|m| m["type"] == "computer.command.results" && m["results"][0]["command_id"] == after).then_some(())
        });
        physical(peer, hooks, "all");
    }
    if c["desktop"]["inspect"] == "started" {
        let still = until(|| {
            let t = fake::lock(script).inspect_stamp.filter(|t| *t > stamp)?;
            peer.video_frames().iter().any(|f| f.idr && f.stime == Some(t)).then_some(t)
        });
        peer.push(json!({"type":"computer.inspect.started","input_video_capture_ntp_ms":still}));
    }
    until(|| {
        let wire = peer.received();
        (wire.iter().filter(|m| m["type"] == "computer.command.results").count() >= cases::answer_count(c)).then_some(())
    });
    cases::check_deadline(c, std::time::Duration::from_nanos(clock::now().0).as_secs_f64());
}

fn send_event(peer: &FakeSkydive, opened: Option<u64>, c: &Value, session: &SessionHandle) {
    if c["variant"] == "during-close" {
        // Ordered channel: bad delivery initiates close, then request, then
        // a trailing update whose drop proves we reached the request in time.
        for msg in c["send"].as_array().unwrap() {
            peer.push(msg.clone());
        }
        return;
    }
    if let Some(text) = c["say"].as_str() {
        let source = if c["variant"] == "spoken_summary" { TextSource::SpokenSummary } else { TextSource::Typed };
        session.say(text.to_owned(), source).unwrap();
    }
    if let Some(text) = c["barrier"].as_str() {
        session.say(text.to_owned(), TextSource::Typed).unwrap();
    }
    for msg in c["send"].as_array().unwrap() {
        let mut msg = msg.clone();
        if c["command"] == true {
            msg["updates"][0]["input_video_capture_ntp_ms"] = until(|| call::marked_stime(peer, false, opened)).into();
        }
        peer.push(msg.clone());
        if c["pages"].is_array() && msg["type"] == "memory.update" {
            until(|| {
                peer.received().iter().any(|m| m["type"] == "memory.updated" && m["update_id"] == msg["update"]["update_id"]).then_some(())
            });
        }
    }
    if c["tool"] == "memory.history.page" {
        let count = c["pages"].as_array().unwrap().len();
        let frames = until(|| {
            let frames = peer.seen().binaries;
            (frames.len() >= count).then_some(frames)
        });
        g1::replay::check_pages(c, &frames);
    } else if c["stop"] != true {
        until(|| {
            peer.received()
                .iter()
                .any(|m| {
                    m["type"] == c["tool"]
                        && (m["type"] != "memory.updated" || m["update_id"] == c["expect"]["update_id"])
                        && (c["tool"] != "telemetry.report" || m["records"][0]["type"] == c["variant"])
                })
                .then_some(())
        });
    }
}

fn finish(
    peer: &FakeSkydive,
    c: &Value,
    session: SessionHandle,
    log: &desktop::Observed,
) -> portos_skydive_session::session::SessionReport {
    let report = if c["stop"] == true || cases::stopped_sleep(c) {
        if cases::stopped_sleep(c) {
            until(|| session.status().busy.then_some(()));
        }
        let report = session.stop();
        assert_eq!(report.close_reason, Some(CloseReason::UserStop));
        assert!(report.loop_report.as_ref().unwrap().schedule.is_closed());
        report
    } else {
        if c["tool"] == "computer.hangup" {
            // FakeSkydive acknowledges session.close automatically. Never
            // initiate shutdown here or let SessionHandle::stop mask a failure.
            until(|| peer.received().iter().any(|m| m["type"] == "session.close").then_some(()));
            until(|| (log.sink.input_events().len() == 2).then_some(()));
        } else if c["variant"] != "during-close" && c["outcome"] != "protocol_error" {
            peer.push(json!({"type":"session.closed","reason":"server_closed"}));
        }
        until(|| session.is_finished().then_some(()));
        session.join()
    };
    let schedule = &report.loop_report.as_ref().unwrap().schedule;
    if c["tool"] == "computer.hangup" {
        assert_eq!(report.close_reason, Some(CloseReason::Hangup));
        assert!(schedule.is_closed());
    }
    if c["variant"] == "during-close" {
        g1::replay::check_closing(schedule, &peer.received());
        assert_eq!(peer.seen().binaries.len(), 0);
    }
    report
}

fn run(c: &mut Value) {
    let peer = FakeSkydive::start(Script::input_text());
    let (mut deps, _) = call::deps(&peer.endpoint());
    let (sink, log, maps) = desktop::setup(c);
    deps.input = Box::new(SinkLane { sink, maps, epoch: InputEpoch::new(), config: Config::default() });
    let surface = FakeOverlay::default();
    deps.overlay = Some(Box::new(surface.clone()));
    let (source, hooks) = FakeHooks::new();
    deps.hooks = Box::new(source);
    let script = Arc::new(Mutex::new(fake::Script::default()));
    if c["desktop"]["inspect"].is_string() {
        deps.media = Box::new(CaptureLane::spawn(fake::builder(script.clone()), Arc::default()).unwrap());
    }
    let session = Session::start(deps).unwrap();
    until(|| session.status().opened.then_some(()));
    let opened = peer.seen().newest_stime;
    until(|| (peer.seen().newest_stime > opened).then_some(()));
    if let Some(scope) = c["desktop"]["physical"].as_str() {
        physical(&peer, &hooks, scope);
    }
    if c["steps"].is_array() {
        send_commands(&peer, opened, c, &script, &hooks, &surface);
        if c["variant"] == "release-on-interrupt" {
            until(|| (log.sink.input_events().len() == 2).then_some(()));
        }
        until(|| g1::overlay_shows(c, &surface).then_some(()));
        g1::check_overlay(c, &surface);
    } else {
        send_event(&peer, opened, c, &session);
    }
    let report = finish(&peer, c, session, &log);
    if c["outcome"] == "protocol_error" {
        assert_eq!(report.close_reason, Some(CloseReason::ProtocolError));
    }
    if c["desktop"]["inspect"] == "started" {
        assert_eq!(report.latency.last_inspect_size, Some([1504, 846]));
    }
    let wire = peer.received();
    if c["steps"].is_array() {
        if !c["desktop"]["physical"].is_string() && !c["desktop"]["interrupt_after"].is_string() {
            assert!(!wire.iter().any(|m| m["type"] == "computer.input.nack"), "unexpected NACK without physical input");
        }
        cases::check_answers(c, &wire);
        desktop::check(c, &log);
    } else if c["tool"] != "memory.history.page" {
        cases::check_event(c, &wire);
    }
    peer.shutdown();
}

#[test]
fn catalog_g2() {
    for mut c in cases::cases("G2") {
        println!("G2 {}", cases::label(&c));
        if let Some(scope) = c["physical"].as_str() {
            cases::check_event(&c, &cadence::stream(&[scope]));
        } else {
            run(&mut c);
        }
    }
}

#[test]
fn mismatched_handshake_never_opens() {
    use portos_testkit::skydive::FAKE_SESSION_ID;
    for wrong_session in [true, false] {
        let peer = FakeSkydive::start(Script::default());
        let (deps, log) = call::deps(&peer.endpoint());
        let mut history = deps.profile.session_body(&deps.init)["history"].clone();
        if !wrong_session {
            history["id"] = "mismatch".into();
        }
        let id = if wrong_session { "mismatch" } else { FAKE_SESSION_ID };
        let session = Session::start(deps).unwrap();
        let stamp = until(|| {
            let seen = peer.seen();
            seen.channel_open.then_some(seen.newest_stime).flatten()
        });
        let command: Value = serde_json::from_str(include_str!("../../portos-skydive-core/tests/tools/computer.press/enter.json")).unwrap();
        peer.push(json!({"type":"session.created","session":{"id":id,"window_index":0,"state_revision":0,"history":history}}));
        peer.push(cases::batch(&command, Some(stamp)));
        until(|| peer.received().iter().any(|m| m["type"] == "session.close").then_some(()));
        assert!(!session.status().opened);
        until(|| session.is_finished().then_some(()));
        let report = session.join();
        assert_eq!(report.close_reason, Some(CloseReason::ProtocolError));
        assert!(log.input_events().is_empty(), "a rejected session must never inject input");
        assert!(report.loop_report.unwrap().counters.dropped_after_close > 0, "the probe must reach the closing worker");
        assert!(!peer.received().iter().any(|m| m["type"] == "computer.command.results" || m["type"] == "telemetry.report"));
        peer.shutdown();
    }
}

#[test]
fn catalog_g1() {
    for c in cases::cases("G1") {
        if c["tool"] == "keymap" {
            continue;
        }
        if !c["steps"].is_array() {
            events::run(&c);
            continue;
        }
        let surface = FakeOverlay::default();
        let (run, log) = g1::components(&c, &surface);
        g1::replay::run(&c, Some(run));
        desktop::check(&c, &log);
    }
}
