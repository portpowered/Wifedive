//! The worker protocol endpoint for the computer-use policy engine.

use crate::{ComputerBackend, Engine, LocalBackend, ROUTE_ID, Settings, ns};
use portos_domain::protocol::{AttributesQueryParams, DispatchParams, DispatchResult, InstanceStartParams, Outcome, RoutesEnumerateResult};
use portos_domain::{Availability, InterfaceRef, Message, MessageHeader, WorkerRoute};
use portos_jsonrpc::{RpcError, error_codes};
use portos_plugin_sdk::{Context, Plugin};
use serde_json::{Map, Value, json};
use std::sync::{Arc, RwLock};

/// Makes the backend an instance's `backend` setting names.
type MakeBackend<B> = Box<dyn Fn(&str) -> Option<B> + Send + Sync>;

/// Where the plugin's backend comes from.
enum Source<B> {
    /// This backend, whatever the instance asks for must match it.
    One(B),
    /// The backend the instance's `backend` setting names, made at start.
    Named { kinds: Vec<String>, make: MakeBackend<B> },
}

/// The plugin: one route, `computer`, with `snapshot` and `computer-use`.
pub struct ComputerUsePlugin<B> {
    source: Source<B>,
    engine: RwLock<Option<(Arc<Engine<B>>, String)>>,
}

impl ComputerUsePlugin<LocalBackend> {
    /// The plugin with whichever in-process backend the instance names
    /// (`backend = "native"`, the default, or `"fake"`).
    #[must_use]
    pub fn local() -> Self {
        Self::named(LocalBackend::KINDS.iter().map(|k| (*k).to_owned()).collect(), LocalBackend::named)
    }
}

impl<B: ComputerBackend + Clone> ComputerUsePlugin<B> {
    /// The plugin with this backend; an instance must name its kind.
    pub fn new(backend: B) -> Self {
        Self { source: Source::One(backend), engine: RwLock::new(None) }
    }

    /// The plugin with the backend `make` returns for the instance's
    /// `backend` setting; `kinds` are the names it accepts.
    pub fn named(kinds: Vec<String>, make: impl Fn(&str) -> Option<B> + Send + Sync + 'static) -> Self {
        Self { source: Source::Named { kinds, make: Box::new(make) }, engine: RwLock::new(None) }
    }

    fn backend_for(&self, kind: &str) -> Result<B, RpcError> {
        let (backend, available) = match &self.source {
            Source::One(b) => {
                let available = b.capabilities().kind;
                ((available == kind).then(|| b.clone()), vec![available])
            }
            Source::Named { kinds, make } => (make(kind), kinds.clone()),
        };
        backend.ok_or_else(|| {
            RpcError::new(
                error_codes::UNSUPPORTED,
                format!("backend {kind:?} is not available here (available: {}); see the computer-use guide", available.join(", ")),
            )
            .with_data("reason", json!("BACKEND_UNAVAILABLE"))
        })
    }

    fn engine(&self) -> Result<(Arc<Engine<B>>, String), RpcError> {
        let g = match self.engine.read() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        g.clone().ok_or_else(|| RpcError::new(error_codes::UNAVAILABLE, "not started"))
    }
}

impl<B: ComputerBackend + Clone> Plugin for ComputerUsePlugin<B> {
    async fn validate_config(&self, config: &Value) -> Result<(), RpcError> {
        Settings::from_config(config).map(|_| ())
    }

    async fn start(&self, ctx: Context, params: InstanceStartParams) -> Result<(), RpcError> {
        let settings = Settings::from_config(&params.config)?;
        let backend = self.backend_for(&settings.backend)?;
        let name = settings.name.clone();
        let engine = Arc::new(Engine::with_host(backend, settings, ctx));
        if let Ok(mut g) = self.engine.write() {
            *g = Some((engine, name));
        }
        Ok(())
    }

    async fn stop(&self) {
        let running = self.engine.write().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some((engine, _)) = running {
            engine.shutdown().await;
        }
    }

    async fn routes(&self) -> Result<RoutesEnumerateResult, RpcError> {
        let (engine, name) = self.engine()?;
        Ok(RoutesEnumerateResult {
            revision: 1,
            routes: vec![WorkerRoute {
                native_id: ROUTE_ID.into(),
                display_name: name,
                interfaces: vec![
                    InterfaceRef { name: ns("snapshot"), version: "1.0".into(), ..Default::default() },
                    InterfaceRef {
                        name: ns("computer-use"),
                        version: "1.0".into(),
                        messages: engine.messages(),
                        configuration: Some(engine.configuration()),
                    },
                ],
                availability: Availability::Ready,
                attributes: engine.attributes(),
                ontological_types: vec!["COMPUTER".into()],
                manufacturer: None,
                model: None,
                mac_addresses: Vec::new(),
            }],
        })
    }

    async fn dispatch(&self, params: DispatchParams) -> Result<DispatchResult, RpcError> {
        let (engine, _) = self.engine()?;
        if params.local_route_id != ROUTE_ID {
            return Err(RpcError::new(error_codes::NOT_FOUND, format!("no route {:?}", params.local_route_id)));
        }
        let h = &params.message.header;
        let body = &params.message.body;
        let (response_name, out) = if h.namespace == ns("snapshot") && h.name == "get-snapshot" {
            ("get-snapshot-response".to_owned(), engine.get_snapshot(body).await?)
        } else if h.namespace == ns("computer-use") {
            (format!("{}-response", h.name), engine.computer_use(&h.name, body).await?)
        } else {
            return Err(RpcError::new(error_codes::UNSUPPORTED, format!("unsupported message {}/{}", h.namespace, h.name)));
        };
        Ok(DispatchResult {
            outcome: Outcome::Completed,
            response: Some(Message {
                header: MessageHeader { namespace: h.namespace.clone(), name: response_name, version: h.version.clone() },
                body: out,
            }),
        })
    }

    async fn query_attributes(&self, _params: AttributesQueryParams) -> Result<Map<String, Value>, RpcError> {
        Ok(self.engine()?.0.attributes())
    }
}
