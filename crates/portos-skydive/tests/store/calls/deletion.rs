//! H12 through the worker's real message dispatch, synthetic media and fake input.

use std::sync::Arc;

use portos_domain::protocol::DispatchParams;
use portos_domain::{CAPABILITY_PREFIX, Message, MessageHeader};
use portos_jsonrpc::{RpcError, error_codes};
use portos_plugin_sdk::Plugin;
use portos_skydive::analytics::event::{Event, Feature};
use portos_skydive::analytics::files::{Files, OPT_OUT_FILE, SENT_FILE};
use portos_skydive::{ROUTE_ID, SkydiveConfig, SkydivePlugin};
use portos_skydive_session::edge::store::OsDisk;
use portos_skydive_session::session::OutputOptions;
use portos_testkit::FakeGa;

use super::*;

async fn send(plugin: &SkydivePlugin, name: &str) -> Result<Value, RpcError> {
    let body = if matches!(name, "delete-data" | "forget-history") { json!({"confirm":true}) } else { json!({}) };
    dispatch(plugin, name, body).await
}

async fn dispatch(plugin: &SkydivePlugin, name: &str, body: Value) -> Result<Value, RpcError> {
    let header = MessageHeader { namespace: format!("{CAPABILITY_PREFIX}wifedive"), name: name.into(), version: "1.0".into() };
    let params = DispatchParams {
        instance_id: ROUTE_ID.into(),
        local_route_id: ROUTE_ID.into(),
        dispatch_id: "test".into(),
        timeout_ms: 30_000,
        message: Message { header, body },
    };
    Ok(plugin.dispatch(params).await?.response.unwrap().body)
}

fn worker(config: &SkydiveConfig) -> SkydivePlugin {
    let dir = config.data_dir.clone().unwrap();
    let endpoint = config.endpoint.clone().unwrap();
    let make = Box::new(move || {
        let (mut deps, _) = call::deps(&endpoint);
        (deps.init, deps.store) = for_call(&dir, &deps.profile, deps.init.history.number)?;
        deps.output = OutputOptions { data_dir: Some(dir.clone()), record: true, trace: true, ..OutputOptions::default() };
        Ok(deps)
    });
    let plugin = SkydivePlugin::with(make, Box::new(Interactive), Arc::new(Mutex::new(Some(config.clone()))));
    plugin.analytics().start(config);
    plugin
}

#[test]
fn delete_data_refuses_a_call_then_clears_its_files_and_rotates_statistics() {
    let _one = ONE_CALL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(delete_after_call());
}

async fn delete_after_call() {
    let (_th, dir) = data_dir();
    let fake = FakeSkydive::start(Script::input_text());
    let ga = FakeGa::start().unwrap();
    let config = SkydiveConfig {
        data_dir: Some(dir.clone()),
        endpoint: Some(fake.endpoint()),
        analytics_endpoint: Some(ga.endpoint()),
        trace: true,
        secure_desktop_wait_ms: 9000,
        ..SkydiveConfig::default()
    };
    let plugin = worker(&config);
    let files = Files::in_dir(&dir);
    let before = files.client_id().unwrap();
    files.log_sent(Some(&before), &[json!({"name":"wd_feature"})], true).unwrap();
    send(&plugin, "start-call").await.unwrap();
    wait_until("the call to open", || plugin.session().status().call_state == "open");
    plugin.analytics().record(Event::Install);
    fake.push(pushed(0));
    wait_until("the saved update", || file_revision(&dir) == Some(REV + 1));
    let busy = send(&plugin, "delete-data").await.unwrap_err();
    assert_eq!(busy.code, error_codes::OVERLOADED);
    assert_eq!(busy.data.unwrap(), json!({"type":"OVERLOADED","reason":"SKYDIVE_BUSY"}));
    assert_eq!(busy.message, "End the call first");
    assert_eq!(file_revision(&dir), Some(REV + 1));
    assert!(files.client_id().as_ref() == Some(&before) && files.sent().len() == 1);
    assert_eq!(send(&plugin, "end-call").await.unwrap()["stopped"], true);
    for folder in ["traces", "recordings"] {
        assert!(fs::read_dir(dir.join(folder)).unwrap().next().is_some());
    }
    let prior = send(&plugin, "get-status").await.unwrap();
    assert!(prior["recording"].is_object());
    let result = send(&plugin, "delete-data").await.unwrap();
    let removed = result["removed"].as_array().unwrap();
    for folder in ["store", "traces", "recordings", SENT_FILE] {
        assert!(!dir.join(folder).exists());
    }
    assert!(removed.contains(&json!("recordings")) && removed.contains(&json!("usage event list")));
    let after = files.client_id().unwrap();
    assert!(before != after && uuid::Uuid::parse_str(&after).unwrap().get_version_num() == 4);
    let output = result.to_string();
    assert!(!output.contains(&before) && !output.contains(&after));
    for secret in FAKE_SECRETS {
        assert!(!output.contains(secret) && !after.contains(secret));
    }
    let idle = send(&plugin, "get-status").await.unwrap();
    assert_eq!(prior["settings"], idle["settings"]);
    assert!(idle["recording"].is_null() && idle["phase"].is_null());
    plugin.analytics().record(Event::Feature { name: Feature::Screen });
    plugin.analytics().finish();
    assert_eq!(ga.events().len(), 1, "deletion did not flush the old queue");
    let uses_replacement = ga.requests()[0].body["client_id"] == after;
    assert!(uses_replacement, "the sender did not use the replacement ID");
    assert_eq!(worker::unjoined_threads(), 0);
}

#[tokio::test]
async fn unconfirmed_deletion_keeps_recordings_identity_and_queued_events() {
    let (_th, dir) = data_dir();
    let ga = FakeGa::start().unwrap();
    let config = SkydiveConfig {
        data_dir: Some(dir.clone()),
        endpoint: Some("http://127.0.0.1:9".into()),
        analytics_endpoint: Some(ga.endpoint()),
        ..SkydiveConfig::default()
    };
    let plugin = worker(&config);
    let files = Files::in_dir(&dir);
    let before = files.client_id().unwrap();
    files.log_sent(Some(&before), &[json!({"name":"wd_feature"})], true).unwrap();
    fs::create_dir_all(dir.join("recordings")).unwrap();
    let recording = dir.join("recordings/screen.h264");
    fs::write(&recording, b"fixture").unwrap();
    plugin.analytics().hold(true);
    plugin.analytics().record(Event::Feature { name: Feature::Screen });
    for body in [json!({}), json!({"confirm":false}), json!({"confirm":"true"}), json!({"confirm":1})] {
        let error = dispatch(&plugin, "delete-data", body).await.unwrap_err();
        assert_eq!(error.code, error_codes::INVALID_PARAMS);
        assert_eq!(error.data.unwrap(), json!({"type":"INVALID_PARAMS","reason":"SKYDIVE_DELETE_CONFIRM_REQUIRED"}));
        assert!(fs::read(&recording).unwrap() == b"fixture");
        assert!(files.client_id().as_ref() == Some(&before) && files.sent().len() == 1);
        assert!(plugin.analytics().held() && ga.events().is_empty());
    }
    // Shutdown flushes even a held queue, so no ordinary post can race this assertion.
    plugin.analytics().finish();
    assert_eq!(ga.events().len(), 1);
    let original_id_kept = ga.requests()[0].body["client_id"] == before;
    assert!(original_id_kept, "the queued event lost its original statistics ID");
}

#[tokio::test]
async fn deletion_protects_a_late_writer_and_respects_an_opt_out() {
    let (_th, dir) = data_dir();
    let config = SkydiveConfig { data_dir: Some(dir.clone()), endpoint: Some("http://127.0.0.1:9".into()), ..SkydiveConfig::default() };
    let plugin = worker(&config);
    let (writer, _) = DiskStore::open(&dir, OsDisk).unwrap();
    let forgotten = send(&plugin, "forget-history").await.unwrap_err();
    assert_eq!(forgotten.code, error_codes::OUTCOME_UNKNOWN);
    assert_eq!(forgotten.data.unwrap(), json!({"type":"OUTCOME_UNKNOWN", "reason":"SKYDIVE_DELETE_INCOMPLETE"}));
    let error = send(&plugin, "delete-data").await.unwrap_err();
    assert_eq!(error.code, error_codes::OUTCOME_UNKNOWN);
    assert_eq!(error.data.unwrap(), json!({"type":"OUTCOME_UNKNOWN", "reason":"SKYDIVE_DELETE_INCOMPLETE"}));
    assert!(dir.join("store/state.lock").exists());
    drop(writer);
    let files = Files::in_dir(&dir);
    files.ensure_client_id().unwrap();
    fs::write(dir.join(OPT_OUT_FILE), br#"{"offBy":"DO_NOT_TRACK"}"#).unwrap();
    for name in ["reports", "logs"] {
        fs::create_dir_all(dir.join(name)).unwrap();
        fs::write(dir.join(name).join("test"), b"data").unwrap();
    }
    let history = ["calls.jsonl", "calls.jsonl.tmp", "calls.pending", "calls.pending.tmp", "analytics-sent.tmp", "analytics-id.tmp"];
    let keep = ["skydive-held.json", "skydive-own.json", "auth.json", "custom", "calls.pending.tmp.bak"];
    for name in history.into_iter().chain(keep) {
        fs::write(dir.join(name), b"fixture").unwrap();
    }
    let result = send(&plugin, "delete-data").await.unwrap();
    assert!(result["removed"].as_array().unwrap().contains(&json!("call and crash history")));
    for name in history.into_iter().chain(["reports", "logs", "store"]) {
        assert!(!dir.join(name).exists());
    }
    for name in keep {
        assert!(fs::read(dir.join(name)).unwrap() == b"fixture");
    }
    assert!(files.client_id().is_none() && files.opted_out().is_some());
    assert_eq!(send(&plugin, "delete-data").await.unwrap()["removed"], json!([]));
}

#[test]
fn forget_refuses_a_call_then_starts_fresh_without_removing_recordings() {
    let _one = ONE_CALL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(forget_after_call());
}

async fn forget_after_call() {
    let (_th, dir) = data_dir();
    let fake = FakeSkydive::start_sessions([Script::input_text(), Script::input_text()]);
    let config =
        SkydiveConfig { data_dir: Some(dir.clone()), endpoint: Some(fake.endpoint()), analytics: false, ..SkydiveConfig::default() };
    let plugin = worker(&config);
    send(&plugin, "start-call").await.unwrap();
    wait_until("first call", || plugin.session().status().call_state == "open");
    fake.push(pushed(0));
    wait_until("first update", || file_revision(&dir) == Some(REV + 1));
    let busy = send(&plugin, "forget-history").await.unwrap_err();
    assert_eq!(busy.code, error_codes::OVERLOADED);
    assert_eq!(busy.data.unwrap(), json!({"type":"OVERLOADED","reason":"SKYDIVE_BUSY"}));
    assert_eq!(send(&plugin, "end-call").await.unwrap()["stopped"], true);
    let before = send(&plugin, "get-status").await.unwrap();
    for body in [json!({}), json!({"confirm":false}), json!({"confirm":"true"}), json!({"confirm":1})] {
        let error = dispatch(&plugin, "forget-history", body).await.unwrap_err();
        assert_eq!(error.data.unwrap(), json!({"type":"INVALID_PARAMS","reason":"SKYDIVE_DELETE_CONFIRM_REQUIRED"}));
        assert_eq!(file_revision(&dir), Some(REV + 1));
    }
    let result = send(&plugin, "forget-history").await.unwrap();
    assert_eq!(result, json!({"removed":["tasks, notes and history"]}));
    assert!(!dir.join(STORE_DIR).exists());
    for folder in ["traces", "recordings"] {
        assert!(fs::read_dir(dir.join(folder)).unwrap().next().is_some());
    }
    let after = send(&plugin, "get-status").await.unwrap();
    assert!(before["recording"].is_object() && before["recording"] == after["recording"]);
    assert_eq!(send(&plugin, "get-tasks").await.unwrap()["tasks"], json!([]));
    send(&plugin, "start-call").await.unwrap();
    wait_until("second call", || plugin.session().status().call_state == "open");
    let next = fake.offered_memory(1).unwrap();
    let previous = fake.offered_memory(0).unwrap();
    let fresh = next["history"]["id"].is_string() && previous["history"]["id"] != next["history"]["id"];
    assert!(fresh, "the new call must have a fresh history key");
    assert_eq!(next["state_snapshot"], portos_skydive_transport::profile::first_run_state_snapshot());
    assert_eq!(next["history"]["remaining_items"], 0);
    assert_eq!(next["history"]["number"], 7);
    assert_eq!(send(&plugin, "end-call").await.unwrap()["stopped"], true);
    plugin.stop().await;
    assert_eq!(worker::unjoined_threads(), 0);
}

#[tokio::test]
async fn forgotten_notes_cannot_be_read_through_an_old_cursor() {
    let (_th, dir) = data_dir();
    let plugin = worker(&SkydiveConfig {
        data_dir: Some(dir.clone()),
        endpoint: Some("http://127.0.0.1:9".into()),
        analytics: false,
        ..SkydiveConfig::default()
    });
    fs::create_dir_all(dir.join(STORE_DIR)).unwrap();
    let mut state = StoreState::default();
    state.tasks.push(json!({"id":1,"state":"active","title":"a".repeat(800_000)}));
    fs::write(state_file(&dir), state.encode()).unwrap();
    let page = send(&plugin, "get-tasks").await.unwrap();
    assert!(page["cursor"].is_string());
    send(&plugin, "forget-history").await.unwrap();
    let error = dispatch(&plugin, "get-tasks", json!({"cursor":page["cursor"]})).await.unwrap_err();
    assert_eq!(error.data.unwrap()["reason"], "TASKS_CURSOR_INVALID");
    plugin.stop().await;
}
