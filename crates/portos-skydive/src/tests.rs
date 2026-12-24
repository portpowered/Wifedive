use portos_domain::protocol::DispatchParams;
use portos_domain::{Message, MessageHeader};
use serde_json::json;

use super::*;

fn dispatch_params(route: &str, namespace: &str, name: &str) -> DispatchParams {
    DispatchParams {
        instance_id: "i".into(),
        local_route_id: route.into(),
        dispatch_id: "d".into(),
        timeout_ms: 1000,
        message: Message {
            header: MessageHeader { namespace: namespace.into(), name: name.into(), version: "1.0".into() },
            body: json!({}),
        },
    }
}

fn run<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(f)
}

#[test]
fn the_route_is_idle_with_the_call_attributes() {
    let routes = run(SkydivePlugin::new().routes()).unwrap();
    let r = &routes.routes[0];
    assert_eq!(r.native_id, ROUTE_ID);
    assert_eq!(r.interfaces[0].name, namespace());
    assert_eq!(r.attributes["callState"], "idle");
    assert_eq!(r.attributes["reason"], Value::Null);
    assert_eq!(r.attributes["paused"], false);
    assert_eq!(r.attributes["busy"], false);
    assert_eq!(r.attributes["thinking"], false);
    assert_eq!(r.attributes["microphone"], "absent");
    assert_eq!(r.attributes["refused"], json!({"count": 0, "reason": "ELEVATED_TARGET"}));
}

struct Interactive;

impl Desktop for Interactive {
    fn interactive(&self) -> bool {
        true
    }
}

/// A plugin whose calls fail to start with `UNAVAILABLE`/`NO_CREDENTIALS`, as one with no sign-in.
fn no_sign_in() -> SkydivePlugin {
    let make: MakeDeps =
        Box::new(|| Err(RpcError::new(error_codes::UNAVAILABLE, "no sign-in").with_data("reason", json!("NO_CREDENTIALS"))));
    SkydivePlugin::with(make, Box::new(Interactive), ConfigCell::default())
}

fn with_body(mut p: DispatchParams, body: Value) -> DispatchParams {
    p.message.body = body;
    p
}

fn reason(e: &RpcError) -> Value {
    e.data.as_ref().map_or(Value::Null, |d| d["reason"].clone())
}

#[test]
fn every_message_answers_with_the_status() {
    let p = no_sign_in();
    let ok = run(p.dispatch(dispatch_params(ROUTE_ID, &namespace(), "get-status"))).unwrap();
    let status = ok.response.unwrap();
    assert_eq!((status.header.name.as_str(), &status.body["callState"]), ("status", &json!("idle")));
    let ended = run(p.dispatch(dispatch_params(ROUTE_ID, &namespace(), "end-call"))).unwrap();
    let body = ended.response.unwrap().body;
    assert_eq!((&body["callState"], &body["stopped"]), (&json!("idle"), &json!(false)), "{body}");
}

#[test]
fn a_call_that_cannot_start_says_why() {
    let p = no_sign_in();
    let e = run(p.dispatch(dispatch_params(ROUTE_ID, &namespace(), "start-call"))).unwrap_err();
    assert_eq!((e.code, reason(&e)), (error_codes::UNAVAILABLE, json!("NO_CREDENTIALS")));
    let say = with_body(dispatch_params(ROUTE_ID, &namespace(), "say"), json!({"text": "hi"}));
    assert_eq!(reason(&run(p.dispatch(say)).unwrap_err()), json!("NO_CREDENTIALS"), "say starts a call first");
    assert_eq!(
        run(p.query_attributes(AttributesQueryParams { instance_id: "i".into(), native_id: ROUTE_ID.into(), names: vec![] })).unwrap()["callState"],
        "idle"
    );
}

#[test]
fn say_needs_text() {
    let p = no_sign_in();
    for (body, want) in [(json!({}), "TEXT_REQUIRED"), (json!({"text": 3}), "TEXT_REQUIRED"), (json!({"text": ""}), "TEXT_EMPTY")] {
        let e = run(p.dispatch(with_body(dispatch_params(ROUTE_ID, &namespace(), "say"), body.clone()))).unwrap_err();
        assert_eq!((e.code, reason(&e)), (error_codes::INVALID_PARAMS, json!(want)), "{body}");
        assert_eq!(e.data.unwrap()["type"], "INVALID_PARAMS");
    }
}

#[test]
fn start_call_keeps_the_droids_own_windows_and_refuses_a_bad_list() {
    let config = ConfigCell::new(std::sync::Mutex::new(Some(SkydiveConfig::default())));
    let p =
        SkydivePlugin::with(Box::new(|| Err(RpcError::new(error_codes::UNAVAILABLE, "no"))), Box::new(Interactive), Arc::clone(&config));
    let start = |body: Value| run(p.dispatch(with_body(dispatch_params(ROUTE_ID, &namespace(), "start-call"), body))).unwrap_err();
    // The call itself cannot start here, but the lists are kept first: the droid's window as the
    // signed integer an `HWND` is, its process id.
    let _ = start(json!({"own_windows": [66_310, -2], "own_processes": [4242]}));
    let kept = |c: &ConfigCell| c.lock().unwrap().as_ref().map(|c| (c.own_windows.clone(), c.own_processes.clone())).unwrap();
    assert_eq!(kept(&config), (vec![66_310, u64::MAX - 1], vec![4242]));
    let _ = start(json!({}));
    assert_eq!(kept(&config), (vec![66_310, u64::MAX - 1], vec![4242]), "absent lists leave the last ones");
    for body in [
        json!({"own_windows": "x"}),
        json!({"own_windows": [1.5]}),
        json!({"own_processes": [-1]}),
        json!({"own_processes": [5_000_000_000_u64]}),
    ] {
        let e = start(body.clone());
        assert_eq!((e.code, reason(&e)), (error_codes::INVALID_PARAMS, json!("OWN_WINDOWS_INVALID")), "{body}");
    }
    assert_eq!(kept(&config).1, vec![4242], "a refused list changes nothing");
}

#[test]
fn a_call_started_by_say_keeps_keys_out_of_the_droids_and_the_workers_windows() {
    use portos_computer_use::grant::{DisplayInfo, Elevation, GrantRefusal, ScreenRect, WindowId, WindowInfo};
    let granted = SkydiveConfig { display: portos_computer_use::DisplaySelection::Primary, ..SkydiveConfig::default() };
    let config = ConfigCell::new(std::sync::Mutex::new(Some(granted)));
    let p =
        SkydivePlugin::with(Box::new(|| Err(RpcError::new(error_codes::UNAVAILABLE, "no"))), Box::new(Interactive), Arc::clone(&config));
    // `say` starts the call (which cannot start here), with the droid's lists as `start-call` sends them.
    let body = json!({"text": "open notepad", "own_windows": [66_310], "own_processes": [4242]});
    let _ = run(p.dispatch(with_body(dispatch_params(ROUTE_ID, &namespace(), "say"), body))).unwrap_err();
    let e =
        run(p.dispatch(with_body(dispatch_params(ROUTE_ID, &namespace(), "say"), json!({"text": "x", "own_windows": "x"})))).unwrap_err();
    assert_eq!(reason(&e), json!("OWN_WINDOWS_INVALID"));
    // The grant that call would act under.
    let screen = DisplayInfo { id: r"\\.\DISPLAY1".into(), primary: true, bounds: ScreenRect { x: 0, y: 0, width: 1920, height: 1080 } };
    let c = config.lock().unwrap().clone().unwrap();
    let grant = deps::call_grant(&c, std::slice::from_ref(&screen)).unwrap();
    let window = |id: u64, pid: u32| WindowInfo {
        window_id: WindowId(id),
        process_id: pid,
        app_id: "app.exe".into(),
        elevation: Elevation::No,
        monitor: Some(screen.id.clone()),
    };
    assert_eq!(grant.check_keys(window(66_310, 1)), Err(GrantRefusal::OwnWindow), "the droid's window");
    assert_eq!(grant.check_keys(window(7, 4242)), Err(GrantRefusal::OwnWindow), "the droid's process");
    assert_eq!(grant.check_keys(window(7, std::process::id())), Err(GrantRefusal::OwnWindow), "the worker's own process");
    assert_eq!(grant.check_keys(window(7, 1)), Ok(()), "anything else on the screen");
}

#[test]
fn an_instance_start_releases_what_a_killed_worker_left_held_before_any_call() {
    use portos_skydive_input::command::Button;
    use portos_skydive_input::coords::ScreenPx;
    use portos_skydive_input::fake::{FakeSink, SinkEvent};

    use crate::ledger_file::{Held, release_stale};
    let dir = tempfile::tempdir().unwrap();
    let config = ConfigCell::default();
    let mut p = SkydivePlugin::with(Box::new(|| Err(RpcError::new(error_codes::UNAVAILABLE, "no"))), Box::new(Interactive), config);
    // The real release, onto a fake desktop.
    let (sink, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let sink = std::sync::Mutex::new(sink);
    p.left_held = Some(Box::new(move |c| deps::held_file(c).map_or(0, |f| release_stale(&f, &mut *sink.lock().unwrap()))));
    let file = crate::ledger_file::HeldFile::in_dir(dir.path());
    file.write(&Held { buttons: vec![Button::Left], ..Held::default() }).unwrap();
    p.configure(&start_params(dir.path())).unwrap();
    assert_eq!(log.input_events(), [SinkEvent::Button(Button::Left, false)]);
    assert!(file.read().is_none(), "released and removed");
}

fn start_params(dir: &std::path::Path) -> portos_domain::protocol::InstanceStartParams {
    portos_domain::protocol::InstanceStartParams {
        instance_id: "i".into(),
        config_revision: "1".into(),
        data_directory: dir.to_string_lossy().into_owned(),
        config: json!({}),
    }
}

fn no_calls(config: ConfigCell) -> SkydivePlugin {
    SkydivePlugin::with(Box::new(|| Err(RpcError::new(error_codes::UNAVAILABLE, "no"))), Box::new(Interactive), config)
}

fn get_status(p: &SkydivePlugin) -> Value {
    run(p.dispatch(dispatch_params(ROUTE_ID, &namespace(), "get-status"))).unwrap().response.unwrap().body
}

#[test]
fn get_status_reports_the_settings_in_effect() {
    let dir = tempfile::tempdir().unwrap();
    let p = no_calls(ConfigCell::default());
    let defaults = json!({
        "hotkey": "off",
        "record": false, "performance_stats": false, "task_retention_days": 7, "done_tasks_max": 50,
        "pointer_quiet_period_ms": 0, "keyboard_quiet_period_ms": 0, "click_quiet_period_ms": 0, "pointer_deadzone_px": 8,
        "secure_desktop_wait_ms": 30_000, "context_bitrate_kbps": 2_000, "inspect_bitrate_kbps": 20_000, "input_step_ms": 8, "slow_action_threshold_ms": 250,
        "video_base_fps": 30, "video_max_fps": 30, "video_predict_refreshes": 1,
        "encoder_quality_vs_speed": 0, "video_gpu_priority": 7, "video_capture": "duplication",
        "video_hold_steady_ms": 100, "video_hold_early_changes": true, "video_after_action_ms": 0,
    });
    assert_eq!(get_status(&p)["settings"], defaults, "before any configure: the defaults");
    p.configure(&start_params(dir.path())).unwrap();
    assert_eq!(get_status(&p)["settings"], defaults, "an empty config: the defaults");
    let set = json!({
        "hotkey": "ctrl+alt+k",
        "record": true, "performance_stats": true, "task_retention_days": 365, "done_tasks_max": 0,
        "pointer_quiet_period_ms": 50, "keyboard_quiet_period_ms": 0, "click_quiet_period_ms": 10_000, "pointer_deadzone_px": 0,
        "secure_desktop_wait_ms": 5_000, "context_bitrate_kbps": 1_500, "inspect_bitrate_kbps": 8_000, "input_step_ms": 16, "slow_action_threshold_ms": 250,
        "video_base_fps": 20, "video_max_fps": 60, "video_predict_refreshes": 0,
        "encoder_quality_vs_speed": 50, "video_gpu_priority": 0, "video_capture": "graphics_capture",
        "video_hold_steady_ms": 0, "video_hold_early_changes": false, "video_after_action_ms": 250,
    });
    p.configure(&portos_domain::protocol::InstanceStartParams { config: set.clone(), ..start_params(dir.path()) }).unwrap();
    assert_eq!(get_status(&p)["settings"], set, "a config change round-trips");
    for name in ["yes", " TaB "] {
        let wrong = json!({"hotkey": name});
        let e = p.configure(&portos_domain::protocol::InstanceStartParams { config: wrong, ..start_params(dir.path()) }).unwrap_err();
        assert_eq!((e.code, e.kind(), reason(&e)), (error_codes::INVALID_CONFIG, Some("INVALID_CONFIG"), json!("HOTKEY_INVALID")));
    }
    let bad = json!({"input_step_ms": 0});
    let e = p.configure(&portos_domain::protocol::InstanceStartParams { config: bad, ..start_params(dir.path()) }).unwrap_err();
    assert_eq!((e.code, reason(&e)), (error_codes::INVALID_CONFIG, json!("SETTING_RANGE")));
    assert_eq!(get_status(&p)["settings"], set, "a refused config changes nothing");
}

#[test]
fn the_droids_lists_outlive_a_worker_restart() {
    let dir = tempfile::tempdir().unwrap();
    let first = ConfigCell::default();
    let p = no_calls(Arc::clone(&first));
    p.configure(&start_params(dir.path())).unwrap();
    let body = json!({"text": "hi", "own_windows": [66_310], "own_processes": [4242]});
    let _ = run(p.dispatch(with_body(dispatch_params(ROUTE_ID, &namespace(), "say"), body)));
    drop(p);
    // A new worker process: a fresh plugin, the same data directory.
    let second = ConfigCell::default();
    let p = no_calls(Arc::clone(&second));
    p.configure(&start_params(dir.path())).unwrap();
    let kept = second.lock().unwrap().as_ref().map(|c| (c.own_windows.clone(), c.own_processes.clone())).unwrap();
    assert_eq!(kept, (vec![66_310], vec![4242]));
    // A CLI `say` (no lists) changes nothing; the file is only the numbers.
    let _ = run(p.dispatch(with_body(dispatch_params(ROUTE_ID, &namespace(), "say"), json!({"text": "x"}))));
    assert_eq!(own_file::OwnFile::in_dir(dir.path()).read(), Some((vec![66_310], vec![4242])));
}

#[test]
fn a_corrupt_saved_list_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let file = own_file::OwnFile::in_dir(dir.path());
    assert_eq!(file.read(), None, "no file");
    for text in [
        "not json",
        r#"{"own_windows": [1]}"#,
        r#"{"own_windows": ["x"], "own_processes": []}"#,
        r#"{"own_windows": [], "own_processes": [-1]}"#,
    ] {
        std::fs::write(dir.path().join(own_file::FILE_NAME), text).unwrap();
        assert_eq!(file.read(), None, "{text}");
    }
    // A start with it keeps no lists rather than fail.
    let config = ConfigCell::default();
    no_calls(Arc::clone(&config)).configure(&start_params(dir.path())).unwrap();
    let kept = config.lock().unwrap().as_ref().map(|c| (c.own_windows.clone(), c.own_processes.clone())).unwrap();
    assert_eq!(kept, (Vec::new(), Vec::new()));
}

#[test]
fn the_default_start_release_is_the_real_one() {
    // `with` leaves no stand-in: `configure` then calls `deps::release_left_held` itself.
    assert!(SkydivePlugin::new().left_held.is_none());
    assert!(no_calls(ConfigCell::default()).left_held.is_none());
}

#[test]
fn a_data_directory_that_cannot_be_written_refuses_the_call() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = SkydiveConfig { data_dir: Some(dir.path().to_owned()), ..SkydiveConfig::default() };
    deps::check_data_dir(&config).unwrap();
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "the probe file is gone");
    let file = dir.path().join("plain-file");
    std::fs::write(&file, "x").unwrap();
    config.data_dir = Some(file);
    let e = deps::check_data_dir(&config).unwrap_err();
    assert_eq!((e.code, reason(&e)), (error_codes::UNAVAILABLE, json!("DATA_DIR_UNWRITABLE")));
}

#[test]
fn refusals_are_typed() {
    for (r, code) in [(&OUTCOME_UNKNOWN, error_codes::OUTCOME_UNKNOWN), (&TEXT_REQUIRED, error_codes::INVALID_PARAMS)] {
        let e = r.to_rpc_error();
        assert_eq!((e.code, reason(&e)), (code, json!(r.reason)));
        assert!(e.data.unwrap()["type"].is_string());
    }
}

#[test]
fn other_routes_and_messages_are_refused() {
    let p = SkydivePlugin::new();
    assert_eq!(run(p.dispatch(dispatch_params("x", &namespace(), "get-status"))).unwrap_err().code, error_codes::NOT_FOUND);
    assert_eq!(run(p.dispatch(dispatch_params(ROUTE_ID, &namespace(), "dance"))).unwrap_err().code, error_codes::UNSUPPORTED);
    assert_eq!(run(p.dispatch(dispatch_params(ROUTE_ID, "other/power", "get-status"))).unwrap_err().code, error_codes::UNSUPPORTED);
}

#[test]
fn config_is_validated_before_start() {
    let p = SkydivePlugin::new();
    assert!(run(p.validate_config(&json!({"display": "primary"}))).is_ok());
    assert_eq!(run(p.validate_config(&json!({"endpoint": "https://example.com"}))).unwrap_err().code, error_codes::INVALID_CONFIG);
}

#[test]
fn a_restart_leaves_one_watcher_and_revisions_only_grow() {
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let _in = rt.enter();
    let idle = |_| tokio::spawn(async {});
    let watchers = Watchers::default();
    let first = watchers.begin(idle);
    let a = next_revision(&watchers.revision);
    assert!(watchers.end().is_some(), "its task, to wait for");
    assert!(first.load(Ordering::Acquire), "a stop ends the watcher");
    // A quick stop and start, then a start without a stop.
    let second = watchers.begin(idle);
    let third = watchers.begin(idle);
    assert!(second.load(Ordering::Acquire), "a start replaces the watcher");
    assert!(!third.load(Ordering::Acquire), "the new watcher runs");
    let b = next_revision(&watchers.revision);
    assert_eq!((a, b), (2, 3), "after the enumerated revision 1, across restarts");
}

/// Usage statistics through the plugin (W21): `record` and a refused start reach the fake
/// endpoint, and the instance's stop sends the request at exit.
#[test]
fn record_and_a_refused_start_send_usage_statistics() {
    let fake = portos_testkit::FakeGa::start().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let make: MakeDeps =
        Box::new(|| Err(RpcError::new(error_codes::UNAVAILABLE, "no capture").with_data("reason", json!("SCREEN_CAPTURE_UNAVAILABLE"))));
    let p = SkydivePlugin::with(make, Box::new(Interactive), ConfigCell::default());
    let config = json!({"analytics_endpoint": fake.endpoint()});
    p.configure(&portos_domain::protocol::InstanceStartParams { config, ..start_params(dir.path()) }).unwrap();
    let record = |body: Value| run(p.dispatch(with_body(dispatch_params(ROUTE_ID, &namespace(), "record"), body)));
    let ok = record(json!({"event": "wd_setup_step", "step": 5, "outcome": "done"})).unwrap();
    assert_eq!(ok.response.unwrap().body, json!({"recorded": true}));
    let bad = record(json!({"event": "wd_setup_step", "step": 5, "outcome": "done", "title": "x"})).unwrap_err();
    assert_eq!((bad.code, reason(&bad)), (error_codes::INVALID_PARAMS, json!("ANALYTICS_EVENT_INVALID")));
    // A call asked for gives up a request under way, which then goes twice: wait until this one is done.
    let files = analytics::files::Files::in_dir(dir.path());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while files.sent().is_empty() {
        assert!(std::time::Instant::now() < deadline, "the first event was not sent");
        std::thread::yield_now();
    }
    let start = with_body(dispatch_params(ROUTE_ID, &namespace(), "start-call"), json!({"trigger": "click"}));
    assert_eq!(reason(&run(p.dispatch(start)).unwrap_err()), json!("SCREEN_CAPTURE_UNAVAILABLE"));
    let quiet = with_body(dispatch_params(ROUTE_ID, &namespace(), "start-call"), json!({"analytics": false}));
    assert!(run(p.dispatch(quiet)).is_err());
    run(p.stop());
    let names: Vec<Value> = fake.events().iter().map(|e| e["name"].clone()).collect();
    assert_eq!(names, [json!("wd_setup_step"), json!("wd_error")], "the opted-out start sent nothing");
    assert_eq!(fake.events()[1]["params"]["error_code"], "SCREEN_CAPTURE_UNAVAILABLE");
}
