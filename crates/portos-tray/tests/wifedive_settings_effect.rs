//! Each wifedive setting, changed the way the UI changes it, and what it does (wire Task 27): a
//! real daemon whose wifedive instance calls the fake Skydive server, with the fake sign-in in the
//! daemon's `CODEX_HOME`. No browser: the Droid settings window's Save is the tray's own handler
//! (`settings::save`, which runs `portos instances update wifedive`), and the keys the window does
//! not show are changed with that same local API call, as `config.md` says to.
//!
//! A change restarts the worker with it, so a call in progress ends (`config.md`; the CX asks
//! nothing more of a running call), and the next call starts with the new value: the display grant
//! decides whether a call starts at all, `endpoint` where it goes, `auth_file` whose sign-in it
//! borrows, and the tuning keys are what `get-status` reports as the settings a call starts with.
//! A real microphone cannot be seen here: it is a step of the hand script
//! (`docs/skydive-hand-tests.md`). Usage statistics turned off delete the stored client id before
//! the worker restarts, and the worker queues nothing more (`recorded: false`); before that it
//! queues an event exactly when its build has a sender (the instance's `analytics_endpoint` is a
//! dead loopback address, so nothing reaches Google). What is posted, and the log behind See what
//! is sent, are `portos-skydive`'s `tests/analytics.rs`, against the fake GA4 endpoint.
//!
//! The fake sign-in works only with a debug build of the worker. Off the user's desktop (locked)
//! the calls are skipped and the rest still runs; `PORTOS_REQUIRE_INTERACTIVE=1` makes that a
//! failure. Needs `cargo build --workspace` first.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::Path;

use common::wifedive::{
    analytics, analytics_status, cli, config, fresh_install, not_interactive, run, say, start_daemon, status, text, texts, wait_for,
};
use portos_testkit::TestHome;
use portos_testkit::skydive::{FakeSkydive, Script};
use portos_tray::agents::Agents;
use portos_tray::settings;
use serde_json::{Map, Value, json};

/// Saves `wifedive` as the Droid settings window's Save does; it must be saved.
fn save_in_the_window(th: &TestHome, wifedive: Value) {
    let changes = Map::from_iter([("wifedive".to_owned(), wifedive)]);
    let answer = settings::save(&cli(th), &th.home, &Agents::new(None), &changes);
    assert_eq!(answer["saved"], true, "{answer}");
}

/// Replaces the instance's `[config]` with the local API call the tray makes
/// (`portos instances update wifedive --config`), keeping the rest of it.
fn update(th: &TestHome, set: &[(&str, Value)]) {
    let mut config = config(&th.home);
    config.extend(set.iter().map(|(k, v)| ((*k).to_owned(), v.clone())));
    let json = Value::Object(config).to_string();
    let o = run(th.path(), &["--json", "instances", "update", "wifedive", "--config", &json]);
    assert!(o.status.success(), "{}", text(&o));
}

/// Starts a call with `said`: true once it opened and `fake` saw the text, false when this desktop
/// cannot make calls (skipped). Refusals panic with what `portos` said.
fn call(home: &Path, said: &str, fake: &FakeSkydive) -> bool {
    let o = say(home, said);
    if not_interactive(&o) {
        return false;
    }
    assert!(o.status.success() && text(&o).contains("Said. The call is open."), "{}", text(&o));
    wait_for("the server did not see the text", || texts(fake).iter().any(|t| t == said));
    true
}

/// A call `portos` refuses: its exit code and the typed reason the droid reads.
fn refused(home: &Path, said: &str) -> (Option<i32>, Option<String>) {
    let o = say(home, said);
    (o.status.code(), portos_agent::wifedive::said(&o.stderr).reason)
}

/// The display grant decides whether the next call starts; a change mid-call ends that call.
fn the_display_grant(th: &TestHome, fake: &FakeSkydive) {
    assert_eq!(refused(th.path(), "before"), (Some(8), Some("DISPLAY_GRANT_REQUIRED".into())), "no grant yet");
    save_in_the_window(th, json!({"display": "primary", "understood": true}));
    if call(th.path(), "granted", fake) {
        assert_eq!(status(th.path())["callState"], "open");
        let forget = portos_tray::wifedive_settings::forget_history(&cli(th));
        assert_eq!(forget["deleteResult"]["error"]["reason"], "SKYDIVE_BUSY");
        let refused = portos_tray::wifedive_settings::delete_data(&cli(th));
        let error = &refused["deleteResult"]["error"];
        assert_eq!(error["type"], "OVERLOADED");
        assert_eq!(error["reason"], "SKYDIVE_BUSY");
        assert_eq!(error["message"], "End the call first");
        assert_eq!(status(th.path())["callState"], "open");
        // A save while a call runs restarts the worker: the call ends, and the next one has it.
        save_in_the_window(th, json!({"secure_desktop_wait_ms": 9000}));
        wait_for("the running call did not end", || status(th.path())["callState"] == "idle");
    } else {
        save_in_the_window(th, json!({"secure_desktop_wait_ms": 9000}));
    }
    save_in_the_window(th, json!({"display": "off"}));
    assert_eq!(refused(th.path(), "revoked"), (Some(8), Some("DISPLAY_GRANT_REQUIRED".into())), "revoked in Settings");
    assert_eq!(texts(fake).iter().filter(|t| *t == "before" || *t == "revoked").count(), 0, "nothing refused reached the server");
}

/// The window's other three: the administrator-prompt wait, the microphone and usage statistics.
fn the_rest_of_the_window(th: &TestHome) {
    assert_eq!(status(th.path())["settings"]["secure_desktop_wait_ms"], 9000, "what the next call waits");
    save_in_the_window(th, json!({"secure_desktop_wait_ms": null}));
    assert_eq!(status(th.path())["settings"]["secure_desktop_wait_ms"], 30000, "back to the default");
    save_in_the_window(th, json!({"microphone": "Headset (USB)"}));
    assert_eq!(config(&th.home).get("microphone"), Some(&json!("Headset (USB)")));
    assert!(status(th.path()).is_object(), "the worker started again with it");
    let sender = analytics_status(th)["sender"] == true;
    assert_eq!(record_screen(th), json!(sender), "on by default: queued when this build has a sender");
    let id = th.home.instance_data_dir("wifedive").join("analytics-id.json");
    std::fs::create_dir_all(id.parent().unwrap()).unwrap();
    std::fs::write(&id, r#"{"client_id":"0f0f0f0f-0000-4000-8000-000000000000"}"#).unwrap();
    save_in_the_window(th, json!({"analytics": false}));
    assert_eq!(analytics(th), (json!(false), json!(false)), "nothing may be sent");
    assert!(!id.exists(), "turning statistics off deletes the stored client id");
    assert_eq!(analytics_status(th)["clientId"], Value::Null);
    assert_eq!(record_screen(th), json!(false), "off stops everything: nothing more is queued");
}

/// `portos wifedive analytics record` a menu item, as the tray does: whether the worker queued it.
fn record_screen(th: &TestHome) -> Value {
    let o = run(th.path(), &["--json", "wifedive", "analytics", "record", r#"{"event":"wd_feature","name":"screen"}"#]);
    assert!(o.status.success(), "{}", text(&o));
    serde_json::from_slice::<Value>(&o.stdout).unwrap()["recorded"].clone()
}

#[test]
fn delete_data_in_settings_clears_only_this_instances_data_and_log_entries() {
    let th = TestHome::new();
    th.install_wifedive(&portos_testkit::workspace_bin("portos-skydive-worker"), "http://127.0.0.1:9");
    let _daemon = start_daemon(th.path(), None);
    let before = config(&th.home);
    let data = th.home.instance_data_dir("wifedive");
    let log = th.home.logs_dir().join("daemon.1.log");
    std::fs::write(&log, b"INFO portos::worker: ended instance=wifedive\nINFO worker instance=agent\n").unwrap();
    std::fs::create_dir_all(data.join("recordings")).unwrap();
    std::fs::write(data.join("recordings/screen.h264"), b"test").unwrap();
    std::fs::write(data.join("analytics-sent.jsonl"), b"{}\n").unwrap();
    for args in [&["wifedive", "delete-data"][..], &["devices", "control", "wifedive/wifedive", "wifedive", "delete-data"]] {
        let refused = std::process::Command::new(portos_testkit::workspace_bin("portos"))
            .arg("--home")
            .arg(th.path())
            .args(args)
            .env("PORTOS_ERROR_FORMAT", "json")
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert_eq!(refused.status.code(), Some(2));
        assert_eq!(portos_agent::wifedive::said(&refused.stderr).reason.as_deref(), Some("SKYDIVE_DELETE_CONFIRM_REQUIRED"));
        assert!(data.join("recordings/screen.h264").exists() && data.join("analytics-sent.jsonl").exists());
        assert!(std::fs::read_to_string(&log).unwrap().contains("instance=wifedive"));
    }
    std::fs::create_dir_all(data.join("store")).unwrap();
    std::fs::write(data.join("store/state.json"), b"fixture").unwrap();
    let forget = portos_tray::wifedive_settings::forget_history(&cli(&th));
    assert_eq!(forget["deleteResult"], json!({"removed":["tasks, notes and history"]}));
    assert!(!data.join("store").exists());
    assert!(data.join("recordings/screen.h264").exists() && data.join("analytics-sent.jsonl").exists());
    assert!(std::fs::read_to_string(&log).unwrap().contains("instance=wifedive"));
    let result = portos_tray::wifedive_settings::delete_data(&cli(&th));
    let removed = result["deleteResult"]["removed"].as_array().unwrap();
    assert!(removed.contains(&json!("Wifedive log entries")) && removed.contains(&json!("recordings")));
    assert_eq!(result["deleteResult"]["analytics"]["sent"], json!([]));
    assert_eq!(std::fs::read(&log).unwrap(), b"INFO worker instance=agent\n");
    assert!(!data.join("recordings").exists());
    let unchanged = config(&th.home) == before;
    assert!(unchanged, "deletion changed the instance settings");
    assert!(th.wifedive_auth_file().is_file());

    std::fs::create_dir(data.join("traces")).unwrap();
    std::fs::write(data.join("reports"), b"not a directory").unwrap();
    let result = portos_tray::wifedive_settings::delete_data(&cli(&th));
    assert_eq!(result["deleteResult"]["error"]["type"], "OUTCOME_UNKNOWN");
    assert!(!data.join("traces").exists(), "a later failure must not claim that nothing changed");
}

#[test]
#[cfg_attr(not(debug_assertions), ignore = "fake sign-in is debug-only")]
fn each_setting_the_window_saves_is_what_the_next_call_uses() {
    let fake = FakeSkydive::start(Script::input_text());
    let th = TestHome::new();
    let codex_home = fresh_install(&th, &fake);
    let _daemon = start_daemon(th.path(), Some(&codex_home));
    the_display_grant(&th, &fake);
    the_rest_of_the_window(&th);
}

#[test]
#[cfg(windows)] // the worker checks a shortcut with Windows' hotkey registrar
fn settings_refuses_plain_tab_before_saving_any_changes() {
    let th = TestHome::new();
    let fake = FakeSkydive::start(Script::input_text());
    let codex_home = fresh_install(&th, &fake);
    let _daemon = start_daemon(th.path(), Some(&codex_home));
    let before = config(&th.home);
    let changes = json!({"wifedive": {"hotkey": " TaB ", "microphone": "Headset"}});
    let answer = settings::save(&cli(&th), &th.home, &Agents::new(None), changes.as_object().unwrap());
    let error = &answer["hotkeyError"];
    assert_eq!(error["data"]["type"], "INVALID_CONFIG");
    assert_eq!(error["data"]["reason"], "HOTKEY_INVALID");
    assert_eq!(answer["errors"]["wifedive.hotkey"], error["message"]);
    assert!(error["message"].as_str().is_some_and(|s| s.contains("Tab")));
    // Keep the full instance config out of assertion output.
    let unchanged = config(&th.home) == before;
    assert!(unchanged, "a refused shortcut must leave every field unchanged");
}

/// No avatar runs here. Exercise both directions without reserving a desktop shortcut.
#[test]
fn the_hotkey_round_trips_through_the_local_api() {
    let th = TestHome::new();
    let fake = FakeSkydive::start(Script::input_text());
    let codex_home = fresh_install(&th, &fake);
    let _daemon = start_daemon(th.path(), Some(&codex_home));
    assert_eq!(status(th.path())["settings"]["hotkey"], "off");
    update(&th, &[("hotkey", json!(true))]);
    assert_eq!(status(th.path())["settings"]["hotkey"], "ctrl+alt+w");
    assert_eq!(portos_tray::wifedive_settings::state(&cli(&th), &th.home)["hotkey"], "ctrl+alt+w");
    update(&th, &[("hotkey", json!("shift+f9"))]);
    assert_eq!(status(th.path())["settings"]["hotkey"], "shift+f9");
    save_in_the_window(&th, json!({"hotkey": "off"}));
    assert_eq!(status(th.path())["settings"]["hotkey"], "off");
}

/// The tuning keys: each set to a value off its default is what `get-status` reports the next
/// call starts with.
fn the_tuning_keys(th: &TestHome) {
    let tuned = [
        ("pointer_quiet_period_ms", json!(250)),
        ("keyboard_quiet_period_ms", json!(300)),
        ("click_quiet_period_ms", json!(350)),
        ("context_bitrate_kbps", json!(1500)),
        ("inspect_bitrate_kbps", json!(12000)),
        ("input_step_ms", json!(16)),
        ("video_base_fps", json!(24)),
        ("video_max_fps", json!(60)),
        ("video_predict_refreshes", json!(3)),
        ("encoder_quality_vs_speed", json!(40)),
        ("video_gpu_priority", json!(3)),
        ("video_capture", json!("graphics_capture")),
        ("task_retention_days", json!(3)),
        ("done_tasks_max", json!(0)),
        ("trace", json!(true)),
    ];
    update(th, &tuned);
    let settings = status(th.path())["settings"].clone();
    for (key, value) in tuned.iter().filter(|(k, _)| *k != "trace") {
        assert_eq!(&settings[*key], value, "{key}: {settings}");
    }
    // `trace` is read but not used in this version (config.md): it is taken, and calls still run.
    assert_eq!(config(&th.home).get("trace"), Some(&json!(true)));
}

/// `endpoint` and `auth_file`: where the next call goes, and whose sign-in it borrows.
fn where_the_call_goes(th: &TestHome, first: &FakeSkydive, codex_home: &Path) {
    let second = FakeSkydive::start(Script::input_text());
    update(th, &[("endpoint", json!(second.endpoint()))]);
    if call(th.path(), "to the second server", &second) {
        assert!(!texts(first).iter().any(|t| t == "to the second server"), "the first server saw nothing");
        assert!(run(th.path(), &["wifedive", "stop"]).status.success());
    }
    // The fake sign-in moved out of `CODEX_HOME` to the file `auth_file` names: calls still sign in.
    // (A fake server takes one session, so this call has a third.)
    let third = FakeSkydive::start(Script::input_text());
    let named = th.path().with_file_name("named-auth.json");
    std::fs::rename(codex_home.join("auth.json"), &named).unwrap();
    update(th, &[("auth_file", json!(named.to_string_lossy())), ("endpoint", json!(third.endpoint()))]);
    if call(th.path(), "signed in by the file named", &third) {
        assert!(run(th.path(), &["wifedive", "stop"]).status.success());
    }
    // A real-looking sign-in there is never sent to a test server: the file named is the one read.
    std::fs::write(&named, json!({"tokens": {"access_token": "not-the-fixture", "account_id": "someone"}}).to_string()).unwrap();
    let (code, reason) = refused(th.path(), "a real sign-in");
    if reason.as_deref() != Some("SKYDIVE_NOT_INTERACTIVE") {
        assert_eq!((code, reason.as_deref()), (Some(8), Some("ENDPOINT_REFUSED")), "the sign-in named is read");
    }
    assert!(!texts(&third).iter().any(|t| t == "a real sign-in"), "nothing reached the server");
}

#[test]
#[cfg_attr(not(debug_assertions), ignore = "fake sign-in is debug-only")]
fn each_key_set_through_the_local_api_is_what_the_next_call_uses() {
    let fake = FakeSkydive::start(Script::input_text());
    let th = TestHome::new();
    let codex_home = fresh_install(&th, &fake);
    update(&th, &[("display", json!("primary"))]);
    let _daemon = start_daemon(th.path(), Some(&codex_home));
    the_tuning_keys(&th);
    if call(th.path(), "tuned", &fake) {
        assert!(run(th.path(), &["wifedive", "stop"]).status.success(), "a call runs with them");
    }
    where_the_call_goes(&th, &fake, &codex_home);
}
