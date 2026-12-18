//! W21 Analytics over HTTP (G1, plan §9.4): the sender started from the instance's settings posts
//! to the fake Measurement Protocol endpoint in `portos-testkit` (never Google), every request and
//! event passes §9.4's table, the local log holds exactly what was sent, and each way of turning
//! statistics off sends nothing. The last test is the opt-in release check against Google's
//! validation endpoint: ignored, it needs the real ids, and the owner runs it.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::time::Duration;

use portos_skydive::SkydiveConfig;
use portos_skydive::analytics::Analytics;
use portos_skydive::analytics::event::{ErrorCode, Event, Feature, Version};
use portos_skydive::analytics::files::{Files, OPT_OUT_FILE};
use portos_testkit::FakeGa;
use portos_testkit::ga::check_request;
use serde_json::{Value, json};

fn config(fake: &FakeGa, dir: &Path) -> SkydiveConfig {
    SkydiveConfig { analytics_endpoint: Some(fake.endpoint()), data_dir: Some(dir.to_owned()), ..SkydiveConfig::default() }
}

fn screen() -> Event {
    Event::Feature { name: Feature::Screen }
}

#[test]
fn events_reach_the_fake_endpoint_and_the_log_keeps_them_as_sent() {
    let fake = FakeGa::start().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let analytics = Analytics::default();
    analytics.start(&config(&fake, dir.path()));
    assert!(analytics.sending());
    analytics.record(screen());
    // The first goes at once; the rest wait for the next minute, so they go in the request at exit.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while Files::in_dir(dir.path()).sent().is_empty() {
        assert!(std::time::Instant::now() < deadline, "the first event did not go at once");
        std::thread::park_timeout(Duration::from_millis(10));
    }
    analytics.record(Event::Error { code: ErrorCode::or_other("SKYDIVE_CONNECTION_LOST") });
    analytics.record(screen());
    analytics.finish();
    let requests = fake.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    for r in &requests {
        check_request(r).unwrap_or_else(|e| panic!("{e}: {r:?}"));
        assert_eq!((r.path.as_str(), r.query.as_str()), ("/mp/collect", "measurement_id=G-TEST000000&api_secret=test-secret"));
    }
    let names: Vec<Value> = fake.events().iter().map(|e| e["name"].clone()).collect();
    assert_eq!(names.len(), 3, "{names:?}");
    let stored = Files::in_dir(dir.path()).client_id().unwrap();
    assert!(requests.iter().all(|r| r.body["client_id"] == stored.as_str()), "usage events go for the stored id");
    let log = Files::in_dir(dir.path()).sent();
    let logged: Vec<Value> = log.iter().map(|l| l["event"].clone()).collect();
    assert_eq!(logged, fake.events(), "the log holds the events exactly as sent");
    assert!(log.iter().all(|l| l["delivered"] == true && l["client_id"] == stored.as_str()));
}

#[test]
fn an_install_ping_goes_alone_for_a_fresh_id() {
    let fake = FakeGa::start().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let analytics = Analytics::default();
    analytics.start(&config(&fake, dir.path()));
    analytics.record(Event::Install);
    analytics.finish();
    let requests = fake.requests();
    assert_eq!(requests.len(), 1);
    check_request(&requests[0]).unwrap();
    assert_eq!(requests[0].events()[0]["name"], "wd_install");
    assert_ne!(requests[0].body["client_id"], Files::in_dir(dir.path()).client_id().unwrap().as_str());
}

/// A sender to `fake` at no pace (the minute between requests is the unit tests'), started the
/// way the instance starts it.
fn eager(fake: &FakeGa, dir: &Path) -> Analytics {
    use portos_skydive::analytics::post::{Destination, Http};
    let analytics = Analytics::default();
    let http = Http::new(&Destination::test(&fake.endpoint())).unwrap();
    analytics.start_with(Files::in_dir(dir), Box::new(http), Duration::ZERO);
    analytics
}

#[test]
fn a_failed_request_is_tried_once_more_then_dropped_and_logged_as_not_delivered() {
    let fake = FakeGa::start().unwrap();
    let dir = tempfile::tempdir().unwrap();
    fake.fail_next(1);
    let analytics = eager(&fake, dir.path());
    analytics.record(screen());
    fake.wait_for(Duration::from_secs(10), |r| r.len() == 2).expect("two requests");
    analytics.finish();
    let accepted: Vec<bool> = fake.requests().iter().map(|r| r.accepted).collect();
    assert_eq!(accepted, [false, true], "failed once, taken the second time");

    let fake = FakeGa::start().unwrap();
    fake.fail_next(2);
    let dir = tempfile::tempdir().unwrap();
    let analytics = eager(&fake, dir.path());
    analytics.record(screen());
    fake.wait_for(Duration::from_secs(10), |r| r.len() == 2).expect("two requests");
    analytics.finish();
    assert_eq!(fake.requests().len(), 2, "two tries, then dropped");
    let log = Files::in_dir(dir.path()).sent();
    assert_eq!((log.len(), &log[0]["delivered"]), (1, &Value::Bool(false)));
}

#[test]
fn each_opt_out_sends_nothing() {
    let fake = FakeGa::start().unwrap();
    // The instance's `analytics = false`.
    let dir = tempfile::tempdir().unwrap();
    let off = Analytics::default();
    off.start(&SkydiveConfig { analytics: false, ..config(&fake, dir.path()) });
    off.record(screen());
    off.finish();
    assert!(!off.sending() && Files::in_dir(dir.path()).client_id().is_none(), "no client_id is made either");
    // DO_NOT_TRACK or WIFEDIVE_NO_ANALYTICS in the daemon's environment (it writes the file), or
    // the installer's ANALYTICS=0.
    for var in ["DO_NOT_TRACK", "WIFEDIVE_NO_ANALYTICS", "ANALYTICS=0"] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(OPT_OUT_FILE), format!("{{\"offBy\":\"{var}\"}}")).unwrap();
        let a = Analytics::default();
        a.start(&config(&fake, dir.path()));
        a.record(screen());
        a.finish();
        assert!(!a.sending(), "{var}");
    }
    assert_eq!(fake.requests().len(), 0);
}

#[test]
fn turning_statistics_off_drops_what_waits() {
    let fake = FakeGa::start().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let analytics = Analytics::default();
    analytics.start(&config(&fake, dir.path()));
    analytics.record(screen());
    let first = fake.wait_for(Duration::from_secs(10), |r| !r.is_empty()).expect("the first event goes at once");
    // `portos wifedive analytics off` deletes the client_id before it restarts the instance.
    std::fs::remove_file(dir.path().join("analytics-id.json")).unwrap();
    analytics.record(screen());
    analytics.finish();
    assert_eq!(fake.requests().len(), first.len(), "nothing after the id went, not even at exit");
}

#[test]
fn a_server_that_never_answers_holds_the_stop_no_longer_than_the_exit_deadline() {
    let fake = FakeGa::start().unwrap();
    fake.hang();
    let dir = tempfile::tempdir().unwrap();
    let analytics = eager(&fake, dir.path());
    analytics.hold(true);
    analytics.record(screen());
    let started = std::time::Instant::now();
    analytics.finish();
    let took = started.elapsed();
    // The request's 1 s, and at most the join's margin (1 s) when the machine is busy.
    assert!(took < Duration::from_secs(3), "the stop waited {took:?}");
    assert_eq!(fake.requests().len(), 1, "the request at exit went, once, with no second try");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let logged = loop {
        let logged = Files::in_dir(dir.path()).sent();
        if !logged.is_empty() || std::time::Instant::now() > deadline {
            break logged;
        }
        std::thread::park_timeout(Duration::from_millis(10));
    };
    assert_eq!((logged.len(), &logged[0]["delivered"]), (1, &json!(false)), "logged as not delivered");
}

/// A test build (`test-util`, which this test and the worker it runs are built with) has no
/// Google address, even with the ids set at build time; a build from source has none either. To
/// check the first, set both build variables to dummy values before building, then run this test.
#[test]
fn a_test_build_has_no_google_address_even_with_the_ids() {
    let worker = std::fs::read(env!("CARGO_BIN_EXE_portos-skydive-worker")).unwrap();
    let has = |needle: &[u8]| worker.windows(needle.len()).any(|w| w == needle);
    assert!(!has(b"google-analytics"), "Google's address is compiled out");
}

/// The ids the release check may use: only with `PORTOS_SKYDIVE_LIVE=1` and both ids set and not
/// blank, read through `var`.
fn live_ids(var: impl Fn(&str) -> Option<String>) -> Option<(String, String)> {
    let set = |name: &str| var(name).filter(|v| !v.trim().is_empty());
    if set("PORTOS_SKYDIVE_LIVE").as_deref() != Some("1") {
        return None;
    }
    Some((set("WIFEDIVE_GA_MEASUREMENT_ID")?, set("WIFEDIVE_GA_API_SECRET")?))
}

#[test]
fn the_release_check_needs_the_live_flag_and_both_ids() {
    fn from<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned())
    }
    let (id, secret) = (("WIFEDIVE_GA_MEASUREMENT_ID", "G-DUMMY00000"), ("WIFEDIVE_GA_API_SECRET", "dummy-secret"));
    let (live, off, blank) = (("PORTOS_SKYDIVE_LIVE", "1"), ("PORTOS_SKYDIVE_LIVE", "0"), ("WIFEDIVE_GA_MEASUREMENT_ID", " "));
    assert_eq!(live_ids(from(&[id, secret])), None, "no live flag");
    assert_eq!(live_ids(from(&[off, id, secret])), None);
    assert_eq!(live_ids(from(&[live, blank, secret])), None, "a blank id");
    assert_eq!(live_ids(from(&[live, id])), None, "no secret");
    assert_eq!(live_ids(from(&[live, id, secret])), Some(("G-DUMMY00000".to_owned(), "dummy-secret".to_owned())));
}

/// The release check (plan §9.4): a sample of each event to GA4's validation endpoint, which
/// answers what it would not take. Needs `PORTOS_SKYDIVE_LIVE=1` and the real ids in the
/// environment. See the owner command in `docs/development/TESTING.md`. Errors never print the
/// address, which holds the secret.
#[test]
#[ignore = "posts to Google's validation endpoint with the real ids; the owner runs it before a release"]
fn every_event_passes_googles_validation_endpoint() {
    use portos_skydive::analytics::bucket::{CountBucket, DurationBucket};
    use portos_skydive::analytics::event::{Common, EndReason, ErrorCode, Input, SessionEnd, Step, StepOutcome, Trigger};
    let Some((id, secret)) = live_ids(|name| std::env::var(name).ok()) else {
        eprintln!("skipped: set PORTOS_SKYDIVE_LIVE=1, WIFEDIVE_GA_MEASUREMENT_ID and WIFEDIVE_GA_API_SECRET to run this check");
        return;
    };
    let end = SessionEnd {
        reason: EndReason::Error,
        error_code: Some(ErrorCode::or_other("SKYDIVE_CONNECTION_LOST")),
        duration: DurationBucket::OneToThreeMinutes,
        commands: CountBucket::of(12),
        interrupts: CountBucket::of(1),
        talk_to_listening: DurationBucket::OneToThree,
        first_audio: DurationBucket::UnderSecond,
    };
    let events = [
        Event::Install,
        Event::Update { from: Version::parse("0.4.0").unwrap() },
        Event::SetupStep {
            step: Step::new(4).unwrap(),
            outcome: StepOutcome::Failed,
            error_code: Some(ErrorCode::or_other("MICROPHONE_UNAVAILABLE")),
        },
        Event::SetupComplete { duration: DurationBucket::TenToThirty },
        Event::SessionStart { trigger: Trigger::Talk, input: Input::Voice },
        Event::SessionEnd(end),
        Event::Tools([CountBucket::of(3); 11]),
        Event::Error { code: ErrorCode::or_other("SKYDIVE_CONNECTION_LOST") },
        screen(),
    ];
    let common = Common::here();
    let body = portos_skydive::analytics::post::body(
        &portos_skydive::analytics::files::new_client_id(),
        &events.iter().map(|e| e.to_json(&common)).collect::<Vec<_>>(),
    );
    let url = format!("https://www.google-analytics.com/debug/mp/collect?measurement_id={id}&api_secret={secret}");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let answer: Result<Value, String> = runtime.block_on(async {
        let r =
            validation::client(Duration::from_secs(5))?.post(&url).body(body.to_string()).send().await.map_err(validation::secret_free)?;
        let text = r.text().await.map_err(validation::secret_free)?;
        serde_json::from_str(&text).map_err(|_| "invalid JSON response".to_owned())
    });
    let answer = answer.unwrap_or_else(|e| panic!("the validation endpoint could not be asked: {e}"));
    assert!(answer["validationMessages"].as_array().is_some_and(Vec::is_empty), "GA4 rejected events or returned an invalid response");
}

#[path = "analytics/validation.rs"]
mod validation;
