//! Instance commands shared by the daemon, app-server and ephemeral runtime.

use portos_jsonrpc::{RpcError, error_codes};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{LocalApi, config_error, issues_json, parse};

impl LocalApi {
    pub(super) async fn set_instance_enabled(&self, enabled: bool, params: Value) -> Result<Value, RpcError> {
        let _edit = self.instance_edits.lock().await;
        let rt = &self.runtime;
        let p: InstanceParams = parse(params)?;
        let desired = rt.validate().await.map_err(config_error)?;
        let instance = desired
            .instances
            .get(&p.instance)
            .ok_or_else(|| RpcError::new(error_codes::NOT_FOUND, format!("no instance {:?}", p.instance)))?;
        let (home, file) = (rt.home().clone(), instance.file.clone());
        let changed = blocking(move || portos_config::set_instance_enabled(&home, &file, enabled)).await?;
        // A daemon or app-server applies it now; a one-shot command
        // leaves it to the next runtime that starts.
        let applied = changed && rt.is_serving();
        if applied {
            self.apply_config().await?;
        }
        Ok(json!({"instance": p.instance, "enabled": enabled, "changed": changed, "applied": applied}))
    }

    pub(super) async fn restart_instance(&self, params: Value) -> Result<Value, RpcError> {
        let rt = &self.runtime;
        let p: InstanceParams = parse(params)?;
        if !rt.is_serving() {
            return Err(RpcError::new(error_codes::UNAVAILABLE, "only a daemon or app-server restarts instances"));
        }
        let result = rt.restart_instance(&p.instance).await;
        rt.check_mcp_cleanup()?;
        result?;
        Ok(json!({"instance": p.instance}))
    }

    /// `instances/create`, `instances/update` and `instances/delete`: the
    /// instance file is checked as an apply would check it, then written or
    /// removed. A daemon or app-server applies it before answering.
    pub(super) async fn edit_instance(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        use portos_config::{create_instance, delete_instance, merge_instance_config, patch_instance_config, update_instance_config};
        let _edit = self.instance_edits.lock().await;
        let rt = &self.runtime;
        let home = rt.home().clone();
        let (instance, file, changed) = match method {
            "instances/create" => {
                let p: CreateInstanceParams = parse(params)?;
                let id = p.instance.clone();
                let file = blocking(move || create_instance(&home, &p.instance, &p.plugin, &p.version, &p.config)).await?;
                (id, file, true)
            }
            "instances/update" => {
                let p: UpdateInstanceParams = parse(params)?;
                let id = p.instance.clone();
                let (file, changed) = blocking(move || match p.update {
                    ConfigUpdate::Replace { config, merge: false } => update_instance_config(&home, &p.instance, &config),
                    ConfigUpdate::Replace { config, merge: true } => merge_instance_config(&home, &p.instance, &config),
                    ConfigUpdate::Patch { set, remove } => patch_instance_config(&home, &p.instance, &Value::Object(set), &remove),
                })
                .await?;
                (id, file, changed)
            }
            _ => {
                let p: InstanceParams = parse(params)?;
                let id = p.instance.clone();
                (id, blocking(move || delete_instance(&home, &p.instance)).await?, true)
            }
        };
        let applied = changed && rt.is_serving();
        if applied {
            self.apply_config().await?;
        }
        Ok(json!({"instance": instance, "file": file.display().to_string(), "changed": changed, "applied": applied}))
    }
}

/// Runs an instance file edit off the async threads.
pub(super) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, portos_config::InstanceEditError> + Send + 'static,
) -> Result<T, RpcError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| RpcError::internal(format!("instance file task failed: {e}")))?
        .map_err(instance_edit_error)
}

/// An instance file was not written or removed; nothing was changed.
fn instance_edit_error(e: portos_config::InstanceEditError) -> RpcError {
    use portos_config::InstanceEditError as E;
    match e {
        E::InvalidName(_) | E::BadConfig(_) => RpcError::invalid_params(e.to_string()),
        E::Exists { .. } => RpcError::new(error_codes::CONFLICT, e.to_string()).with_data("reason", json!("INSTANCE_EXISTS")),
        E::NotFound { .. } => RpcError::new(error_codes::NOT_FOUND, e.to_string()),
        E::Invalid(issues) => RpcError::new(error_codes::INVALID_CONFIG, "the instance would not be valid; nothing was changed")
            .with_data("issues", issues_json(&issues)),
        E::Unreadable { .. } => RpcError::new(error_codes::INVALID_CONFIG, e.to_string()),
        E::Io { .. } => {
            RpcError::internal(e.to_string()).with_data("type", json!("INTERNAL_ERROR")).with_data("reason", json!("INSTANCE_EDIT_FAILED"))
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateInstanceParams {
    instance: String,
    plugin: String,
    version: String,
    #[serde(default)]
    config: Value,
}

#[derive(Deserialize)]
struct UpdateInstanceParams {
    instance: String,
    #[serde(flatten)]
    update: ConfigUpdate,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum ConfigUpdate {
    Replace {
        config: Value,
        #[serde(default)]
        merge: bool,
    },
    Patch {
        set: Map<String, Value>,
        remove: Vec<String>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstanceParams {
    instance: String,
}
