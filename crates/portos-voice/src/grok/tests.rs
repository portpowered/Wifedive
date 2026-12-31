#![allow(clippy::unwrap_used)]

use super::*;
use crate::Session;
use tokio::io::{DuplexStream, duplex};
use tokio_tungstenite::tungstenite::protocol::Role;

type Peer = WebSocketStream<DuplexStream>;

/// Exercise the actual wire driver behind a host-independent Session.
struct Local(Peer);

impl Provider for Local {
    async fn run(self, inputs: mpsc::Receiver<Input>, events: mpsc::Sender<Event>) -> Result<(), Error> {
        let mut client = Some(self.0);
        resume::drive(&Config::default(), inputs, events, |_| std::future::ready(client.take().ok_or(Error::Disconnected))).await
    }
}

async fn connected() -> (Session, Peer) {
    let (a, b) = duplex(8192);
    let client = WebSocketStream::from_raw_socket(a, Role::Client, None).await;
    let mut peer = WebSocketStream::from_raw_socket(b, Role::Server, None).await;
    let mut session = Session::start(Local(client));
    let sent = receive(&mut peer).await.unwrap();
    assert_eq!(sent["type"], "session.update");
    assert_eq!(sent["session"]["voice"], "eve");
    assert_eq!(sent["session"]["audio"]["input"]["format"], json!({"type":"audio/pcm","rate":16000}));
    assert_eq!(sent["session"]["audio"]["output"]["format"], sent["session"]["audio"]["input"]["format"]);
    assert_eq!(sent["session"]["turn_detection"]["type"], "server_vad");
    send(&mut peer, json!({"type":"session.created"})).await.unwrap();
    send(&mut peer, json!({"type":"session.updated"})).await.unwrap();
    assert_eq!(session.next().await.unwrap(), Event::Ready);
    (session, peer)
}

#[test]
fn credentials_are_only_in_sensitive_headers_and_settings_are_checked() {
    let mut grok = Grok::new(
        "test-only".into(),
        Config {
            voice: Some("leo".into()),
            model: Some("grok-voice-3.0".into()),
            instructions: Some("Hello!".into()),
            reasoning_effort: Some("none".into()),
            tools: vec![json!({"type":"function","name":"jump"})],
            ..Config::default()
        },
    );
    let request = grok.request().unwrap();
    assert_eq!(request.uri(), "wss://api.grok.com/v1/realtime?model=grok-voice-3.0");
    assert_eq!(request.headers()["authorization"], "Bearer test-only");
    assert!(!format!("{request:?}").contains("test-only"));
    let custom = &update(&grok.config)["session"];
    assert_eq!(custom["voice"], "leo");
    assert_eq!(custom["instructions"], "Hello!");
    assert_eq!(custom["reasoning"]["effort"], "none");
    assert_eq!(custom["tools"][0]["name"], "jump");
    assert!(!custom.to_string().contains("test-only"));
    grok.key = "bad\r\nkey".into();
    assert_eq!(grok.request().unwrap_err(), Error::Credential);
    grok.config.model = Some("grok-voice-latest&injected=1".into());
    assert_eq!(grok.request().unwrap_err(), Error::Settings);
}

#[tokio::test]
async fn duplex_audio_text_interruption_and_teardown() {
    timeout(WITHIN, async {
        let (mut session, mut peer) = connected().await;
        session.input.send(Input::Audio(vec![0, 1, 2, 3])).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap(), json!({"type":"input_audio_buffer.append","audio":"AAECAw=="}));
        session.input.send(Input::Text("hi".into())).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap()["item"]["content"][0]["text"], "hi");
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "response.create");
        send(&mut peer, json!({"type":"response.created","response":{"id":"first"}})).await.unwrap();
        let audio = json!({"type":"response.output_audio.delta","item_id":"sound","response_id":"first","delta":"AAECAw=="});
        send(&mut peer, audio.clone()).await.unwrap();
        assert_eq!(session.next().await.unwrap(), Event::Audio { item: Some("sound".into()), pcm: vec![0, 1, 2, 3] });
        send(&mut peer, json!({"type":"response.output_audio_transcript.delta","delta":"hi"})).await.unwrap();
        assert_eq!(session.next().await.unwrap(), Event::TranscriptDelta("hi".into()));
        send(&mut peer, json!({"type":"input_audio_buffer.speech_started"})).await.unwrap();
        assert_eq!(session.next().await.unwrap(), Event::Speech(true));
        assert_eq!(session.next().await.unwrap(), Event::Clear);
        session.input.send(Input::Truncate { item: "sound".into(), played_ms: 10 }).await.unwrap();
        assert_eq!(
            receive(&mut peer).await.unwrap(),
            json!({"type":"conversation.item.truncate","item_id":"sound","content_index":0,"audio_end_ms":10})
        );
        send(&mut peer, audio).await.unwrap();
        send(&mut peer, json!({"type":"response.done","response":{"id":"first","status":"cancelled"}})).await.unwrap();
        send(&mut peer, json!({"type":"conversation.item.input_audio_transcription.completed","transcript":"new question"})).await.unwrap();
        assert_eq!(session.next().await.unwrap(), Event::Transcript { item: None, assistant: false, text: "new question".into() });
        drop(session);
        assert_eq!(receive(&mut peer).await.unwrap_err(), Error::Disconnected);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn tools_execute_once_on_completed_responses_and_results_continue_the_turn() {
    timeout(WITHIN, async {
        let (mut session, mut peer) = connected().await;
        let tool = json!({"type":"function_call","name":"jump","call_id":"job","arguments":"{}"});
        send(&mut peer, json!({"type":"response.output_item.done","item":tool})).await.unwrap();
        send(&mut peer, json!({"type":"response.done","response":{"status":"cancelled","output":[tool]}})).await.unwrap();
        send(&mut peer, json!({"type":"response.created","response":{"id":"next"}})).await.unwrap();
        send(&mut peer, json!({"type":"response.output_audio_transcript.done","item_id":"item-1","transcript":"OK"})).await.unwrap();
        assert_eq!(session.next().await.unwrap(), Event::Transcript { item: Some("item-1".into()), assistant: true, text: "OK".into() });
        send(&mut peer, json!({"type":"response.output_item.done","item":tool})).await.unwrap();
        send(&mut peer, json!({"type":"response.done","response":{"status":"completed","output":[tool]}})).await.unwrap();
        assert_eq!(session.next().await.unwrap(), Event::ToolCall { id: "job".into(), name: "jump".into(), arguments: json!({}) });
        session.input.send(Input::ToolResult { id: "job".into(), output: json!(true), respond: true }).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap()["item"], json!({"type":"function_call_output","call_id":"job","output":"true"}));
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "response.create");
        send(&mut peer, json!({"type":"error","error":{"message":"sensitive server text"}})).await.unwrap();
        assert_eq!(session.next().await.unwrap_err(), Error::Refused);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn malformed_audio_is_terminal() {
    timeout(WITHIN, async {
        let (mut session, mut peer) = connected().await;
        send(&mut peer, json!({"type":"response.output_audio.delta","delta":"invalid!"})).await.unwrap();
        assert_eq!(session.next().await.unwrap_err(), Error::Protocol);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn stale_output_cannot_play_audio_or_release_a_different_responses_tool() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut state = State::default();
    for event in [
        json!({"type":"response.created","response":{"id":"a"}}),
        json!({"type":"input_audio_buffer.speech_started"}),
        json!({"type":"response.output_audio.delta","delta":"AQI="}),
        json!({"type":"response.created","response":{"id":"b"}}),
        json!({"type":"response.function_call_arguments.done","response_id":"b","call_id":"id","name":"gesture","arguments":"{}"}),
        json!({"type":"response.done","response":{"id":"a","status":"completed"}}),
        json!({"type":"response.done","response":{"id":"b","status":"cancelled"}}),
        json!({"type":"response.output_audio.delta","response_id":"b","delta":"AQI="}),
    ] {
        state.handle(&event, &tx).await.unwrap();
    }
    assert_eq!(rx.try_recv().unwrap(), Event::Speech(true));
    assert_eq!(rx.try_recv().unwrap(), Event::Clear);
    assert!(rx.try_recv().is_err());
    assert!(state.delivered.is_empty());
}

#[tokio::test]
async fn text_racing_a_vad_response_defers_only_the_response_request() {
    timeout(WITHIN, async {
        let (session, mut peer) = connected().await;
        session.input.send(Input::Text("hello".into())).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "conversation.item.create");
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "response.create");
        send(&mut peer, json!({"type":"response.created","response":{"id":"auto"}})).await.unwrap();
        send(&mut peer, json!({"type":"error","error":{"message":"Conversation already has an active response in progress: auto"}}))
            .await
            .unwrap();
        send(&mut peer, json!({"type":"response.done","response":{"id":"auto","status":"completed"}})).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap(), json!({"type":"response.create"}));
    })
    .await
    .unwrap();
}

#[test]
fn standalone_tls_uses_system_roots_and_an_explicit_provider() {
    assert!(matches!(connector(), Ok(Connector::Rustls(_))));
}
