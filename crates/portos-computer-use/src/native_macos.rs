//! The signed sibling executable owns the `AppKit` main thread. One bounded invocation per operation.
use crate::OPERATIONS;
use crate::backend::{
    AppRef, BackendCapabilities, BackendError, BackendErrorKind, BackendResult, ComputerBackend, NativeObservation, ValidatedAction,
    WindowRef,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

#[derive(Clone)]
pub struct MacBackend;

fn failed(e: impl std::fmt::Display) -> BackendError {
    BackendError::new(BackendErrorKind::Failed, format!("macOS computer use: {e}"))
}
fn unsupported() -> BackendError {
    BackendError::new(BackendErrorKind::Unsupported, "operation unavailable on macOS")
}
fn request<T: DeserializeOwned>(body: &Value) -> BackendResult<T> {
    let path = std::env::current_exe().and_then(std::fs::canonicalize).map_err(failed)?.with_file_name("portos-mac-backend");
    let mut child = Command::new(path).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().map_err(failed)?;
    let sent = child
        .stdin
        .take()
        .ok_or_else(|| failed("no input pipe"))
        .and_then(|mut pipe| pipe.write_all(body.to_string().as_bytes()).map_err(failed));
    let out = child.wait_with_output().map_err(failed)?;
    sent?;
    if !out.status.success() {
        return Err(failed("helper exited unexpectedly"));
    }
    let value: Value = serde_json::from_slice(&out.stdout).map_err(failed)?;
    match value["error"].as_str() {
        Some("permission") => {
            Err(BackendError::new(BackendErrorKind::Permission, "check Screen Recording and Accessibility in System Settings"))
        }
        Some("unknownApp") => Err(BackendError::new(BackendErrorKind::NotFound, "application is not installed or cannot open this page")),
        Some("stale") => Err(BackendError::new(BackendErrorKind::NotFound, "focus the target and observe it again")),
        Some("unsupported") => Err(unsupported()),
        Some(_) => Err(failed("operation failed")),
        None => serde_json::from_value(value).map_err(failed),
    }
}
fn status() -> Value {
    request(&json!({"op":"status"})).unwrap_or_default()
}

impl ComputerBackend for MacBackend {
    fn capabilities(&self) -> BackendCapabilities {
        let state = status();
        BackendCapabilities {
            kind: "native".into(),
            operations: OPERATIONS
                .into_iter()
                .filter(|s| !matches!(*s, "perform-element-action" | "set-element-value"))
                .map(String::from)
                .collect(),
            screen_capture_permission: state["screen"] == true,
            input_control_permission: state["input"] == true,
        }
    }
    fn interactive_session_available(&self) -> bool {
        status()["available"] == true
    }
    async fn applications(&self) -> BackendResult<Vec<AppRef>> {
        request(&json!({"op":"apps"}))
    }
    async fn windows(&self, app_id: &str) -> BackendResult<Vec<WindowRef>> {
        Ok(self.all_windows().await?.into_iter().filter(|w| w.app_id == app_id).collect())
    }
    async fn all_windows(&self) -> BackendResult<Vec<WindowRef>> {
        request(&json!({"op":"windows"}))
    }
    async fn observe(&self, id: &str) -> BackendResult<NativeObservation> {
        request(&json!({"op":"observe","id":id}))
    }
    async fn capture_display(&self) -> BackendResult<NativeObservation> {
        Err(unsupported())
    }
    async fn act(&self, action: ValidatedAction) -> BackendResult<()> {
        request::<Value>(&json!({"op":"act","window":action.window,"input":action.input})).map(drop)
    }
    async fn launch(&self, app_id: &str) -> BackendResult<()> {
        request::<Value>(&json!({"op":"launch","app":app_id})).map(drop)
    }
    async fn resolve_application(&self, name: &str) -> BackendResult<AppRef> {
        request(&json!({"op":"resolve", "name":name}))
    }
    async fn default_browser(&self) -> BackendResult<AppRef> {
        request(&json!({"op":"browser"}))
    }
    async fn open(&self, app_id: &str, url: Option<&str>) -> BackendResult<()> {
        request::<Value>(&json!({"op":"open","app":app_id,"url":url})).map(drop)
    }
    async fn focus(&self, id: &str) -> BackendResult<()> {
        request::<Value>(&json!({"op":"focus","id":id})).map(drop)
    }
    async fn release_input(&self) -> BackendResult<()> {
        Ok(())
    } // each action sends both edges
}
