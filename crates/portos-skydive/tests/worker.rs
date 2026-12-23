//! W11a: the call library against the fake Skydive server on loopback. `say` starts a call and the
//! server sees the text once; a second start is refused; `end` leaves the status idle; a call the
//! server drops ends by itself and the next `say` starts another.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portos_jsonrpc::{RpcError, error_codes};
use portos_skydive::worker::{Desktop, Session};
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_session::edge::desktop::{DesktopNotice, ScriptedDesktop};
use portos_testkit::skydive::{FakeServer, FakeSkydive, Reply, Script, Step};

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;
use call::LIMIT;

struct Interactive;

impl Desktop for Interactive {
    fn interactive(&self) -> bool {
        true
    }
}

/// A call library whose calls go to the server at `endpoint` (changed between calls: the fake
/// serves one session).
fn session(endpoint: &Arc<Mutex<String>>) -> Arc<Session> {
    let endpoint = Arc::clone(endpoint);
    let make = Box::new(move || Ok(call::deps(&endpoint.lock().unwrap()).0));
    Arc::new(Session::new(make, Box::new(Interactive)))
}

/// Polls `done` until it holds; panics with `what` after [`LIMIT`].
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2)); // a poll interval inside a deadline loop
    }
}

fn texts(fake: &FakeSkydive) -> Vec<String> {
    let typed = fake.received().into_iter().filter(|m| m["type"] == "input.text.append");
    typed.map(|m| m["text"].as_str().unwrap_or("?").to_owned()).collect()
}

fn reason(e: &RpcError) -> Option<&str> {
    e.data.as_ref().and_then(|d| d["reason"].as_str())
}

/// `say` from an async caller, as the route will call it.
fn say_async(session: &Arc<Session>, text: &str) -> Result<(), RpcError> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let (session, text) = (Arc::clone(session), text.to_owned());
    runtime.block_on(async move { tokio::task::spawn_blocking(move || session.say(text)).await.unwrap() })
}

#[test]
fn say_starts_a_call_and_end_leaves_it_idle() {
    let fake = FakeSkydive::start(Script::input_text());
    let session = session(&Arc::new(Mutex::new(fake.endpoint())));
    assert_eq!(session.status().call_state, "idle");

    say_async(&session, "hi").unwrap();
    assert_eq!(session.status().call_state, "open");
    assert_eq!(session.status().to_json()["phase"], "open");
    wait_until("the server to see the text", || !texts(&fake).is_empty());
    wait_until("the accepted turn to reach the route", || session.status().attributes().thinking);
    assert_eq!(session.status().to_json()["thinking"], true);

    let e = session.start().unwrap_err();
    assert_eq!((e.code, reason(&e)), (error_codes::CONFLICT, Some("SKYDIVE_ALREADY_RUNNING")), "{e:?}");

    let report = session.end().expect("a call was running");
    assert_eq!(report.close_reason, Some(CloseReason::UserStop), "{report:?}");
    assert_eq!(texts(&fake), ["hi"], "said once");
    let status = session.status();
    assert_eq!(status.call_state, "idle");
    let attributes = status.attributes();
    assert!(!attributes.thinking);
    assert_eq!(attributes.reason.as_deref(), Some("user_stop"));
    let json = status.to_json();
    assert_eq!((json["callState"].clone(), json["opened"].clone(), json["ended"].clone()), ("idle".into(), true.into(), true.into()));
    assert!(json["timings"]["sessionCreated"].is_u64(), "{json}");
    assert_eq!(json["phase"], "closed", "{json}");
    assert!(session.end().is_none(), "nothing left to end");
}

#[test]
fn a_dropped_call_ends_by_itself_and_say_starts_another() {
    let first = FakeSkydive::start(Script::input_text());
    let endpoint = Arc::new(Mutex::new(first.endpoint()));
    let session = session(&endpoint);
    session.start().unwrap();
    say_async(&session, "one").unwrap();
    drop(first);
    wait_until("the call to end", || session.status().call_state == "idle");
    assert_eq!(session.status().attributes().reason.as_deref(), Some("connection_lost"));

    let second = FakeSkydive::start(Script::input_text());
    *endpoint.lock().unwrap() = second.endpoint();
    session.say("two".into()).unwrap();
    wait_until("the server to see the text", || !texts(&second).is_empty());
    assert_eq!(texts(&second), ["two"]);
    assert!(session.end().is_some());
}

#[test]
fn a_start_that_fails_says_why_and_stays_idle() {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let server = runtime.block_on(FakeServer::start(vec![Reply::Status(500, "{}".into())]));
    let session = session(&Arc::new(Mutex::new(server.url.clone())));
    let e = session.say("hi".into()).unwrap_err();
    assert_eq!((e.code, reason(&e)), (error_codes::OUTCOME_UNKNOWN, Some("OFFER_OUTCOME_UNKNOWN")), "{e:?}");
    assert_eq!(session.status().call_state, "idle");
    drop(server);
    runtime.shutdown_timeout(LIMIT);
}

/// Wave 3 Task 46: a `say` waiting for a call that the computer's sleep ended before it opened
/// fails with `SKYDIVE_SUSPENDED` (no droid card), not the generic `SKYDIVE_CALL_ENDED`, and nothing
/// starts again.
#[test]
fn a_say_into_a_call_the_sleep_ended_says_suspended() {
    // The server never sends `session.created`: the call waits to open.
    let fake =
        FakeSkydive::start(Script { steps: vec![Step::AwaitClient { type_: "never.sent".into(), timeout: LIMIT }], accept_text: false });
    let (desktop, feed) = ScriptedDesktop::new();
    feed.send(DesktopNotice::Suspend); // heard as soon as the call's watch starts
    let desktop = Mutex::new(Some(desktop));
    let endpoint = fake.endpoint();
    let make = Box::new(move || {
        let (mut deps, _) = call::deps(&endpoint);
        deps.desktop = Box::new(desktop.lock().unwrap().take().expect("one call"));
        Ok(deps)
    });
    let session = Arc::new(Session::new(make, Box::new(Interactive)));
    let e = say_async(&session, "hello").unwrap_err();
    assert_eq!((e.code, reason(&e)), (error_codes::UNAVAILABLE, Some("SKYDIVE_SUSPENDED")), "{e:?}");
    assert_eq!(texts(&fake), Vec::<String>::new(), "nothing was said");
    let _ = session.end();
    assert_eq!(fake.offers(), 1, "nothing starts again");
}
