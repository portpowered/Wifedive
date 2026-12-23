//! W21's vocabulary, pace and session events (G0/G1, plan §9.4). Every event is checked against
//! §9.4's table as `portos-testkit` writes it out, independently of this code.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_session::session::SessionStatus;
use portos_testkit::ga::check_event;
use serde_json::{Value, json};

use super::bucket::{CountBucket, DurationBucket};
use super::event::{Common, ERROR_CODES, EndReason, ErrorCode, Event, Feature, Input, SessionEnd, Step, StepOutcome, Trigger, Version};
use super::files::Files;
use super::pace::{BATCH, Client, Pace, QUEUE};
use super::post::{Outcome, Post, Stop};
use super::*;
use crate::worker::CallStatus;

fn common() -> Common {
    Common { app_version: Version::parse("0.4.2").unwrap(), os_build: Some(26100), arch: "x86_64", channel: "release" }
}

/// One of every event, with every declared value of each parameter at least once.
fn every_event() -> Vec<Event> {
    let mut all = vec![Event::Install, Event::Update { from: Version::parse("0.3.9-rc.1").unwrap() }];
    for outcome in StepOutcome::ALL {
        for n in 1..=7 {
            let error_code = (*outcome == StepOutcome::Failed).then(|| ErrorCode::or_other("MICROPHONE_UNAVAILABLE"));
            all.push(Event::SetupStep { step: Step::new(n).unwrap(), outcome: *outcome, error_code });
        }
    }
    all.extend(DurationBucket::LABELS.iter().map(|l| Event::SetupComplete { duration: DurationBucket::parse(l).unwrap() }));
    for trigger in Trigger::ALL {
        for input in Input::ALL {
            all.push(Event::SessionStart { trigger: *trigger, input: *input });
        }
    }
    for reason in EndReason::ALL {
        all.push(Event::SessionEnd(SessionEnd {
            reason: *reason,
            error_code: (*reason == EndReason::Error).then(|| ErrorCode::or_other("SKYDIVE_CONNECTION_LOST")),
            duration: DurationBucket::OverHalfHour,
            commands: CountBucket::of(7),
            interrupts: CountBucket::Zero,
            talk_to_listening: DurationBucket::OneToThree,
            first_audio: DurationBucket::None,
        }));
    }
    all.push(Event::Tools(std::array::from_fn(|i| CountBucket::of(u64::try_from(i * 11).unwrap()))));
    all.extend(ERROR_CODES.iter().map(|c| Event::Error { code: ErrorCode::or_other(c) }));
    all.extend(Feature::ALL.iter().map(|f| Event::Feature { name: *f }));
    all
}

#[test]
fn every_event_matches_the_table_and_holds_only_declared_values() {
    let names: std::collections::BTreeSet<&str> = every_event().iter().map(Event::name).collect();
    assert_eq!(names.len(), 9, "all nine events: {names:?}");
    for event in every_event() {
        let v = event.to_json(&common());
        check_event(&v).unwrap_or_else(|e| panic!("{e}"));
        for (k, value) in v["params"].as_object().unwrap() {
            if let Some(code) = (k == "error_code").then(|| value.as_str().unwrap()) {
                assert!(ERROR_CODES.contains(&code), "{code} is a declared code");
            }
        }
    }
    let v = Event::Update { from: Version::parse("0.3.9-rc.1").unwrap() }.to_json(&common());
    assert_eq!(
        v,
        json!({"name": "wd_update", "params": {"app_version": "0.4.2", "os_build": "26100", "arch": "x86_64", "channel": "release", "from_version": "0.3.9"}})
    );
}

#[test]
fn durations_and_counts_go_in_buckets() {
    let d = |ms| DurationBucket::of(Some(Duration::from_millis(ms))).label();
    let cases = [(0, "<1s"), (999, "<1s"), (1_000, "1-3s"), (2_999, "1-3s"), (3_000, "3-10s"), (29_999, "10-30s"), (59_999, "30-60s")];
    for (ms, label) in cases {
        assert_eq!(d(ms), label, "{ms} ms");
    }
    assert_eq!((d(60_000), d(600_000), d(1_799_999), d(1_800_000)), ("1-3m", "10-30m", "10-30m", "30m+"));
    assert_eq!(DurationBucket::of(None).label(), "none");
    let c = |n| CountBucket::of(n).label();
    assert_eq!(
        [c(0), c(1), c(2), c(5), c(6), c(10), c(11), c(25), c(26), c(50), c(51), c(100), c(101)],
        ["0", "1", "2-5", "2-5", "6-10", "6-10", "11-25", "11-25", "26-50", "26-50", "51-100", "51-100", "101+"]
    );
    assert!(DurationBucket::LABELS.iter().all(|l| DurationBucket::parse(l).is_some_and(|b| b.label() == *l)));
    assert!(CountBucket::LABELS.iter().all(|l| portos_testkit::ga::COUNT_BUCKETS.contains(l)));
}

#[test]
fn nothing_personal_can_be_recorded() {
    // Free text where a declared value goes is refused; an unknown error code is sent as OTHER.
    let refused = [
        json!({"event": "wd_feature", "name": "C:\\Users\\me\\taxes.xlsx"}),
        json!({"event": "wd_setup_step", "step": 4, "outcome": "done", "note": "my password"}),
        json!({"event": "wd_setup_step", "step": 9, "outcome": "done"}),
        json!({"event": "wd_update", "from_version": "Inbox - Outlook"}),
        json!({"event": "wd_session_end", "reason": "user"}),
        json!({"event": "wd_error", "error_code": 42}),
        json!({"event": "page_view", "title": "Bank of Example"}),
    ];
    for body in refused {
        let e = parse_record(&body).unwrap_err();
        assert_eq!(e.data.unwrap()["reason"], "ANALYTICS_EVENT_INVALID", "{body}");
    }
    let secret = parse_record(&json!({"event": "wd_error", "error_code": "sk-live-token Alice's Window"})).unwrap();
    let sent = secret.to_json(&common()).to_string();
    assert!(sent.contains("\"OTHER\"") && !sent.contains("Alice") && !sent.contains("sk-live"), "{sent}");
    // The never-sent list: no event's JSON has room for any of it.
    // Exempt only the exact public menu label, still checking all field names and other values.
    let all: String = every_event()
        .iter()
        .map(|e| {
            let mut v = e.to_json(&common());
            if matches!(e, Event::Feature { name: Feature::TasksAndNotes }) {
                assert_eq!(v["params"]["name"], "tasks_and_notes");
                v["params"]["name"] = Value::Null;
            }
            v.to_string()
        })
        .collect();
    for word in ["title", "window", "query", "file", "path", "account", "email", "session_id", "token", "note", "task", "audio\"", "image"]
    {
        assert!(!all.contains(word), "{word} in the events");
    }
}

#[test]
fn start_call_and_say_name_their_trigger() {
    assert_eq!(launch(&json!({}), Input::Voice).unwrap(), Launch { trigger: Trigger::Cli, input: Input::Voice, allowed: true });
    let talk = launch(&json!({"trigger": "talk", "analytics": false}), Input::Text).unwrap();
    assert_eq!(talk, Launch { trigger: Trigger::Talk, input: Input::Text, allowed: false });
    for bad in [json!({"trigger": "my app"}), json!({"trigger": 1}), json!({"analytics": "no"})] {
        assert_eq!(launch(&bad, Input::Voice).unwrap_err().data.unwrap()["reason"], "ANALYTICS_EVENT_INVALID");
    }
}

#[test]
fn the_queue_holds_64_and_a_request_25_once_a_minute() {
    let t0 = Instant::now();
    let mut pace = Pace::new(Duration::from_secs(60));
    for _ in 0..QUEUE {
        assert!(pace.push(Client::Stored, Event::Install));
    }
    assert!(!pace.push(Client::Stored, Event::Install), "the 65th is dropped");
    assert_eq!(pace.dropped(), 1);
    let first = pace.due(t0).unwrap();
    assert_eq!(first.events.len(), BATCH);
    pace.sent(t0, first, true);
    assert!(pace.due(t0 + Duration::from_secs(59)).is_none(), "one request a minute");
    assert_eq!(pace.wait(t0 + Duration::from_secs(59)), Some(Duration::from_secs(1)));
    assert_eq!(pace.due(t0 + Duration::from_secs(60)).unwrap().events.len(), BATCH);
}

#[test]
fn a_session_holds_the_queue_and_a_failure_is_tried_once_more() {
    let t0 = Instant::now();
    let mut pace = Pace::new(Duration::ZERO);
    pace.push(Client::Stored, Event::Install);
    pace.hold(true);
    assert!(pace.due(t0).is_none() && pace.wait(t0).is_none(), "nothing while a session runs");
    pace.hold(false);
    let batch = pace.due(t0).unwrap();
    pace.sent(t0, batch, false);
    let again = pace.due(t0).unwrap();
    assert_eq!(again.attempts, 1, "tried once more");
    pace.sent(t0, again, false);
    assert!(pace.due(t0).is_none(), "then dropped");
    // A ping goes alone, for its own client.
    pace.push(Client::Fresh("a".into()), Event::Install);
    pace.push(Client::Stored, Event::Feature { name: Feature::Screen });
    pace.push(Client::Stored, Event::Feature { name: Feature::Screen });
    assert_eq!(pace.due(t0).unwrap().events.len(), 1);
    pace.hold(true);
    assert_eq!(pace.last_batch().unwrap().events.len(), 2, "the request at exit goes whatever the hold");
}

/// A [`Post`] that keeps what it was given.
/// Each request: its `client_id` and events.
type Requests = Vec<(String, Vec<Value>)>;

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Requests>>);

impl Post for Capture {
    fn post(&mut self, client_id: &str, events: &[Value], _deadline: Instant, _stop: &Stop<'_>) -> Outcome {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push((client_id.to_owned(), events.to_vec()));
        Outcome::Taken
    }
}

impl Capture {
    /// The names sent, once there are `n` (at most 10 s): after `finish`, a thread the machine
    /// was too busy to run in time is left to end on its own, and this fake ignores deadlines.
    fn settled(&self, n: usize) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.names().len() < n && Instant::now() < deadline {
            std::thread::park_timeout(Duration::from_millis(5));
        }
        self.names()
    }

    fn names(&self) -> Vec<String> {
        let sent = self.0.lock().unwrap();
        sent.iter().flat_map(|(_, events)| events.iter().map(|e| e["name"].as_str().unwrap().to_owned())).collect()
    }
}

fn status(call_state: &'static str, session: Option<SessionStatus>) -> CallStatus {
    CallStatus { call_state, session }
}

#[allow(clippy::default_trait_access)] // the status's own types are private to their modules
fn session(opened: bool, reason: Option<CloseReason>) -> SessionStatus {
    let mut transport = portos_skydive_session::edge::transport::TransportCounts { interrupts: 2, ..Default::default() };
    transport.server.tools[0] = 3;
    transport.server.tools[10] = 1;
    SessionStatus {
        phase: Default::default(),
        reason,
        detail: None,
        notice: None,
        paused: false,
        busy: false,
        thinking: false,
        elevated_refusals: 0,
        ink_drawn: 0,
        end_reason: None,
        ended: reason.is_some(),
        opened,
        changes: 0,
        timings: portos_skydive_transport::connect::ConnectTimings {
            session_created: Some(Duration::from_millis(1_500)),
            ..Default::default()
        },
        timeout: None,
        latency: Default::default(),
        perf: Default::default(),
        stats: Default::default(),
        transport,
        audio: None,
        recording: None,
        trace_dropped: None,
        media: Default::default(),
        hooks: Default::default(),
    }
}

#[test]
fn a_session_sends_start_then_end_tools_and_setup_complete_once() {
    let dir = tempfile::tempdir().unwrap();
    let analytics = Arc::new(Analytics::default());
    let capture = Capture::default();
    analytics.start_with(Files::in_dir(dir.path()), Box::new(capture.clone()), Duration::ZERO);
    let mut tracker = Tracker::new(Arc::clone(&analytics), Some(Files::in_dir(dir.path())));
    let t0 = Instant::now();
    for call in 0..2 {
        analytics.launching(Launch { trigger: Trigger::Talk, input: Input::Voice, allowed: true });
        tracker.observe(&status("connecting", None), t0);
        tracker.observe(&status("open", Some(session(true, None))), t0);
        tracker.observe(&status("idle", Some(session(true, Some(CloseReason::ConnectionLost)))), t0 + Duration::from_secs(5));
        assert!(call == 1 || Files::in_dir(dir.path()).practiced());
    }
    analytics.finish();
    let names = capture.settled(9);
    let one = ["wd_session_start", "wd_session_end", "wd_tools", "wd_error"];
    let mut expected: Vec<&str> = one.to_vec();
    expected.push("wd_setup_complete");
    expected.extend(one);
    assert_eq!(names, expected, "setup complete after the first session only");
    let sent = capture.0.lock().unwrap();
    let events: Vec<&Value> = sent.iter().flat_map(|(_, e)| e).collect();
    for e in &events {
        check_event(e).unwrap();
    }
    let end = &events[1]["params"];
    assert_eq!(
        (&end["reason"], &end["error_code"], &end["duration_bucket"]),
        (&json!("error"), &json!("SKYDIVE_CONNECTION_LOST"), &json!("3-10s"))
    );
    assert_eq!(
        (&end["commands_bucket"], &end["interrupts_bucket"], &end["talk_to_listening_bucket"]),
        (&json!("2-5"), &json!("2-5"), &json!("1-3s"))
    );
    assert_eq!((&events[2]["params"]["pointer"], &events[2]["params"]["memory"]), (&json!("2-5"), &json!("1")));
    assert_eq!(events[0]["params"]["trigger"], "talk");
    let id = Files::in_dir(dir.path()).client_id().unwrap();
    assert!(sent.iter().all(|(c, _)| *c == id), "usage events go for the stored client_id");
}

#[test]
fn a_call_whose_caller_opted_out_sends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let analytics = Arc::new(Analytics::default());
    let capture = Capture::default();
    analytics.start_with(Files::in_dir(dir.path()), Box::new(capture.clone()), Duration::ZERO);
    let mut tracker = Tracker::new(Arc::clone(&analytics), Some(Files::in_dir(dir.path())));
    analytics.launching(Launch { trigger: Trigger::Cli, input: Input::Text, allowed: false });
    let t0 = Instant::now();
    tracker.observe(&status("open", Some(session(true, None))), t0);
    tracker.observe(&status("open", Some(session(true, None))), t0);
    tracker.observe(&status("idle", Some(session(true, Some(CloseReason::UserStop)))), t0);
    analytics.finish();
    assert_eq!(capture.names(), Vec::<String>::new());
}

#[test]
fn pings_go_for_a_fresh_client_id_each_never_stored() {
    let dir = tempfile::tempdir().unwrap();
    let analytics = Analytics::default();
    let capture = Capture::default();
    analytics.start_with(Files::in_dir(dir.path()), Box::new(capture.clone()), Duration::ZERO);
    analytics.record(Event::Install);
    // Once stopping, only the request at exit goes: the second ping is that one.
    let deadline = Instant::now() + Duration::from_secs(10);
    while capture.names().is_empty() {
        assert!(Instant::now() < deadline, "the install ping did not go");
        std::thread::park_timeout(Duration::from_millis(5));
    }
    analytics.record(Event::Update { from: Version::parse("0.4.1").unwrap() });
    analytics.finish();
    capture.settled(2);
    let stored = Files::in_dir(dir.path()).client_id().unwrap();
    let sent = capture.0.lock().unwrap();
    let ids: Vec<&String> = sent.iter().map(|(c, _)| c).collect();
    assert_eq!(ids.len(), 2, "each ping alone");
    assert!(ids[0] != ids[1] && ids.iter().all(|c| **c != stored), "{ids:?}");
    let disk: String = std::fs::read_dir(dir.path()).unwrap().map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap()).collect();
    assert!(ids.iter().all(|c| !disk.contains(c.as_str())), "a ping's id is kept nowhere");
    assert!(Files::in_dir(dir.path()).sent().iter().all(|l| l["client_id"].is_null()), "the log keeps the pings without it");
}

#[cfg(feature = "test-util")]
#[test]
fn a_test_build_never_sends_to_google_even_with_the_ids_set() {
    // `cfg(wifedive_ga)` may be on here (the ids set at build time): a test build still has no
    // Google destination, only a loopback endpoint when one is set.
    let mut config = crate::config::SkydiveConfig::from_value(&json!({})).unwrap();
    assert!(config.analytics, "on by default");
    assert_eq!(destination(&config), None);
    config.analytics_endpoint = Some("http://127.0.0.1:9".into());
    assert!(destination(&config).is_some_and(|d| d.is_test()));
}

#[test]
fn a_call_holds_the_queue_from_its_asking_until_it_ends_or_is_refused() {
    let analytics = Arc::new(Analytics::default());
    let launch = Launch { trigger: Trigger::Cli, input: Input::Voice, allowed: true };
    analytics.launching(launch);
    assert!(analytics.held(), "held from the asking, before the watcher sees the call");
    let refused: Result<(), _> = Err(portos_jsonrpc::RpcError::new(portos_jsonrpc::error_codes::DENIED, "no"));
    let _ = analytics.refused(&launch, refused);
    assert!(!analytics.held(), "a refused call starts nothing");
    let mut tracker = Tracker::new(Arc::clone(&analytics), None);
    let t0 = Instant::now();
    analytics.launching(launch);
    tracker.observe(&status("idle", None), t0);
    assert!(analytics.held(), "not seen yet: still held");
    tracker.observe(&status("connecting", None), t0);
    tracker.observe(&status("open", Some(session(true, None))), t0);
    assert!(analytics.held());
    tracker.observe(&status("idle", Some(session(true, Some(CloseReason::UserStop)))), t0);
    assert!(!analytics.held(), "let go when it ends");
    analytics.launching(launch);
    tracker.observe(&status("idle", None), Instant::now() + LAUNCH_HOLD);
    assert!(!analytics.held(), "a call never seen holds the queue no longer than LAUNCH_HOLD");
}

#[test]
fn the_queue_holds_64_events_in_all() {
    let dir = tempfile::tempdir().unwrap();
    let files = Files::in_dir(dir.path());
    let id = files.ensure_client_id().unwrap();
    let mut running = super::sender::Running::spawn(Box::new(Capture::default()), files, id, Duration::ZERO).unwrap();
    running.hold(true);
    for _ in 0..100 {
        running.record(Client::Stored, Event::Feature { name: Feature::Screen });
    }
    assert_eq!(running.queued(), QUEUE, "the channel and the queue together");
    running.finish();
}

#[tokio::test]
async fn only_the_menu_open_records_tasks_and_notes_when_enabled() {
    let home = portos_testkit::TestHome::new();
    let capture = Capture::default();
    let plugin = crate::SkydivePlugin::new();
    let analytics = plugin.analytics();
    let menu = json!({"menu":true});
    analytics.start_with(Files::in_dir(home.path()), Box::new(capture.clone()), Duration::ZERO);
    crate::answer(&plugin, "get-tasks", &menu).await.unwrap();
    crate::answer(&plugin, "get-tasks", &json!({})).await.unwrap();
    assert!(crate::answer(&plugin, "get-tasks", &json!({"menu":true,"cursor":"expired"})).await.is_err());
    analytics.finish();
    crate::answer(&plugin, "get-tasks", &menu).await.unwrap();
    assert!(!analytics.sending());
    assert_eq!(capture.settled(1), ["wd_feature"]);
    let sent = capture.0.lock().unwrap();
    let event = &sent[0].1[0];
    assert_eq!(event["params"]["name"], "tasks_and_notes");
    check_event(event).unwrap();
}

#[test]
fn turning_off_drops_what_waits_pings_included() {
    let dir = tempfile::tempdir().unwrap();
    let analytics = Analytics::default();
    let capture = Capture::default();
    analytics.start_with(Files::in_dir(dir.path()), Box::new(capture.clone()), Duration::ZERO);
    analytics.hold(true);
    analytics.record(Event::Install);
    analytics.record(Event::Feature { name: Feature::TasksAndNotes });
    Files::in_dir(dir.path()).forget_client_id();
    analytics.hold(false);
    analytics.finish();
    assert_eq!(capture.names(), Vec::<String>::new(), "the id gone: nothing goes, not even the ping");
}

#[test]
fn a_watcher_that_missed_the_end_before_deletion_cannot_report_it_under_the_new_id() {
    let dir = tempfile::tempdir().unwrap();
    let files = Files::in_dir(dir.path());
    let analytics = Arc::new(Analytics::default());
    let capture = Capture::default();
    analytics.start_with(files.clone(), Box::new(capture.clone()), Duration::ZERO);
    let mut tracker = Tracker::new(Arc::clone(&analytics), Some(files.clone()));
    for _ in 0..2 {
        tracker.observe(&status("open", Some(session(true, None))), Instant::now());
    }
    analytics.discard();
    files.reset(true, &mut Vec::new()).unwrap();
    analytics.start_with(files.clone(), Box::new(capture.clone()), Duration::ZERO);
    let idle = crate::worker::Session::new(Box::new(|| panic!("no call")), Box::new(crate::worker::ThisDesktop));
    tracker.sample(&idle, true);
    analytics.finish();
    assert!(capture.names().is_empty() && files.sent().is_empty() && !files.practiced());
}

#[test]
fn the_instance_stopping_during_a_call_ends_it_in_the_statistics() {
    let dir = tempfile::tempdir().unwrap();
    let analytics = Arc::new(Analytics::default());
    let capture = Capture::default();
    analytics.start_with(Files::in_dir(dir.path()), Box::new(capture.clone()), Duration::from_secs(3600));
    let mut tracker = Tracker::new(Arc::clone(&analytics), None);
    let t0 = Instant::now();
    tracker.observe(&status("open", Some(session(true, None))), t0);
    tracker.observe(&status("open", Some(session(true, None))), t0);
    tracker.close(&status("open", Some(session(true, None))), t0 + Duration::from_secs(2));
    assert!(!analytics.held());
    analytics.finish();
    assert_eq!(capture.settled(3), ["wd_session_start", "wd_session_end", "wd_tools"], "with the request at exit");
    let sent = capture.0.lock().unwrap();
    let end = sent.iter().flat_map(|(_, e)| e).find(|e| e["name"] == "wd_session_end").unwrap();
    assert_eq!(end["params"]["reason"], "user", "someone stopped the instance");
}
