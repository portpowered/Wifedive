use std::sync::Arc;

use portos_jsonrpc::{RpcError, error_codes};
use serde_json::Value;

#[cfg(test)]
mod tests;

/// A device-code link run by a long-lived runtime (daemon or embedded
/// app-server) for a local client such as the app (architecture plan §8,
/// M13): `cloud/link` starts it and returns the code at once, the runtime
/// polls the token service in the background, and `cloud/status` shows
/// `linking` until the grant is stored. One link runs at a time; asking
/// again returns the same code.
pub struct Linker {
    state: Arc<tokio::sync::Mutex<LinkState>>,
    stop: tokio_util::sync::CancellationToken,
}

enum LinkState {
    Idle,
    Pending { view: Value, cancel: tokio_util::sync::CancellationToken },
    Failed(RpcError),
}

impl LinkState {
    fn status_fields(&self) -> Option<Value> {
        match self {
            Self::Idle => None,
            Self::Pending { view, .. } => Some(view.clone()),
            Self::Failed(e) => Some(serde_json::json!({"lastLinkError": e})),
        }
    }

    fn after_poll(
        home: &portos_config::Home,
        key: &portos_cloud::DpopKey,
        outcome: Result<portos_cloud::TokenReply, RpcError>,
        on_linked: impl FnOnce(),
    ) -> Self {
        use portos_cloud::GrantStore;

        let stored = outcome.and_then(|reply| {
            let grant = portos_cloud::Grant::new(&reply, key, portos_cloud::unix_now());
            portos_cloud::FileGrantStore::new(home).save(&grant)
        });
        match stored {
            Ok(()) => {
                tracing::info!("linked to Port OS Cloud");
                on_linked();
                Self::Idle
            }
            Err(e) => {
                tracing::warn!(error = %e.message, "the Port OS Cloud link did not complete");
                Self::Failed(e)
            }
        }
    }
}

impl Default for Linker {
    fn default() -> Self {
        Self { state: Arc::new(tokio::sync::Mutex::new(LinkState::Idle)), stop: tokio_util::sync::CancellationToken::new() }
    }
}

impl Drop for Linker {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Linker {
    /// Starts a link for `home`, or returns the one already waiting.
    /// `on_linked` runs once the grant is stored.
    pub async fn start(
        &self,
        home: &portos_config::Home,
        device_client: &portos_config::model::DeviceClientSection,
        on_linked: impl FnOnce() + Send + 'static,
    ) -> Result<Value, RpcError> {
        let mut state = self.state.lock().await;
        if let LinkState::Pending { view, .. } = &*state {
            return Ok(view.clone());
        }
        if portos_cloud::stored_status(home)?["linked"] == true {
            return Err(RpcError::new(
                error_codes::CONFLICT,
                "this computer is already linked to Port OS Cloud; unlink it first to link it again",
            )
            .with_data("reason", serde_json::json!("ALREADY_LINKED")));
        }
        // A link that cannot start (no network, a refused request) is the
        // last failure too, for `cloud/status`.
        let started = async {
            let endpoints = portos_cloud::Endpoints::from_config(device_client)?;
            let http = portos_cloud::HttpsClient::new()?;
            let key = portos_cloud::DpopKey::generate().map_err(RpcError::internal)?;
            let auth = portos_cloud::start(&http, &endpoints, &key).await?;
            Ok::<_, RpcError>((endpoints, http, key, auth))
        };
        let (endpoints, http, key, auth) = match started.await {
            Ok(started) => started,
            Err(e) => {
                *state = LinkState::Failed(e.clone());
                return Err(e);
            }
        };
        let view = serde_json::json!({
            "linked": false,
            "state": "linking",
            "userCode": auth.user_code,
            "verificationUri": auth.verification_uri,
            "verificationUriComplete": auth.verification_uri_complete,
            "expiresAt": portos_cloud::unix_now() + auth.expires_in,
        });
        let cancel = self.stop.child_token();
        *state = LinkState::Pending { view: view.clone(), cancel: cancel.clone() };
        let (shared, home) = (self.state.clone(), home.clone());
        tokio::spawn(async move {
            let outcome = tokio::select! {
                () = cancel.cancelled() => return,
                r = portos_cloud::poll(&http, &endpoints, &key, &auth) => r,
            };
            let mut state = shared.lock().await;
            // An unlink that cancelled the link while the reply was on its
            // way wins: nothing is stored.
            if cancel.is_cancelled() {
                return;
            }
            *state = LinkState::after_poll(&home, &key, outcome, on_linked);
        });
        Ok(view)
    }

    /// Fields added to status while a link is pending or has failed.
    pub async fn status(&self) -> Option<Value> {
        self.state.lock().await.status_fields()
    }

    /// Reads the stored grant and pending link under the same lock used to
    /// finish approval. A status poll sees either the pending link or its
    /// stored grant, including when approval finishes during the poll.
    pub(crate) async fn status_with_grant(&self, home: &portos_config::Home) -> Result<Value, RpcError> {
        let state = self.state.lock().await;
        let mut status = portos_cloud::stored_status(home)?;
        if status["linked"] == false
            && let Some(Value::Object(extra)) = state.status_fields()
            && let Some(fields) = status.as_object_mut()
        {
            fields.extend(extra);
        }
        Ok(status)
    }

    /// Abandons a waiting link and forgets a failed one. True if a link was
    /// waiting.
    pub async fn cancel(&self) -> bool {
        let mut state = self.state.lock().await;
        let was_pending = match &*state {
            LinkState::Pending { cancel, .. } => {
                cancel.cancel();
                true
            }
            _ => false,
        };
        *state = LinkState::Idle;
        was_pending
    }
}
