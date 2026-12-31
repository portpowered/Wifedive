//! Expose the droid through the plugin protocol.

use super::{
    AttributesQueryParams, Availability, Context, DispatchParams, DispatchResult, Droid, DroidHandle, HealthResult, HealthStatus,
    INTERFACE, InstanceStartParams, InterfaceRef, JoinHandle, Map, Message, MessageHeader, Mutex, MutexGuard, Origin, Outcome, Path,
    PathBuf, Paths, Plugin, ROUTE_ID, RoutesEnumerateResult, RpcError, Settings, Status, Value, Voice, WorkerRoute, error_codes, exe,
    find_codex, home, json, ns, own_codex_sign_in, portos_home, surface, typed, wake, webview_data_dir,
};

#[derive(Default)]
pub(super) struct Inner {
    pub(super) settings: Option<Settings>,
    pub(super) droid: Option<Droid>,
    publisher: Option<JoinHandle<()>>,
}

/// The agent plugin.
#[derive(Default)]
pub struct AgentPlugin {
    inner: Mutex<Inner>,
}

impl AgentPlugin {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn status(&self) -> Status {
        self.lock().droid.as_ref().map_or_else(Status::default, Droid::status)
    }

    /// The running droid's voice.
    fn voice(&self) -> Option<Voice> {
        self.lock().settings.as_ref().map(|s| s.voice)
    }

    async fn start_droid(&self, params: &InstanceStartParams, ctx: &Context) -> Result<(Settings, Droid), RpcError> {
        let settings = Settings::from_config(&params.config)?;
        let detector = wake::detector(&settings)?;
        let data = PathBuf::from(&params.data_directory);
        let worker_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_owned));
        let portos = settings
            .portos_path
            .clone()
            .or_else(|| worker_dir.as_ref().map(|d| d.join(exe("portos"))))
            .unwrap_or_else(|| PathBuf::from(exe("portos")));
        let portos_home = portos_home(&data)
            .ok_or_else(|| typed(error_codes::INTERNAL_ERROR, "DATA_DIRECTORY_UNEXPECTED", "unexpected data directory"))?;
        let codex_home = data.join("codex");
        let spec = home::HomeSpec {
            portos: portos.clone(),
            portos_home: portos_home.clone(),
            model: settings.model.clone(),
            unattended: settings.unattended,
            name: settings.name.clone(),
            camera: settings.sees(),
            voice: settings.voice.codex_call(),
            effort: settings.reasoning_effort.clone(),
            service_tier: settings.service_tier.clone(),
            direct: settings.direct(),
            instructions: settings.codex_instructions.clone(),
        };
        if settings.camera && !settings.sees() {
            eprintln!("agent: the camera needs the window's voice call (voice = \"live\" or \"realtime\"); it stays off");
        }
        if settings.needs_codex() {
            let write = if settings.grok_agent() { home::write_voice_only } else { home::write };
            write(&codex_home, &spec).map_err(|e| {
                typed(error_codes::INTERNAL_ERROR, "CODEX_HOME_FAILED", format!("cannot write {}: {e}", codex_home.display()))
            })?;
        }
        let codex = find_codex(settings.codex_path.as_deref(), worker_dir.as_deref()).unwrap_or_else(|| PathBuf::from(exe("codex")));
        let avatar_window = worker_dir.map_or_else(|| PathBuf::from(exe("portos-avatar")), |d| d.join(exe("portos-avatar")));
        let avatar_data = webview_data_dir(&data);
        let bundled = portos.parent().and_then(crate::agents::installed_dir);
        let character = crate::character::resolve(settings.character.as_deref(), bundled.as_deref(), &data);
        // A Wifedive droid signs in where the calls read their sign-in: the person's own
        // Codex home when they are signed in there.
        let own_codex_home = if settings.voice == Voice::Wifedive { own_codex_sign_in() } else { None };
        let paths = Paths { codex_home, own_codex_home, codex, portos, portos_home, avatar_window, avatar_data, character };
        // Settings and setup provision an account for the profile's named
        // droid. Other agent instances must never inherit its account.
        let private = (params.instance_id == "agent").then(|| paths.portos_home.join("private"));
        let external = super::external::factory(&settings, &paths, Some(ctx.clone()), private.clone());
        let stream = super::stream::factory(&settings, &paths, Some(ctx.clone()), private);
        let droid = Droid::launch(settings.clone(), paths, detector, super::Deadlines::default(), stream, external).await?;
        // The page's URL (with its token), for opening it in another
        // webview or browser; readable only by this user, like the home.
        if let Some(url) = droid.url() {
            let _ = std::fs::write(data.join("avatar-url"), url);
        }
        Ok((settings, droid))
    }
}

impl Plugin for AgentPlugin {
    async fn validate_config(&self, config: &Value) -> Result<(), RpcError> {
        let settings = Settings::from_config(config)?;
        wake::detector(&settings).map(|_| ())
    }

    async fn start(&self, ctx: Context, params: InstanceStartParams) -> Result<(), RpcError> {
        let (settings, droid) = self.start_droid(&params, &ctx).await?;
        let mut changes = droid.watch();
        let publisher = tokio::spawn(async move {
            let mut revision = 1;
            let mut last = Map::new();
            while changes.changed().await.is_ok() {
                let attrs = changes.borrow_and_update().attributes();
                if attrs != last {
                    revision += 1;
                    ctx.publish_attributes(ROUTE_ID, revision, attrs.clone()).await;
                    last = attrs;
                }
            }
        });
        let mut g = self.lock();
        if let Some(p) = g.publisher.replace(publisher) {
            p.abort();
        }
        g.settings = Some(settings);
        g.droid = Some(droid);
        Ok(())
    }

    async fn routes(&self) -> Result<RoutesEnumerateResult, RpcError> {
        let name = self
            .lock()
            .settings
            .as_ref()
            .map(|s| s.name.clone())
            .ok_or_else(|| typed(error_codes::UNAVAILABLE, "NOT_STARTED", "not started"))?;
        Ok(RoutesEnumerateResult {
            revision: 1,
            routes: vec![WorkerRoute {
                native_id: ROUTE_ID.into(),
                display_name: name,
                interfaces: vec![
                    InterfaceRef { name: ns(), version: "1.0".into(), messages: None, configuration: None },
                    InterfaceRef {
                        name: surface::namespace(),
                        version: "1.0".into(),
                        messages: None,
                        configuration: Some(surface::configuration()),
                    },
                ],
                availability: Availability::Ready,
                attributes: self.status().attributes(),
                ontological_types: vec!["VOICE_ASSISTANT".into()],
                manufacturer: None,
                model: None,
                mac_addresses: Vec::new(),
            }],
        })
    }

    async fn dispatch(&self, params: DispatchParams) -> Result<DispatchResult, RpcError> {
        if params.local_route_id != ROUTE_ID {
            return Err(RpcError::new(error_codes::NOT_FOUND, format!("no route {:?}", params.local_route_id)));
        }
        let h = &params.message.header;
        let body = &params.message.body;
        let surface_message = h.namespace == surface::namespace();
        if h.namespace != ns() && !surface_message {
            return Err(RpcError::new(error_codes::UNSUPPORTED, format!("unsupported message {}/{}", h.namespace, h.name)));
        }
        let droid =
            self.lock().droid.as_ref().map(Droid::handle).ok_or_else(|| typed(error_codes::UNAVAILABLE, "NOT_STARTED", "not started"))?;
        if surface_message {
            let response = droid.surface_message(h, body).await?;
            return Ok(DispatchResult { outcome: Outcome::Completed, response });
        }
        let response = self.session_message(&droid, h, body).await?;
        Ok(DispatchResult { outcome: Outcome::Completed, response })
    }

    async fn query_attributes(&self, _params: AttributesQueryParams) -> Result<Map<String, Value>, RpcError> {
        Ok(self.status().attributes())
    }

    async fn health(&self) -> HealthResult {
        let status = self.status();
        match status.problem {
            Some(detail) => HealthResult { status: HealthStatus::Degraded, detail: Some(detail) },
            None if status.state == "error" => HealthResult { status: HealthStatus::Degraded, detail: status.caption },
            None => HealthResult { status: HealthStatus::Ok, detail: None },
        }
    }

    async fn stop(&self) {
        let (droid, publisher) = {
            let mut g = self.lock();
            (g.droid.take(), g.publisher.take())
        };
        if let Some(p) = publisher {
            p.abort();
        }
        drop(droid);
    }
}

impl AgentPlugin {
    async fn session_message(&self, droid: &DroidHandle, h: &MessageHeader, body: &Value) -> Result<Option<Message>, RpcError> {
        let response = match h.name.as_str() {
            // wifedive's session is the Skydive worker's, which the droid
            // does not start for another agent: refused, typed, before the
            // droid is touched.
            "start-session" if self.voice() == Some(Voice::Wifedive) => return Err(crate::wifedive::not_available()),
            "start-session"
                if self.voice() == Some(Voice::Grok)
                    && body["initialText"].as_str().is_some_and(|s| s.trim().len() > portos_voice::MAX_TEXT_BYTES) =>
            {
                return Err(typed(error_codes::INVALID_PARAMS, "VOICE_TEXT_TOO_LONG", "initialText exceeds 65536 bytes")
                    .with_data("type", json!("INVALID_PARAMS")));
            }
            "start-session" => Some(droid.start_session_response(h, body).await?),
            "end-session" => {
                let id = body
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| typed(error_codes::INVALID_PARAMS, "SESSION_ID_REQUIRED", "end-session needs sessionId"))?;
                droid.end_session(id).await?;
                None
            }
            // Port OS Desktop's own messages, for the tray: not in the
            // canonical interface, and never sent by Port OS Cloud.
            "show-avatar" | "sign-in" => {
                droid.show(h.name == "sign-in").await?;
                None
            }
            "close-avatar" => {
                droid.close_avatar();
                None
            }
            "usage" => Some(Message {
                header: MessageHeader { namespace: h.namespace.clone(), name: "usage-response".into(), version: h.version.clone() },
                body: droid.usage.refresh().await?,
            }),
            // Codex's voices, asked now and kept for `portos agent
            // settings` (the settings window, when its list is stale).
            "list-voices" => {
                let catalogue = droid.list_voices().await?;
                Some(Message {
                    header: MessageHeader {
                        namespace: h.namespace.clone(),
                        name: "list-voices-response".into(),
                        version: h.version.clone(),
                    },
                    body: serde_json::to_value(&catalogue).unwrap_or(Value::Null),
                })
            }
            other => return Err(RpcError::new(error_codes::UNSUPPORTED, format!("unsupported message {INTERFACE}/{other}"))),
        };
        Ok(response)
    }
}

impl DroidHandle {
    async fn start_session_response(&self, h: &MessageHeader, body: &Value) -> Result<Message, RpcError> {
        let text = body.get("initialText").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned);
        let (session, state) = self.start_session(text, Origin::PortOs).await?;
        // The droid's window opens, if it was closed, and comes
        // forward, as `show-avatar` does: its page makes the call.
        if let Err(e) = self.show_avatar().await {
            eprintln!("agent: {}", e.message);
        }
        Ok(Message {
            header: MessageHeader { namespace: h.namespace.clone(), name: "start-session-response".into(), version: h.version.clone() },
            body: json!({"sessionId": session, "state": state}),
        })
    }
}
