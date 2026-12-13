//! Functional tests (test plan L1): the real runtime, config loader,
//! planner, plugin host and protocol, with in-process mock workers.

use std::sync::Arc;
use std::time::Duration;

use portos_config::load_snapshot;
use portos_plugin_host::{Spawner, WorkerIo};
use portos_testkit::{InMemorySpawner, TestHome};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::deps::{SequentialIds, UuidIds};
use crate::{FileSecrets, LocalApi};

struct Env {
    th: TestHome,
    spawner: Arc<InMemorySpawner>,
    rt: Arc<Runtime>,
}

fn env() -> Env {
    let th = TestHome::new();
    // In-memory workers ignore the executable, but the loader verifies it.
    th.install_mock_light(&std::env::current_exe().unwrap());
    let spawner = Arc::new(InMemorySpawner::default());
    let deps = RuntimeDeps {
        media: None,
        spawner: spawner.clone(),
        secrets: Arc::new(FileSecrets::new(&th.home)),
        ids: Arc::new(SequentialIds::default()),
        load: Arc::new(load_snapshot),
    };
    let rt = Runtime::open(th.home.clone(), deps).unwrap();
    Env { th, spawner, rt }
}

fn off() -> MessageRef {
    MessageRef::parse("power/turn-off").unwrap()
}

async fn eventually<F, Fut>(what: &str, mut f: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..200 {
        if f().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test]
async fn reconcile_start_dispatch_and_attributes() {
    let e = env();
    e.th.add_mock_instance("lights", "");
    let report = e.rt.reconcile(None).await.unwrap();
    assert!(report.all_ok(), "{report:?}");
    let routes = e.rt.routes().await;
    assert_eq!(routes.len(), 2);
    assert!(routes[0].local_route_id.starts_with(&format!("local:{}:lights:", e.rt.installation_id())));

    let r = e.rt.dispatch("Living room", off(), json!({}), Origin::Local, None).await.unwrap();
    assert_eq!(r.outcome, Outcome::Completed);
    assert_eq!(r.route.native_id, "living-room");
    assert_eq!(r.dispatch_id, "dispatch-2"); // gen-1 was the first ID

    let rt = e.rt.clone();
    eventually("attribute event", || {
        let rt = rt.clone();
        async move { rt.resolve("living-room").await.unwrap().attributes["power"] == "off" }
    })
    .await;
    let (_, attrs) = e.rt.query_attributes("lights/living-room").await.unwrap();
    assert_eq!(attrs["power"], "off");

    // Unsupported interface and unknown target are typed errors.
    let err = e.rt.dispatch("kitchen", MessageRef::parse("brightness/set").unwrap(), json!({}), Origin::Local, None).await.unwrap_err();
    assert_eq!(err.kind(), Some("UNSUPPORTED"));
    let err = e.rt.dispatch("garage", off(), json!({}), Origin::Local, None).await.unwrap_err();
    assert_eq!(err.kind(), Some("NOT_FOUND"));
    e.rt.shutdown().await;
}

#[tokio::test]
async fn invalid_config_keeps_last_accepted_state() {
    let e = env();
    e.th.add_mock_instance("lights", "");
    e.rt.reconcile(None).await.unwrap();
    std::fs::write(e.th.home.instances_dir().join("broken.toml"), "schema_version = 1\n[instance]\n").unwrap();
    assert!(e.rt.reconcile(None).await.is_err());
    assert_eq!(e.rt.routes().await.len(), 2);
    assert_eq!(e.spawner.spawns(), 1);
    e.rt.shutdown().await;
}

#[tokio::test]
async fn config_changes_replace_disable_and_remove() {
    let e = env();
    e.th.add_mock_instance("lights", "");
    e.rt.reconcile(None).await.unwrap();
    let gen1 = e.rt.instances().await[0].generation_id.clone().unwrap();

    // Same config: nothing changes.
    let r = e.rt.reconcile(None).await.unwrap();
    assert!(r.results.iter().all(|s| !s.action.is_change()));

    // Changed config: replaced with a new generation and new routes.
    e.th.add_mock_instance("lights", "[config]\nlights = [{id = \"porch\", name = \"Porch\"}]\n");
    let r = e.rt.reconcile(None).await.unwrap();
    assert!(matches!(r.results[0].action, Action::Replace { .. }));
    let info = &e.rt.instances().await[0];
    assert_ne!(info.generation_id.as_deref(), Some(gen1.as_str()));
    assert_eq!(e.rt.routes().await[0].display_name, "Porch");

    // Disabled: stopped but still listed.
    e.th.add_mock_instance("lights", "enabled = false\n");
    e.rt.reconcile(None).await.unwrap();
    assert_eq!(e.rt.routes().await, [] as [portos_domain::Route; 0]);
    assert_eq!(e.rt.instances().await[0].status, InstanceStatus::Stopped);

    // Removed: gone.
    std::fs::remove_file(e.th.home.instances_dir().join("lights.toml")).unwrap();
    e.rt.reconcile(None).await.unwrap();
    assert!(e.rt.instances().await.is_empty());
}

#[tokio::test]
async fn failed_start_is_degraded_with_reason() {
    let e = env();
    e.th.add_mock_instance("bad", "[config]\nfail_start = true\n");
    let r = e.rt.reconcile(None).await.unwrap();
    assert!(!r.all_ok());
    let info = &e.rt.instances().await[0];
    assert_eq!(info.status, InstanceStatus::Degraded);
    assert!(info.last_error.as_deref().unwrap().contains("fail_start"));
    // The step results are kept, for status and for after a restart.
    let last = &e.rt.status().await["lastApply"];
    assert_eq!(last["changes"], 1, "{last}");
    assert!(last["finishedAt"].as_str().unwrap().ends_with('Z'), "{last}");
    assert_eq!(last["failed"][0]["instance"], "bad", "{last}");
    assert_eq!(last["failed"][0]["action"], "start", "{last}");
    assert!(last["failed"][0]["error"].as_str().unwrap().contains("fail_start"), "{last}");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(e.th.home.state_dir().join("last-apply.json")).unwrap()).unwrap();
    assert!(saved["revisions"]["bad"].as_str().unwrap().starts_with("sha256:"), "{saved}");
    // A failed start does not loop.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(e.spawner.spawns(), 1);
}

/// `config/validate`: settings the schema accepts but the plugin refuses
/// are a failed start with the plugin's reason, and nothing is started.
#[tokio::test]
async fn a_plugin_can_refuse_settings_the_schema_accepts() {
    let e = env();
    e.th.add_mock_instance("twins", "[config]\nlights = [{id = \"a\", name = \"A\"}, {id = \"a\", name = \"B\"}]\n");
    let r = e.rt.reconcile(None).await.unwrap();
    assert!(!r.all_ok());
    let info = &e.rt.instances().await[0];
    assert_eq!(info.status, InstanceStatus::Degraded);
    let reason = info.last_error.as_deref().unwrap();
    assert!(reason.contains("config/validate") && reason.contains("two lights"), "{reason}");
    assert_eq!(e.rt.routes().await, [] as [portos_domain::Route; 0]);
    e.rt.shutdown().await;
}

/// `plugin/describe`: what a running worker says about itself is listed
/// with its instance, and dropped once it stops.
#[tokio::test]
async fn instances_list_what_their_worker_says_about_itself() {
    let e = env();
    e.th.add_mock_instance("lights", "");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    let info = &e.rt.instances().await[0];
    let described = info.plugin_description.as_ref().expect("a description");
    assert_eq!(described["sdk"], "rust", "{described}");
    assert!(described["pluginVersion"].is_string(), "{described}");
    let listed = serde_json::to_value(info).unwrap();
    assert_eq!(listed["pluginDescription"], *described);

    e.th.add_mock_instance("lights", "enabled = false\n");
    e.rt.reconcile(None).await.unwrap();
    assert!(e.rt.instances().await[0].plugin_description.is_none());
    e.rt.shutdown().await;
}

/// `request/progress` from a worker reaches local event subscribers with
/// the dispatch it is about; progress from a replaced generation does not.
#[tokio::test]
async fn progress_from_a_worker_is_a_local_event() {
    let e = env();
    e.th.add_mock_instance("lights", "[config]\ndispatch_delay_ms = 60000\n");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    let (mut rx, _) = e.rt.subscribe_events();
    let rt = e.rt.clone();
    let slow = tokio::spawn(async move { rt.dispatch("lights/kitchen", off(), json!({}), Origin::Local, Some(60_000)).await });
    let progress = loop {
        let event = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("an event in time").unwrap();
        if event["type"] == "progress" {
            break event;
        }
    };
    assert_eq!(progress["instance"], "lights", "{progress}");
    assert_eq!(progress["message"], "waiting", "{progress}");
    assert_eq!(progress["fraction"], 0.0, "{progress}");
    assert!(progress["dispatchId"].as_str().unwrap().starts_with("dispatch-"), "{progress}");
    assert!(progress["request"].is_string(), "{progress}");

    // A stale generation's progress is dropped.
    e.rt.on_event(WorkerEvent::Progress {
        instance_id: "lights".into(),
        generation_id: "gen-old".into(),
        progress: portos_domain::protocol::RequestProgress {
            instance_id: "lights".into(),
            id: json!("host:1"),
            dispatch_id: None,
            message: Some("stale".into()),
            fraction: None,
        },
    })
    .await;
    tokio::time::timeout(Duration::from_secs(10), e.rt.shutdown()).await.expect("shutdown is bounded");
    let _ = tokio::time::timeout(Duration::from_secs(10), slow).await.expect("the slow command ends");
    while let Ok(event) = rx.try_recv() {
        assert_ne!(event["message"], "stale", "{event}");
    }
}

/// `messages/status`: each command is kept with how it went, newest
/// first, with the plugin's progress while it runs.
#[tokio::test]
async fn recent_commands_are_kept_with_their_state() {
    let e = env();
    e.th.add_mock_instance("lights", "").add_mock_instance("slow", "[config]\ndispatch_delay_ms = 60000\n");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    let done = e.rt.dispatch("lights/kitchen", off(), json!({}), Origin::Mcp, None).await.unwrap();
    let c = e.rt.command_status(&done.dispatch_id).unwrap();
    assert_eq!((c.state, c.origin, c.route_name.as_str()), ("completed", "mcp", "Kitchen"));
    assert!(c.finished_at.is_some() && c.error.is_none());
    assert_eq!(c.message["name"], "turn-off");

    // Running, with the plugin's progress.
    let (mut rx, _) = e.rt.subscribe_events();
    let rt = e.rt.clone();
    let slow = tokio::spawn(async move { rt.dispatch("slow/kitchen", off(), json!({}), Origin::Local, Some(60_000)).await });
    let id = loop {
        let event = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("an event in time").unwrap();
        if event["type"] == "progress" {
            break event["dispatchId"].as_str().unwrap().to_owned();
        }
    };
    let c = e.rt.command_status(&id).unwrap();
    assert_eq!(c.state, "running");
    assert_eq!(c.progress, Some(json!({"message": "waiting", "fraction": 0.0})));
    let recent: Vec<String> = e.rt.recent_commands().into_iter().map(|c| c.dispatch_id).collect();
    assert_eq!(recent, [id.clone(), done.dispatch_id.clone()]);

    // The caller gives up: it may still happen.
    slow.abort();
    let _ = slow.await;
    let c = e.rt.command_status(&id).unwrap();
    assert_eq!(c.state, "outcomeUnknown");
    assert_eq!(c.error.unwrap().kind(), Some("OUTCOME_UNKNOWN"));

    // Over the local API.
    let api = LocalApi::new(e.rt.clone(), CancellationToken::new());
    let all = api.call("messages/status", Value::Null).await.unwrap();
    assert_eq!(all["messages"].as_array().unwrap().len(), 2, "{all}");
    let one = api.call("messages/status", json!({"dispatchId": done.dispatch_id})).await.unwrap();
    assert_eq!(one["state"], "completed", "{one}");
    assert_eq!(one["routeName"], "Kitchen", "{one}");
    let err = api.call("messages/status", json!({"dispatchId": "dispatch-nope"})).await.unwrap_err();
    assert_eq!(err.kind(), Some("NOT_FOUND"));
    let err = api.call("messages/status", json!({"id": "x"})).await.unwrap_err();
    assert_eq!(err.code, error_codes::INVALID_PARAMS, "{err}");
    tokio::time::timeout(Duration::from_secs(10), e.rt.shutdown()).await.expect("shutdown is bounded");
}

/// A worker that dies mid-command leaves it `outcomeUnknown`; the oldest
/// commands make way for new ones.
#[tokio::test]
async fn a_lost_command_is_outcome_unknown_and_old_ones_are_dropped() {
    let e = env();
    e.th.add_mock_instance("lights", "").add_mock_instance("crashy", "[config]\nexit_on_dispatch = true\n");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    let err = e.rt.dispatch("crashy/kitchen", off(), json!({}), Origin::Local, None).await.unwrap_err();
    assert_eq!(err.kind(), Some("OUTCOME_UNKNOWN"));
    let lost = e.rt.recent_commands().remove(0);
    assert_eq!((lost.state, lost.instance.as_str()), ("outcomeUnknown", "crashy"));
    assert_eq!(err.data.as_ref().unwrap()["dispatchId"], lost.dispatch_id.as_str(), "the error names the command");
    for _ in 0..RECENT_COMMANDS {
        e.rt.dispatch("lights/kitchen", off(), json!({}), Origin::Local, None).await.unwrap();
    }
    let recent = e.rt.recent_commands();
    assert_eq!(recent.len(), RECENT_COMMANDS);
    assert!(e.rt.command_status(&lost.dispatch_id).is_none());
    assert!(recent.iter().all(|c| c.state == "completed"));
    e.rt.shutdown().await;
}

#[tokio::test]
async fn crash_is_outcome_unknown_then_restarts_with_backoff() {
    let e = env();
    e.th.add_mock_instance("lights", "[config]\nexit_on_dispatch = true\n");
    e.rt.reconcile(None).await.unwrap();
    let err = e.rt.dispatch("kitchen", off(), json!({}), Origin::Local, Some(2000)).await.unwrap_err();
    assert_eq!(err.kind(), Some("OUTCOME_UNKNOWN"), "{err}");
    let rt = e.rt.clone();
    eventually("restart after backoff", || {
        let rt = rt.clone();
        async move { rt.instances().await[0].status == InstanceStatus::Ready }
    })
    .await;
    assert_eq!(e.spawner.spawns(), 2);
    e.rt.shutdown().await;
}

#[test]
fn restart_waits_double_up_to_30_s_with_jitter_in_the_upper_half() {
    let secs = |n, j| restart_delay(n, j).as_secs_f64();
    assert_eq!([secs(1, 0), secs(1, u16::MAX)], [0.5, 1.0]);
    assert_eq!([secs(2, 0), secs(3, u16::MAX), secs(5, u16::MAX)], [1.0, 4.0, 16.0]);
    assert_eq!([secs(6, 0), secs(6, u16::MAX), secs(40, u16::MAX)], [15.0, 30.0, 30.0]);
    assert!((secs(4, u16::MAX / 2) - 6.0).abs() < 0.01);
}

/// The circuit breaker: after `MAX_RESTARTS` quick crashes in a row the
/// instance stays degraded and is not restarted; applying the
/// configuration starts it again with a fresh count.
#[tokio::test]
async fn a_crash_loop_stops_restarting_until_the_configuration_is_applied() {
    let e = env();
    e.th.add_mock_instance("lights", "");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    let generation = e.rt.instances().await[0].generation_id.clone().unwrap();
    e.rt.records.write().await.get_mut("lights").unwrap().restarts = MAX_RESTARTS;
    e.rt.on_event(WorkerEvent::Exited { instance_id: "lights".into(), generation_id: generation }).await;
    let info = e.rt.instances().await.remove(0);
    assert_eq!(info.status, InstanceStatus::Degraded);
    assert!(info.last_error.as_deref().unwrap().contains("10 times in a row"), "{info:?}");
    assert_eq!(e.spawner.spawns(), 1, "a tripped instance was restarted");

    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    assert_eq!(e.rt.instances().await[0].status, InstanceStatus::Ready);
    assert_eq!(e.rt.records.read().await["lights"].restarts, 0);
    assert_eq!(e.spawner.spawns(), 2);
    e.rt.shutdown().await;
}

/// `instance/health`: a plugin's own report makes its instance degraded
/// with the reason, while commands still reach it, and an `ok` makes it
/// ready again. A plugin that reports nothing stays ready.
#[tokio::test]
async fn a_plugin_that_reports_a_problem_is_degraded_until_it_reports_ok() {
    let e = env();
    e.th.add_mock_instance("lights", "").add_mock_instance("other", "");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    let status = |id: &'static str| {
        let rt = e.rt.clone();
        async move { rt.instances().await.into_iter().find(|i| i.id == id).unwrap() }
    };
    e.rt.check_health().await;
    assert_eq!(status("lights").await.status, InstanceStatus::Ready);

    let marker = e.th.home.instance_data_dir("lights").join("unhealthy");
    std::fs::write(&marker, "the bridge does not answer").unwrap();
    e.rt.check_health().await;
    let lights = status("lights").await;
    assert_eq!(lights.status, InstanceStatus::Degraded);
    assert_eq!(lights.last_error.as_deref(), Some("the plugin reports a problem: the bridge does not answer"));
    assert_eq!(status("other").await.status, InstanceStatus::Ready);
    let report = e.rt.dispatch("lights/kitchen", off(), json!({}), Origin::Local, None).await.unwrap();
    assert_eq!(report.outcome, Outcome::Completed, "a degraded worker that runs still takes commands");

    std::fs::remove_file(&marker).unwrap();
    e.rt.check_health().await;
    let lights = status("lights").await;
    assert_eq!((lights.status, lights.last_error), (InstanceStatus::Ready, None));
    assert_eq!(e.spawner.spawns(), 2, "a health check never restarts a worker");
    e.rt.shutdown().await;
}

#[tokio::test]
async fn names_must_be_unambiguous() {
    let e = env();
    e.th.add_mock_instance("a", "").add_mock_instance("b", "");
    e.rt.reconcile(None).await.unwrap();
    let err = e.rt.resolve("Kitchen").await.unwrap_err();
    assert_eq!(err.kind(), Some("CONFLICT"));
    assert_eq!(err.data.unwrap()["candidates"].as_array().unwrap().len(), 2);
    assert_eq!(e.rt.resolve("b/kitchen").await.unwrap().instance_id, "b");
    e.rt.shutdown().await;
}

#[tokio::test]
async fn local_only_messages_are_refused_to_mcp_and_cloud() {
    let e = env();
    e.th.add_mock_instance("lights", "");
    e.rt.reconcile(None).await.unwrap();
    for name in ["show-avatar", "close-avatar"] {
        let msg = || MessageRef::parse(&format!("assistant-session/{name}")).unwrap();
        for origin in [Origin::Mcp, Origin::Cloud] {
            let err = e.rt.dispatch("kitchen", msg(), json!({}), origin, None).await.unwrap_err();
            assert_eq!(err.kind(), Some("DENIED"), "{name} from {origin:?}");
            assert_eq!(err.data.as_ref().unwrap()["reason"], "LOCAL_ONLY");
        }
        // A local client passes the policy (the mock light then has no such
        // interface).
        let err = e.rt.dispatch("kitchen", msg(), json!({}), Origin::Local, None).await.unwrap_err();
        assert_eq!(err.kind(), Some("UNSUPPORTED"), "{err:?}");
    }
    // The rest of the interface is not affected.
    let err = e.rt.dispatch("kitchen", MessageRef::parse("assistant-session/start-session").unwrap(), json!({}), Origin::Mcp, None).await;
    assert_ne!(err.unwrap_err().kind(), Some("DENIED"));
    e.rt.shutdown().await;
}

#[tokio::test]
async fn desktop_plugins_are_gated_by_origin() {
    let e = env();
    let manifest = e.th.home.plugin_dir("mock-light", "0.1.0").join("plugin.toml");
    let text = std::fs::read_to_string(&manifest).unwrap().replace("local_network = false", "local_network = false\ndesktop = true");
    std::fs::write(&manifest, text).unwrap();
    e.th.add_mock_instance("desk", "");
    e.rt.reconcile(None).await.unwrap();
    assert!(e.rt.dispatch("kitchen", off(), json!({}), Origin::Local, None).await.is_ok());
    let err = e.rt.dispatch("kitchen", off(), json!({}), Origin::Mcp, None).await.unwrap_err();
    assert_eq!(err.kind(), Some("DENIED"));
    assert!(err.message.contains("allow_computer_use"));
    let err = e.rt.dispatch("kitchen", off(), json!({}), Origin::Cloud, None).await.unwrap_err();
    assert!(err.message.contains("not shared"));

    // `[desktop] enabled = false` refuses every origin, local included.
    let cfg = e.th.home.config_file();
    let text = std::fs::read_to_string(&cfg).unwrap().replace("[desktop]\nenabled = true", "[desktop]\nenabled = false");
    std::fs::write(&cfg, text).unwrap();
    e.rt.reconcile(None).await.unwrap();
    let err = e.rt.dispatch("kitchen", off(), json!({}), Origin::Local, None).await.unwrap_err();
    assert_eq!(err.kind(), Some("DENIED"));
    assert!(err.message.contains("[desktop] enabled"), "{}", err.message);
    e.rt.shutdown().await;
}

#[tokio::test]
async fn one_shot_starts_only_requested_instances() {
    let e = env();
    e.th.add_mock_instance("a", "").add_mock_instance("b", "");
    let only = BTreeSet::from(["b".to_owned()]);
    e.rt.reconcile(Some(&only)).await.unwrap();
    assert_eq!(e.spawner.spawns(), 1);
    assert!(e.rt.routes().await.iter().all(|r| r.instance_id == "b"));
    e.rt.shutdown().await;
}

#[tokio::test]
async fn installation_id_is_stable() {
    let th = TestHome::new();
    let deps = || RuntimeDeps {
        media: None,
        spawner: Arc::new(InMemorySpawner::default()),
        secrets: Arc::new(FileSecrets::new(&th.home)),
        ids: Arc::new(UuidIds),
        load: Arc::new(load_snapshot),
    };
    let a = Runtime::open(th.home.clone(), deps()).unwrap().installation_id().to_owned();
    let b = Runtime::open(th.home.clone(), deps()).unwrap().installation_id().to_owned();
    assert_eq!(a, b);
}

/// F29: a corrupt identity file is an explicit error and is left alone, not
/// replaced by a new identity.
#[tokio::test]
async fn f29_a_corrupt_installation_id_is_an_error_not_a_new_identity() {
    let th = TestHome::new();
    let deps = || RuntimeDeps {
        media: None,
        spawner: Arc::new(InMemorySpawner::default()),
        secrets: Arc::new(FileSecrets::new(&th.home)),
        ids: Arc::new(UuidIds),
        load: Arc::new(load_snapshot),
    };
    drop(Runtime::open(th.home.clone(), deps()).unwrap());
    let file = th.home.installation_file();
    for corrupt in ["{\"installationId\": ", "{}", "{\"installationId\": \"\"}"] {
        std::fs::write(&file, corrupt).unwrap();
        let Err(err) = Runtime::open(th.home.clone(), deps()) else { panic!("{corrupt:?} was accepted") };
        assert!(err.to_string().contains("is corrupt"), "{err}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), corrupt);
    }
}

#[tokio::test]
async fn local_api_methods() {
    let e = env();
    e.th.add_mock_instance("lights", "");
    let stop = CancellationToken::new();
    let api = LocalApi::new(e.rt.clone(), stop.clone());
    let v = api.call("config/validate", Value::Null).await.unwrap();
    assert_eq!(v["valid"], true);
    let plan = api.call("config/plan", Value::Null).await.unwrap();
    assert_eq!(plan["actions"][0]["action"], "start");
    api.call("config/apply", Value::Null).await.unwrap();
    let q = api.call("endpoints/query", json!({"query": "kit", "interface": "power"})).await.unwrap();
    assert_eq!(q["routes"].as_array().unwrap().len(), 1);
    let d = api.call("message/dispatch", json!({"target": "Kitchen", "message": "power/turn-off"})).await.unwrap();
    assert_eq!(d["outcome"], "completed");
    let full = json!({"target": "Kitchen", "message": {"header": {"namespace": "port1/systems/zero/capability-interfaces/power", "name": "turn-on", "version": "1.0"}}});
    assert_eq!(api.call("message/dispatch", full).await.unwrap()["outcome"], "completed");
    let a = api.call("attributes/query", json!({"target": "Kitchen"})).await.unwrap();
    assert_eq!(a["attributes"]["power"], "on");
    let s = api.call("daemon/status", Value::Null).await.unwrap();
    assert_eq!(s["routes"], 2);
    assert_eq!(api.call("nope", Value::Null).await.unwrap_err().code, portos_jsonrpc::error_codes::METHOD_NOT_FOUND);
    std::fs::write(e.th.home.instances_dir().join("x.toml"), "nope").unwrap();
    let v = api.call("config/validate", Value::Null).await.unwrap();
    assert_eq!(v["valid"], false);
    let err = api.call("config/apply", Value::Null).await.unwrap_err();
    assert_eq!(err.kind(), Some("INVALID_CONFIG"));
    api.call("shutdown", Value::Null).await.unwrap();
    assert!(stop.is_cancelled());
    e.rt.shutdown().await;
}

#[tokio::test]
async fn ipc_serves_local_api() {
    let e = env();
    e.th.add_mock_instance("lights", "");
    e.rt.reconcile(None).await.unwrap();
    assert!(crate::ipc::connect(&e.th.home).await.unwrap().is_none());
    let stop = CancellationToken::new();
    let server = crate::ipc::serve(&e.th.home, LocalApi::new(e.rt.clone(), stop.clone()), stop.clone()).unwrap();
    for _ in 0..3 {
        let client = crate::ipc::connect(&e.th.home).await.unwrap().expect("daemon reachable");
        let s = client.request("daemon/status", Value::Null, Some(Duration::from_secs(5))).await.unwrap();
        assert_eq!(s["routes"], 2);
        client.close().await;
    }
    // A second server for the same home is refused.
    assert!(crate::ipc::serve(&e.th.home, LocalApi::new(e.rt.clone(), stop.clone()), stop.clone()).is_err() || cfg!(unix));
    stop.cancel();
    server.await.unwrap();
    e.rt.shutdown().await;
}

/// The local API closes a connection from another user unread, so a
/// loosened socket mode does not open the daemon to them (test plan §12:
/// local socket permissions and peer identity). The listener's own peer
/// credentials are checked by `ipc_serves_local_api` and the broker test.
#[cfg(unix)]
#[tokio::test]
async fn ipc_refuses_a_peer_of_another_user() {
    use crate::ipc::PeerInfo;
    let e = env();
    let stop = CancellationToken::new();
    let tracked: Arc<std::sync::Mutex<tokio::task::JoinSet<()>>> = Arc::default();
    let on = crate::ipc::api_connections(LocalApi::new(e.rt.clone(), stop.clone()), stop.clone(), tracked.clone());
    let who = |uid: Option<u32>| PeerInfo { uid, pid: Some(4242), owner_uid: Some(1000) };
    for (info, served) in [(who(Some(1000)), true), (who(Some(0)), true), (who(Some(1001)), false), (who(None), false)] {
        let (client, server) = tokio::io::duplex(64 * 1024);
        on(Box::new(server), info.clone());
        let (r, w) = tokio::io::split(client);
        let peer = portos_jsonrpc::Peer::spawn(r, w, "client", Arc::new(portos_jsonrpc::NoopHandler), portos_jsonrpc::Limits::default());
        let reply = peer.request("daemon/status", Value::Null, Some(Duration::from_secs(5))).await;
        assert_eq!(reply.is_ok(), served, "{info:?}: {reply:?}");
        peer.close().await;
    }
    stop.cancel();
    let mut set = std::mem::take(&mut *tracked.lock().unwrap());
    while set.join_next().await.is_some() {}
    e.rt.shutdown().await;
}

/// M01: `daemon/stop` always gets its reply, even though it cancels the
/// server, and the server still ends with an idle client connected.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn daemon_stop_always_replies_before_the_server_ends() {
    let e = env();
    for round in 0..30 {
        let stop = CancellationToken::new();
        // On Windows the last round's unused pipe instance closes once the
        // I/O driver sees its cancelled connect, a moment after that server
        // ended; until then a new first instance of the name is refused.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let server = loop {
            match crate::ipc::serve(&e.th.home, LocalApi::new(e.rt.clone(), stop.clone()), stop.clone()) {
                Ok(server) => break server,
                Err(err) if round > 0 && std::time::Instant::now() < deadline => {
                    tracing::debug!(%err, "pipe still held; retrying");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(err) => panic!("round {round}: cannot serve: {err}"),
            }
        };
        // An idle client holds the server for at most the grace period.
        let idle = if round == 0 { crate::ipc::connect(&e.th.home).await.unwrap() } else { None };
        let client = crate::ipc::connect(&e.th.home).await.unwrap().expect("daemon reachable");
        let reply = client.request("daemon/stop", Value::Null, Some(Duration::from_secs(5))).await;
        assert!(reply.is_ok(), "round {round}: {reply:?}");
        client.close().await;
        tokio::time::timeout(Duration::from_secs(10), server).await.expect("the server ended").unwrap();
        if let Some(idle) = idle {
            idle.close().await;
        }
    }
    e.rt.shutdown().await;
}

#[tokio::test]
async fn config_watcher_applies_changes() {
    let e = env();
    e.rt.reconcile(None).await.unwrap();
    let stop = CancellationToken::new();
    let task = crate::watch_config(e.rt.clone(), Duration::from_millis(50), stop.clone());
    e.th.add_mock_instance("lights", "");
    let rt = e.rt.clone();
    eventually("watcher reconcile", || {
        let rt = rt.clone();
        async move { rt.routes().await.len() == 2 }
    })
    .await;
    stop.cancel();
    task.await.unwrap();
    e.rt.shutdown().await;
}

async fn power(rt: &Arc<Runtime>, target: &str) -> Value {
    rt.resolve(target).await.unwrap().attributes["power"].clone()
}

/// F01: with no instances the runtime is ready and starts nothing.
#[tokio::test]
async fn f01_empty_config_is_ready_without_workers() {
    let e = env();
    let report = e.rt.reconcile(None).await.unwrap();
    assert!(report.all_ok(), "{report:?}");
    assert!(e.rt.instances().await.is_empty());
    assert_eq!(e.rt.routes().await, [] as [portos_domain::Route; 0]);
    assert_eq!(e.spawner.spawns(), 0);
    e.rt.shutdown().await;
}

/// F03: two instances of one plugin get their own routes, data directories
/// and state; a command to one never reaches the other.
#[tokio::test]
async fn f03_instances_of_one_plugin_are_isolated() {
    let e = env();
    e.th.add_mock_instance("a", "").add_mock_instance("b", "");
    e.rt.reconcile(None).await.unwrap();
    assert_eq!(e.spawner.spawns(), 2);
    let a = e.rt.resolve("a/kitchen").await.unwrap();
    let b = e.rt.resolve("b/kitchen").await.unwrap();
    assert_ne!(a.local_route_id, b.local_route_id);

    let r = e.rt.dispatch("a/kitchen", off(), json!({}), Origin::Local, None).await.unwrap();
    assert_eq!((r.outcome, r.route.instance_id.as_str()), (Outcome::Completed, "a"));
    let rt = e.rt.clone();
    eventually("a/kitchen off", || {
        let rt = rt.clone();
        async move { power(&rt, "a/kitchen").await == "off" }
    })
    .await;
    assert_eq!(power(&e.rt, "b/kitchen").await, "on");
    assert!(e.th.home.instance_data_dir("a").join("state.json").is_file());
    assert!(!e.th.home.instance_data_dir("b").join("state.json").exists());
    e.rt.shutdown().await;
}

/// F05: re-enabling an instance brings back the same route IDs, and the data
/// it kept while disabled.
#[tokio::test]
async fn f05_reenabled_instance_keeps_route_ids_and_data() {
    let e = env();
    e.th.add_mock_instance("lights", "");
    e.rt.reconcile(None).await.unwrap();
    let before: Vec<String> = e.rt.routes().await.into_iter().map(|r| r.local_route_id).collect();
    e.rt.dispatch("kitchen", off(), json!({}), Origin::Local, None).await.unwrap();

    e.th.add_mock_instance("lights", "enabled = false\n");
    e.rt.reconcile(None).await.unwrap();
    assert_eq!(e.rt.routes().await, [] as [portos_domain::Route; 0]);
    let err = e.rt.dispatch("kitchen", off(), json!({}), Origin::Local, None).await.unwrap_err();
    assert_eq!(err.kind(), Some("NOT_FOUND"));
    assert!(e.th.home.instance_data_dir("lights").join("state.json").is_file());

    e.th.add_mock_instance("lights", "");
    e.rt.reconcile(None).await.unwrap();
    let after: Vec<String> = e.rt.routes().await.into_iter().map(|r| r.local_route_id).collect();
    assert_eq!(before, after);
    assert_eq!(power(&e.rt, "kitchen").await, "off");
    assert_eq!(e.spawner.spawns(), 2);
    e.rt.shutdown().await;
}

/// Installs a copy of the mock light release as `version`.
fn install_mock_version(th: &TestHome, version: &str) {
    let from = th.home.plugin_dir("mock-light", "0.1.0");
    let to = th.home.plugin_dir("mock-light", version);
    std::fs::create_dir_all(to.join("bin")).unwrap();
    for entry in walk(&from) {
        let rel = entry.strip_prefix(&from).unwrap();
        std::fs::copy(&entry, to.join(rel)).unwrap();
    }
    let manifest = to.join("plugin.toml");
    let text = std::fs::read_to_string(&manifest).unwrap().replace("version = \"0.1.0\"", &format!("version = \"{version}\""));
    std::fs::write(manifest, text).unwrap();
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() { out.extend(walk(&path)) } else { out.push(path) }
    }
    out
}

fn pin_version(th: &TestHome, version: &str, extra_toml: &str) {
    let body = format!("schema_version = 1\n[instance]\nid = \"lights\"\nplugin = \"mock-light\"\nversion = \"{version}\"\n{extra_toml}");
    std::fs::write(th.home.instances_dir().join("lights.toml"), body).unwrap();
}

/// F09: upgrading an instance's plugin replaces the worker and keeps its
/// data and route IDs; an upgrade that fails to start is an explicit
/// degraded state with the data intact; a missing release keeps the
/// last accepted state running.
#[tokio::test]
async fn f09_upgrades_keep_data_and_fail_explicitly() {
    let e = env();
    install_mock_version(&e.th, "0.2.0");
    e.th.add_mock_instance("lights", "");
    e.rt.reconcile(None).await.unwrap();
    let ids: Vec<String> = e.rt.routes().await.into_iter().map(|r| r.local_route_id).collect();
    e.rt.dispatch("kitchen", off(), json!({}), Origin::Local, None).await.unwrap();

    pin_version(&e.th, "0.2.0", "");
    let r = e.rt.reconcile(None).await.unwrap();
    assert!(matches!(r.results[0].action, Action::Replace { .. }), "{r:?}");
    assert_eq!(e.rt.instances().await[0].status, InstanceStatus::Ready);
    assert_eq!(e.rt.routes().await.into_iter().map(|r| r.local_route_id).collect::<Vec<_>>(), ids);
    assert_eq!(power(&e.rt, "kitchen").await, "off");

    // Not installed: the configuration is invalid and 0.2.0 keeps running.
    pin_version(&e.th, "0.3.0", "");
    assert!(e.rt.reconcile(None).await.is_err());
    assert_eq!(e.rt.instances().await[0].status, InstanceStatus::Ready);
    assert_eq!(e.spawner.spawns(), 2);

    // Installed but failing to start: degraded with the reason, data kept.
    install_mock_version(&e.th, "0.3.0");
    pin_version(&e.th, "0.3.0", "[config]\nfail_start = true\n");
    let r = e.rt.reconcile(None).await.unwrap();
    assert!(!r.all_ok());
    let info = &e.rt.instances().await[0];
    assert_eq!(info.status, InstanceStatus::Degraded);
    assert!(info.last_error.as_deref().unwrap().contains("fail_start"));
    assert!(e.th.home.instance_data_dir("lights").join("state.json").is_file());
    e.rt.shutdown().await;
}

/// F22: a slow worker does not hold up another instance, and stopping the
/// runtime ends its command instead of waiting for it (F23).
#[tokio::test]
async fn f22_a_slow_worker_does_not_block_others() {
    let e = env();
    e.th.add_mock_instance("slow", "[config]\ndispatch_delay_ms = 60000\n").add_mock_instance("fast", "");
    e.rt.reconcile(None).await.unwrap();
    let rt = e.rt.clone();
    let slow = tokio::spawn(async move { rt.dispatch("slow/kitchen", off(), json!({}), Origin::Local, None).await });
    let r = e.rt.dispatch("fast/kitchen", off(), json!({}), Origin::Local, Some(5000)).await.unwrap();
    assert_eq!(r.outcome, Outcome::Completed);
    assert!(!slow.is_finished());
    tokio::time::timeout(Duration::from_secs(10), e.rt.shutdown()).await.expect("shutdown is bounded");
    let err = tokio::time::timeout(Duration::from_secs(10), slow).await.expect("the slow command ends").unwrap().unwrap_err();
    assert_eq!(err.kind(), Some("OUTCOME_UNKNOWN"), "{err}");
}

/// F31: a command queued behind another on the same route is checked again
/// when its turn comes. If the instance was replaced or the route removed
/// meanwhile, it never goes to the old worker: it runs on the new one or
/// fails with a retry-safe error, while the command that was in flight is
/// `OUTCOME_UNKNOWN`.
#[tokio::test]
async fn f31_a_queued_command_never_reaches_a_replaced_worker() {
    let e = env();
    for change in [
        "[config]
dispatch_delay_ms = 0
",
        "enabled = false
",
    ] {
        e.th.add_mock_instance(
            "lights",
            "[config]
dispatch_delay_ms = 60000
",
        );
        e.rt.reconcile(None).await.unwrap();
        let route = e.rt.resolve("kitchen").await.unwrap().local_route_id;
        let send = || {
            let rt = e.rt.clone();
            tokio::spawn(async move { rt.dispatch("kitchen", off(), json!({}), Origin::Local, None).await })
        };
        let (first, second) = (send(), send());
        // Both commands hold the route's lane: one is in the worker, one waits.
        let lane = e.rt.lane(&route);
        eventually("both commands on the lane", || {
            let n = Arc::strong_count(&lane);
            async move { n == 4 }
        })
        .await;
        drop(lane);

        e.th.add_mock_instance("lights", change);
        e.rt.reconcile(None).await.unwrap();
        let kinds: Vec<Option<String>> = [first.await.unwrap(), second.await.unwrap()]
            .into_iter()
            .map(|r| r.err().map(|e| e.kind().unwrap_or("untyped").to_owned()))
            .collect();
        let unknown = kinds.iter().filter(|k| k.as_deref() == Some("OUTCOME_UNKNOWN")).count();
        assert_eq!(unknown, 1, "{change:?}: {kinds:?}");
        let queued = kinds.iter().find(|k| k.as_deref() != Some("OUTCOME_UNKNOWN")).unwrap();
        assert!(matches!(queued.as_deref(), None | Some("UNAVAILABLE" | "NOT_FOUND")), "{change:?}: {kinds:?}");
    }
    e.rt.shutdown().await;
}

/// F08: a restarted runtime on the same home comes back with the same
/// installation ID, route IDs and device state, without provisioning.
#[tokio::test]
async fn f08_a_restart_keeps_identity_routes_and_state() {
    let e = env();
    e.th.add_mock_instance("lights", "");
    e.rt.reconcile(None).await.unwrap();
    e.rt.dispatch("kitchen", off(), json!({}), Origin::Local, None).await.unwrap();
    let ids = |routes: Vec<portos_domain::Route>| routes.into_iter().map(|r| r.local_route_id).collect::<Vec<_>>();
    let before = (e.rt.installation_id().to_owned(), ids(e.rt.routes().await));
    e.rt.shutdown().await;

    let spawner = Arc::new(InMemorySpawner::default());
    let deps = RuntimeDeps {
        media: None,
        spawner: spawner.clone(),
        secrets: Arc::new(FileSecrets::new(&e.th.home)),
        ids: Arc::new(UuidIds),
        load: Arc::new(load_snapshot),
    };
    let rt = Runtime::open(e.th.home.clone(), deps).unwrap();
    assert!(rt.reconcile(None).await.unwrap().all_ok());
    assert_eq!((rt.installation_id().to_owned(), ids(rt.routes().await)), before);
    assert_eq!(power(&rt, "kitchen").await, "off");
    assert_eq!(spawner.spawns(), 1);
    rt.shutdown().await;
}

/// F06: a burst of edits is applied once, as its final state: the watcher
/// waits until the files stop changing, so no intermediate revision starts
/// a worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn f06_an_edit_burst_starts_one_worker_with_the_final_config() {
    let e = env();
    e.rt.reconcile(None).await.unwrap();
    let stop = CancellationToken::new();
    let task = crate::watch_config(e.rt.clone(), Duration::from_millis(300), stop.clone());
    // The burst spans several scans, with edits about 10 ms apart, so a
    // watcher that applied the first change it saw would start a worker
    // with an intermediate revision. It runs on its own OS thread: a busy
    // tokio worker must not open a gap as long as the 300 ms quiet period.
    let file = e.th.home.instances_dir().join("lights.toml");
    tokio::task::spawn_blocking(move || {
        for n in 0..40 {
            let body = format!(
                "schema_version = 1\n[instance]\nid = \"lights\"\nplugin = \"mock-light\"\nversion = \"0.1.0\"\n\
                 [config]\nlights = [{{id = \"porch\", name = \"Porch {n}\"}}]\n"
            );
            std::fs::write(&file, body).unwrap();
            std::thread::sleep(Duration::from_millis(10));
        }
    })
    .await
    .unwrap();
    let rt = e.rt.clone();
    eventually("the final revision", || {
        let rt = rt.clone();
        async move { rt.routes().await.first().is_some_and(|r| r.display_name == "Porch 39") }
    })
    .await;
    assert_eq!(e.spawner.spawns(), 1);
    stop.cancel();
    task.await.unwrap();
    e.rt.shutdown().await;
}

/// F21: events from a replaced worker generation are ignored: a late
/// attribute change does not touch the new generation's state, and a late
/// exit does not mark the running instance degraded or restart it.
#[tokio::test]
async fn f21_events_from_an_old_generation_are_ignored() {
    let e = env();
    e.th.add_mock_instance("lights", "");
    e.rt.reconcile(None).await.unwrap();
    let old = e.rt.instances().await[0].generation_id.clone().unwrap();
    e.th.add_mock_instance("lights", "[config]\ndispatch_delay_ms = 0\n");
    e.rt.reconcile(None).await.unwrap();
    let current = e.rt.instances().await[0].generation_id.clone().unwrap();
    assert_ne!(old, current);

    let change = |generation: &str, native_id: &str| WorkerEvent::AttributesChanged {
        instance_id: "lights".into(),
        generation_id: generation.to_owned(),
        change: portos_domain::protocol::AttributesChanged {
            instance_id: "lights".into(),
            native_id: native_id.into(),
            revision: 100,
            attributes: serde_json::from_value(json!({"power": "off"})).unwrap(),
        },
    };
    e.rt.on_event(change(&old, "kitchen")).await;
    assert_eq!(power(&e.rt, "kitchen").await, "on");
    e.rt.on_event(change(&current, "kitchen")).await;
    assert_eq!(power(&e.rt, "kitchen").await, "off");

    e.rt.on_event(WorkerEvent::Exited { instance_id: "lights".into(), generation_id: old }).await;
    assert_eq!(e.rt.instances().await[0].status, InstanceStatus::Ready);
    assert_eq!(e.spawner.spawns(), 2);
    e.rt.shutdown().await;
}

/// Only instances shared with Port OS Cloud feed the device client:
/// their attribute changes are broadcast and their last known values are
/// in the snapshot; an unshared instance's never are.
#[tokio::test]
async fn only_shared_instances_report_attributes_to_the_cloud() {
    let e = env();
    e.th.add_mock_instance("private", "");
    e.th.add_mock_instance("shared", "[cloud]\npublish = true\n");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    let snapshot = e.rt.shared_snapshot().await;
    assert_eq!(snapshot.len(), 2, "{snapshot:?}");
    assert!(snapshot.iter().all(|s| s.route.contains(":shared:") && s.attributes["power"] == "on"), "{snapshot:?}");

    let mut changes = e.rt.subscribe_shared();
    let generation = |id: &str| {
        let rt = e.rt.clone();
        let id = id.to_owned();
        async move { rt.instances().await.into_iter().find(|i| i.id == id).and_then(|i| i.generation_id).unwrap() }
    };
    for id in ["private", "shared"] {
        e.rt.on_event(WorkerEvent::AttributesChanged {
            instance_id: id.into(),
            generation_id: generation(id).await,
            change: portos_domain::protocol::AttributesChanged {
                instance_id: id.into(),
                native_id: "kitchen".into(),
                revision: 100,
                attributes: serde_json::from_value(json!({"power": "off"})).unwrap(),
            },
        })
        .await;
    }
    let change = changes.try_recv().unwrap();
    assert!(change.route.ends_with(":shared:kitchen"), "{change:?}");
    assert_eq!(change.attributes["power"], "off");
    assert_eq!(change.interfaces, [format!("{}power", portos_domain::CAPABILITY_PREFIX)]);
    assert!(changes.try_recv().is_err(), "the unshared instance's change was broadcast");
    e.rt.shutdown().await;
}

/// Sharing an instance, or no longer sharing it, applies at once without
/// replacing its worker, and a newly shared instance's state goes to the
/// cloud connection straight away.
#[tokio::test]
async fn publishing_an_instance_keeps_its_worker() {
    let e = env();
    e.th.add_mock_instance("lights", "");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    let generation = e.rt.instances().await[0].generation_id.clone();
    let mut changes = e.rt.subscribe_shared();
    let cloud = |e: &Env| {
        let rt = e.rt.clone();
        async move { rt.dispatch("kitchen", off(), json!({}), Origin::Cloud, None).await.map(|_| ()).map_err(|e| e.message) }
    };
    set_device_client(&e, true);

    e.th.add_mock_instance("lights", "[cloud]\npublish = true\n");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    assert_eq!(e.rt.instances().await[0].generation_id, generation, "sharing replaced the worker");
    let mut routes: Vec<String> = [changes.try_recv().unwrap(), changes.try_recv().unwrap()].into_iter().map(|c| c.route).collect();
    routes.sort();
    assert!(routes[0].ends_with(":lights:kitchen") && routes[1].ends_with(":lights:living-room"), "{routes:?}");
    cloud(&e).await.unwrap();

    e.th.add_mock_instance("lights", "");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    assert_eq!(e.rt.instances().await[0].generation_id, generation);
    assert!(cloud(&e).await.unwrap_err().contains("not shared"));
    assert_eq!(e.rt.shared_snapshot().await, []);
    assert_eq!(e.spawner.spawns(), 1);
    e.rt.shutdown().await;
}

/// `message/publish` from a worker: refused for an instance that is not
/// shared, and refused, not kept, while this runtime holds no cloud
/// connection to deliver it.
#[tokio::test]
async fn a_published_event_needs_a_shared_instance_and_a_connection() {
    let e = env();
    e.th.add_mock_instance("private", "[config]\nevent_on_dispatch = \"power/changed\"\n");
    e.th.add_mock_instance("shared", "[cloud]\npublish = true\n[config]\nevent_on_dispatch = \"power/changed\"\n");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    let err = e.rt.dispatch("private/kitchen", off(), json!({}), Origin::Local, None).await.unwrap_err();
    assert_eq!(err.data.as_ref().unwrap()["reason"], "NOT_SHARED", "{err:?}");
    let err = e.rt.dispatch("shared/kitchen", off(), json!({}), Origin::Local, None).await.unwrap_err();
    assert_eq!((err.kind(), err.data.as_ref().unwrap()["reason"].as_str()), (Some("UNAVAILABLE"), Some("NOT_CONNECTED")), "{err:?}");
    let err = e.rt.publish_event("shared", "porch", "power/changed".into(), json!({})).await.unwrap_err();
    assert_eq!(err.kind(), Some("NOT_FOUND"));
    e.rt.shutdown().await;
}

/// `lifecycle.mode = "on-demand"` (architecture plan §6): started once to
/// learn its routes, stopped when idle with its routes still listed, started
/// again by a command, and not started by a reconcile while its cached
/// routes match its configuration.
#[tokio::test]
async fn an_on_demand_instance_runs_only_while_it_is_used() {
    let e = env();
    e.th.add_mock_instance("lights", "[lifecycle]\nmode = \"on-demand\"\n");
    let status = |rt: Arc<Runtime>| async move { rt.instances().await[0].status };
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    assert_eq!((status(e.rt.clone()).await, e.spawner.spawns()), (InstanceStatus::Ready, 1));

    e.rt.stop_idle(Some(Duration::ZERO)).await;
    assert_eq!(status(e.rt.clone()).await, InstanceStatus::Idle);
    let routes = e.rt.routes().await;
    assert_eq!(routes.len(), 2, "{routes:?}");
    assert!(routes.iter().all(|r| r.availability == Availability::Ready), "{routes:?}");
    // A reconcile lists it from the cache instead of starting it.
    let report = e.rt.reconcile(None).await.unwrap();
    assert!(report.results.iter().all(|r| !r.action.is_change()), "{report:?}");
    assert_eq!((status(e.rt.clone()).await, e.spawner.spawns()), (InstanceStatus::Idle, 1));

    // A command starts it and runs.
    let report = e.rt.dispatch("lights/kitchen", off(), json!({}), Origin::Local, None).await.unwrap();
    assert_eq!(report.outcome, Outcome::Completed);
    assert_eq!((status(e.rt.clone()).await, e.spawner.spawns()), (InstanceStatus::Ready, 2));
    // It is not idle right after a command.
    e.rt.stop_idle(Some(Duration::from_secs(60))).await;
    assert_eq!(status(e.rt.clone()).await, InstanceStatus::Ready);
    e.rt.stop_idle(Some(Duration::ZERO)).await;
    assert_eq!(status(e.rt.clone()).await, InstanceStatus::Idle);
    // A query wakes it too, and the last values were kept.
    let (_, attrs) = e.rt.query_attributes("lights/kitchen").await.unwrap();
    assert_eq!(attrs["power"], "off");
    assert_eq!(e.spawner.spawns(), 3);

    // Another configuration means other routes: it is started to learn them.
    e.rt.stop_idle(Some(Duration::ZERO)).await;
    e.th.add_mock_instance("lights", "[lifecycle]\nmode = \"on-demand\"\n[config]\ndispatch_delay_ms = 0\n");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    assert_eq!((status(e.rt.clone()).await, e.spawner.spawns()), (InstanceStatus::Ready, 4));
    // And once it is `always`, an idle stop leaves it alone.
    e.th.add_mock_instance("lights", "");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    e.rt.stop_idle(Some(Duration::ZERO)).await;
    assert_eq!(status(e.rt.clone()).await, InstanceStatus::Ready);
    e.rt.shutdown().await;
}

/// `lifecycle.idle_timeout_seconds` sets how long an `on-demand` instance
/// runs without a command, and changing it does not replace the worker.
#[tokio::test]
async fn an_on_demand_instance_stops_after_its_own_idle_time() {
    let e = env();
    e.th.add_mock_instance("lights", "[lifecycle]\nmode = \"on-demand\"\nidle_timeout_seconds = 3600\n");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    let status = |rt: Arc<Runtime>| async move { rt.instances().await[0].status };
    let unused_for = |secs: u64| {
        let rt = e.rt.clone();
        async move {
            let mut records = rt.records.write().await;
            let r = records.get_mut("lights").unwrap();
            r.last_used = Instant::now().checked_sub(Duration::from_secs(secs)).unwrap();
        }
    };
    unused_for(IDLE_TIMEOUT.as_secs() + 1).await;
    e.rt.stop_idle(None).await;
    assert_eq!(status(e.rt.clone()).await, InstanceStatus::Ready, "an hour, not the default");

    e.th.add_mock_instance("lights", "[lifecycle]\nmode = \"on-demand\"\nidle_timeout_seconds = 60\n");
    let report = e.rt.reconcile(None).await.unwrap();
    assert!(report.results.iter().all(|r| !r.action.is_change()), "the worker is kept: {report:?}");
    unused_for(30).await;
    e.rt.stop_idle(None).await;
    assert_eq!(status(e.rt.clone()).await, InstanceStatus::Ready);
    unused_for(61).await;
    e.rt.stop_idle(None).await;
    assert_eq!((status(e.rt.clone()).await, e.spawner.spawns()), (InstanceStatus::Idle, 1));
    e.rt.shutdown().await;
}

/// Pins the mock worker's digest in its manifest; returns the worker path.
fn pin_worker_digest(th: &TestHome) -> std::path::PathBuf {
    let pdir = th.home.plugin_dir("mock-light", "0.1.0");
    let exe = format!("bin/portos-mock-light-worker{}", std::env::consts::EXE_SUFFIX);
    let digest = portos_config::artifact_digest(&pdir.join(&exe)).unwrap();
    let manifest = pdir.join("plugin.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, format!("{text}\n[artifacts]\n\"{exe}\" = \"{digest}\"\n")).unwrap();
    pdir.join(exe)
}

fn tamper(file: &std::path::Path) {
    let mut bytes = std::fs::read(file).unwrap();
    bytes.push(0);
    std::fs::write(file, bytes).unwrap();
}

/// F32: tampering with an installed plugin is caught before execution: the
/// running worker keeps serving (last known good), and a fresh runtime on
/// the home refuses to start the instance.
#[tokio::test]
async fn f32_a_tampered_plugin_never_runs_and_the_known_good_one_keeps_serving() {
    let e = env();
    let worker = pin_worker_digest(&e.th);
    e.th.add_mock_instance("lights", "");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());

    tamper(&worker);
    let issues = e.rt.reconcile(None).await.unwrap_err();
    assert!(issues.to_string().contains("digest mismatch"), "{issues}");
    assert_eq!(e.rt.instances().await[0].status, InstanceStatus::Ready);
    assert_eq!(e.rt.dispatch("kitchen", off(), json!({}), Origin::Local, None).await.unwrap().outcome, Outcome::Completed);
    assert_eq!(e.spawner.spawns(), 1);
    e.rt.shutdown().await;

    let spawner = Arc::new(InMemorySpawner::default());
    let deps = RuntimeDeps {
        media: None,
        spawner: spawner.clone(),
        secrets: Arc::new(FileSecrets::new(&e.th.home)),
        ids: Arc::new(UuidIds),
        load: Arc::new(load_snapshot),
    };
    let rt = Runtime::open(e.th.home.clone(), deps).unwrap();
    assert!(rt.reconcile(None).await.is_err());
    assert_eq!(spawner.spawns(), 0);
    rt.shutdown().await;
}

/// F32: a worker that crashes after its release was tampered with is not
/// restarted from the changed files; the instance is degraded instead.
#[tokio::test]
async fn f32_a_crash_never_restarts_a_tampered_plugin() {
    let e = env();
    let worker = pin_worker_digest(&e.th);
    e.th.add_mock_instance("lights", "[config]\nexit_on_dispatch = true\n");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    tamper(&worker);
    let err = e.rt.dispatch("kitchen", off(), json!({}), Origin::Local, Some(2000)).await.unwrap_err();
    assert_eq!(err.kind(), Some("OUTCOME_UNKNOWN"), "{err}");
    let rt = e.rt.clone();
    eventually("the restart refused", || {
        let rt = rt.clone();
        async move {
            let info = rt.instances().await.remove(0);
            info.status == InstanceStatus::Degraded && info.last_error.is_some_and(|m| m.contains("changed on disk"))
        }
    })
    .await;
    assert_eq!(e.spawner.spawns(), 1);
    e.rt.shutdown().await;
}

/// F04: each kind of bad edit (TOML syntax, a schema violation, a second
/// file claiming the same instance ID) is rejected with the last accepted
/// state still running; the next valid edit replaces the worker once.
#[tokio::test]
async fn f04_bad_edits_keep_the_last_good_state_and_a_good_one_replaces_once() {
    let e = env();
    e.th.add_mock_instance("lights", "");
    e.rt.reconcile(None).await.unwrap();
    let gen1 = e.rt.instances().await[0].generation_id.clone();
    let dir = e.th.home.instances_dir();
    let bad = [
        ("lights.toml", "schema_version = 1\n[instance\nid = \"lights\"\n"),
        (
            "lights.toml",
            "schema_version = 1\n[instance]\nid = \"lights\"\nplugin = \"mock-light\"\nversion = \"0.1.0\"\n[config]\nwatts = 60\n",
        ),
        ("copy.toml", "schema_version = 1\n[instance]\nid = \"lights\"\nplugin = \"mock-light\"\nversion = \"0.1.0\"\n"),
    ];
    for (file, text) in bad {
        let good = std::fs::read_to_string(dir.join("lights.toml")).unwrap();
        std::fs::write(dir.join(file), text).unwrap();
        assert!(e.rt.reconcile(None).await.is_err(), "{file}: {text:?} was accepted");
        assert_eq!(e.rt.instances().await[0].generation_id, gen1, "{text:?}");
        assert_eq!(e.rt.dispatch("kitchen", off(), json!({}), Origin::Local, None).await.unwrap().outcome, Outcome::Completed);
        if file == "copy.toml" {
            std::fs::remove_file(dir.join(file)).unwrap();
        } else {
            std::fs::write(dir.join(file), good).unwrap();
        }
    }
    assert_eq!(e.spawner.spawns(), 1);

    e.th.add_mock_instance("lights", "[config]\nlights = [{id = \"porch\", name = \"Porch\"}]\n");
    let r = e.rt.reconcile(None).await.unwrap();
    assert_eq!(r.results.iter().filter(|s| s.action.is_change()).count(), 1);
    assert_eq!(e.spawner.spawns(), 2);
    e.rt.shutdown().await;
}

fn cloud(e: &Env) -> crate::cloud::CloudDispatch {
    crate::cloud::CloudDispatch(e.rt.clone())
}

/// Sets `[device_client] enabled` in the home's config.
fn set_device_client(e: &Env, enabled: bool) {
    let cfg = e.th.home.config_file();
    let text = std::fs::read_to_string(&cfg).unwrap();
    let start = text.find("[device_client]").unwrap();
    let key = start + text[start..].find("enabled = ").unwrap();
    let end = key + text[key..].find('\n').unwrap();
    std::fs::write(&cfg, format!("{}enabled = {enabled}{}", &text[..key], &text[end..])).unwrap();
}

/// A bad edit to `portos.toml` keeps the accepted `[device_client]`, like
/// everything else: the cloud connection follows the configuration the
/// runtime applies, not the file.
#[tokio::test]
async fn the_device_client_settings_are_the_accepted_ones() {
    let e = env();
    set_device_client(&e, true);
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    let cfg = e.th.home.config_file();
    let good = std::fs::read_to_string(&cfg).unwrap();
    std::fs::write(&cfg, format!("{good}\n[device_client\n")).unwrap();
    assert!(e.rt.reconcile(None).await.is_err());
    assert!(e.rt.device_client().await.unwrap().enabled);
    std::fs::write(&cfg, good).unwrap();
    set_device_client(&e, false);
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    assert!(!e.rt.device_client().await.unwrap().enabled);
    e.rt.shutdown().await;
}

/// A daemon that starts with an invalid configuration runs the last one
/// accepted on its home, with nothing shared with Port OS Cloud, until the
/// configuration is fixed.
#[tokio::test]
async fn a_bad_configuration_at_start_runs_the_last_known_good_one_unshared() {
    let e = env();
    set_device_client(&e, true);
    e.th.add_mock_instance("lights", "[cloud]\npublish = true\n");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    e.rt.shutdown().await;
    // A bad edit while the daemon is stopped.
    e.th.add_mock_instance("lights", "[cloud]\npublish = true\n[config]\nno_such_setting = 1\n");

    let deps = RuntimeDeps {
        media: None,
        spawner: Arc::new(InMemorySpawner::default()),
        secrets: Arc::new(FileSecrets::new(&e.th.home)),
        ids: Arc::new(SequentialIds::default()),
        load: Arc::new(load_snapshot),
    };
    let rt = Runtime::open(e.th.home.clone(), deps).unwrap();
    assert!(rt.reconcile(None).await.is_err());
    assert!(rt.reconcile_last_known_good().await.unwrap().unwrap().all_ok());
    assert!(rt.running_last_known_good());
    assert_eq!(rt.status().await["lastKnownGood"], true);
    assert_eq!(rt.instances().await[0].status, InstanceStatus::Ready);
    assert!(rt.dispatch("lights/kitchen", off(), json!({}), Origin::Local, None).await.is_ok());
    // Nothing is shared from it.
    assert!(!rt.device_client().await.unwrap().enabled);
    assert_eq!(rt.shared_snapshot().await, []);
    let route = rt.resolve("lights/kitchen").await.unwrap().local_route_id;
    let err = rt.dispatch(&route, off(), json!({}), Origin::Cloud, None).await.unwrap_err();
    assert_eq!(err.kind(), Some("DENIED"));

    // Fixed: the configuration as written applies again.
    e.th.add_mock_instance("lights", "[cloud]\npublish = true\n");
    assert!(rt.reconcile(None).await.unwrap().all_ok());
    assert!(!rt.running_last_known_good());
    assert!(rt.device_client().await.unwrap().enabled);
    rt.shutdown().await;
}

/// F15: a remote command reaches only a published instance, by local route
/// ID, and remote desktop control needs `[desktop] remote_control`; local
/// control works whatever the cloud settings are.
#[tokio::test]
async fn f15_remote_commands_follow_local_policy() {
    use portos_cloud::LocalDispatch;
    let e = env();
    e.th.add_mock_instance("lights", "");
    e.rt.reconcile(None).await.unwrap();
    let route = e.rt.resolve("kitchen").await.unwrap().local_route_id;
    let err = cloud(&e).dispatch(&route, "power/turn-off", json!({})).await.unwrap_err();
    assert_eq!(err.kind(), Some("DENIED"));
    assert!(err.message.contains("not shared"), "{}", err.message);
    assert_eq!(power(&e.rt, "kitchen").await, "on", "a denied command does nothing");
    e.rt.dispatch(&route, off(), json!({}), Origin::Local, None).await.unwrap();

    e.th.add_mock_instance("lights", "[cloud]\npublish = true\n");
    e.rt.reconcile(None).await.unwrap();
    // Published, but the device client is off (the default).
    let err = cloud(&e).dispatch(&route, "power/turn-on", json!({})).await.unwrap_err();
    assert!(err.message.contains("[device_client] enabled"), "{}", err.message);
    set_device_client(&e, true);
    e.rt.reconcile(None).await.unwrap();
    let report = cloud(&e).dispatch(&route, "power/turn-on", json!({})).await.unwrap();
    assert_eq!(report["outcome"], json!(Outcome::Completed));
    assert_eq!(report["route"]["localRouteId"], json!(route));
    assert_eq!(power(&e.rt, "kitchen").await, "on");
    // Only the opaque route ID: a name could point at another route later.
    for other in ["kitchen", "lights/kitchen", "Kitchen"] {
        let err = cloud(&e).dispatch(other, "power/turn-off", json!({})).await.unwrap_err();
        assert_eq!(err.kind(), Some("NOT_FOUND"), "{other}");
    }
    let err = cloud(&e).dispatch(&route, "not a message", json!({})).await.unwrap_err();
    assert_eq!(err.code, portos_jsonrpc::error_codes::INVALID_PARAMS);

    // A desktop plugin also needs remote control turned on.
    let manifest = e.th.home.plugin_dir("mock-light", "0.1.0").join("plugin.toml");
    let text = std::fs::read_to_string(&manifest).unwrap().replace("local_network = false", "local_network = false\ndesktop = true");
    std::fs::write(&manifest, text).unwrap();
    e.th.add_mock_instance("lights", "[cloud]\npublish = true\n[config]\ndispatch_delay_ms = 0\n");
    e.rt.reconcile(None).await.unwrap();
    let route = e.rt.resolve("kitchen").await.unwrap().local_route_id;
    let err = cloud(&e).dispatch(&route, "power/turn-off", json!({})).await.unwrap_err();
    assert!(err.message.contains("remote computer control is turned off"), "{}", err.message);
    let cfg = e.th.home.config_file();
    let text = std::fs::read_to_string(&cfg).unwrap().replace("remote_control = false", "remote_control = true");
    std::fs::write(&cfg, text).unwrap();
    e.rt.reconcile(None).await.unwrap();
    cloud(&e).dispatch(&route, "power/turn-off", json!({})).await.unwrap();
    assert_eq!(power(&e.rt, "kitchen").await, "off");
    e.rt.shutdown().await;
}

/// F12: local and remote commands for one route share its lane: one runs,
/// the other waits its turn, whichever origin it came from.
#[tokio::test]
async fn f12_local_and_remote_commands_to_one_route_are_serialized() {
    use portos_cloud::LocalDispatch;
    let e = env();
    e.th.add_mock_instance("lights", "[cloud]\npublish = true\n[config]\ndispatch_delay_ms = 60000\n");
    set_device_client(&e, true);
    e.rt.reconcile(None).await.unwrap();
    let route = e.rt.resolve("kitchen").await.unwrap().local_route_id;
    let remote = {
        let (c, route) = (cloud(&e), route.clone());
        tokio::spawn(async move { c.dispatch(&route, "power/turn-off", json!({})).await })
    };
    let lane = e.rt.lane(&route);
    let on_lane = |n: usize| {
        let lane = lane.clone();
        // The runtime's map, `lane`, this clone, and one per command.
        move || {
            let count = Arc::strong_count(&lane);
            async move { count == 3 + n }
        }
    };
    eventually("the remote command on the lane", on_lane(1)).await;
    let local = {
        let (rt, route) = (e.rt.clone(), route.clone());
        tokio::spawn(async move { rt.dispatch(&route, off(), json!({}), Origin::Local, None).await })
    };
    eventually("both commands on the lane", on_lane(2)).await;
    assert!(!remote.is_finished() && !local.is_finished());
    drop(lane);
    tokio::time::timeout(Duration::from_secs(10), e.rt.shutdown()).await.expect("shutdown is bounded");
    let err = remote.await.unwrap().unwrap_err();
    assert_eq!(err.kind(), Some("OUTCOME_UNKNOWN"), "the remote command was in the worker: {err}");
    let err = local.await.unwrap().unwrap_err();
    assert_ne!(err.kind(), Some("OUTCOME_UNKNOWN"), "the local command never reached the worker: {err}");
}

/// F15: `cloud/publication/update` shares an instance or stops sharing it.
/// On a running instance it applies before returning, so a remote command
/// right after unpublishing is already refused; local control is unchanged.
#[tokio::test]
async fn f15_unpublishing_takes_effect_before_the_call_returns() {
    use portos_cloud::LocalDispatch;
    let e = env();
    e.th.add_mock_instance("lights", "# my lights\n");
    set_device_client(&e, true);
    e.rt.reconcile(None).await.unwrap();
    let api = LocalApi::new(e.rt.clone(), CancellationToken::new());
    let route = e.rt.resolve("kitchen").await.unwrap().local_route_id;
    let publish = |on: bool| api.call("cloud/publication/update", json!({"instance": "lights", "publish": on}));

    let v = publish(true).await.unwrap();
    assert_eq!(v, json!({"instance": "lights", "publish": true, "changed": true}));
    cloud(&e).dispatch(&route, "power/turn-off", json!({})).await.unwrap();
    assert_eq!(publish(true).await.unwrap()["changed"], false);

    assert_eq!(publish(false).await.unwrap()["changed"], true);
    let err = cloud(&e).dispatch(&route, "power/turn-on", json!({})).await.unwrap_err();
    assert!(err.message.contains("not shared"), "{}", err.message);
    e.rt.dispatch(&route, off(), json!({}), Origin::Local, None).await.unwrap();
    let file = std::fs::read_to_string(e.th.home.instances_dir().join("lights.toml")).unwrap();
    assert!(file.starts_with("schema_version = 1") && file.contains("# my lights"), "{file}");

    let err = api.call("cloud/publication/update", json!({"instance": "garage", "publish": true})).await.unwrap_err();
    assert_eq!(err.kind(), Some("NOT_FOUND"));
    let err = api.call("cloud/publication/update", json!({"instance": "lights"})).await.unwrap_err();
    assert_eq!(err.code, portos_jsonrpc::error_codes::INVALID_PARAMS);
    e.rt.shutdown().await;
}

/// `instances/disable`, `instances/enable` and `instances/restart`: the file
/// is edited in place and a daemon or app-server applies it at once; a
/// restart starts a new generation, also of a `manual` instance.
#[tokio::test]
async fn instances_are_disabled_enabled_and_restarted() {
    let e = env();
    e.th.add_mock_instance("lights", "# my lights\n");
    e.th.add_mock_instance("spare", "[lifecycle]\nmode = \"manual\"\n");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    let api = LocalApi::new(e.rt.clone(), CancellationToken::new());
    let call = |method: &'static str, id: &'static str| api.call(method, json!({"instance": id}));
    let info = |id: &'static str| {
        let rt = e.rt.clone();
        async move { rt.instances().await.into_iter().find(|i| i.id == id) }
    };

    // A one-shot runtime runs nothing for long, so it restarts nothing.
    assert_eq!(call("instances/restart", "lights").await.unwrap_err().kind(), Some("UNAVAILABLE"));
    // A daemon marks itself serving before it listens, before the cloud
    // connection is held: a client that connects in between is served.
    e.rt.mark_serving();
    assert!(!e.rt.connection().is_held());

    let before = info("lights").await.unwrap().generation_id;
    assert_eq!(call("instances/restart", "lights").await.unwrap(), json!({"instance": "lights"}));
    let after = info("lights").await.unwrap();
    assert_eq!(after.status, InstanceStatus::Ready);
    assert_ne!(after.generation_id, before, "a new generation");
    assert!(info("spare").await.is_none_or(|i| i.status != InstanceStatus::Ready), "manual is not started by apply");
    call("instances/restart", "spare").await.unwrap();
    assert_eq!(info("spare").await.unwrap().status, InstanceStatus::Ready, "a restart starts a manual instance");

    let v = call("instances/disable", "lights").await.unwrap();
    assert_eq!(v, json!({"instance": "lights", "enabled": false, "changed": true, "applied": true}));
    assert_ne!(info("lights").await.unwrap().status, InstanceStatus::Ready);
    assert!(e.rt.dispatch("lights/kitchen", off(), json!({}), Origin::Local, None).await.is_err(), "a disabled instance takes no command");
    let file = std::fs::read_to_string(e.th.home.instances_dir().join("lights.toml")).unwrap();
    assert!(file.contains("# my lights") && file.contains("enabled = false"), "{file}");
    let err = call("instances/restart", "lights").await.unwrap_err();
    assert_eq!(err.kind(), Some("CONFLICT"));
    assert_eq!(err.data.as_ref().unwrap()["reason"], "INSTANCE_DISABLED");

    let v = call("instances/enable", "lights").await.unwrap();
    assert_eq!(v, json!({"instance": "lights", "enabled": true, "changed": true, "applied": true}));
    assert_eq!(info("lights").await.unwrap().status, InstanceStatus::Ready);
    e.rt.dispatch("lights/kitchen", off(), json!({}), Origin::Local, None).await.unwrap();
    assert_eq!(call("instances/enable", "lights").await.unwrap()["changed"], false);

    assert_eq!(call("instances/enable", "garage").await.unwrap_err().kind(), Some("NOT_FOUND"));
    assert_eq!(call("instances/restart", "garage").await.unwrap_err().kind(), Some("NOT_FOUND"));
    let err = api.call("instances/disable", json!({})).await.unwrap_err();
    assert_eq!(err.code, portos_jsonrpc::error_codes::INVALID_PARAMS);
    e.rt.shutdown().await;
}

/// `plugins/list` and `config/get` for a host program, such as the desktop
/// app, that cannot read the home itself.
#[tokio::test]
async fn the_local_api_lists_plugins_and_the_applied_configuration() {
    fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                copy_tree(&entry.path(), &to.join(entry.file_name()));
            } else {
                std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
            }
        }
    }

    let e = env();
    let api = LocalApi::new(e.rt.clone(), CancellationToken::new());
    let v = api.call("config/get", Value::Null).await.unwrap();
    assert_eq!(v, json!({"config": null, "instances": [], "lastKnownGood": false}));

    e.th.add_mock_instance("lights", "[config]\ndispatch_delay_ms = 0\n");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    // An edit not applied yet is not in it.
    e.th.add_mock_instance("lights", "[config]\ndispatch_delay_ms = 5\n");
    let v = api.call("config/get", Value::Null).await.unwrap();
    assert_eq!(v["config"]["schema_version"], 1, "{v}");
    let lights = &v["instances"][0];
    assert_eq!(lights["instance"]["id"], "lights", "{v}");
    assert_eq!(lights["config"]["dispatch_delay_ms"], 0, "{v}");
    assert_eq!(lights["revision"], json!(e.rt.instances().await[0].revision), "{v}");
    assert!(lights["file"].as_str().unwrap().ends_with("lights.toml"), "{v}");

    let v = api.call("plugins/list", Value::Null).await.unwrap();
    let plugins = v["plugins"].as_array().unwrap();
    assert_eq!(plugins.len(), 1, "{v}");
    assert_eq!((&plugins[0]["id"], &plugins[0]["version"]), (&json!("mock-light"), &json!("0.1.0")), "{v}");
    assert!(plugins[0]["signature"].is_string(), "{v}");

    let v = api.call("plugins/versions", json!({"plugin": "mock-light"})).await.unwrap();
    assert_eq!(v["versions"][0]["usedBy"], json!(["lights"]), "{v}");
    let e2 = api.call("plugins/remove", json!({"plugin": "mock-light", "version": "0.1.0"})).await.unwrap_err();
    assert_eq!(e2.kind(), Some("CONFLICT"), "{e2:?}");
    assert_eq!(e2.data.as_ref().unwrap()["reason"], "PLUGIN_IN_USE", "{e2:?}");
    assert_eq!(e2.data.as_ref().unwrap()["instances"], json!(["lights"]), "{e2:?}");
    let e2 = api.call("plugins/remove", json!({"plugin": "mock-light", "version": "9.9.9"})).await.unwrap_err();
    assert_eq!(e2.kind(), Some("NOT_FOUND"), "{e2:?}");
    let e2 = api.call("plugins/versions", json!({"plugin": "../x"})).await.unwrap_err();
    assert_eq!(e2.code, portos_jsonrpc::error_codes::INVALID_PARAMS, "{e2:?}");
    assert!(e.th.home.plugin_dir("mock-light", "0.1.0").join("plugin.toml").is_file());
    // Its file is gone, but the applied configuration still runs it.
    std::fs::remove_file(e.th.home.instances_dir().join("lights.toml")).unwrap();
    let e2 = api.call("plugins/remove", json!({"plugin": "mock-light", "version": "0.1.0"})).await.unwrap_err();
    assert!(e2.message.contains("applied configuration"), "{e2:?}");
    assert!(e.th.home.plugin_dir("mock-light", "0.1.0").join("plugin.toml").is_file());
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    // Keep a copy to install back.
    let copy = e.th.home.root().join("mock-light-copy");
    copy_tree(&e.th.home.plugin_dir("mock-light", "0.1.0"), &copy);
    let v = api.call("plugins/remove", json!({"plugin": "mock-light", "version": "0.1.0"})).await.unwrap();
    assert_eq!(v["removed"], true, "{v}");
    assert!(!e.th.home.plugin_dir("mock-light", "0.1.0").exists());

    let v = api.call("plugins/install", json!({"from": copy})).await.unwrap();
    assert_eq!((&v["plugin"], &v["version"]), (&json!("mock-light"), &json!("0.1.0")), "{v}");
    assert!(e.th.home.plugin_dir("mock-light", "0.1.0").join("plugin.toml").is_file());
    let e2 = api.call("plugins/install", json!({"from": copy})).await.unwrap_err();
    assert_eq!(e2.data.as_ref().unwrap()["reason"], "PLUGIN_INSTALLED", "{e2:?}");
    api.call("plugins/install", json!({"from": copy, "force": true})).await.unwrap();
    let e2 = api.call("plugins/install", json!({"from": "relative/dir"})).await.unwrap_err();
    assert_eq!(e2.code, portos_jsonrpc::error_codes::INVALID_PARAMS, "{e2:?}");
    e.rt.shutdown().await;
}

/// `daemon/diagnostics`: the doctor's checks plus an instance that failed
/// to start.
#[tokio::test]
async fn diagnostics_report_a_failed_instance() {
    let e = env();
    let api = LocalApi::new(e.rt.clone(), CancellationToken::new());
    e.th.add_mock_instance("lights", "").add_mock_instance("bad", "[config]\nfail_start = true\n");
    assert!(!e.rt.reconcile(None).await.unwrap().all_ok());
    let v = api.call("daemon/diagnostics", Value::Null).await.unwrap();
    assert_eq!(v["ok"], true, "warnings only: {v}");
    let checks = v["checks"].as_array().unwrap();
    let has = |check: &str, status: &str, text: &str| {
        checks.iter().any(|c| c["check"] == check && c["status"] == status && c["message"].as_str().unwrap().contains(text))
    };
    assert!(has("config", "ok", "2 instance(s)"), "{v}");
    assert!(has("instances", "warn", "bad: degraded"), "{v}");
    assert!(!checks.iter().any(|c| c["check"] == "instances" && c["message"].as_str().unwrap().starts_with("lights")), "{v}");
    assert!(has("runtime", "ok", "one-shot"), "{v}");
    e.rt.shutdown().await;
}

/// A subscriber that stops reading is not waited for: once it reads again
/// it gets one `gap` item saying how many it missed, then later items.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subscriber_that_falls_behind_is_told_how_much_it_missed() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    async fn next_frame<R: tokio::io::AsyncBufRead + Unpin>(lines: &mut tokio::io::Lines<R>) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line()).await.expect("a line in time").unwrap().expect("open");
        serde_json::from_str(&line).unwrap()
    }
    let e = env();
    let (server_io, client_io) = tokio::io::duplex(4096);
    let (sr, sw) = tokio::io::split(server_io);
    let api = LocalApi::new(e.rt.clone(), CancellationToken::new());
    let limits = portos_jsonrpc::Limits { outbound_queue: 1, ..portos_jsonrpc::Limits::default() };
    let server = portos_jsonrpc::Peer::spawn(sr, sw, "server", Arc::new(api), limits);
    // A raw client, so it can stop reading.
    let (cr, mut cw) = tokio::io::split(client_io);
    let mut lines = tokio::io::BufReader::new(cr).lines();
    cw.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"logs/subscribe\"}\n").await.unwrap();
    let reply = next_frame(&mut lines).await;
    assert!(reply["result"]["subscription"].is_string(), "{reply}");

    // Not reading: the subscription's sender soon waits on the stream, and
    // the lines pass it by.
    for n in 0..crate::logs::LOG_BUFFER * 3 {
        crate::logs::publish(&format!("gap-test line {n}"));
    }
    let missed = loop {
        let n = next_frame(&mut lines).await;
        assert_eq!(n["method"], "logs/line", "{n}");
        if n["params"]["line"]["type"] == "gap" {
            break n["params"]["line"]["missed"].as_u64().unwrap();
        }
    };
    assert!(missed > 0);
    crate::logs::publish("gap-test after");
    loop {
        let n = next_frame(&mut lines).await;
        if n["params"]["line"]["text"] == "gap-test after" {
            break;
        }
    }
    server.close().await;
    e.rt.shutdown().await;
}

/// Collects `events/event` notifications.
struct Collect(tokio::sync::mpsc::UnboundedSender<Value>);

impl portos_jsonrpc::Handler for Collect {
    fn request(&self, _peer: portos_jsonrpc::Peer, method: String, _params: Value) -> portos_jsonrpc::BoxFuture<Result<Value, RpcError>> {
        Box::pin(async move { Err(RpcError::method_not_found(&method)) })
    }

    fn notification(&self, _peer: portos_jsonrpc::Peer, method: String, params: Value) -> portos_jsonrpc::BoxFuture<()> {
        if method == "events/event" {
            let _ = self.0.send(params);
        }
        Box::pin(async {})
    }
}

/// `events/subscribe` over the daemon's IPC: instance status changes, the
/// end of an apply and attribute changes arrive in order with rising
/// sequence numbers, filtered by type, until the client unsubscribes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn events_reach_a_subscriber_in_order() {
    let e = env();
    let api = LocalApi::new(e.rt.clone(), CancellationToken::new());
    let err = api.call("events/subscribe", Value::Null).await.unwrap_err();
    assert_eq!(err.kind(), Some("UNSUPPORTED"), "a one-shot call has no connection to send events on");

    let stop = CancellationToken::new();
    let server = crate::ipc::serve(&e.th.home, LocalApi::new(e.rt.clone(), stop.clone()), stop.clone()).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let stream = crate::ipc::dial(&crate::ipc::endpoint(&e.th.home)).await.unwrap().expect("daemon reachable");
    let (r, w) = tokio::io::split(stream);
    let client = portos_jsonrpc::Peer::spawn(r, w, "client", Arc::new(Collect(tx)), portos_jsonrpc::Limits::default());
    let timeout = Some(Duration::from_secs(5));
    let sub = client.request("events/subscribe", json!({"types": ["instance", "apply", "attributes"]}), timeout).await.unwrap();
    let (id, base) = (sub["subscription"].as_str().unwrap().to_owned(), sub["seq"].as_u64().unwrap());

    e.th.add_mock_instance("lights", "");
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    let generation_id = e.rt.instances().await[0].generation_id.clone().unwrap();
    e.rt.on_event(WorkerEvent::AttributesChanged {
        instance_id: "lights".into(),
        generation_id,
        change: portos_domain::protocol::AttributesChanged {
            instance_id: "lights".into(),
            native_id: "kitchen".into(),
            revision: 100,
            attributes: serde_json::from_value(json!({"power": "off"})).unwrap(),
        },
    })
    .await;
    let mut seen = Vec::new();
    for _ in 0..3 {
        let n = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("an event").expect("open");
        assert_eq!(n["subscription"], id.as_str(), "{n}");
        seen.push(n["event"].clone());
    }
    assert_eq!((&seen[0]["type"], &seen[0]["instance"], &seen[0]["status"]), (&json!("instance"), &json!("lights"), &json!("ready")));
    assert_eq!((&seen[1]["type"], &seen[1]["changes"], &seen[1]["failed"]), (&json!("apply"), &json!(1), &json!(0)), "{seen:?}");
    assert_eq!(seen[2]["type"], "attributes", "{seen:?}");
    assert!(seen[2]["route"].as_str().unwrap().ends_with(":lights:kitchen"), "{seen:?}");
    assert_eq!(seen[2]["attributes"], json!({"power": "off"}));
    let seqs: Vec<u64> = seen.iter().map(|e| e["seq"].as_u64().unwrap()).collect();
    assert!(seqs[0] > base && seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?} after {base}");

    client.request("events/unsubscribe", json!({"subscription": id}), timeout).await.unwrap();
    let err = client.request("events/unsubscribe", json!({"subscription": id}), timeout).await.unwrap_err();
    assert!(format!("{err:?}").contains("NOT_FOUND"), "{err:?}");
    e.th.add_mock_instance(
        "lights",
        "enabled = false
",
    );
    assert!(e.rt.reconcile(None).await.unwrap().all_ok());
    // The apply's own event is sent before reconcile returns; a forwarded
    // one would be queued by now.
    let after = client.request("daemon/status", Value::Null, timeout).await.unwrap();
    assert_eq!(after["instances"]["configured"], 1);
    assert!(rx.try_recv().is_err(), "no events after unsubscribing");

    client.close().await;
    stop.cancel();
    server.await.unwrap();
    e.rt.shutdown().await;
}

/// Waits until `cloud/status` satisfies `ok`; the token service is polled
/// once a second, so this allows several polls.
async fn cloud_status_until(api: &LocalApi, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let status = api.call("cloud/status", Value::Null).await.unwrap();
        if ok(&status) {
            return status;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {what}: {status}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn authorizations(service: &portos_testkit::FakeTokenService) -> usize {
    service.requests().iter().filter(|r| r.path == "/auth/device-authorization").count()
}

/// M13 from a local client (the app): `cloud/link` returns the code at
/// once and the runtime polls in the background; asking again returns the
/// same code; once approved the grant is stored and no token is shown.
#[tokio::test]
async fn m13_the_runtime_links_in_the_background_for_a_local_client() {
    let e = env();
    let service = portos_testkit::FakeTokenService::start();
    service.configure(&e.th);
    service.set_device_code_error(Some("authorization_pending"));
    let api = LocalApi::new(e.rt.clone(), CancellationToken::new());

    let v = api.call("cloud/link", Value::Null).await.unwrap();
    assert_eq!((v["state"].clone(), v["userCode"].clone()), (json!("linking"), json!("TEST-CODE")));
    assert_eq!(v["verificationUri"], format!("{}/device", service.url()));
    assert!(!v.to_string().contains("dc-test"), "the device code stays in the runtime");
    assert_eq!(api.call("cloud/link", Value::Null).await.unwrap()["userCode"], "TEST-CODE");
    let status = api.call("cloud/status", Value::Null).await.unwrap();
    assert_eq!(
        (status["linked"].clone(), status["state"].clone(), status["userCode"].clone()),
        (json!(false), json!("linking"), json!("TEST-CODE"))
    );
    assert_eq!(authorizations(&service), 1, "asking again returns the waiting link");

    service.set_device_code_error(None);
    let status = cloud_status_until(&api, "the approved link", |s| s["linked"] == true).await;
    assert!(status.get("userCode").is_none(), "{status}");
    assert!(!status.to_string().contains("at-test") && !status.to_string().contains("rt-test"));
    assert!(e.th.home.private_dir().join("cloud").join("grant.json").exists());
    let err = api.call("cloud/link", Value::Null).await.unwrap_err();
    assert_eq!((err.kind(), err.data.as_ref().map(|d| d["reason"].clone())), (Some("CONFLICT"), Some(json!("ALREADY_LINKED"))));
    e.rt.shutdown().await;
}

/// A link declined in the browser is reported by `cloud/status`; one
/// abandoned by `cloud/unlink` stops polling and never stores a grant; a
/// new link afterwards works.
#[tokio::test]
async fn m13_a_declined_or_abandoned_runtime_link_stores_nothing() {
    let e = env();
    let service = portos_testkit::FakeTokenService::start();
    service.configure(&e.th);
    let grant = e.th.home.private_dir().join("cloud").join("grant.json");
    let api = LocalApi::new(e.rt.clone(), CancellationToken::new());

    service.set_device_code_error(Some("access_denied"));
    api.call("cloud/link", Value::Null).await.unwrap();
    let status = cloud_status_until(&api, "the declined link", |s| s.get("lastLinkError").is_some()).await;
    assert_eq!((status["state"].clone(), status["lastLinkError"]["data"]["reason"].clone()), (json!("unlinked"), json!("LINK_DENIED")));
    assert!(!grant.exists());

    service.set_device_code_error(Some("authorization_pending"));
    assert_eq!(api.call("cloud/link", Value::Null).await.unwrap()["state"], "linking", "a failed link can be retried");
    let v = api.call("cloud/unlink", Value::Null).await.unwrap();
    assert_eq!((v["wasLinked"].clone(), v["revokedAtServer"].clone()), (json!(false), json!(false)));
    let status = api.call("cloud/status", Value::Null).await.unwrap();
    assert_eq!(status, json!({"linked": false, "state": "unlinked"}), "unlink abandons the waiting link");

    service.set_device_code_error(None);
    api.call("cloud/link", Value::Null).await.unwrap();
    assert_eq!(authorizations(&service), 3);
    cloud_status_until(&api, "the new link", |s| s["linked"] == true).await;
    e.rt.shutdown().await;
}

/// A link that cannot start because Port OS Cloud does not answer fails
/// with `CLOUD_UNREACHABLE`, and `cloud/status` says so afterwards (the
/// setup window shows why).
#[tokio::test]
async fn m13_a_runtime_link_that_cannot_start_is_the_last_link_error() {
    let e = env();
    let service = portos_testkit::FakeTokenService::start();
    service.configure(&e.th);
    drop(service);
    let api = LocalApi::new(e.rt.clone(), CancellationToken::new());

    let err = api.call("cloud/link", Value::Null).await.unwrap_err();
    assert_eq!(err.data.as_ref().map(|d| d["reason"].clone()), Some(json!("CLOUD_UNREACHABLE")), "{err:?}");
    let status = api.call("cloud/status", Value::Null).await.unwrap();
    assert_eq!(
        (status["state"].clone(), status["lastLinkError"]["data"]["reason"].clone()),
        (json!("unlinked"), json!("CLOUD_UNREACHABLE"))
    );
    assert!(api.call("cloud/link", Value::Null).await.is_err(), "it is tried again each time");
    e.rt.shutdown().await;
}

/// The browser at the fake token service: opens the authorize URL (the
/// fake approves at once) and returns the callback's query, as the
/// loopback listener would get it.
async fn approve_in_browser(authorize_url: &str) -> std::collections::BTreeMap<String, String> {
    let url = authorize_url.to_owned();
    let (status, location, _) = tokio::task::spawn_blocking(move || portos_testkit::http_get(&url)).await.unwrap().unwrap();
    assert_eq!(status, 302, "the fake approves and redirects");
    let location = location.unwrap();
    let query = location.split_once('?').unwrap().1;
    query.split('&').map(|p| p.split_once('=').unwrap()).map(|(k, v)| (k.to_owned(), v.replace("%2D", "-").replace("%5F", "_"))).collect()
}

fn reason_of(e: &RpcError) -> (Option<&str>, Value) {
    (e.kind(), e.data.as_ref().map_or(Value::Null, |d| d["reason"].clone()))
}

/// The browser sign-in from the process that runs the listener:
/// `cloud/link` in browser mode returns the authorize URL (the key, the
/// verifier and `state` stay in the runtime), `cloud/status` shows it
/// waiting, and `cloud/link/complete` with the callback redeems the code
/// and stores the grant; the answer is `cloud/status`, linked.
#[tokio::test]
async fn browser_link_completes_and_links() {
    let e = env();
    let service = portos_testkit::FakeTokenService::start();
    service.configure(&e.th);
    let api = LocalApi::new(e.rt.clone(), CancellationToken::new());

    let v = api.call("cloud/link", json!({"mode": "browser", "redirectPort": 41_234})).await.unwrap();
    assert_eq!((v["state"].clone(), v["mode"].clone(), v["linked"].clone()), (json!("linking"), json!("browser"), json!(false)));
    let url = v["authorizeUrl"].as_str().unwrap().to_owned();
    assert!(url.starts_with(&format!("{}/oauth/authorize?", service.url())), "{url}");
    assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A41234%2Fcallback"), "{url}");
    assert!(v["expiresAt"].as_u64().unwrap() >= portos_cloud::unix_now() + 590);
    assert!(service.requests().is_empty(), "nothing is sent before the callback");
    let status = api.call("cloud/status", Value::Null).await.unwrap();
    assert_eq!((status["mode"].clone(), status["authorizeUrl"].clone()), (json!("browser"), json!(url)));

    let callback = approve_in_browser(&url).await;
    let status = api.call("cloud/link/complete", json!({"code": callback["code"], "state": callback["state"]})).await.unwrap();
    assert_eq!(status["linked"], true, "{status}");
    assert!(!status.to_string().contains("at-test") && !status.to_string().contains("rt-test"));
    assert!(e.th.home.private_dir().join("cloud").join("grant.json").exists());
    let redeem = service.requests().into_iter().find(|r| r.path == "/auth/token").unwrap();
    assert_eq!(redeem.form.get("grant_type").map(String::as_str), Some("authorization_code"));
    assert!(redeem.dpop);

    // The code was spent and the link is done: the same callback again has nothing to finish.
    let err = api.call("cloud/link/complete", json!({"code": callback["code"], "state": callback["state"]})).await.unwrap_err();
    assert_eq!(reason_of(&err), (Some("NOT_FOUND"), json!("NO_PENDING_LINK")));
    let err = api.call("cloud/link", json!({"mode": "browser", "redirectPort": 1})).await.unwrap_err();
    assert_eq!(reason_of(&err), (Some("CONFLICT"), json!("ALREADY_LINKED")));
    e.rt.shutdown().await;
}

/// Review focus 2: a callback after Port OS restarted, or after the link
/// was cancelled, is a typed error, not a panic.
#[tokio::test]
async fn complete_without_pending_link_is_typed() {
    let e = env();
    let service = portos_testkit::FakeTokenService::start();
    service.configure(&e.th);
    let api = LocalApi::new(e.rt.clone(), CancellationToken::new());
    let err = api.call("cloud/link/complete", json!({"code": "c", "state": "s"})).await.unwrap_err();
    assert_eq!(reason_of(&err), (Some("NOT_FOUND"), json!("NO_PENDING_LINK")));
    let status = api.call("cloud/status", Value::Null).await.unwrap();
    assert_eq!(status["lastLinkError"]["data"]["reason"], "NO_PENDING_LINK", "the window that started it can show why: {status}");

    api.call("cloud/link", json!({"mode": "browser", "redirectPort": 1})).await.unwrap();
    api.call("cloud/unlink", Value::Null).await.unwrap();
    let err = api.call("cloud/link/complete", json!({"code": "c", "state": "s"})).await.unwrap_err();
    assert_eq!(reason_of(&err), (Some("NOT_FOUND"), json!("NO_PENDING_LINK")), "unlink cancelled it");

    for bad in
        [json!({"mode": "browser"}), json!({"mode": "browser", "redirectPort": 0}), json!({"mode": "tv"}), json!({"redirectPort": 5})]
    {
        assert_eq!(api.call("cloud/link", bad.clone()).await.unwrap_err().code, portos_jsonrpc::error_codes::INVALID_PARAMS, "{bad}");
    }
    e.rt.shutdown().await;
}

/// A new sign-in (or a cancel, an unlink, a device code) while the code is
/// on its way to Port OS Cloud: the code may have been redeemed, so the
/// callback's answer is `OUTCOME_UNKNOWN`, never "nothing was waiting".
#[tokio::test]
async fn link_replaced_during_redeem_is_outcome_unknown() {
    let e = env();
    let service = portos_testkit::FakeTokenService::start();
    service.configure(&e.th);
    let api = Arc::new(LocalApi::new(e.rt.clone(), CancellationToken::new()));

    let v = api.call("cloud/link", json!({"mode": "browser", "redirectPort": 1})).await.unwrap();
    let callback = approve_in_browser(v["authorizeUrl"].as_str().unwrap()).await;
    service.hold_token(true);
    let completing = {
        let api = api.clone();
        tokio::spawn(async move { api.call("cloud/link/complete", json!({"code": callback["code"], "state": callback["state"]})).await })
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !service.token_held() {
        assert!(std::time::Instant::now() < deadline, "the redeem never reached the token service");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    api.call("cloud/link", json!({"mode": "browser", "redirectPort": 2})).await.unwrap();
    let err = completing.await.unwrap().unwrap_err();
    assert_eq!(reason_of(&err), (Some("OUTCOME_UNKNOWN"), json!("LINK_INTERRUPTED")), "{err:?}");
    service.hold_token(false);
    let status = api.call("cloud/status", Value::Null).await.unwrap();
    assert_eq!((status["linked"].clone(), status["mode"].clone()), (json!(false), json!("browser")), "the new sign-in waits: {status}");
    e.rt.shutdown().await;
}

/// A callback whose `state` is not this sign-in's is refused and ends the
/// link, so a later right one cannot use it either; the code is never
/// redeemed. A callback with an error (Cancel on the consent page) ends it
/// too, as `LINK_DENIED`, and `cloud/status` says why.
#[tokio::test]
async fn complete_with_wrong_state_is_refused_and_clears_the_link() {
    let e = env();
    let service = portos_testkit::FakeTokenService::start();
    service.configure(&e.th);
    let api = LocalApi::new(e.rt.clone(), CancellationToken::new());

    let v = api.call("cloud/link", json!({"mode": "browser", "redirectPort": 1})).await.unwrap();
    let callback = approve_in_browser(v["authorizeUrl"].as_str().unwrap()).await;
    let err = api.call("cloud/link/complete", json!({"code": callback["code"], "state": "not-the-state"})).await.unwrap_err();
    assert_eq!(reason_of(&err), (Some("DENIED"), json!("STATE_MISMATCH")));
    let err = api.call("cloud/link/complete", json!({"code": callback["code"], "state": callback["state"]})).await.unwrap_err();
    assert_eq!(reason_of(&err), (Some("NOT_FOUND"), json!("NO_PENDING_LINK")), "the link is gone");
    assert!(service.requests().iter().all(|r| r.path != "/auth/token"), "the code was never redeemed");
    let status = api.call("cloud/status", Value::Null).await.unwrap();
    assert_eq!((status["state"].clone(), status["lastLinkError"]["data"]["reason"].clone()), (json!("unlinked"), json!("STATE_MISMATCH")));

    service.set_authorize_error(Some("access_denied"));
    let v = api.call("cloud/link", json!({"mode": "browser", "redirectPort": 1})).await.unwrap();
    let callback = approve_in_browser(v["authorizeUrl"].as_str().unwrap()).await;
    assert_eq!(callback.get("error").map(String::as_str), Some("access_denied"));
    let err = api.call("cloud/link/complete", json!({"error": "access_denied", "state": callback["state"]})).await.unwrap_err();
    assert_eq!(reason_of(&err), (Some("DENIED"), json!("LINK_DENIED")));
    let status = api.call("cloud/status", Value::Null).await.unwrap();
    assert_eq!(status["lastLinkError"]["data"]["reason"], "LINK_DENIED");
    assert!(!e.th.home.private_dir().join("cloud").join("grant.json").exists());
    e.rt.shutdown().await;
}

/// A browser link older than 10 minutes is refused (`LINK_EXPIRED`), and
/// `cloud/status` shows it expired rather than waiting.
#[tokio::test]
async fn complete_after_expiry_is_refused() {
    let e = env();
    let service = portos_testkit::FakeTokenService::start();
    service.configure(&e.th);
    let api = LocalApi::new(e.rt.clone(), CancellationToken::new());

    let v = api.call("cloud/link", json!({"mode": "browser", "redirectPort": 1})).await.unwrap();
    let callback = approve_in_browser(v["authorizeUrl"].as_str().unwrap()).await;
    e.rt.linker().age_browser_link(599).await;
    assert_eq!(api.call("cloud/status", Value::Null).await.unwrap()["state"], "linking", "not yet");
    e.rt.linker().age_browser_link(1).await;
    let status = api.call("cloud/status", Value::Null).await.unwrap();
    assert_eq!((status["state"].clone(), status["lastLinkError"]["data"]["reason"].clone()), (json!("unlinked"), json!("LINK_EXPIRED")));
    let err = api.call("cloud/link/complete", json!({"code": callback["code"], "state": callback["state"]})).await.unwrap_err();
    assert_eq!(reason_of(&err), (Some("TIMEOUT"), json!("LINK_EXPIRED")));
    assert!(service.requests().iter().all(|r| r.path != "/auth/token"));
    e.rt.shutdown().await;
}

/// The device-code link is unchanged by the browser mode (`mode:
/// "device"` is the same as no parameters), and starting one replaces a
/// waiting browser link, as "sign in on another device" does.
#[tokio::test]
async fn device_link_still_works_unchanged() {
    let e = env();
    let service = portos_testkit::FakeTokenService::start();
    service.configure(&e.th);
    service.set_device_code_error(Some("authorization_pending"));
    let api = LocalApi::new(e.rt.clone(), CancellationToken::new());

    let v = api.call("cloud/link", json!({"mode": "browser", "redirectPort": 1})).await.unwrap();
    let callback = approve_in_browser(v["authorizeUrl"].as_str().unwrap()).await;
    let v = api.call("cloud/link", json!({"mode": "device"})).await.unwrap();
    assert_eq!((v["state"].clone(), v["mode"].clone(), v["userCode"].clone()), (json!("linking"), json!("device"), json!("TEST-CODE")));
    assert_eq!(api.call("cloud/link", Value::Null).await.unwrap()["userCode"], "TEST-CODE", "the same waiting link");
    let err = api.call("cloud/link/complete", json!({"code": callback["code"], "state": callback["state"]})).await.unwrap_err();
    assert_eq!(reason_of(&err), (Some("NOT_FOUND"), json!("NO_PENDING_LINK")), "the device link replaced the browser one");
    service.set_device_code_error(None);
    cloud_status_until(&api, "the device link", |s| s["linked"] == true).await;
    e.rt.shutdown().await;
}

#[test]
fn routes_keep_each_hardware_mac_address_once_in_one_form() {
    let raw: Vec<String> = ["00-0e-58-A0-B1-C2", "00:00:00:00:00:00", "00:0e:58:a0:b1:c2", "09:00:00:00:00:71", "001a11000071"]
        .iter()
        .map(|m| (*m).to_owned())
        .collect();
    assert_eq!(mac_addresses(&raw), ["00:0e:58:a0:b1:c2", "00:1a:11:00:00:71"]);
    let many: Vec<String> = (0..20).map(|i| format!("00:11:22:33:44:{i:02x}")).collect();
    assert_eq!(mac_addresses(&many).len(), MAX_MAC_ADDRESSES);
}

/// A step a test holds: it says when it is reached, then waits until the
/// test drops its end of `release`.
struct Hold {
    reached: std::sync::mpsc::Sender<()>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Hold {
    fn new() -> (Arc<Self>, std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (reached, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release) = std::sync::mpsc::channel();
        (Arc::new(Self { reached, release: std::sync::Mutex::new(release) }), reached_rx, release_tx)
    }

    fn wait(&self) {
        let _ = self.reached.send(());
        if let Ok(release) = self.release.lock() {
            let _ = release.recv();
        }
    }
}

/// Spawns in-memory workers once the test lets it, as a process start does
/// that waits while a new executable is scanned.
struct HeldSpawner(Arc<Hold>, InMemorySpawner);

impl Spawner for HeldSpawner {
    fn spawn(&self, spec: &WorkerSpec) -> std::io::Result<WorkerIo> {
        self.0.wait();
        self.1.spawn(spec)
    }
}

/// Whether the runtime answers `initialize` while a reconcile is held in a
/// blocking step. Run on a runtime with one worker thread: in the daemon,
/// the thread a timer wakes for the watcher is the one that polls for I/O,
/// and while it blocks the idle ones sleep, so one thread is what the daemon
/// has, however many it started. The answer is awaited on the test's own
/// thread, which that worker does not drive.
async fn answers_during_a_held_reconcile(
    rt: Arc<Runtime>,
    reached: &std::sync::mpsc::Receiver<()>,
    release: std::sync::mpsc::Sender<()>,
) -> bool {
    let reconcile = tokio::spawn({
        let rt = rt.clone();
        async move { rt.reconcile(None).await }
    });
    reached.recv_timeout(Duration::from_secs(10)).expect("the reconcile reaches the held step");
    let api = LocalApi::new(rt.clone(), CancellationToken::new());
    let (tx, rx) = std::sync::mpsc::channel();
    tokio::spawn(async move {
        let _ = tx.send(api.call("initialize", json!({})).await.is_ok());
    });
    let answered = rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false);
    drop(release);
    assert!(reconcile.await.unwrap().unwrap().all_ok());
    rt.shutdown().await;
    answered
}

/// Loading the configuration hashes every file of a bundled plugin, which
/// took long enough on a loaded macOS runner that `portos agent setup`'s
/// `initialize` timed out behind it. It runs off the async threads.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_slow_configuration_load_does_not_hold_up_requests() {
    let th = TestHome::new();
    th.install_mock_light(&std::env::current_exe().unwrap());
    th.add_mock_instance("lights", "");
    let (hold, reached, release) = Hold::new();
    let deps = RuntimeDeps {
        media: None,
        spawner: Arc::new(InMemorySpawner::default()),
        secrets: Arc::new(FileSecrets::new(&th.home)),
        ids: Arc::new(SequentialIds::default()),
        load: Arc::new(move |home| {
            hold.wait();
            load_snapshot(home)
        }),
    };
    let rt = Runtime::open(th.home.clone(), deps).unwrap();
    assert!(answers_during_a_held_reconcile(rt, &reached, release).await, "nothing was answered while the configuration loaded");
}

/// Starting a worker process (and checking its release again first) runs
/// off the async threads too.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_slow_worker_start_does_not_hold_up_requests() {
    let th = TestHome::new();
    th.install_mock_light(&std::env::current_exe().unwrap());
    th.add_mock_instance("lights", "");
    let (hold, reached, release) = Hold::new();
    let deps = RuntimeDeps {
        media: None,
        spawner: Arc::new(HeldSpawner(hold, InMemorySpawner::default())),
        secrets: Arc::new(FileSecrets::new(&th.home)),
        ids: Arc::new(SequentialIds::default()),
        load: Arc::new(load_snapshot),
    };
    let rt = Runtime::open(th.home.clone(), deps).unwrap();
    assert!(answers_during_a_held_reconcile(rt, &reached, release).await, "nothing was answered while a worker started");
}
