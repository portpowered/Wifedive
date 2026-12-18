use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine as _;
use portos_domain::protocol::{
    AttributesQueryParams, DispatchParams, DispatchResult, HealthResult, HealthStatus, InstanceStartParams, RoutesEnumerateResult,
};
use portos_domain::{Availability, CAPABILITY_PREFIX, InterfaceRef, WorkerRoute};
use portos_plugin_sdk::{Context, Plugin, RpcError, completed, error_codes};
use serde_json::{Map, Value, json};

/// Deterministic light plugin: each configured light implements
/// `power` 1.0 (`turn-on`, `turn-off`) and reports a `power` attribute.
/// State persists in the instance data directory, like a real plugin.
///
/// Config: `lights = [{id, name}]` (default: living-room, kitchen),
/// `fail_start`, `start_delay_ms` (a plugin slow to start), `exit_on_dispatch` (simulates a crash mid-command),
/// `dispatch_delay_ms`, `event_on_dispatch` (an `interface/event` name the
/// light publishes with `message/publish` after each command; a refusal
/// fails the command). While a file `unhealthy` exists in the data
/// directory, `instance/health` reports `degraded` with its text.
/// `speaker = true` makes each light a speaker too, for Port OS Cloud's
/// media profile: the `speaker` interface (no messages) and a `muted`
/// attribute that is true while the light is off.
/// `config/validate` refuses two lights with one ID; a delayed command
/// reports `request/progress` before it waits.
#[derive(Default)]
pub struct MockLight {
    state: Mutex<Option<Started>>,
    /// In-process workers simulate a crash by dropping the connection
    /// instead of exiting the (test) process.
    in_process: bool,
}

struct Started {
    ctx: Context,
    lights: Vec<(String, String)>,
    power: BTreeMap<String, bool>,
    state_file: PathBuf,
    exit_on_dispatch: bool,
    delay: Duration,
    revision: u64,
    event: Option<String>,
    speaker: bool,
}

fn power_ns() -> String {
    format!("{CAPABILITY_PREFIX}power")
}

impl MockLight {
    #[must_use]
    pub fn in_process() -> Self {
        Self { state: Mutex::new(None), in_process: true }
    }

    fn with<T>(&self, f: impl FnOnce(&mut Started) -> Result<T, RpcError>) -> Result<T, RpcError> {
        let mut guard = self.state.lock().map_err(|_| RpcError::internal("state poisoned"))?;
        let started = guard.as_mut().ok_or_else(|| RpcError::new(error_codes::UNAVAILABLE, "not started"))?;
        f(started)
    }
}

impl Plugin for MockLight {
    async fn validate_config(&self, config: &Value) -> Result<(), RpcError> {
        let mut seen = std::collections::BTreeSet::new();
        for id in config.get("lights").and_then(Value::as_array).into_iter().flatten().filter_map(|l| l.get("id")?.as_str()) {
            if !seen.insert(id) {
                return Err(RpcError::new(error_codes::INVALID_CONFIG, format!("two lights have the ID {id:?}")));
            }
        }
        Ok(())
    }

    async fn start(&self, ctx: Context, params: InstanceStartParams) -> Result<(), RpcError> {
        let cfg = &params.config;
        if cfg.get("fail_start").and_then(Value::as_bool) == Some(true) {
            return Err(RpcError::new(error_codes::INVALID_CONFIG, "fail_start requested by test config"));
        }
        // A plugin slow to start, as one that looks for devices first.
        if let Some(ms) = cfg.get("start_delay_ms").and_then(Value::as_u64) {
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
        }
        if !self.in_process && cfg["echo_secret"].as_bool() == Some(true) {
            let credential = ctx.secret("diagnostic-key").await?;
            let b64 = base64::engine::general_purpose::STANDARD.encode(&credential);
            let url = credential.bytes().fold(String::new(), |mut out, byte| {
                use std::fmt::Write as _;
                let _ = write!(out, "%{byte:02X}");
                out
            });
            eprintln!("{}oversized tail token={credential}", "x".repeat(9_000));
            eprintln!("mock diagnostic credential={credential} base64={b64} url={url}");
        }
        let lights: Vec<(String, String)> = match cfg.get("lights").and_then(Value::as_array) {
            Some(list) => {
                list.iter().filter_map(|l| Some((l.get("id")?.as_str()?.to_owned(), l.get("name")?.as_str()?.to_owned()))).collect()
            }
            None => vec![("living-room".into(), "Living room".into()), ("kitchen".into(), "Kitchen".into())],
        };
        let state_file = PathBuf::from(&params.data_directory).join("state.json");
        let saved: BTreeMap<String, bool> =
            std::fs::read_to_string(&state_file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let power = lights.iter().map(|(id, _)| (id.clone(), saved.get(id).copied().unwrap_or(true))).collect();
        let started = Started {
            ctx,
            lights,
            power,
            state_file,
            exit_on_dispatch: cfg.get("exit_on_dispatch").and_then(Value::as_bool) == Some(true),
            delay: Duration::from_millis(cfg.get("dispatch_delay_ms").and_then(Value::as_u64).unwrap_or(0)),
            revision: 1,
            event: cfg.get("event_on_dispatch").and_then(Value::as_str).map(str::to_owned),
            speaker: cfg.get("speaker").and_then(Value::as_bool) == Some(true),
        };
        *self.state.lock().map_err(|_| RpcError::internal("state poisoned"))? = Some(started);
        Ok(())
    }

    async fn routes(&self) -> Result<RoutesEnumerateResult, RpcError> {
        self.with(|s| {
            let routes = s
                .lights
                .iter()
                .map(|(id, name)| {
                    let mut interfaces = vec![InterfaceRef { name: power_ns(), version: "1.0".into(), ..Default::default() }];
                    if s.speaker {
                        interfaces.push(InterfaceRef {
                            name: format!("{CAPABILITY_PREFIX}speaker"),
                            version: "1.0".into(),
                            ..Default::default()
                        });
                    }
                    WorkerRoute {
                        native_id: id.clone(),
                        display_name: name.clone(),
                        interfaces,
                        availability: Availability::Ready,
                        attributes: attrs(s.power.get(id).copied().unwrap_or(false), s.speaker),
                        ontological_types: vec![if s.speaker { "SPEAKER" } else { "LIGHT" }.into()],
                        manufacturer: None,
                        model: None,
                        mac_addresses: Vec::new(),
                    }
                })
                .collect();
            Ok(RoutesEnumerateResult { revision: s.revision, routes })
        })
    }

    async fn dispatch(&self, params: DispatchParams) -> Result<DispatchResult, RpcError> {
        let (delay, exit, ctx) = self.with(|s| Ok((s.delay, s.exit_on_dispatch, s.ctx.clone())))?;
        if !delay.is_zero() {
            ctx.progress(Some("waiting"), Some(0.0)).await;
            tokio::time::sleep(delay).await;
        }
        if exit {
            // Simulate a crash after the side effect may have happened.
            if !self.in_process {
                std::process::exit(3);
            }
            let ctx = self.with(|s| Ok(s.ctx.clone()))?;
            ctx.abort().await;
            std::future::pending::<()>().await;
        }
        let header = &params.message.header;
        if header.namespace != power_ns() {
            return Err(RpcError::new(error_codes::UNSUPPORTED, format!("unsupported interface {}", header.namespace)));
        }
        let on = match header.name.as_str() {
            "turn-on" => true,
            "turn-off" => false,
            other => return Err(RpcError::new(error_codes::UNSUPPORTED, format!("unsupported message power/{other}"))),
        };
        let (ctx, revision, event, speaker) = self.with(|s| {
            if !s.power.contains_key(&params.local_route_id) {
                return Err(RpcError::new(error_codes::NOT_FOUND, format!("no light {:?}", params.local_route_id)));
            }
            s.power.insert(params.local_route_id.clone(), on);
            s.revision += 1;
            let text = serde_json::to_string(&s.power).map_err(|e| RpcError::internal(e.to_string()))?;
            std::fs::write(&s.state_file, text).map_err(|e| RpcError::internal(e.to_string()))?;
            Ok((s.ctx.clone(), s.revision, s.event.clone(), s.speaker))
        })?;
        ctx.publish_attributes(&params.local_route_id, revision, attrs(on, speaker)).await;
        if let Some(name) = event {
            ctx.publish_event(&params.local_route_id, &name, json!({ "on": on })).await?;
        }
        Ok(completed())
    }

    async fn health(&self) -> HealthResult {
        let detail = self.with(|s| Ok(std::fs::read_to_string(s.state_file.with_file_name("unhealthy")).ok())).ok().flatten();
        match detail {
            Some(detail) => HealthResult { status: HealthStatus::Degraded, detail: Some(detail) },
            None => HealthResult { status: HealthStatus::Ok, detail: None },
        }
    }

    async fn query_attributes(&self, params: AttributesQueryParams) -> Result<Map<String, Value>, RpcError> {
        self.with(|s| {
            s.power
                .get(&params.native_id)
                .map(|on| attrs(*on, s.speaker))
                .ok_or_else(|| RpcError::new(error_codes::NOT_FOUND, format!("no light {:?}", params.native_id)))
        })
    }
}

fn attrs(on: bool, speaker: bool) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("power".into(), json!(if on { "on" } else { "off" }));
    if speaker {
        m.insert("muted".into(), json!(!on));
    }
    m
}
