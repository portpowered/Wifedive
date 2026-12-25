//! Everything around a real runner, in its own process or container: Port OS, a robot in a
//! simulated room, a model that drives it, a relay and somebody who watches. All of it is on the
//! loopback address, which a container shares with the runner's when both are in one network
//! namespace. The relay can be on another address of that namespace.

use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::time::{Duration, Instant};

use droid_devices::{Motion, Robot};
use droid_runner::panel::{Field, Panel, PanelButton};
use droid_runner::relay::{RelayConfig, RelayTransport, TurnCredentials, TurnPath};
use droid_runner::serve::speech::SAID;
use portos_cloud::agent_runs::{DesiredState, ExitReason, RunStatus};
use serde_json::{Value, json};
use skydive_rtc::{Viewer, ViewerOptions};
use skydive_turn::fake::FakeTurnServer;

use super::{FakePortOs, Keys, ScriptedPortOs};
use crate::skydive::{FakeSkydive, Script, Step};

const DEADLINE: Duration = Duration::from_secs(60);
const TASK: &str = "task-1";
/// What the model writes on the picture.
const GREETING: &str = "Hello, I am driving now.";
/// The keys the runner gets, all made up. None may show up in its log.
pub const DEVICE_KEY: &str = "FAKEdevicekey000001";
pub const REPORT_KEY: &str = "FAKEreportkey000002";
pub const CHATGPT_KEY: &str = "FAKEchatgptkey00003";
pub const ACCOUNT: &str = "FAKEaccount0000004";
pub const RELAY_USER: &str = "FAKErelayuser00005";
pub const RELAY_KEY: &str = "FAKErelaykey000006";
pub const ENDPOINT: &str = "FAKEendpoint0000007";

/// One run's surroundings.
pub struct Scenario {
    port_os: ScriptedPortOs,
    server: FakePortOs,
    model: FakeSkydive,
    relay: FakeTurnServer,
}

impl Scenario {
    /// Starts everything, with one task waiting.
    ///
    /// # Errors
    /// Something could not be started.
    pub fn start() -> std::io::Result<Scenario> {
        Scenario::start_with_relay_on(Ipv4Addr::LOCALHOST.into())
    }

    /// [`Scenario::start`] with the relay on `address`, so that the connections to it come from
    /// there too.
    ///
    /// # Errors
    /// Something could not be started.
    pub fn start_with_relay_on(address: IpAddr) -> std::io::Result<Scenario> {
        let port_os = ScriptedPortOs::new();
        port_os.ask(TASK, "drive forward a little");
        let server = FakePortOs::start(0, port_os.clone(), Keys { device: DEVICE_KEY.into(), report: REPORT_KEY.into() })?;
        let relay = FakeTurnServer::try_spawn_tcp_on(address, RELAY_USER, RELAY_KEY)?;
        Ok(Scenario { port_os, server, model: FakeSkydive::start(drives()), relay })
    }

    /// The environment the runner is started with; `folder` is the agent's, as the runner sees it.
    #[must_use]
    pub fn env(&self, folder: &str) -> Vec<(&'static str, String)> {
        let later = "2099-01-01T00:00:00Z";
        let relay = json!({"iceServers": [{"urls": format!("turn:{}?transport=tcp", self.relay.addr()), "username": RELAY_USER,
            "credential": RELAY_KEY}], "expiresAt": later});
        vec![
            ("RUN_ID", "run-1".into()),
            ("RUN_NUMBER", "1".into()),
            ("SESSION_ID", "port1/principals/p/agent-sessions/session-1".into()),
            ("AGENT_ID", "port1/principals/p/agents/agent-1".into()),
            ("ENDPOINT_ID", format!("port1/principals/p/endpoints/{ENDPOINT}")),
            ("RUN_EXPIRES_AT", later.into()),
            ("PORTOS_API_URL", self.server.url()),
            ("MODEL_RUNTIME", "SKYDIVE".into()),
            ("MODEL_URL", self.model.endpoint()),
            ("RUN_CONFIG", json!({"standingInstructions": "Be careful.", "sessionExpiresAt": later, "askForName": false}).to_string()),
            ("AGENT_FOLDER", folder.into()),
            // The simulated robot drives, and is not heard unless that is asked for.
            ("MICROPHONE", "on".into()),
            ("PORTOS_TOKEN", DEVICE_KEY.into()),
            ("PORTOS_REPORT_TOKEN", REPORT_KEY.into()),
            ("CHATGPT_ACCESS_TOKEN", CHATGPT_KEY.into()),
            ("CHATGPT_ACCOUNT_ID", ACCOUNT.into()),
            ("RELAY_CREDENTIALS", relay.to_string()),
        ]
    }

    /// Follows the run to its end: the model drives the robot, hears it, speaks (so the runner must have a
    /// voice, of any kind) and settles the task, somebody
    /// watches through the relay, the session is stopped, the robot goes home, and what the run
    /// leaves in `folder` (the agent's, as it is seen from here) is there.
    ///
    /// # Errors
    /// What did not happen.
    pub fn play(&self, folder: &Path) -> Result<(), String> {
        self.wait("the run to be ready", || self.port_os.status() == Some(RunStatus::Running))?;
        self.wait("the robot to drive", || self.server.messages().iter().any(|m| m == "remote-control/move"))?;
        // More than the few bytes of a packet of silence.
        self.wait("the model to hear the robot's microphone", || self.model.audio().iter().filter(|p| p.len > 50).count() >= 10)?;
        self.watch()?;
        let save = folder.join("history/SKYDIVE/00000001-000001");
        let done = || {
            save.join("state.json").exists()
                && std::fs::read_to_string(save.join("runner.json")).is_ok_and(|s| s.contains(TASK) && s.contains("DONE"))
        };
        self.wait("the task to be saved as done", done)?;
        self.wait("the droid to have spoken", || events(folder).contains(&format!("{SAID}{GREETING}")))?;
        self.port_os.want(DesiredState::Ended);
        self.wait("the last report", || self.port_os.exit().is_some())?;
        let exit = self.port_os.exit().ok_or("no exit")?;
        if exit.reason != ExitReason::UserStopped {
            return Err(format!("the run ended with {exit:?}"));
        }
        self.wait("the robot to dock", || self.server.sim().docked() == Ok(Some(true)))?;
        Ok(())
    }

    /// Joins as a viewer, through the relay only, until a picture comes.
    fn watch(&self) -> Result<(), String> {
        let relay = RelayConfig {
            server: self.relay.addr(),
            transport: RelayTransport::Tcp,
            credentials: TurnCredentials { username: RELAY_USER.into(), password: RELAY_KEY.into() },
        };
        let path = TurnPath::allocate(&relay).map_err(|e| format!("the viewer's relay: {e}"))?;
        let options = ViewerOptions { video: true, audio: false };
        let (viewer, offer) = Viewer::offer(Box::new(path), options).map_err(|e| format!("the viewer's offer: {e}"))?;
        self.port_os.offer("viewer-1", &offer);
        self.wait("the viewer to be answered", || self.port_os.answer("viewer-1").is_some())?;
        let answer = self.port_os.answer("viewer-1").unwrap_or_default();
        let session = viewer.accept(&answer).map_err(|e| format!("the viewer's answer: {e}"))?;
        session.frames().recv_timeout(DEADLINE).map(drop).map_err(|_| "the viewer saw no picture".into())
    }

    fn wait(&self, what: &str, done: impl Fn() -> bool) -> Result<(), String> {
        let deadline = Instant::now() + DEADLINE;
        while !done() {
            // The first wait after the session is stopped is for the last report.
            if let Some(exit) = self.port_os.exit().filter(|e| e.reason != ExitReason::UserStopped) {
                return Err(format!("waiting for {what}, the run ended: {exit:?}"));
            }
            if Instant::now() > deadline {
                let model = self.model.script_error();
                return Err(format!("timed out waiting for {what} (statuses {:?}, model {model:?})", self.port_os.statuses()));
            }
            std::thread::sleep(Duration::from_millis(20)); // a poll interval inside a deadline loop
        }
        Ok(())
    }
}

/// The run's log of events, as far as it is written.
fn events(folder: &Path) -> String {
    let files = std::fs::read_dir(folder.join("events/session-1")).into_iter().flatten().flatten();
    files.filter_map(|f| std::fs::read_to_string(f.path()).ok()).collect()
}

/// A model that clicks Forward once, says hello and then settles its task.
fn drives() -> Script {
    let panel = Panel::new(1024, 576);
    let click = |button: PanelButton| {
        let (x, y, w, h) = panel.button_rect(button);
        [
            json!({"type": "computer.move", "x": {"absolute": x + w / 2}, "y": {"absolute": y + h / 2}}),
            json!({"type": "computer.click", "button": "left"}),
        ]
    };
    let batch = |number: u32, commands: Vec<Value>| {
        let updates: Vec<Value> = (0u32..)
            .zip(commands)
            .map(|(i, command)| json!({"op": "ready", "command_id": format!("cmd_{number}_{i}"), "command": command}))
            .collect();
        json!({"type": "computer.commands", "event_id": format!("event_{number}"), "batch_seq": number, "updates": updates})
    };
    let results = || Step::AwaitClient { type_: "computer.command.results".into(), timeout: DEADLINE };
    let mut settle = vec![json!({"type": "computer.ink", "tool": "text1", "points": ["40,50"], "text": GREETING})];
    settle.extend(click(PanelButton::Field(Field::Move)));
    settle.push(json!({"type": "computer.text", "text": "done 1 drove a step\n"}));
    Script {
        steps: vec![
            Step::SessionCreated,
            Step::AwaitClient { type_: "input.text.append".into(), timeout: DEADLINE },
            Step::SendFresh(batch(1, click(PanelButton::Move(Motion::Forward)).to_vec())),
            results(),
            Step::SendFresh(batch(2, settle)),
            results(),
        ],
        accept_text: true,
    }
}
