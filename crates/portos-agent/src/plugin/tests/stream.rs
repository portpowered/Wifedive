//! Test the actual droid actor, authenticated HTTP upgrade, and session
//! lifetime with a local provider. No live credentials or microphone.
use super::*;
use futures_util::{SinkExt as _, StreamExt as _};
use portos_voice::{Error, Event as Output, Input, Provider, Session};
use tokio_tungstenite::{connect_async, tungstenite::Message as Ws};

struct Local;

impl Provider for Local {
    async fn run(self, mut inputs: mpsc::Receiver<Input>, events: mpsc::Sender<Output>) -> Result<(), Error> {
        events.send(Output::Ready).await.map_err(|_| Error::Disconnected)?;
        while let Some(input) = inputs.recv().await {
            let event = match input {
                Input::Text(text) => Output::Transcript { assistant: true, text },
                Input::Audio(pcm) => Output::Audio { item: Some("item".into()), pcm },
                _ => return Err(Error::InvalidInput),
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
        let paths = Paths {
            codex_home: dir.path().join("codex"),
            codex: dir.path().join("no-codex"),
            portos: dir.path().join("portos"),
            portos_home: dir.path().join("home"),
            avatar_window: dir.path().join("no-window"),
            avatar_data: dir.path().join("webview"),
            character: Ok(None),
            own_codex_home: None,
        };
        let mut settings = settings();
        settings.voice = Voice::Grok;
        let open: super::super::stream::Factory = Arc::new(|| Box::pin(async { Ok(Session::start(Local)) }));
        let droid = Droid::launch(settings, paths, None, Deadlines::default(), Some(open)).await.unwrap();
        until(&droid, "idle", |s| s.state == "idle").await;
        let h = droid.handle();
        let (id, _) = h.start_session(None, Origin::User).await.unwrap();
        let url = address(&droid, &id);
        let (mut socket, _) = connect_async(&url).await.unwrap();
        let ready = socket.next().await.unwrap().unwrap();
        assert_eq!(ready.to_text().unwrap(), r#"{"type":"ready"}"#);
        let (mut duplicate, _) = connect_async(&url).await.unwrap();
        assert!(!matches!(duplicate.next().await, Some(Ok(Ws::Text(_) | Ws::Binary(_)))));
        socket.send(Ws::Binary(vec![0, 1, 2, 3].into())).await.unwrap();
        assert_eq!(socket.next().await.unwrap().unwrap().to_text().unwrap(), r#"{"id":"item","type":"item"}"#);
        assert_eq!(socket.next().await.unwrap().unwrap().into_data().as_ref(), &[0, 1, 2, 3]);
        socket.send(Ws::Text(r#"{"type":"text","text":"hey"}"#.into())).await.unwrap();
        let reply: Value = serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(reply, json!({"type":"transcript_done","text":"hey"}));
        h.end_session(&id).await.unwrap();
        assert!(!matches!(socket.next().await, Some(Ok(Ws::Text(_) | Ws::Binary(_)))));
        assert_eq!(droid.status().state, "idle");
    })
    .await
    .unwrap();
}
