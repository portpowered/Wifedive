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
    let denied = tools.call("control", control("observe", json!({"sessionId":id, "windowId":"win-2"}))).await;
    assert!(denied.text.contains("TARGET_NOT_ALLOWED") && denied.images.is_empty());
    let observe = control("observe", json!({"sessionId":id, "windowId":"win-1"}));
    let before = tools.call("control", observe.clone()).await;
    assert_eq!(before.images.len(), 1);
    assert!(before.images[0].starts_with("data:image/png;base64,"));
    assert!(!before.text.contains("iVBORw0"));
    let seen = &body(&before)["observation"];
    let actions = control(
        "perform-actions",
        json!({"sessionId":id,"observationId":seen["observationId"],"observeAfter":{}, "actions":[
            {"type":"CLICK","position":{"x":20,"y":20}},
            {"type":"CLICK","position":{"x":20,"y":60}},
            {"type":"TYPE_TEXT","text":"Apricot"},
        ]}),
    );
    let result = tools.call("control", actions).await;
    assert_eq!(body(&result)["outcome"], "COMPLETED", "{}", result.text);
    assert_eq!(body(&result)["completedActions"], 3);
    assert_ne!(body(&result)["observation"]["observationId"], seen["observationId"]);
    let after = tools.call("control", observe).await;
    assert_eq!(after.images.len(), 1);
    assert_ne!(after.images[0], before.images[0]);
    assert_eq!(result.images, after.images);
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
    let task = "In the fixture-app Counter window, click the blue button exactly once. Verify that one green bar appeared and report only the number of clicks.";
    let result = tokio::time::timeout(std::time::Duration::from_secs(100), agent.task(task.into())).await.map_err(|_| Error::Timeout)?;
    let client = agent.tools.client.as_mut().ok_or(Error::Protocol)?;
    let id = body(&client.call("control", control("start-session", json!({}))).await)["sessionId"].clone();
    let observed = client.call("control", control("observe", json!({"sessionId":id,"windowId":"win-1"}))).await;
    agent.close().await;
    result?;
    // Check the pixels against a separate fixture with exactly one known click.
    let reference = desktop(true);
    let mut expected = mcp::Client::start(&workspace_bin("portos"), reference.home.root(), false).await.unwrap();
    let id = body(&expected.call("control", control("start-session", json!({}))).await)["sessionId"].clone();
    let before = expected.call("control", control("observe", json!({"sessionId":id,"windowId":"win-1"}))).await;
    let seen = &body(&before)["observation"];
    let clicked = expected
        .call(
            "control",
            control(
                "perform-actions",
                json!({
                    "sessionId":id,"observationId":seen["observationId"],"observeAfter":{},
                    "actions":[{"type":"CLICK","position":{"x":20,"y":20}}]
                }),
            ),
        )
        .await;
    expected.close().await;
    assert_eq!(clicked.images.len(), 1);
    assert_ne!(clicked.images, before.images);
    assert_eq!(observed.images, clicked.images);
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

/// A real daemon exposes the command journal, so a second client can
/// cancel during a list without relying on a fixed delay.
struct DesktopDaemon(std::process::Child);

impl Drop for DesktopDaemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_daemon(executable: &Path, home: &Path) -> DesktopDaemon {
    use std::process::{Command, Stdio};
    DesktopDaemon(
        Command::new(executable)
            .arg("--home")
            .arg(home)
            .arg("daemon")
            .env_remove("PORTOS_HOME")
            .env("PORTOS_LOG", "warn")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

#[tokio::test]
async fn cancelling_grok_releases_an_in_flight_action_list_and_blocks_a_retry() {
    interrupt_list(Interrupt::Cancel).await;
}

#[tokio::test]
async fn computer_access_off_ends_the_active_grok_session_only() {
    interrupt_list(Interrupt::Revoke).await;
}

#[tokio::test]
async fn a_broken_neighbor_does_not_prevent_stopping_grok_input() {
    interrupt_list(Interrupt::InvalidSnapshot).await;
}

#[tokio::test]
async fn stopping_an_action_requires_a_later_user_request_to_resume_grok_control() {
    interrupt_list(Interrupt::Stop).await;
}

enum Interrupt {
    Cancel,
    Stop,
    Revoke,
    InvalidSnapshot,
}

async fn prepare_actions(client: &mut mcp::Client) -> (Value, Output, Value) {
    let session = client.call("control", control("start-session", json!({}))).await;
    let id = &body(&session)["sessionId"];
    assert!(id.is_string(), "{}", session.text);
    let seen = client.call("control", control("observe", json!({"sessionId":id, "windowId":"win-1"}))).await;
    let observation = &body(&seen)["observation"]["observationId"];
    let change = json!({"type":"CLICK","position":{"x":20,"y":20}});
    let actions = control(
        "perform-actions",
        json!({
            "sessionId":id,"observationId":observation,"actions":[
                {"type":"KEY_DOWN","key":"Shift"}, {"type":"WAIT","durationMs":10_000},change
            ]
        }),
    );
    let held = control(
        "perform-actions",
        json!({
            "sessionId":id,"observationId":observation,"actions":[change],"keepHeldMs":500
        }),
    );
    assert!(client.call("control", held).await.text.contains("single list"));
    (id.clone(), seen, actions)
}

struct DesktopCli<'a> {
    executable: &'a Path,
    home: &'a Path,
}

impl DesktopCli<'_> {
    async fn read(&self, args: &[&str]) -> Value {
        let out = tokio::process::Command::new(self.executable)
            .arg("--home")
            .arg(self.home)
            .args(["--no-ephemeral", "--json"])
            .args(args)
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        serde_json::from_slice::<Value>(&out.stdout).unwrap_or_default()
    }

    async fn wait_for(&self, action: &str, status: &str) {
        loop {
            let journal = self.read(&["devices", "commands"]).await;
            if journal["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["origin"] == "mcp" && entry["message"]["name"] == action && entry["state"] == status)
            {
                return;
            }
        }
    }
}

async fn interrupt_list(interrupt: Interrupt) {
    use std::time::Duration;
    let th = desktop(true);
    let executable = workspace_bin("portos");
    let home = th.home.root();
    let mut daemon = start_daemon(&executable, home);
    let cli = DesktopCli { executable: &executable, home };
    tokio::time::timeout(Duration::from_secs(20), async {
        while cli.read(&["status"]).await["instances"]["ready"] != 1 {
            assert!(daemon.0.try_wait().unwrap().is_none());
        }
    })
    .await
    .unwrap();

    let mut client = mcp::Client::start(&executable, home, true).await.unwrap();
    let (session, seen, actions) = prepare_actions(&mut client).await;
    let id = &session;
    if matches!(interrupt, Interrupt::Stop) {
        let request = Instant::now();
        assert!(client.begin_task(request));
        let stop = async {
            cli.wait_for("perform-actions", "running").await;
            let body = json!({"sessionId":id}).to_string();
            let reply = cli.read(&["devices", "control", "computer/computer", "computer-use", "stop-actions", "--body", &body]).await;
            assert!(reply["response"]["body"].is_object(), "{reply}");
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(8), async { tokio::join!(client.call("control", actions), stop) })
            .await
            .expect("stop-actions must interrupt the list before the final click");
        assert_eq!(body(&result)["stopReason"], "STOP_REQUESTED", "{}", result.text);
        assert!(!client.uncertain());
        let observe = control("observe", json!({"sessionId":id,"windowId":"win-1"}));
        assert!(!client.begin_task(request));
        assert!(client.call("control", observe.clone()).await.text.contains("interrupted"));
        assert!(client.begin_task(Instant::now()));
        let after = client.call("control", observe).await;
        assert_eq!(seen.images, after.images);
    } else if matches!(interrupt, Interrupt::Cancel) {
        tokio::select! {
            result = client.call("control",actions.clone()) => unreachable!("the list ended before cancellation: {}",result.text),
            () = cli.wait_for("perform-actions","running") => {},
            () = tokio::time::sleep(Duration::from_secs(6)) => unreachable!("the list did not start")
        };
        assert!(client.uncertain());
        assert!(client.call("control", actions).await.text.contains("OUTCOME_UNKNOWN"));
        // end-session only returns when the worker has released the held keys.
        // Its deadline here is shorter than the WAIT preceding the click.
        tokio::time::timeout(Duration::from_secs(5), cli.wait_for("end-session", "completed")).await.unwrap();
        let mut observer = mcp::Client::start(&executable, home, true).await.unwrap();
        let watch = body(&observer.call("control", control("start-session", json!({}))).await)["sessionId"].clone();
        let after = observer.call("control", control("observe", json!({"sessionId":watch,"windowId":"win-1"}))).await;
        assert_eq!(seen.images.len(), 1);
        assert_eq!(seen.images, after.images, "the click after the wait must not run");
        observer.close().await;
    } else {
        // The local CLI's independent session must survive a change to MCP.
        let local = async |action: &str, value: Value| {
            let result = cli.read(&["devices", "control", "computer/computer", "computer-use", action, "--body", &value.to_string()]).await;
            result["response"]["body"].clone()
        };
        let local_id = local("start-session", json!({})).await["sessionId"].clone();
        assert!(local_id.is_string());
        let revoke = async {
            cli.wait_for("perform-actions", "running").await;
            if matches!(interrupt, Interrupt::InvalidSnapshot) {
                fs::write(th.home.instances_dir().join("broken.toml"), "[").unwrap();
            }
            let off = cli.read(&["agent", "computer-access", "--off"]).await;
            assert_eq!(off["mcpEnabled"], false, "{off}");
            assert_eq!(off["savedMcpEnabled"], false, "{off}");
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(8), async { tokio::join!(client.call("control", actions), revoke) })
            .await
            .expect("the gate must interrupt the WAIT before the next click");
        let stopped = body(&result);
        assert_eq!(stopped["stopReason"], "SESSION_ENDED", "{}", result.text);
        assert_eq!(stopped["outcome"], "STOPPED");
        assert!(stopped["completedActions"].as_u64().unwrap() <= 1);
        let check = async |session: &Value| local("list-windows", json!({"sessionId": session})).await;
        assert!(!check(id).await.is_object(), "the revoked session is still active");
        assert!(check(&local_id).await.is_object(), "an independent local session was stopped");
        local("end-session", json!({"sessionId":local_id})).await;
    }
    client.close().await;
    cli.read(&["stop"]).await;
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Some(exit) = daemon.0.try_wait().unwrap() {
                assert!(exit.success());
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
