//! Start and reap the Codex process tree.

use super::{
    CodexChild, CodexIo, Duration, Error, Launch, MAX_LINE, MAX_NOTIFICATIONS, RpcError, SHUTDOWN_WITHIN, client_error, not_found,
    rpc_error, user_home,
};
use codex_jsonrpc::Limits;
use portos_codex::{ChildLauncher, ProcessError, client};

impl Launch {
    /// Starts `program app-server` with stderr discarded at launch. Worker
    /// diagnostics can contain credentials. Kill the process tree if Codex
    /// does not initialize within `initialize`.
    pub(super) async fn start(&self, initialize: Duration) -> Result<(CodexChild, CodexIo), RpcError> {
        let program = &self.program;
        let launcher = ChildLauncher::new(program, self.client.clone());
        let mut child = launcher.spawn(&self.codex_home, &user_home(), &[]).map_err(|e| match e {
            ProcessError::Spawn(e) => not_found(program, &e.text()),
            _ => not_found(program, "it did not start"),
        })?;
        let limits = Limits {
            line_bytes: MAX_LINE,
            pending_requests: 128,
            notifications: MAX_NOTIFICATIONS,
            request_timeout: self.deadlines.request,
        };
        let mut io = child.take_io(limits).map_err(|_| not_found(program, "no stdio"))?;
        let initialized = match tokio::time::timeout(initialize, client::initialize(&mut io, &self.client)).await {
            Ok(r) => r.map_err(|e| client_error("initialize", e)),
            Err(_) => Err(rpc_error("initialize", Error::Deadline)),
        };
        if let Err(e) = initialized {
            // Killed while its pipes are open: one that saw them close
            // would exit first, leaving what it started behind.
            kill_tree(child).await;
            drop(io);
            return Err(e);
        }
        Ok((child, io))
    }
}

/// Kills Codex and what it started (its MCP servers, a command it was
/// running), then reaps it.
pub(super) async fn kill_tree(mut child: CodexChild) {
    if let Some(pid) = child.id() {
        let _ = tokio::time::timeout(SHUTDOWN_WITHIN, kill_descendants(pid)).await;
    }
    if child.shutdown(SHUTDOWN_WITHIN).await.is_err() {
        eprintln!("agent: the old codex app-server did not exit");
    }
}

/// Kills `pid` and what it started. `pid` first, so it can start nothing
/// more: `taskkill /T` missed a child started while it ran, and every child
/// of a Codex that had already exited.
#[cfg(windows)]
async fn kill_descendants(pid: u32) {
    // `pid` names no other process: `kill_tree` still holds the child.
    let ended = tokio::task::spawn_blocking(move || portos_windows_desktop::end_tree(pid, SHUTDOWN_WITHIN)).await;
    if !matches!(ended, Ok(true)) {
        eprintln!("agent: something the old codex app-server started may still be running");
    }
}

/// Kills `pid`'s descendants, found with `pgrep -P` while their parents are
/// still there; the caller kills `pid`.
#[cfg(unix)]
async fn kill_descendants(pid: u32) {
    use std::process::Stdio;
    let mut parents = vec![pid];
    let mut found = Vec::new();
    while let Some(parent) = parents.pop() {
        let Ok(out) = tokio::process::Command::new("pgrep").arg("-P").arg(parent.to_string()).stderr(Stdio::null()).output().await else {
            return;
        };
        for child in String::from_utf8_lossy(&out.stdout).split_whitespace().filter_map(|p| p.parse::<u32>().ok()) {
            found.push(child.to_string());
            parents.push(child);
        }
    }
    if !found.is_empty() {
        let _ = tokio::process::Command::new("kill").arg("-KILL").args(&found).stderr(Stdio::null()).status().await;
    }
}
