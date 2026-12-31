//! An ordinary client of the bundled `portos mcp` server. The daemon applies
//! the MCP desktop gate and the computer-use worker owns every observation.
use portos_jsonrpc::{Limits, NoopHandler, Peer, RpcError, error_codes};
use portos_voice::grok::agent::Output;
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, sync::Arc, time::Duration};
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
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        let mut child = command.spawn().map_err(|_| failure())?;
        let input = child.stdout.take().ok_or_else(failure)?;
        let output = child.stdin.take().ok_or_else(failure)?;
        let peer = Peer::spawn(input, output, "droid", Arc::new(NoopHandler), Limits::default());
        let mut client = Self { peer, child, sessions: Vec::new(), uncertain: false };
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
            if self.uncertain {
                return super::text("OUTCOME_UNKNOWN. Do not send another command. Ask the user to verify the previous result.");
            }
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
                operation = Some((target.to_owned(), act.to_owned(), id.to_owned()));
            }
        }
        // If the future is cancelled with a control outstanding, leave the
        // session frozen. A new task must not silently repeat the operation.
        self.uncertain |= name == "control";
        let result = match self.peer.request("tools/call", json!({"name":name,"arguments":arguments}), Some(WITHIN)).await {
            Ok(value) => {
                if name == "control" {
                    self.uncertain = false;
                }
                value
            }
            Err(e) => {
                let e = if name == "control" { e.into_outcome_error() } else { e.into_rpc_error() };
                if name == "control" {
                    self.uncertain = e.code == error_codes::OUTCOME_UNKNOWN;
                }
                return super::text(e.kind().unwrap_or("UNAVAILABLE"));
            }
        };
        let structured = &result["structuredContent"];
        self.uncertain |= structured["error"] == "OUTCOME_UNKNOWN" || structured["data"]["type"] == "OUTCOME_UNKNOWN";
        if let Some((route, action, id)) = operation {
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
        convert(&result)
    }

    pub(super) fn uncertain(&self) -> bool {
        self.uncertain
    }

    pub(super) async fn close(&mut self) {
        for (target, id) in self.sessions.drain(..) {
            let body = json!({"target":target,"message":"computer-use/end-session","body":{"sessionId":id}});
            let _ = self.peer.request("tools/call", json!({"name":"control","arguments":body}), Some(Duration::from_secs(2))).await;
        }
        self.peer.close().await;
        if timeout(Duration::from_secs(2), self.child.wait()).await.is_err() {
            let _ = self.child.kill().await;
        }
    }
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
