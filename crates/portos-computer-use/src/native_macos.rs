//! The signed sibling executable owns the `AppKit` main thread. One bounded invocation per
//! operation, so what stays held down between them is remembered here and sent with each.
use crate::OPERATIONS;
use crate::backend::{
    AppRef, BackendCapabilities, BackendError, BackendErrorKind, BackendResult, Button, ComputerBackend, Input, NativeObservation,
    ValidatedAction, WindowRef,
};
use crate::lock;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long one reading of the person's idle time is used: each costs a process.
const IDLE_FRESH: Duration = Duration::from_millis(150);

/// Cloning shares what is held.
#[derive(Clone, Default)]
pub struct MacBackend {
    held: Arc<Mutex<Held>>,
    person: Arc<Mutex<Person>>,
}

#[derive(Default)]
struct Held {
    buttons: Vec<Button>,
    keys: Vec<String>,
    /// The window's place on screen when a button went down: positions of a
    /// drag are of the picture it began in, wherever the window is by now.
    origin: Value,
}

#[derive(Default)]
struct Person {
    watched_since: Option<Instant>,
    /// When the person last used the keyboard or mouse, and when that was read.
    last: Option<(Instant, Option<Instant>)>,
}

fn failed(e: impl std::fmt::Display) -> BackendError {
    BackendError::new(BackendErrorKind::Failed, format!("macOS computer use: {e}"))
}
fn unsupported() -> BackendError {
    BackendError::new(BackendErrorKind::Unsupported, "operation unavailable on macOS")
}
fn request<T: DeserializeOwned>(mut body: Value) -> BackendResult<T> {
    // The helper must refuse fresh input if this worker dies while it is
    // starting or waiting for an Accessibility response.
    body["workerPid"] = json!(std::process::id());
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
        Some("stale") => Err(BackendError::new(BackendErrorKind::NotFound, "focus the target and observe it again")),
        Some("unsupported") => Err(unsupported()),
        Some(_) => Err(failed("operation failed")),
        None => serde_json::from_value(value).map_err(failed),
    }
}
async fn ask<T: DeserializeOwned + Send + 'static>(body: Value) -> BackendResult<T> {
    tokio::task::spawn_blocking(move || request(body)).await.map_err(failed)?
}
fn status() -> Value {
    request(json!({"op":"status"})).unwrap_or_default()
}

impl ComputerBackend for MacBackend {
    fn capabilities(&self) -> BackendCapabilities {
        let state = status();
        BackendCapabilities {
            kind: "native".into(),
            operations: OPERATIONS.map(String::from).to_vec(),
            screen_capture_permission: state["screen"] == true,
            input_control_permission: state["input"] == true,
        }
    }
    fn interactive_session_available(&self) -> bool {
        status()["available"] == true
    }
    async fn applications(&self) -> BackendResult<Vec<AppRef>> {
        ask(json!({"op":"apps"})).await
    }
    async fn windows(&self, app_id: &str) -> BackendResult<Vec<WindowRef>> {
        Ok(self.all_windows().await?.into_iter().filter(|w| w.app_id == app_id).collect())
    }
    async fn all_windows(&self) -> BackendResult<Vec<WindowRef>> {
        ask(json!({"op":"windows"})).await
    }
    async fn observe(&self, id: &str) -> BackendResult<NativeObservation> {
        ask(json!({"op":"observe","id":id})).await
    }
    async fn capture_display(&self) -> BackendResult<NativeObservation> {
        Err(unsupported())
    }
    async fn act(&self, action: ValidatedAction) -> BackendResult<()> {
        let input = action.input;
        let body = {
            let mut held = lock(&self.held);
            // On record before it is sent: a press that may have gone in is let go.
            match &input {
                Input::ButtonDown(b) => held.buttons.push(*b),
                Input::KeyDown(k) => held.keys.push(k.clone()),
                _ => {}
            }
            json!({"op":"act","window":action.window,"input":input,"buttons":held.buttons,"keys":held.keys,"origin":held.origin})
        };
        let result = ask::<Value>(body).await;
        let mut held = lock(&self.held);
        let refused = result.as_ref().is_err_and(|e| e.kind != BackendErrorKind::Failed);
        match (&input, &result) {
            // The helper can exit between the down and up edges of a click.
            (Input::Click { button, .. }, Err(_)) if !refused && !held.buttons.contains(button) => held.buttons.push(*button),
            (Input::ButtonDown(_), Ok(done)) => held.origin = done["origin"].clone(),
            (Input::ButtonDown(b), Err(_)) if refused => held.buttons.retain(|h| h != b),
            (Input::KeyDown(k), Err(_)) if refused => held.keys.retain(|h| h != k),
            (Input::ButtonUp(b), Ok(_)) => held.buttons.retain(|h| h != b),
            (Input::KeyUp(k), Ok(_)) => held.keys.retain(|h| h != k),
            _ => {}
        }
        result.map(drop)
    }
    async fn resolve_application(&self, name: &str) -> BackendResult<AppRef> {
        self.installed(json!({"op":"resolve","app":name}), &format!("no installed application is called {name:?}")).await
    }
    async fn default_browser(&self) -> BackendResult<AppRef> {
        self.installed(json!({"op":"browser"}), "no default browser is set").await
    }
    async fn open(&self, app_id: &str, url: Option<&str>) -> BackendResult<()> {
        ask::<Value>(json!({"op":"launch","app":app_id,"url":url})).await.map(drop)
    }
    async fn focus(&self, id: &str) -> BackendResult<()> {
        ask::<Value>(json!({"op":"focus","id":id})).await.map(drop)
    }
    async fn watch_person(&self, watch: bool) {
        let mut p = lock(&self.person);
        if !watch {
            *p = Person::default();
        } else if p.watched_since.is_none() {
            p.watched_since = Some(Instant::now());
        }
    }
    /// macOS keeps the time of the last hardware input itself, which input
    /// posted to the login session, as ours is, does not change.
    async fn person_idle(&self) -> Option<u64> {
        let (since, last) = {
            let p = lock(&self.person);
            (p.watched_since?, p.last)
        };
        let at = match last {
            Some((read, at)) if read.elapsed() < IDLE_FRESH => at,
            _ => {
                let seconds = ask::<Value>(json!({"op":"idle"})).await.ok().and_then(|v| v["seconds"].as_f64());
                let idle = seconds.and_then(|s| Duration::try_from_secs_f64(s).ok());
                let at = idle.and_then(|i| Instant::now().checked_sub(i));
                lock(&self.person).last = Some((Instant::now(), at));
                at
            }
        };
        at.filter(|at| *at >= since).and_then(|at| u64::try_from(at.elapsed().as_millis()).ok())
    }
    async fn release_input(&self) -> BackendResult<()> {
        let (buttons, keys) = {
            let held = lock(&self.held);
            (held.buttons.clone(), held.keys.clone())
        };
        if buttons.is_empty() && keys.is_empty() {
            return Ok(());
        }
        ask::<Value>(json!({"op":"release","buttons":buttons,"keys":keys})).await?;
        *lock(&self.held) = Held::default();
        Ok(())
    }
}

impl MacBackend {
    async fn installed(&self, body: Value, missing: &str) -> BackendResult<AppRef> {
        ask(body).await.map_err(|e| match e.kind {
            BackendErrorKind::NotFound => BackendError::new(BackendErrorKind::NotFound, missing),
            _ => e,
        })
    }
}
