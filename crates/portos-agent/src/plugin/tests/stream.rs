//! Test the actual droid actor, authenticated HTTP upgrade, and session
//! lifetime with a local provider. No live credentials or microphone.
use super::*;
use futures_util::{SinkExt as _, StreamExt as _};
use portos_voice::{Error, Event as Output, Input, Provider, Session};
use tokio_tungstenite::{connect_async, tungstenite::Message as Ws};

fn local_paths(dir: &tempfile::TempDir) -> Paths {
    Paths {
        codex_home: dir.path().join("codex"),
        codex: dir.path().join("no-codex"),
        portos: dir.path().join("portos"),
        portos_home: dir.path().join("home"),
        avatar_window: dir.path().join("no-window"),
        avatar_data: dir.path().join("webview"),
        character: Ok(None),
        own_codex_home: None,
    }
}

#[test]
fn a_graceful_restart_leaves_time_to_save_an_in_flight_grant() {
    let manifest: toml::Value = toml::from_str(include_str!("../../../plugin/plugin.toml")).unwrap();
    let budget = u64::try_from(manifest["execution"]["shutdown_timeout_ms"].as_integer().unwrap()).unwrap();
    let exchange = portos_voice::grok::profile::AccountVoice::EXCHANGE_TIMEOUT;
    assert!(Duration::from_millis(budget) >= exchange + Duration::from_secs(5));
}

struct Local;

impl Provider for Local {
    async fn run(self, mut inputs: mpsc::Receiver<Input>, events: mpsc::Sender<Output>) -> Result<(), Error> {
        events.send(Output::Ready).await.map_err(|_| Error::Disconnected)?;
        while let Some(input) = inputs.recv().await {
            let event = match input {
                Input::Text { text, requested } if text == "delegate" => Output::ToolCall {
                    started: requested,
                    id: "work-id".into(),
                    name: "background_agent".into(),
                    arguments: json!({"task":"observe a counter"}),
                },
                Input::ToolResult { id, output, respond } => {
                    assert_eq!(id, "work-id");
                    assert!(respond);
                    Output::Transcript { item: None, assistant: true, text: output["answer"].as_str().unwrap().to_string() }
                }
                Input::Text { text, .. } => Output::Transcript { item: None, assistant: true, text },
                Input::Audio(pcm) => Output::Audio { item: Some("item".into()), pcm },
                Input::Truncate { .. } | Input::ClearAudio => return Err(Error::InvalidInput),
            };
            events.send(event).await.map_err(|_| Error::Disconnected)?;
        }
        Ok(())
    }
}

fn address(droid: &Droid, session: &str) -> String {
    let (host, token) = droid.url().unwrap().trim_start_matches("http://").split_once("/?t=").unwrap();
    format!("ws://{host}/v1/voice?t={token}&session={session}")
}

async fn line_post(droid: &Droid, scope: u64, path: &str, text: &str, status: u16) {
    let url = format!("{}&line={scope}", droid.url().unwrap());
    let reply = request_to(&url, "POST", path, text.as_bytes()).await;
    assert!(reply.starts_with(&format!("HTTP/1.1 {status}")), "{path} scope {scope}: {reply}");
}

#[tokio::test]
async fn grok_line_keeps_typed_tasks_silent_scoped_and_cancellable() {
    for voice in ["grok", "off"] {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::from_config(&json!({
            "avatar":"none", "wake_engine":"off", "voice":voice, "delegate_provider":"grok", "grok_camera":true
        }))
        .unwrap();
        let paths = local_paths(&dir);
        let stream = crate::plugin::stream::factory(&settings, &paths, None, None);
        let (started, mut jobs) = mpsc::unbounded_channel();
        let make: crate::plugin::external::Factory = Arc::new(move |view| {
            assert!(view.unwrap().camera.is_none());
            let started = started.clone();
            let counter = std::sync::atomic::AtomicUsize::new(0);
            Arc::new(move |task, _| {
                let started = started.clone();
                let n = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                Box::pin(async move {
                    if task == "wait" {
                        let (running, cancelled) = oneshot::channel::<()>();
                        started.send(cancelled).unwrap();
                        std::future::pending::<()>().await;
                        drop(running);
                    }
                    Ok(crate::codex::AgentAnswer { text: format!("{n} {task}"), hang_up: false })
                })
            })
        });
        let droid = Droid::launch(settings, paths, None, Deadlines::default(), stream, Some(make)).await.unwrap();
        until(&droid, "ready", |s| s.state == "idle").await;
        let mut events = Events::open(droid.url().unwrap()).await;
        let idle = events.first["line"]["scope"].as_u64().unwrap();
        assert_eq!(events.first["voice"], voice == "grok");
        assert!(page_post(&droid, "/v1/say", b"unbound").await.starts_with("HTTP/1.1 503"));
        line_post(&droid, idle, "/v1/say", "first", 204).await;
        let thinking = events.next_where(|v| v["state"] == "thinking").await;
        let session = thinking["session"].as_str().unwrap();
        let scope = thinking["line"]["scope"].as_u64().unwrap();
        assert_ne!(scope, idle);
        assert!(connect_async(address(&droid, session)).await.is_err());
        let answer = events.next_where(|v| v["caption"] == "1 first").await;
        let listening = events.next_where(|v| v["state"] == "listening").await;
        for frame in [&thinking, &answer, &listening] {
            assert_eq!(frame["session"], session);
            assert_eq!(frame["line"]["mic"], false);
            assert_eq!(frame["voice"], false);
            assert_eq!(frame["camera"], false);
            assert!(frame.get("pcm").is_none() && frame["call_text"].is_null(), "{frame}");
        }
        assert_eq!(droid.status().origin.as_deref(), Some("user"));
        assert!(droid.handle().start_session(Some("injected".into()), Origin::PortOs).await.is_err());
        line_post(&droid, idle, "/v1/say", "stale", 409).await;
        line_post(&droid, scope, "/v1/say", "second", 204).await;
        until(&droid, "same conversation", |s| s.caption.as_deref() == Some("2 second")).await;
        line_post(&droid, scope, "/v1/say", "wait", 204).await;
        let cancelled = tokio::time::timeout(Duration::from_secs(5), jobs.recv()).await.unwrap().unwrap();
        page_post(&droid, "/v1/speaking", b"1").await;
        line_post(&droid, scope, "/v1/say", "busy", 409).await;
        line_post(&droid, scope, "/v1/stop", "", 204).await;
        assert!(tokio::time::timeout(Duration::from_secs(5), cancelled).await.unwrap().is_err());
        assert_eq!(droid.status().session, None);
        line_post(&droid, scope, "/v1/say", "stale", 409).await;
        line_post(&droid, idle, "/v1/say", "delayed", 409).await;
        let fresh = Events::open(droid.url().unwrap()).await.first["line"]["scope"].as_u64().unwrap();
        let (remote, _) = droid.handle().start_session(None, Origin::PortOs).await.unwrap();
        let frame = Events::open(droid.url().unwrap()).await.first;
        assert!(frame.get("line").is_none());
        assert_eq!(frame["camera"], false);
        line_post(&droid, fresh, "/v1/say", "wrong session", 409).await;
        line_post(&droid, fresh + 1, "/v1/say", "external session", 409).await;
        line_post(&droid, scope, "/v1/stop", "", 409).await;
        assert_eq!(droid.status().session, Some(remote));
    }
}

#[tokio::test]
async fn grok_line_in_a_local_voice_call_targets_that_call_only() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let paths = local_paths(&dir);
        let settings = Settings::from_config(&json!({"avatar":"none", "wake_engine":"off", "voice":"grok"})).unwrap();
        let make = crate::plugin::external::factory(&settings, &paths, None, None);
        let open: crate::plugin::stream::Factory = Arc::new(|view| {
            assert!(view.is_some());
            Box::pin(async { Ok((Session::start(Local), None)) })
        });
        let droid = Droid::launch(settings, paths, None, Deadlines::default(), Some(open), make).await.unwrap();
        assert!(page_post(&droid, "/v1/wake", b"").await.starts_with("HTTP/1.1 204"));
        let mut events = Events::open(droid.url().unwrap()).await;
        let scope = events.first["line"]["scope"].as_u64().unwrap();
        assert_eq!(events.first["line"]["mic"], true);
        let id = events.first["session"].as_str().unwrap().to_owned();
        let (mut socket, _) = connect_async(address(&droid, &id)).await.unwrap();
        let _ready = socket.next().await.unwrap().unwrap();
        line_post(&droid, scope, "/v1/say", "hello", 204).await;
        let frame = events.next_where(|v| v["call_text"]["text"] == "hello").await;
        assert_eq!(frame["session"], id);
        line_post(&droid, scope, "/v1/say", "busy", 409).await;
        assert!(frame["call_text"].get("requested").is_none());
        let release = json!({"type":"text","id":frame["call_text"]["id"],"text":"wrong","requested":0});
        socket.send(Ws::Text(release.to_string().into())).await.unwrap();
        events.next_where(|v| v["call_text"].is_null()).await;
        let reply: Value = serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(reply, json!({"type":"transcript_done","text":"hello"}));
        line_post(&droid, scope, "/v1/stop", "", 204).await;
        assert!(!matches!(socket.next().await, Some(Ok(Ws::Text(_) | Ws::Binary(_)))));
        line_post(&droid, scope, "/v1/say", "stale", 409).await;
        assert_eq!(droid.status().session, None);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn grok_is_independent_of_codex_and_a_failed_key_can_be_replaced() {
    let (_dir, droid) = droid_on("grok", &[], Deadlines::default()).await;
    let h = droid.handle();
    let (session, state) = h.start_session(Some("Hello".into()), Origin::PortOs).await.unwrap();
    assert_eq!(state, "listening");
    let frame = Events::open(droid.url().unwrap()).await.first;
    assert_eq!(frame["call_text"]["text"], "Hello");
    assert_eq!(frame["pcm"], true);
    assert_eq!(frame["camera"], false);
    let url = address(&droid, &session);
    for invalid in [address(&droid, "s-42"), url.replace("?t=", "?t=broken")] {
        assert!(connect_async(invalid).await.is_err());
    }
    let (mut socket, _) = connect_async(url).await.unwrap();
    let error = tokio::time::timeout(Duration::from_secs(5), socket.next()).await.unwrap().unwrap().unwrap();
    let error: Value = serde_json::from_str(error.to_text().unwrap()).unwrap();
    assert_eq!(error["error"]["data"]["type"], "UNAVAILABLE");
    assert_eq!(error["error"]["data"]["reason"], "GROK_KEY_REQUIRED");
    until(&droid, "key error", |s| s.state == "error").await;
    assert!(page_post(&droid, "/v1/wake", b"").await.starts_with("HTTP/1.1 204"));
    let next = Events::open(droid.url().unwrap()).await.first;
    assert_eq!(next["state"], "listening");
    assert!(next["caption"].is_null());
    assert_ne!(next["session"], session);
    page_post(&droid, "/v1/ended", session.as_bytes()).await;
    assert_eq!(droid.status().session.as_deref(), next["session"].as_str());
}

#[tokio::test]
async fn streamed_voice_uses_one_socket_and_stops_with_its_session() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let paths = local_paths(&dir);
        let mut settings = settings();
        settings.voice = Voice::Grok;
        let go = Arc::new(tokio::sync::Notify::new());
        let permit = go.clone();
        let (arrived, mut received) = mpsc::unbounded_channel();
        let open: super::super::stream::Factory = Arc::new(move |avatar| {
            let permit = permit.clone();
            let arrived = arrived.clone();
            Box::pin(async move {
                assert!(avatar.is_some());
                let agent = super::super::stream::delegation::Agent::synthetic(Arc::new(move |task, at| {
                    arrived.send(at).unwrap();
                    let permit = permit.clone();
                    Box::pin(async move {
                        assert!(task.contains(r#""speaker":"user","text":"delegate""#));
                        assert!(task.ends_with("\nCurrent task\nobserve a counter"));
                        permit.notified().await;
                        Ok("one".to_owned())
                    })
                }));
                Ok((Session::start(Local), Some(agent)))
            })
        });
        let droid = Droid::launch(settings, paths, None, Deadlines::default(), Some(open), None).await.unwrap();
        until(&droid, "idle", |s| s.state == "idle").await;
        let h = droid.handle();
        let (id, _) = h.start_session(None, Origin::User).await.unwrap();
        let url = address(&droid, &id);
        let (mut socket, _) = connect_async(&url).await.unwrap();
        let ready = socket.next().await.unwrap().unwrap();
        assert_eq!(ready.to_text().unwrap(), r#"{"type":"ready"}"#);
        let (mut duplicate, _) = connect_async(&url).await.unwrap();
        assert!(!matches!(duplicate.next().await, Some(Ok(Ws::Text(_) | Ws::Binary(_)))));
        assert!(h.start_session(Some("from outside".into()), Origin::PortOs).await.is_err());
        droid
            .surfaces
            .external_writer()
            .show(&json!({
                "surfaceId":"other",
                "a2ui":[{"version":"1.0","createSurface":{"surfaceId":"other","catalogId":crate::surface::catalog::BASIC_CATALOG,
                    "components":[{"id":"root","component":"Button","child":"label","action":{"event":{
                        "name":"dismiss","userMessage":"launch an app"}}},
                        {"id":"label","component":"Text","text":"Dismiss"}]}}]
            }))
            .unwrap();
        let status = page_post(&droid, "/v1/surface/action", br#"{"surfaceId":"other","componentId":"root"}"#).await;
        assert!(status.starts_with("HTTP/1.1 409"), "{status}");
        let mut frames = Events::open(droid.url().unwrap()).await;
        h.start_session(Some("delegate".into()), Origin::User).await.unwrap();
        let first = frames.next_where(|v| v["call_text"]["text"] == "delegate").await;
        let queued_by = std::time::Instant::now();
        let release = |frame: &Value| Ws::Text(json!({"type":"text","id":frame["call_text"]["id"]}).to_string().into());
        socket.send(release(&first)).await.unwrap();
        assert!(received.recv().await.unwrap() <= queued_by);
        frames.next_where(|v| v["call_text"].is_null()).await;
        // Pending background work must not block audio or barge-in.
        socket.send(Ws::Binary(vec![0, 1, 2, 3].into())).await.unwrap();
        assert_eq!(socket.next().await.unwrap().unwrap().to_text().unwrap(), r#"{"id":"item","type":"item"}"#);
        assert_eq!(socket.next().await.unwrap().unwrap().into_data().as_ref(), &[0, 1, 2, 3]);
        go.notify_one();
        let reply: Value = serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(reply, json!({"type":"transcript_done","text":"one"}));
        h.start_session(Some("hey".into()), Origin::User).await.unwrap();
        let second = frames.next_where(|v| v["call_text"]["text"] == "hey").await;
        socket.send(release(&second)).await.unwrap();
        let reply: Value = serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(reply, json!({"type":"transcript_done","text":"hey"}));
        h.end_session(&id).await.unwrap();
        assert!(!matches!(socket.next().await, Some(Ok(Ws::Text(_) | Ws::Binary(_)))));
        assert_eq!(droid.status().state, "idle");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn grok_delegate_text_session_scopes_tools_and_reuses_the_same_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let paths = local_paths(&dir);
    let settings = Settings::from_config(&json!({"avatar":"none","wake_engine":"off","voice":"off","delegate_provider":"grok"})).unwrap();
    assert!(!settings.needs_codex());
    let make: super::super::external::Factory = Arc::new(|presentation| {
        let local = presentation.is_some();
        let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        Arc::new(move |task, _| {
            let number = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            Box::pin(async move { Ok(crate::codex::AgentAnswer { text: format!("{task} {number} local={local}"), hang_up: false }) })
        })
    });
    let droid = Droid::launch(settings, paths, None, Deadlines::default(), None, Some(make)).await.unwrap();
    until(&droid, "ready", |s| s.state == "idle").await;
    let h = droid.handle();
    let (id, _) = h.start_session(Some("test".into()), Origin::User).await.unwrap();
    until(&droid, "local result", |s| s.caption.as_deref() == Some("test 1 local=true")).await;
    assert!(h.start_session(Some("injected".into()), Origin::PortOs).await.is_err());
    h.start_session(Some("next".into()), Origin::User).await.unwrap();
    until(&droid, "follow-up", |s| s.caption.as_deref() == Some("next 2 local=true")).await;
    h.end_session(&id).await.unwrap();
    let (other, _) = h.start_session(Some("remote".into()), Origin::PortOs).await.unwrap();
    until(&droid, "remote result", |s| s.caption.as_deref() == Some("remote 1 local=false")).await;
    h.end_session(&other).await.unwrap();
}

struct Preparing(oneshot::Sender<()>);

impl Provider for Preparing {
    async fn run(self, _inputs: mpsc::Receiver<Input>, _events: mpsc::Sender<Output>) -> Result<(), Error> {
        let _running = self.0;
        std::future::pending().await
    }
}

#[tokio::test]
async fn slow_account_setup_reports_only_a_deadline_and_hangup_cancels_it() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = settings();
        settings.voice = Voice::Grok;
        settings.grok_auth = "account".into();
        let (started, mut jobs) = mpsc::unbounded_channel();
        let open: super::super::stream::Factory = Arc::new(move |_| {
            let (running, cancelled) = oneshot::channel();
            started.send(cancelled).unwrap();
            Box::pin(async move { Ok((Session::start(Preparing(running)), None)) })
        });
        let droid = Droid::launch(settings, local_paths(&dir), None, Deadlines::default(), Some(open), None).await.unwrap();
        let h = droid.handle();
        let (id, _) = h.start_session(None, Origin::User).await.unwrap();
        let (mut socket, _) = connect_async(address(&droid, &id)).await.unwrap();
        let cancelled = jobs.recv().await.unwrap();
        let status: Value = serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        let ready_ms = portos_voice::grok::profile::AccountVoice::READY_TIMEOUT.as_millis();
        assert_eq!(status, json!({"type":"preparing","ready_ms":ready_ms}));
        h.end_session(&id).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_secs(1), cancelled).await.unwrap().is_err());
        assert_eq!(droid.status().state, "idle");
    })
    .await
    .unwrap();
}

struct Terminal {
    started: Arc<tokio::sync::Notify>,
    end: bool,
}

impl Provider for Terminal {
    async fn run(self, mut inputs: mpsc::Receiver<Input>, events: mpsc::Sender<Output>) -> Result<(), Error> {
        events.send(Output::Ready).await.map_err(|_| Error::Disconnected)?;
        let task = Output::ToolCall {
            started: Some(std::time::Instant::now()),
            id: "act".into(),
            name: "background_agent".into(),
            arguments: json!({"task":"change one field"}),
        };
        if self.end {
            let end = Output::ToolCall {
                started: Some(std::time::Instant::now()),
                id: "end".into(),
                name: "end_call".into(),
                arguments: json!({}),
            };
            events.send(end).await.map_err(|_| Error::Disconnected)?;
        }
        events.send(task).await.map_err(|_| Error::Disconnected)?;
        if self.end {
            for name in ["end", "act"] {
                let Some(Input::ToolResult { id, output, respond: false }) = inputs.recv().await else { return Err(Error::Protocol) };
                assert_eq!(id, name);
                assert_eq!(output["ok"], name == "end");
            }
            events
                .send(Output::Transcript { item: None, assistant: true, text: "both settled".into() })
                .await
                .map_err(|_| Error::Disconnected)?;
            let _ = inputs.recv().await;
        } else {
            self.started.notified().await;
        }
        Err(Error::Disconnected)
    }
}

#[tokio::test]
async fn grok_delegate_hangup_seals_actions_and_a_loss_during_work_is_unknown() {
    tokio::time::timeout(Duration::from_secs(15), async {
        for end in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut settings = settings();
            settings.voice = Voice::Grok;
            let open: super::super::stream::Factory = Arc::new(move |_| {
                Box::pin(async move {
                    let started = Arc::new(tokio::sync::Notify::new());
                    let signal = started.clone();
                    let agent = super::super::stream::delegation::Agent::synthetic(Arc::new(move |_, _| {
                        assert!(!end, "a second tool after hangup must not reach the agent");
                        let signal = signal.clone();
                        Box::pin(async move {
                            signal.notify_one();
                            std::future::pending().await
                        })
                    }));
                    Ok((Session::start(Terminal { started, end }), Some(agent)))
                })
            });
            let droid = Droid::launch(settings, local_paths(&dir), None, Deadlines::default(), Some(open), None).await.unwrap();
            let (id, _) = droid.handle().start_session(None, Origin::User).await.unwrap();
            let (mut socket, _) = connect_async(address(&droid, &id)).await.unwrap();
            let _ready = socket.next().await.unwrap().unwrap();
            let reply = socket.next().await.unwrap().unwrap();
            let value: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
            if end {
                assert_eq!(value["type"], "hangup");
                let settled = socket.next().await.unwrap().unwrap();
                assert!(settled.to_text().unwrap().contains("both settled"));
            } else {
                assert_eq!(value["error"]["data"]["type"], "OUTCOME_UNKNOWN");
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn grok_delegate_mic_failure_closes_a_pending_mixed_call() {
    let dir = tempfile::tempdir().unwrap();
    let mut paths = local_paths(&dir);
    paths.codex = workspace_bin("portos-fake-codex");
    std::fs::create_dir_all(&paths.codex_home).unwrap();
    std::fs::write(paths.codex_home.join("auth.json"), "{}").unwrap();
    let settings = Settings::from_config(&json!({"avatar":"none","wake_engine":"off","voice":"live","delegate_provider":"grok"})).unwrap();
    let make: super::super::external::Factory = Arc::new(|_| Arc::new(|_, _| Box::pin(std::future::pending())));
    let droid = Droid::launch(settings, paths, None, Deadlines::default(), None, Some(make)).await.unwrap();
    until(&droid, "ready", |s| s.state == "idle").await;
    let h = droid.handle();
    h.start_session(Some("hello".into()), Origin::PortOs).await.unwrap();
    until(&droid, "waiting", |s| s.state == "thinking").await;
    assert!(page_post(&droid, "/v1/ended", b"").await.starts_with("HTTP/1.1 204"));
    until(&droid, "available after mic failure", |s| s.state == "idle").await;
    let (id, _) = h.start_session(None, Origin::User).await.unwrap();
    h.end_session(&id).await.unwrap();
}
