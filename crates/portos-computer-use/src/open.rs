//! Both app-allowlist sessions and display sessions use the same name resolver
//! and open operation. A display grant never accepts a URL or command line.
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{OwnedMutexGuard, oneshot};

use super::{
    ComputerBackend, Core, Entry, MAX_APP_NAME, MAX_URL, RpcError, Session, Value, backend_error, error_codes, fail, json, str_field,
    window_json,
};
use crate::backend::{AppRef, BackendErrorKind, WindowRef};
use crate::grant::DisplayGrant;

/// An optional, non-empty string field.
fn optional_str<'a>(body: &'a Value, key: &str) -> Result<Option<&'a str>, RpcError> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(Some(s.as_str())),
        Some(_) => Err(RpcError::invalid_params(format!("{key} must be a non-empty string"))),
    }
}

/// An application's name, never a path, a command line or arguments.
fn check_app_name(name: &str) -> Result<(), RpcError> {
    let plain = name.chars().count() <= MAX_APP_NAME && name.chars().all(|c| !c.is_control() && !r#"\/:"*?<>|%&^;`$'"#.contains(c));
    if plain && !name.trim().starts_with('-') {
        Ok(())
    } else {
        Err(RpcError::invalid_params(format!(
            "app must be an application's name, such as \"chrome\" or \"notepad.exe\", at most {MAX_APP_NAME} characters, not a path or command"
        )))
    }
}

/// An absolute `http` or `https` URL with a host, with no spaces, quotes or
/// control characters (percent-encode them), so it reaches the browser as
/// one argument and opens nothing else.
fn check_url(url: &str) -> Result<(), RpcError> {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &url[8..]
    } else if lower.starts_with("http://") {
        &url[7..]
    } else {
        ""
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let clean = url.chars().all(|c| c.is_ascii_graphic() && !r#""<>\^`{|}"#.contains(c));
    if url.len() <= MAX_URL && clean && !host.is_empty() && !host.starts_with('@') {
        Ok(())
    } else {
        Err(RpcError::invalid_params(format!(
            "url must be an http:// or https:// address with a host, at most {MAX_URL} characters, with spaces and quotes percent-encoded"
        )))
    }
}

enum Activation {
    Open(AppRef, Option<String>),
    Focus(WindowRef),
}

impl<B: ComputerBackend> Core<B> {
    /// `open`: an installed application by name (`app`), a web page in the
    /// default browser (`url`), or a page in a named browser (both). The
    /// backend says which application that is; the session must allow it.
    pub(super) async fn open(self: &Arc<Self>, body: &Value) -> Result<Value, RpcError> {
        let (id, entry) = self.entry(body)?;
        let s = self.locked(&id, &entry).await?;
        let name = optional_str(body, "app")?;
        let url = optional_str(body, "url")?;
        if name.is_none() && url.is_none() {
            return Err(RpcError::invalid_params("app or url is required"));
        }
        if let Some(name) = name {
            check_app_name(name)?;
        }
        if let Some(url) = url {
            check_url(url)?;
        }
        let app = resolve(&self.backend, name).await?;
        if !s.permits(&app.app_id) {
            return Err(fail(
                error_codes::DENIED,
                "TARGET_NOT_ALLOWED",
                format!("{} ({}) is not allowed in this session; add it to allowed_apps in the instance config", app.app_id, app.name),
            ));
        }
        let writer = self.input.clone().lock_owned().await;
        self.activate(id, entry, s, writer, Activation::Open(app, url.map(str::to_owned))).await
    }

    /// `focus-window`: brings a window to the front.
    pub(super) async fn focus(self: &Arc<Self>, body: &Value) -> Result<Value, RpcError> {
        let (session, entry) = self.entry(body)?;
        let s = self.locked(&session, &entry).await?;
        let id = str_field(body, "windowId")?;
        let writer = self.input.clone().lock_owned().await;
        let window = self.window(id, &s).await?;
        self.activate(session, entry, s, writer, Activation::Focus(window)).await
    }

    // The OS may still be activating an app after request/cancel. Keep both
    // locks until the native call returns so end-session waits for it, and
    // no input from another session can be redirected to that app.
    async fn activate(
        self: &Arc<Self>,
        id: String,
        entry: Arc<Entry>,
        session: OwnedMutexGuard<Session>,
        writer: OwnedMutexGuard<()>,
        action: Activation,
    ) -> Result<Value, RpcError> {
        let core = self.clone();
        let (reply, answer) = oneshot::channel();
        tokio::spawn(async move {
            let _writer = writer;
            if reply.is_closed() {
                return;
            }
            let result = async {
                entry.require_active(&session)?;
                core.prepare_input(&id).await?;
                entry.require_active(&session)?;
                if reply.is_closed() {
                    return Ok(Value::Null);
                }
                match action {
                    Activation::Open(app, url) => {
                        open(&core.backend, &app, url.as_deref()).await?;
                        Ok(json!({"appId": app.app_id, "appName": app.name}))
                    }
                    Activation::Focus(window) => {
                        core.backend.focus(&window.window_id).await.map_err(backend_error)?;
                        Ok(json!({"window": window_json(&window)}))
                    }
                }
            }
            .await;
            let _ = reply.send(result);
        });
        answer
            .await
            .map_err(|_| fail(error_codes::OUTCOME_UNKNOWN, "OUTCOME_UNKNOWN", "the desktop activation did not report its outcome"))?
    }
}

async fn resolve(backend: &impl ComputerBackend, name: Option<&str>) -> Result<AppRef, RpcError> {
    let found = match name {
        Some(name) => backend.resolve_application(name).await,
        None => backend.default_browser().await,
    };
    found.map_err(|e| match e.kind {
        BackendErrorKind::NotFound => fail(error_codes::NOT_FOUND, "UNKNOWN_APPLICATION", e.message),
        // Finding the application changes nothing, so nothing is unknown.
        BackendErrorKind::Failed => fail(error_codes::UNAVAILABLE, "UNKNOWN_APPLICATION", e.message),
        _ => backend_error(e),
    })
}

async fn open(backend: &impl ComputerBackend, app: &AppRef, url: Option<&str>) -> Result<(), RpcError> {
    backend.open(&app.app_id, url).await.map_err(|e| match e.kind {
        // The system could not start it: nothing was opened.
        BackendErrorKind::NotFound => fail(error_codes::NOT_FOUND, "UNKNOWN_APPLICATION", e.message),
        _ => backend_error(e),
    })
}

impl DisplayGrant {
    /// W19 runs on the display session's single input writer. Check the live grant
    /// again after inventory lookup. Never hold it over backend IO.
    pub async fn open_application(
        grant: &Mutex<Self>,
        backend: &impl ComputerBackend,
        name: &str,
        permitted: &dyn Fn() -> bool,
    ) -> Result<bool, RpcError> {
        if name.trim().is_empty() || check_app_name(name).is_err() || !permitted() {
            return Ok(false);
        }
        grant.lock().unwrap_or_else(PoisonError::into_inner).granted()?;
        let app = match resolve(backend, Some(name)).await {
            Ok(app) => app,
            Err(e) if e.code == error_codes::NOT_FOUND => return Ok(false),
            Err(e) => return Err(e),
        };
        if !permitted() {
            return Ok(false);
        }
        grant.lock().unwrap_or_else(PoisonError::into_inner).granted()?;
        open(backend, &app, None).await.map(|()| true)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::FakeBackend;
    use crate::grant::{DisplayInfo, DisplaySelection, ScreenRect, SessionEvent};

    #[tokio::test]
    async fn display_open_accepts_only_an_installed_name_and_rechecks_permission() {
        let backend = FakeBackend::default();
        let mut grant = DisplayGrant::new(DisplaySelection::Primary);
        let bounds = ScreenRect { x: 0, y: 0, width: 640, height: 480 };
        grant.bind(&[DisplayInfo { id: "main".into(), primary: true, bounds }]).unwrap();
        let grant = Mutex::new(grant);
        for name in ["", "not installed", "C:\\chrome.exe", "https://example.invalid", "-chrome"] {
            assert!(!DisplayGrant::open_application(&grant, &backend, name, &|| true).await.unwrap());
        }
        let checks = std::cell::Cell::new(0);
        assert!(
            !DisplayGrant::open_application(&grant, &backend, "Google Chrome", &|| {
                checks.set(checks.get() + 1);
                checks.get() == 1
            })
            .await
            .unwrap()
        );
        assert!(backend.with_state(|s| s.effects.is_empty()));
        assert!(DisplayGrant::open_application(&grant, &backend, "Google Chrome", &|| true).await.unwrap());
        grant.lock().unwrap().on_session_event(SessionEvent::Revoked);
        let e = DisplayGrant::open_application(&grant, &backend, "Google Chrome", &|| true).await.unwrap_err();
        assert_eq!(e.kind(), Some("DENIED"));
        assert_eq!(e.data.unwrap()["reason"], "DISPLAY_GRANT_REQUIRED");
        assert_eq!(backend.with_state(|s| s.effects.clone()), ["Open(chrome.exe, None)"]);
    }
}
