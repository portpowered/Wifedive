//! W21 Analytics stopping (plan §9.4), over HTTP to the fake GA4 endpoint in `portos-testkit`
//! (never Google): a request under way is given up, its connection closed at once (well before
//! the 3 s a request may take), when statistics are turned off or a call is asked for, and counts
//! as a try; stopping has one deadline that the request at exit, the HTTP client's making and the
//! moment it is sent all keep, so nothing is sent once `finish` has returned; and the client never
//! follows a redirect, so a test's statistics cannot leave loopback.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::time::{Duration, Instant};

use portos_skydive::SkydiveConfig;
use portos_skydive::analytics::event::{Event, Feature, Input, Trigger};
use portos_skydive::analytics::files::Files;
use portos_skydive::analytics::post::{Destination, Http, Outcome, Stop};
use portos_skydive::analytics::{Analytics, Launch};
use portos_testkit::FakeGa;
use serde_json::json;

fn screen() -> Event {
    Event::Feature { name: Feature::Screen }
}

/// A sender to `fake` at no pace, as the instance starts it.
fn eager(fake: &FakeGa, dir: &Path) -> Analytics {
    let analytics = Analytics::default();
    analytics.start_with(Files::in_dir(dir), Box::new(Http::new(&Destination::test(&fake.endpoint())).unwrap()), Duration::ZERO);
    analytics
}

/// Well under the 3 s an ordinary request may take: a close sooner than this was the stop's.
const PROMPT: Duration = Duration::from_millis(2_000);

/// Waits for `done`, at most 10 s.
fn until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::park_timeout(Duration::from_millis(10));
    }
}

/// A request under way to a server that never answers.
fn under_way(dir: &Path) -> (FakeGa, Analytics) {
    let fake = FakeGa::start().unwrap();
    fake.hang();
    let analytics = eager(&fake, dir);
    analytics.record(screen());
    until("no request went", || fake.requests().len() == 1);
    (fake, analytics)
}

#[test]
fn turning_statistics_off_closes_a_request_under_way_with_no_retry() {
    let dir = tempfile::tempdir().unwrap();
    let (fake, analytics) = under_way(dir.path());
    // `portos wifedive analytics off` (and Settings): the id goes, then the instance restarts with
    // `analytics = false`, which starts statistics again, off.
    Files::in_dir(dir.path()).forget_client_id();
    let started = Instant::now();
    let config = SkydiveConfig { analytics: false, data_dir: Some(dir.path().to_owned()), ..SkydiveConfig::default() };
    analytics.start(&config);
    // At most the 1 s deadline and the join's margin (0.5 s), and some for a busy machine; that the stop
    // closed the request, not its 3 s timeout, is checked below.
    assert!(started.elapsed() < Duration::from_millis(2_500), "the restart waited {:?}", started.elapsed());
    until("the connection was not closed", || fake.closed() == 1);
    assert!(fake.held_for()[0] < PROMPT, "closed by the stop, not the timeout: {:?}", fake.held_for());
    assert_eq!(fake.requests().len(), 1, "no retry, and nothing at exit");
    assert!(Files::in_dir(dir.path()).sent().is_empty(), "nothing was delivered or given up on");
}

#[test]
fn a_call_asked_for_closes_a_request_under_way_and_it_goes_after_the_call() {
    let dir = tempfile::tempdir().unwrap();
    let (fake, analytics) = under_way(dir.path());
    let call = Launch { trigger: Trigger::Cli, input: Input::Text, allowed: true };
    analytics.launching(call);
    until("the connection was not closed for the call", || fake.closed() == 1);
    assert!(fake.held_for()[0] < PROMPT, "closed by the call, not the timeout: {:?}", fake.held_for());
    assert_eq!(fake.requests().len(), 1, "nothing while the call is asked for");
    analytics.hold(false); // the call ended
    until("the request was not tried again after the call", || fake.requests().len() == 2);
    // It may have reached the server, so it counted as a try: given up again, it is not tried
    // a third time, nor at exit.
    analytics.launching(call);
    until("the retry was not closed for the call", || fake.closed() == 2);
    analytics.hold(false);
    analytics.finish();
    assert_eq!(fake.requests().len(), 2, "two tries in all");
    let logged = Files::in_dir(dir.path()).sent();
    assert_eq!((logged.len(), &logged[0]["delivered"]), (1, &json!(false)), "{logged:?}");
}

#[test]
fn stopping_during_a_request_sends_the_exit_request_by_one_deadline_and_nothing_after() {
    let dir = tempfile::tempdir().unwrap();
    let (fake, analytics) = under_way(dir.path());
    analytics.record(screen());
    let started = Instant::now();
    analytics.finish();
    let took = started.elapsed();
    // The 1 s deadline, and at most the join's margin (0.5 s) when the machine is busy.
    assert!(took < Duration::from_millis(2_500), "the stop waited {took:?}");
    let requests = fake.requests();
    assert_eq!(requests.len(), 2, "the request under way given up, then the one at exit");
    let names: Vec<_> = requests[1].events().iter().map(|e| e["name"].clone()).collect();
    assert_eq!(names, [json!("wd_feature"), json!("wd_feature")], "the one at exit carries both events");
    until("the request at exit was not closed at the deadline", || fake.closed() == 2);
    assert_eq!(fake.requests().len(), 2, "nothing after finish");
    let logged = Files::in_dir(dir.path()).sent();
    assert_eq!(logged.len(), 2, "both events in the one request at exit, each logged once");
    assert!(logged.iter().all(|l| l["delivered"] == false && l["event"]["name"] == "wd_feature"), "{logged:?}");
}

#[test]
fn a_redirect_is_never_followed() {
    let fake = FakeGa::start().unwrap();
    let elsewhere = FakeGa::start().unwrap();
    fake.redirect_to(&elsewhere.endpoint());
    let dir = tempfile::tempdir().unwrap();
    let analytics = eager(&fake, dir.path());
    analytics.record(screen());
    until("the request and its retry did not go", || fake.requests().len() == 2);
    analytics.finish();
    assert_eq!(elsewhere.requests().len(), 0, "a 307 is a failure, not a second request");
}

#[test]
fn the_sender_can_be_dropped_inside_the_plugins_runtime() {
    // The worker starts and stops statistics from async code: dropping a sender whose client and
    // runtime were made must not block there (tokio panics on a runtime dropped in async).
    let fake = FakeGa::start().unwrap();
    let mut http = Http::new(&Destination::test(&fake.endpoint())).unwrap();
    let woken = tokio::sync::Notify::new();
    let never = || false;
    let sent = portos_skydive::analytics::post::Post::post(
        &mut http,
        "0f0f0f0f-0000-4000-8000-000000000000",
        &[json!({"name": "wd_install", "params": {}})],
        Instant::now() + Duration::from_secs(5),
        &Stop::new(&woken, &never),
    );
    assert_eq!(sent, Outcome::Taken, "the client and its runtime are made");
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    rt.block_on(async move { drop(http) });
}
