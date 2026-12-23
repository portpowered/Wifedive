//! The tests of [`super`]: a call's deps made of the instance's settings.

use std::path::Path;

use portos_skydive_session::edge::hooks::HookLane;
use portos_skydive_session::edge::input::InstantMap;
use portos_skydive_session::rings::Rings;
use serde_json::json;

use super::*;

fn auth(dir: &Path, token: &str, account: &str) -> std::path::PathBuf {
    let path = dir.join("auth.json");
    let text = serde_json::json!({"tokens": {"access_token": token, "account_id": account}}).to_string();
    std::fs::write(&path, text).unwrap();
    path
}

#[test]
fn a_call_is_made_of_the_settings() {
    let config = SkydiveConfig {
        endpoint: Some("http://127.0.0.1:9/realtime".into()),
        pointer_quiet_period_ms: 5,
        click_quiet_period_ms: 7,
        display: DisplayChoice::Primary,
        ..SkydiveConfig::default()
    };
    let deps = session_deps(&config).unwrap();
    assert_eq!(deps.profile.endpoint, "http://127.0.0.1:9/realtime");
    assert_eq!(deps.transport.host, Some(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    assert_eq!((deps.quiet.pointer_ms, deps.quiet.keyboard_ms, deps.quiet.click_ms), (5, 0, 7));
    assert!(deps.audio.is_none(), "a test server: no microphone, no speaker");
    // The real server's deps without the real screen: a unit test captures nothing (nor opens
    // a device: the audio lanes open when a call starts).
    let real = deps_with(&SkydiveConfig { display: DisplayChoice::Primary, ..SkydiveConfig::default() }, false).unwrap();
    assert_eq!(real.audio.is_some(), cfg!(windows), "the real server: the system's audio (Windows)");
    assert_eq!(real.transport.host, None, "the real server: the default route's address");
    assert!(real.profile.endpoint.starts_with("https://chatgpt.com/"), "{}", real.profile.endpoint);
}

#[test]
fn a_call_to_a_test_server_has_no_hooks() {
    let config = SkydiveConfig { endpoint: Some("http://127.0.0.1:9/realtime".into()), ..SkydiveConfig::default() };
    let clock: Arc<dyn portos_skydive_session::edge::LoopClock> =
        Arc::new(portos_skydive_session::edge::OsClock::new(portos_skydive_session::clock::SessionClock::sample()));
    let (tx, mut rx) = Rings::new(&clock);
    let source = HookLane::spawn(hooks(&config), InputEpoch::new(), tx.hooks, InstantMap::sample(clock.as_ref())).unwrap();
    assert!(rx.hooks.try_next().is_none());
    assert!(rx.hooks.is_disconnected(), "nothing reports: the sender is gone at once");
    source.end();
}

#[test]
fn only_the_fixtures_made_up_sign_in_is_fake() {
    let dir = tempfile::tempdir().unwrap();
    let dummy = portos_skydive_transport::FakeCredentials::dummy().0;
    let fake = auth(dir.path(), dummy.access_token.expose(), dummy.account_id.expose());
    let fake = credentials(&SkydiveConfig { auth_file: Some(fake), ..SkydiveConfig::default() }).unwrap();
    assert_eq!(fake.is_real(), !cfg!(debug_assertions), "fake only in a debug build");
    let real = auth(dir.path(), "a-real-token", dummy.account_id.expose());
    let real = credentials(&SkydiveConfig { auth_file: Some(real), ..SkydiveConfig::default() }).unwrap();
    assert!(real.is_real());
    let missing = credentials(&SkydiveConfig { auth_file: Some(dir.path().join("none.json")), ..SkydiveConfig::default() });
    assert!(missing.unwrap().is_real(), "read at the POST, where a missing file is NO_CREDENTIALS");
}

#[test]
fn no_call_before_the_instance_starts() {
    let cell = ConfigCell::default();
    let make = make_deps(cell.clone());
    let e = make().err().unwrap();
    assert_eq!(e.data.unwrap()["reason"], "SKYDIVE_NOT_CONFIGURED");
    // A test server's call: the still picture (a unit test captures nothing).
    *cell.lock().unwrap() = Some(SkydiveConfig {
        endpoint: Some("http://127.0.0.1:9/realtime".into()),
        display: DisplayChoice::Primary,
        ..SkydiveConfig::default()
    });
    assert!(make().is_ok());
}

/// Setup skipped, or the screen step refused: the instance has no `display` (or `"off"`), which
/// grants nothing, so every call is refused before anything is captured or sent (Wifedive CX B6).
#[test]
fn no_display_setting_is_no_grant_and_no_call() {
    let endpoint = "http://127.0.0.1:9/realtime";
    for config in
        [json!({"endpoint": endpoint}), json!({"endpoint": endpoint, "display": "off"}), json!({"endpoint": endpoint, "display": null})]
    {
        let c = SkydiveConfig::from_value(&config).unwrap();
        let e = deps_with(&c, false).err().unwrap();
        assert_eq!(
            (e.code, e.data.unwrap()["reason"].clone()),
            (portos_jsonrpc::error_codes::DENIED, json!("DISPLAY_GRANT_REQUIRED")),
            "{config}"
        );
    }
}

#[test]
fn only_a_call_to_the_real_server_on_windows_captures_the_screen() {
    let test = SkydiveConfig { endpoint: Some("http://127.0.0.1:9/realtime".into()), ..SkydiveConfig::default() };
    assert!(on_test_server(&test) && !captures_screen(&test), "a test server's call sees the still picture");
    assert_eq!(captures_screen(&SkydiveConfig::default()), cfg!(windows));
}

#[test]
fn an_instance_that_names_its_display_does_not_start() {
    let named = SkydiveConfig { display: DisplayChoice::Monitor("DISPLAY2".into()), ..SkydiveConfig::default() };
    let e = check_display(&named);
    if cfg!(windows) {
        assert_eq!(e.err().unwrap().data.unwrap()["reason"], "SCREEN_CAPTURE_UNAVAILABLE");
    } else {
        assert!(e.is_ok(), "no capture here: nothing to check");
    }
    let primary = SkydiveConfig { display: DisplayChoice::Primary, ..SkydiveConfig::default() };
    assert!(check_display(&primary).is_ok(), "the primary display starts");
    assert!(check_display(&SkydiveConfig::default()).is_ok(), "off starts too: its calls are refused, not the instance");
    let test = SkydiveConfig { endpoint: Some("http://127.0.0.1:9/realtime".into()), ..named };
    assert!(check_display(&test).is_ok(), "a test server's call captures nothing");
}

#[test]
fn a_screen_that_cannot_be_captured_is_screen_capture_unavailable() {
    let e = capture_unavailable(&portos_skydive_media::MediaError::Unsupported("no Desktop Duplication here"));
    assert_eq!(e.code, portos_jsonrpc::error_codes::UNAVAILABLE);
    assert_eq!(e.data.unwrap()["reason"], "SCREEN_CAPTURE_UNAVAILABLE");
    let named = SkydiveConfig { display: DisplayChoice::Monitor("DISPLAY2".into()), ..SkydiveConfig::default() };
    // Refused before any capture starts, on every platform.
    let e = deps_with(&named, true).err().unwrap();
    assert_eq!(e.data.unwrap()["reason"], "SCREEN_CAPTURE_UNAVAILABLE");
}

/// The real lane through the worker's own path: the primary display captured and encoded,
/// sizes known before the call, nothing sent anywhere (the lane is never started). Needs a
/// desktop session with a display and a GPU encoder:
/// `cargo test -p portos-skydive --lib deps::tests::the_primary_display_is_captured -- --ignored`.
#[cfg(windows)]
#[test]
#[ignore = "needs a desktop with a display"]
fn the_primary_display_is_captured() {
    let _ = portos_windows_desktop::make_dpi_aware();
    let deps = deps_with(&SkydiveConfig { display: DisplayChoice::Primary, ..SkydiveConfig::default() }, true)
        .expect("the primary display is captured");
    let (context, inspect) = deps.media.sizes();
    assert!(context.width > 0 && inspect.width >= context.width, "{context:?} {inspect:?}");
    drop(deps); // the unstarted lane drops its pipeline on its own thread, and is joined
}
