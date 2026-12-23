//! W7: a session through the driver against the fake Skydive server on loopback: it opens, says
//! things, stops gracefully and ends when the server goes; a POST with no usable answer is
//! `OFFER_OUTCOME_UNKNOWN`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::{Duration, Instant};

use portos_jsonrpc::error_codes;
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_session::session::{Session, SessionDeps, SessionHandle};
use portos_testkit::skydive::{FakeServer, FakeSkydive, Reply, Script};
use serde_json::Value;

mod call;
use call::LIMIT;

fn deps(endpoint: &str) -> SessionDeps {
    call::deps(endpoint).0
}

/// Polls `done` until it holds; panics with `what` after [`LIMIT`].
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2)); // a poll interval inside a deadline loop
    }
}

fn wait_open(session: &SessionHandle) {
    wait_until("the session to open", || {
        let s = session.status();
        assert!(!s.ended, "the session ended before it opened: {s:?}");
        s.phase == Phase::Open
    });
}

fn types(received: &[Value]) -> Vec<String> {
    received.iter().map(|m| m["type"].as_str().unwrap_or("?").to_owned()).collect()
}

#[test]
fn a_session_opens_says_and_stops_cleanly() {
    let fake = FakeSkydive::start(Script::input_text());
    let started = Instant::now();
    let session = Session::start(deps(&fake.endpoint())).unwrap();
    wait_open(&session);
    let connect = started.elapsed();

    let t = session.status().timings;
    let order = [
        t.offer_built,
        t.post_sent,
        t.response_headers,
        t.answer_body,
        t.ice_connected,
        t.dtls_connected,
        t.channel_open,
        t.session_created,
    ];
    assert!(order.iter().all(Option::is_some), "every stage is timed: {t:?}");
    assert!(order.windows(2).all(|w| w[0] <= w[1]), "the stages are in order: {t:?}");
    assert_eq!(session.status().timeout, None);

    session.say("hi".into(), TextSource::Typed).unwrap();
    wait_until("the text at the server", || types(&fake.received()).iter().any(|t| t == "input.text.append"));
    let said = fake.received().into_iter().find(|m| m["type"] == "input.text.append").unwrap();
    assert_eq!(said["text"], "hi", "{said}");

    let stopping = Instant::now();
    let report = session.stop();
    let close = stopping.elapsed();
    assert_eq!(report.close_reason, Some(CloseReason::UserStop), "{report:?}");
    assert!(report.loop_report.is_some(), "the loop did not panic");
    let sent = types(&fake.received());
    assert_eq!(sent.last().map(String::as_str), Some("session.close"), "session.close is the last thing sent (I1): {sent:?}");
    let telemetry = sent.iter().position(|t| t == "telemetry.report");
    assert!(telemetry.is_some_and(|i| i + 1 < sent.len()), "the startup telemetry went before the close: {sent:?}");
    assert_eq!(report.transport.after_close, 0, "{report:?}");
    assert!(report.link.video_frames_sent > 0, "{report:?}");
    assert!(report.media.frames_sent > 0, "{report:?}");
    // Acceptance is connect plus a clean close, offline, in under 2 s. Wall-clock time on a shared
    // machine is not that measurement: the bound here only catches a hang, and the time is printed.
    eprintln!("connect {connect:?} + close {close:?}");
    assert!(connect + close < Duration::from_secs(10), "connect {connect:?} + close {close:?}");
}

#[test]
fn a_killed_server_ends_the_session_with_connection_lost() {
    let fake = FakeSkydive::start(Script::input_text());
    let session = Session::start(deps(&fake.endpoint())).unwrap();
    wait_open(&session);
    drop(fake);
    wait_until("the session to end", || session.is_finished());
    let status = session.status();
    assert!(status.ended && status.phase == Phase::Closed, "{status:?}");
    assert_eq!(status.reason, Some(CloseReason::ConnectionLost), "{status:?}");
    let report = session.join();
    assert_eq!(report.close_reason, Some(CloseReason::ConnectionLost), "{report:?}");
    assert_eq!(report.timeout, None);
}

#[test]
fn saying_into_an_ended_call_is_refused() {
    let fake = FakeSkydive::start(Script::input_text());
    let session = Session::start(deps(&fake.endpoint())).unwrap();
    wait_open(&session);
    drop(fake);
    wait_until("the session to end", || session.is_finished());
    let e = session.say("late".into(), TextSource::Typed).unwrap_err();
    assert_eq!(e.kind(), Some("UNAVAILABLE"), "{e:?}");
    assert_eq!(e.data.as_ref().and_then(|d| d["reason"].as_str()), Some("SKYDIVE_CALL_ENDED"));
}

#[test]
fn a_post_without_a_usable_answer_is_offer_outcome_unknown() {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let server = runtime.block_on(FakeServer::start(vec![Reply::Status(500, "{}".into())]));
    let Err(e) = Session::start(deps(&server.url)) else { panic!("a 500 must fail the start") };
    assert_eq!(e.code, error_codes::OUTCOME_UNKNOWN, "{e:?}");
    assert_eq!(e.data.as_ref().and_then(|d| d["reason"].as_str()), Some("OFFER_OUTCOME_UNKNOWN"), "{e:?}");

    // What was posted: the still picture's sizes, no empty `deferred_tasks`, no `instant_connect`.
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    let context = body["session"]["context"].as_str().unwrap();
    assert!(context.starts_with("Screen 1024\u{d7}660, inspect 1024\u{d7}660."), "{context}");
    assert!(body["session"]["state_snapshot"].get("deferred_tasks").is_none(), "{body}");
    assert!(body["transport"].get("instant_connect").is_none(), "{body}");
    drop(server);
    runtime.shutdown_timeout(LIMIT);
}

#[test]
fn a_connect_that_times_out_names_its_stage() {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    // An answer from a peer that has already gone: ICE never connects.
    let server = runtime.block_on(FakeServer::start(vec![Reply::DeadAnswer]));
    let mut deps = deps(&server.url);
    deps.transport.connect_timeout = Duration::from_millis(300);
    let session = Session::start(deps).unwrap();
    wait_until("the session to end", || session.is_finished());
    let status = session.status();
    assert_eq!(status.reason, Some(CloseReason::ConnectionLost), "{status:?}");
    let timeout = status.timeout.as_ref().expect("a stage timeout").to_rpc_error();
    assert_eq!(
        timeout.data.as_ref().map(|d| (d["reason"].clone(), d["stage"].clone(), d["budget_ms"].clone())),
        Some(("STAGE_TIMEOUT".into(), "ICE".into(), 300.into()))
    );
    assert!(status.timings.answer_body.is_some() && status.timings.ice_connected.is_none(), "{:?}", status.timings);
    let report = session.join();
    assert_eq!(report.timeout, status.timeout);
    drop(server);
    runtime.shutdown_timeout(LIMIT);
}
