//! An ordinary client of the bundled `portos mcp` server. The daemon applies
//! the MCP desktop gate and the computer-use worker owns every observation.
use portos_jsonrpc::{Limits, NoopHandler, Peer, RpcError, error_codes};
use portos_voice::grok::agent::Output;
use serde_json::{Value, json};
use std::{
    path::Path,
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::process::{Child, Command};
use tokio::time::timeout;

const WITHIN: Duration = Duration::from_secs(25);

pub(super) struct Client {
    peer: Peer,
    child: Child,
    // The host closes only sessions created here. Never accept a session
    // id copied out of a screenshot, another conversation or a tool answer.
    sessions: Vec<(String, String)>,
    uncertain: bool,
    takeover: Takeover,
}

/// A provider can issue several tool calls with different IDs for a single
/// request. Only input that arrived after the person took over can resume.
#[derive(Default)]
struct Takeover {
    stopped_at: Option<Instant>,
    interrupted: bool,
}

impl Takeover {
    fn observe(&mut self, result: &Value) {
        let reason = &result["data"]["reason"];
        let halt = &result["response"]["body"]["stopReason"];
        if [reason, halt].iter().any(|v| matches!(v.as_str(), Some("USER_ACTIVE" | "STOP_REQUESTED"))) {
            self.stopped_at = Some(Instant::now());
            self.interrupted = true;
        }
    }

    fn begin(&mut self, requested: Instant) -> bool {
        if self.stopped_at.is_some_and(|at| requested <= at) {
            return false;
        }
        self.interrupted = false;
        true
    }
}

/// Cancelling a task drops its future. End only its own input session
/// so queued opens, focus changes and input stop and held keys are released.
/// Dropping the RPC alone cannot do that.
struct RunningActions(Option<(Peer, String, String)>);

impl Drop for RunningActions {
    fn drop(&mut self) {
        if let Some((peer, target, id)) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move { end_session(&peer, target, id).await });
        }
    }
}

async fn end_session(peer: &Peer, target: String, id: String) {
    let body = json!({"target":target,"message":"computer-use/end-session","body":{"sessionId":id}});
    let _ = peer.request("tools/call", json!({"name":"control","arguments":body}), Some(Duration::from_secs(2))).await;
}

fn failure() -> RpcError {
    RpcError::new(error_codes::UNAVAILABLE, "The local Port OS tool server could not start.")
}

impl Client {
    pub(super) async fn start(portos: &Path, home: &Path, require_daemon: bool) -> Result<Self, RpcError> {
        let mut command = Command::new(portos);
        command.arg("--home").arg(home);
        if require_daemon {
            command.arg("--no-ephemeral");
        }
        command.arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
        // Keep the cleanup channel alive while the CLI handles Ctrl-C.
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        let mut child = command.spawn().map_err(|_| failure())?;
        let input = child.stdout.take().ok_or_else(failure)?;
        let output = child.stdin.take().ok_or_else(failure)?;
        let peer = Peer::spawn(input, output, "droid", Arc::new(NoopHandler), Limits::default());
        let mut client = Self { peer, child, sessions: Vec::new(), uncertain: false, takeover: Takeover::default() };
        client.initialize().await?;
        Ok(client)
    }

    async fn initialize(&mut self) -> Result<(), RpcError> {
        let params = json!({
            "protocolVersion":portos_local_mcp::SUPPORTED_PROTOCOL_VERSIONS[0],
            "capabilities":{},"clientInfo":{"name":"portos-agent","version":env!("CARGO_PKG_VERSION")}
        });
        let hello = self.peer.request("initialize", params, Some(WITHIN)).await.map_err(portos_jsonrpc::CallError::into_rpc_error)?;
        if hello["serverInfo"]["name"] != "portos" || !hello["capabilities"]["tools"].is_object() {
            return Err(failure());
        }
        self.peer.notify("notifications/initialized", json!({})).await.map_err(portos_jsonrpc::CallError::into_rpc_error)
    }

    pub(super) async fn call(&mut self, name: &str, arguments: Value) -> Output {
        if !matches!(name, "endpoint_query" | "endpoint_show" | "control") || !arguments.is_object() {
            return super::text("Unknown or malformed Port OS tool.");
        }
        let mut operation = None;
        if name == "control" {
            let target = arguments["target"].as_str().unwrap_or_default();
            let message = arguments["message"].as_str().unwrap_or_default();
            let Ok(reference) = portos_domain::MessageRef::parse(message) else {
                return super::text("Use interface/action from a Port OS route.");
            };
            // A delegate must not start a second assistant or send input to
            // the user's own voice or screen-sharing call.
            let interface = reference.namespace.rsplit('/').next().unwrap_or_default();
            if matches!(interface, "assistant-session" | "wifedive" | "generative-ui") {
                return super::text("This tool cannot start or control another assistant session.");
            }
            if interface == "computer-use" {
                let act = reference.name.as_str();
                let id = arguments["body"]["sessionId"].as_str().unwrap_or_default();
                if act == "start-session" {
                    if let Some((_, existing)) = self.sessions.iter().find(|(route, _)| route == target) {
                        return super::text(json!({"sessionId":existing, "alreadyOpen":true}).to_string());
                    }
                    if self.sessions.len() >= 4 {
                        return super::text("End an existing computer session first.");
                    }
                } else if !self.sessions.iter().any(|(route, own)| route == target && own == id) {
                    return super::text("Start a computer session first. Use the same target and returned sessionId for the whole task.");
                }
                if act == "perform-actions" && arguments["body"].get("keepHeldMs").is_some_and(|v| v != 0) {
                    return super::text("Keep the entire input in a single list. No keys or buttons may stay down between lists.");
                }
                operation = Some((target.to_owned(), act.to_owned(), id.to_owned()));
            }
            let cleanup = operation.as_ref().is_some_and(|(_, act, _)| matches!(act.as_str(), "stop-actions" | "end-session"));
            if self.uncertain && !cleanup {
                return super::text("OUTCOME_UNKNOWN. Do not send another command. Ask the user to verify the previous result.");
            }
            if self.takeover.interrupted && !cleanup {
                return super::text("The person interrupted the last action. Stop and ask before continuing.");
            }
        }
        // Losing an observation must not block the next task. An input that
        // might already have reached a worker must never be replayed.
        let risky = may_act(name, operation.as_ref().map(|(_, action, _)| action.as_str()));
        let mut running = RunningActions(operation.as_ref().and_then(|(target, act, id)| {
            matches!(act.as_str(), "perform-actions" | "open" | "focus-window").then(|| (self.peer.clone(), target.clone(), id.clone()))
        }));
        self.uncertain |= risky;
        let result = match self.peer.request("tools/call", json!({"name":name,"arguments":arguments}), Some(WITHIN)).await {
            Ok(value) => {
                if risky {
                    self.uncertain = false;
                }
                value
            }
            Err(e) => {
                let e = if risky { e.into_outcome_error() } else { e.into_rpc_error() };
                if risky {
                    self.uncertain = e.code == error_codes::OUTCOME_UNKNOWN;
                }
                return super::text(e.kind().unwrap_or("UNAVAILABLE"));
            }
        };
        let structured = &result["structuredContent"];
        self.uncertain |= risky && (structured["error"] == "OUTCOME_UNKNOWN" || structured["data"]["type"] == "OUTCOME_UNKNOWN");
        if let Some((route, action, id)) = operation {
            self.takeover.observe(structured);
            if action == "perform-actions" {
                let outcome = &structured["response"]["body"];
                self.uncertain |= unsafe_input_state(outcome);
            }
            if action == "start-session" && result["isError"] == false {
                if let Some(session) = structured["response"]["body"]["sessionId"].as_str() {
                    self.sessions.push((route, session.to_owned()));
                }
            } else if (action == "end-session" && result["isError"] == false)
                || matches!(structured["data"]["reason"].as_str(), Some("SESSION_EXPIRED" | "SESSION_NOT_FOUND"))
            {
                self.sessions.retain(|(target, own)| *target != route || *own != id);
            }
        }
        // A native release can fail even after all actions completed.
        // Keep the drop guard armed so ending the session tries to release again.
        if !self.uncertain {
            running.0 = None;
        }
        convert(&result)
    }

    pub(super) fn begin_task(&mut self, requested: Instant) -> bool {
        self.takeover.begin(requested)
    }

    pub(super) fn uncertain(&self) -> bool {
        self.uncertain
    }

    pub(super) async fn close(&mut self) {
        for (target, id) in self.sessions.drain(..) {
            end_session(&self.peer, target, id).await;
        }
        self.peer.close().await;
        if timeout(Duration::from_secs(2), self.child.wait()).await.is_err() {
            let _ = self.child.kill().await;
        }
    }
}

fn may_act(name: &str, computer_operation: Option<&str>) -> bool {
    name == "control" && !matches!(computer_operation, Some("observe" | "list-windows" | "start-session" | "stop-actions" | "end-session"))
}

fn unsafe_input_state(body: &Value) -> bool {
    body["outcome"] == "UNKNOWN"
        || ["heldButtons", "heldKeys"].iter().any(|field| body[field].as_array().is_some_and(|held| !held.is_empty()))
}

// Structured fields carry the typed error and observation IDs. The image
// bytes are separate MCP content blocks. Ignore external URLs and audio.
fn convert(result: &Value) -> Output {
    let structured = &result["structuredContent"];
    let mut out = super::text(if structured.is_object() { structured.to_string() } else { String::new() });
    for block in result["content"].as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("text") if !structured.is_object() => out.text.push_str(block["text"].as_str().unwrap_or_default()),
            Some("image") if result["isError"] == false && out.images.len() < 4 => {
                if let (Some(mime @ ("image/png" | "image/jpeg")), Some(data)) = (block["mimeType"].as_str(), block["data"].as_str()) {
                    out.images.push(format!("data:{mime};base64,{data}"));
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_tool_id_cannot_resume_control_after_a_takeover() {
        for refusal in [
            json!({"response":{"body":{"stopReason":"USER_ACTIVE"}}}),
            json!({"response":{"body":{"stopReason":"STOP_REQUESTED"}}}),
            json!({"data":{"reason":"USER_ACTIVE"}}),
        ] {
            let mut gate = Takeover::default();
            let first = Instant::now();
            assert!(gate.begin(first));
            gate.observe(&refusal);
            let at = gate.stopped_at.unwrap();
            gate.observe(&json!({"response":{"body":{"ended":true}}}));
            assert!(!gate.begin(first));
            assert!(!gate.begin(at));
            assert!(gate.interrupted);
            assert!(gate.begin(at + Duration::from_secs(1)));
            assert!(!gate.interrupted);
            assert!(!gate.begin(first));
        }
    }

    #[test]
    fn cancelling_a_screen_read_does_not_prevent_the_next_task() {
        for action in ["list-windows", "observe", "start-session", "end-session", "stop-actions"] {
            assert!(!may_act("control", Some(action)));
        }
        for action in ["open", "focus-window", "perform-actions"] {
            assert!(may_act("control", Some(action)));
        }
        assert!(may_act("control", None));
        assert!(!may_act("endpoint_query", None));
    }

    #[test]
    fn a_failed_release_is_unsafe_even_if_every_action_completed() {
        let mut completed = json!({"outcome":"COMPLETED","heldButtons":[],"heldKeys":[]});
        assert!(!unsafe_input_state(&completed));
        completed["heldButtons"] = json!(["LEFT"]);
        assert!(unsafe_input_state(&completed));
        completed["heldButtons"] = json!([]);
        completed["heldKeys"] = json!(["Shift"]);
        assert!(unsafe_input_state(&completed));
        assert!(unsafe_input_state(&json!({"outcome":"UNKNOWN"})));
    }
}
