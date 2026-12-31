#![allow(clippy::unwrap_used)]

use super::*;
use portos_testkit::{TestHome, workspace_bin};
use std::{fs, path::Path};

fn desktop(enabled: bool) -> TestHome {
    let th = TestHome::new();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-computer-use/plugin");
    let dir = th.home.plugin_dir("computer-use", "0.1.0");
    fs::create_dir_all(dir.join("bin")).unwrap();
    for file in ["plugin.toml", "config.schema.json"] {
        fs::copy(source.join(file), dir.join(file)).unwrap();
    }
    let exe = format!("portos-computer-use-worker{}", std::env::consts::EXE_SUFFIX);
    fs::copy(workspace_bin("portos-computer-use-worker"), dir.join("bin").join(exe)).unwrap();
    fs::write(
        th.home.instances_dir().join("computer.toml"),
        "schema_version = 1\n[instance]\nid = \"computer\"\nplugin = \"computer-use\"\nversion = \"0.1.0\"\n[config]\nbackend = \"fake\"\nallowed_apps = [\"fixture-app\"]\n",
    )
    .unwrap();
    if enabled {
        let path = th.home.config_file();
        let text = fs::read_to_string(&path).unwrap();
        fs::write(path, text.replace("allow_computer_use = false", "allow_computer_use = true")).unwrap();
    }
    th
}

fn control(name: &str, body: Value) -> Value {
    json!({"target":"computer/computer","message": format!("computer-use/{name}"),"body":body})
}

fn body(output: &Output) -> Value {
    let value: Value = serde_json::from_str(&output.text).unwrap();
    value["response"]["body"].clone()
}

#[tokio::test]
async fn grok_delegate_observes_clicks_and_verifies_a_change_through_the_mcp_gate() {
    let th = desktop(true);
    let mut tools = DesktopTools::new(Some((workspace_bin("portos"), th.home.root().to_owned())));
    tools.require_daemon = false;
    let defs = tools.definitions();
    assert_eq!(defs.len(), 3);
    assert!(defs.iter().all(|d| d["type"] == "function" && d["parameters"]["type"] == "object"));
    let routes = tools.call("endpoint_query", json!({"interface":"computer-use"})).await;
    assert!(routes.text.contains("computer"));
    let start = tools.call("control", control("start-session", json!({}))).await;
    let id = &body(&start)["sessionId"];
    assert!(id.is_string(), "{}", start.text);
    let stolen = tools.call("control", control("observe", json!({"sessionId":"another-user"}))).await;
    assert!(stolen.text.contains("Start a computer session") && stolen.images.is_empty());
    let denied =
        tools.call("control", control("observe", json!({"sessionId":id, "target":{"appId":"other-app","windowId":"win-2"}}))).await;
    assert!(denied.text.contains("TARGET_NOT_ALLOWED") && denied.images.is_empty());
    let target = json!({"appId":"fixture-app","windowId":"win-1"});
    let observe = control("observe", json!({"sessionId":id,"target":target}));
    let before = tools.call("control", observe.clone()).await;
    assert_eq!(before.images.len(), 1);
    assert!(before.images[0].starts_with("data:image/png;base64,"));
    assert!(!before.text.contains("iVBORw0"));
    let seen = body(&before);
    let click = control(
        "click",
        json!({"sessionId":id,"target":target,"observationId":seen["observationId"],"elementId":seen["elements"][0]["elementId"]}),
    );
    let result = tools.call("control", click).await;
    assert_eq!(body(&result)["status"], "executed");
    let after = tools.call("control", observe).await;
    assert_eq!(after.images.len(), 1);
    assert_ne!(after.images[0], before.images[0]);
    let recursive = tools
        .call(
            "control",
            json!({"target":"agent/assistant","message":format!("{}assistant-session/start-session",portos_domain::CAPABILITY_PREFIX)}),
        )
        .await;
    assert!(recursive.text.contains("another assistant"));
    tools.client.as_mut().unwrap().close().await;
    tools.client = None;
}

#[tokio::test]
async fn grok_disabled_local_tools_and_mcp_opt_out_cannot_be_bypassed() {
    let mut off = DesktopTools::new(None);
    assert_eq!(off.definitions(), Vec::<Value>::new());
    let start = control("start-session", json!({}));
    let refused = off.call("control", start.clone()).await;
    assert!(refused.text.contains("unavailable") && off.client.is_none());
    let th = desktop(false);
    let mut client = mcp::Client::start(&workspace_bin("portos"), th.home.root(), false).await.unwrap();
    let result = client.call("control", start).await;
    assert!(result.text.contains("allow_computer_use"), "{}", result.text);
    assert_eq!(result.images, Vec::<String>::new());
    client.close().await;
}

#[tokio::test]
#[ignore = "Billable Grok agent with a synthetic window. No microphone, real desktop or device."]
async fn grok_live_acts_on_the_fixture_through_portos_mcp() -> Result<(), Error> {
    let private = std::env::var_os("PORTOS_GROK_LIVE_PRIVATE").filter(|v| !v.is_empty()).ok_or(Error::AccountStore)?;
    let th = desktop(true);
    let settings =
        Settings::from_config(&json!({"voice":"grok","wake_engine":"off","grok_web_search":false,"grok_x_search":false})).unwrap();
    let mut agent = Grok::new(Source::Account(private.into()), &settings, workspace_bin("portos"), th.home.root().to_owned())?;
    agent.allow_ephemeral();
    let task = "In the fixture-app window, use the computer-use tools to observe the Name field and set it to Apricot once, then verify the value. Report only the final name.";
    let result = tokio::time::timeout(std::time::Duration::from_secs(100), agent.task(task.into())).await.map_err(|_| Error::Timeout)?;
    let client = agent.tools.client.as_mut().ok_or(Error::Protocol)?;
    let id = body(&client.call("control", control("start-session", json!({}))).await)["sessionId"].clone();
    let observed =
        client.call("control", control("observe", json!({"sessionId":id,"target":{"appId":"fixture-app","windowId":"win-1"}}))).await;
    agent.close().await;
    assert!(result?.contains("Apricot"));
    assert!(body(&observed)["elements"].as_array().unwrap().iter().any(|e| e["name"] == "Name: Apricot"));
    Ok(())
}

#[tokio::test]
async fn grok_delegate_in_a_worker_never_restarts_a_lost_daemon() {
    let th = desktop(true);
    let mut tools = DesktopTools::new(Some((workspace_bin("portos"), th.home.root().to_owned())));
    let result = tools.call("endpoint_query", json!({"interface":"computer-use"})).await;
    assert!(!result.text.contains("computer/computer"));
    assert!(!result.text.contains("fixture-app"));
}
