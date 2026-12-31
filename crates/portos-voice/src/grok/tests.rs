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
        session.input.send(Input::request("hi".into())).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap()["item"]["content"][0]["text"], "hi");
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "response.create");
        send(&mut peer, json!({"type":"response.created","response":{"id":"first"}})).await.unwrap();
        let audio = json!({"type":"response.output_audio.delta","item_id":"sound","response_id":"first","delta":"AAECAw=="});
        send(&mut peer, audio.clone()).await.unwrap();
        assert_eq!(session.next().await.unwrap(), Event::Audio { item: Some("sound".into()), pcm: vec![0, 1, 2, 3] });
        send(&mut peer, json!({"type":"response.output_audio_transcript.delta","delta":"hi"})).await.unwrap();
        assert_eq!(session.next().await.unwrap(), Event::TranscriptDelta("hi".into()));
        send(&mut peer, json!({"type":"input_audio_buffer.speech_started","item_id":"mic-1"})).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::SpeechStarted { item: Some(id), .. } if id == "mic-1"));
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
        send(&mut peer, json!({"type":"input_audio_buffer.speech_started"})).await.unwrap();
        let Event::SpeechStarted { at: before, .. } = session.next().await.unwrap() else { unreachable!("speech start") };
        assert_eq!(session.next().await.unwrap(), Event::Clear);
        let cutoff = Instant::now();
        send(&mut peer, json!({"type":"input_audio_buffer.speech_stopped"})).await.unwrap();
        assert_eq!(session.next().await.unwrap(), Event::SpeechStopped);
        send(&mut peer, json!({"type":"response.created","response":{"id":"next"}})).await.unwrap();
        send(&mut peer, json!({"type":"response.output_audio_transcript.done","item_id":"item-1","transcript":"OK"})).await.unwrap();
        assert_eq!(session.next().await.unwrap(), Event::Transcript { item: Some("item-1".into()), assistant: true, text: "OK".into() });

        send(&mut peer, json!({"type":"response.output_item.done","item":tool})).await.unwrap();
        send(&mut peer, json!({"type":"response.done","response":{"status":"completed","output":[tool]}})).await.unwrap();
        let Event::ToolCall { id, name, arguments, started: Some(started) } = session.next().await.unwrap() else {
            unreachable!("missing tool start")
        };
        assert_eq!((id.as_str(), name.as_str(), arguments), ("job", "jump", json!({})));
        assert_eq!(started, before);
        assert!(started <= cutoff);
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
    assert!(matches!(rx.try_recv().unwrap(), Event::SpeechStarted { .. }));
    assert_eq!(rx.try_recv().unwrap(), Event::Clear);
    assert!(rx.try_recv().is_err());
    assert!(state.delivered.is_empty());
}

#[tokio::test]
async fn clearing_the_microphone_drops_uncommitted_speech_and_waits_for_acknowledgment() {
    timeout(WITHIN, async {
        let (mut session, mut peer) = connected().await;
        session.input.send(Input::ClearAudio).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap(), json!({"type":"input_audio_buffer.clear"}));
        send(&mut peer, json!({"type":"input_audio_buffer.speech_started","item_id":"old"})).await.unwrap();
        send(&mut peer, json!({"type":"input_audio_buffer.speech_stopped"})).await.unwrap();
        send(&mut peer, json!({"type":"input_audio_buffer.cleared"})).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::SpeechStarted { .. }));
        assert_eq!(session.next().await.unwrap(), Event::Clear);
        assert_eq!(session.next().await.unwrap(), Event::SpeechStopped);
        send(&mut peer, json!({"type":"response.created","response":{"id":"a"}})).await.unwrap();
        assert_eq!(session.next().await.unwrap(), Event::InputCleared);
        send(&mut peer, json!({"type":"response.output_audio.delta","response_id":"a","delta":"AQI="})).await.unwrap();
        let task = json!({"type":"function_call","call_id":"old","name":"background_agent","arguments":"{}"});
        send(&mut peer, json!({"type":"response.done","response":{"status":"completed","output":[task]}})).await.unwrap();
        // Neither a stale action nor a late sound can cross the input clear.
        send(&mut peer, json!({"type":"input_audio_buffer.speech_started","item_id":"new"})).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::SpeechStarted { item: Some(item), .. } if item == "new"));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn speech_interrupts_a_typed_request_even_before_its_first_response_is_announced() {
    for before_stop in [true, false] {
        timeout(WITHIN, async {
            let (mut session, mut peer) = connected().await;
            session.input.send(Input::request("Inspect this".into())).await.unwrap();
            assert_eq!(receive(&mut peer).await.unwrap()["type"], "conversation.item.create");
            assert_eq!(receive(&mut peer).await.unwrap()["type"], "response.create");
            send(&mut peer, json!({"type":"input_audio_buffer.speech_started"})).await.unwrap();
            let Event::SpeechStarted { at, .. } = session.next().await.unwrap() else { unreachable!("speech") };
            assert_eq!(session.next().await.unwrap(), Event::Clear);
            if !before_stop {
                send(&mut peer, json!({"type":"input_audio_buffer.speech_stopped"})).await.unwrap();
                assert_eq!(session.next().await.unwrap(), Event::SpeechStopped);
            }
            let tool = |id: &str| json!({"type":"function_call","name":"background_agent","arguments":"{}","call_id":id});
            send(&mut peer, json!({"type":"response.created","response":{"id":"late"}})).await.unwrap();
            send(&mut peer, json!({"type":"response.output_audio.delta","response_id":"late","delta":"AQI="})).await.unwrap();
            send(&mut peer, json!({"type":"response.done","response":{"id":"late","status":"completed","output":[tool("old")]}}))
                .await
                .unwrap();
            if before_stop {
                send(&mut peer, json!({"type":"input_audio_buffer.speech_stopped"})).await.unwrap();
                assert_eq!(session.next().await.unwrap(), Event::SpeechStopped);
            }
            send(&mut peer, json!({"type":"response.created","response":{"id":"spoken"}})).await.unwrap();
            send(&mut peer, json!({"type":"response.done","response":{"id":"spoken","status":"completed","output":[tool("new")]}}))
                .await
                .unwrap();
            assert!(matches!(session.next().await.unwrap(), Event::ToolCall {id, started:Some(origin), ..} if id=="new" && origin==at));
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_delayed_response_after_clear_cannot_borrow_the_next_owner_request() {
    timeout(WITHIN, async {
        let (mut session, mut peer) = connected().await;
        send(&mut peer, json!({"type":"input_audio_buffer.speech_started"})).await.unwrap();
        send(&mut peer, json!({"type":"input_audio_buffer.speech_stopped"})).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::SpeechStarted { .. }));
        assert_eq!(session.next().await.unwrap(), Event::Clear);
        assert_eq!(session.next().await.unwrap(), Event::SpeechStopped);
        // A second utterance starts but never commits. It cannot erase the
        // pending automatic response for the first utterance.
        send(&mut peer, json!({"type":"input_audio_buffer.speech_started"})).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::SpeechStarted { .. }));
        assert_eq!(session.next().await.unwrap(), Event::Clear);
        session.input.send(Input::ClearAudio).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "input_audio_buffer.clear");
        send(&mut peer, json!({"type":"input_audio_buffer.cleared"})).await.unwrap();
        // Even an owner request already in the input channel must wait for
        // the earlier automatic response to drain before response.create.
        let owner = Instant::now();
        session.input.send(Input::Text { text: "Check the camera".into(), requested: Some(owner) }).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "conversation.item.create");
        let tool = |id: &str| json!({"type":"function_call","name":"background_agent","arguments":"{}","call_id":id});
        send(&mut peer, json!({"type":"response.created","response":{"id":"a"}})).await.unwrap();
        assert_eq!(session.next().await.unwrap(), Event::InputCleared);
        send(&mut peer, json!({"type":"response.done","response":{"id":"a","status":"completed","output":[tool("old")]}})).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "response.create");
        send(&mut peer, json!({"type":"response.created","response":{"id":"b"}})).await.unwrap();
        send(&mut peer, json!({"type":"response.done","response":{"id":"b","status":"completed","output":[tool("fresh")]}})).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::ToolCall {id, started:Some(at), ..} if id == "fresh" && at == owner));
        session.input.send(Input::ToolResult { id: "fresh".into(), output: json!({}), respond: false }).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "conversation.item.create");
        session.input.send(Input::ClearAudio).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "input_audio_buffer.clear");
        send(&mut peer, json!({"type":"input_audio_buffer.cleared"})).await.unwrap();
        assert_eq!(session.next().await.unwrap(), Event::InputCleared);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn clearing_multiple_committed_turns_waits_for_all_their_replies() {
    let (tx, mut rx) = mpsc::channel(12);
    let mut state = State::default();
    for _ in 0..2 {
        state.handle(&json!({"type":"input_audio_buffer.speech_started"}), &tx).await.unwrap();
        state.handle(&json!({"type":"input_audio_buffer.speech_stopped"}), &tx).await.unwrap();
        assert!(matches!(rx.try_recv(), Ok(Event::SpeechStarted { .. })));
        assert_eq!(rx.try_recv().unwrap(), Event::Clear);
        assert_eq!(rx.try_recv().unwrap(), Event::SpeechStopped);
    }
    state.input(Input::ClearAudio).unwrap();
    state.handle(&json!({"type":"input_audio_buffer.cleared"}), &tx).await.unwrap();
    for id in ["one", "two"] {
        assert!(rx.try_recv().is_err());
        state.handle(&json!({"type":"response.created","response":{"id":id}}), &tx).await.unwrap();
        state.handle(&json!({"type":"response.output_audio.delta","response_id":id,"delta":"AQI="}), &tx).await.unwrap();
        state.handle(&json!({"type":"response.done","response":{"id":id,"status":"completed"}}), &tx).await.unwrap();
    }
    assert_eq!(rx.try_recv().unwrap(), Event::InputCleared);
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn text_racing_a_vad_response_defers_only_the_response_request() {
    timeout(WITHIN, async {
        let (mut session, mut peer) = connected().await;
        session.input.send(Input::Text { text: "task cancelled".into(), requested: None }).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "conversation.item.create");
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "response.create");
        send(&mut peer, json!({"type":"input_audio_buffer.speech_started"})).await.unwrap();
        let Event::SpeechStarted { at: start, .. } = session.next().await.unwrap() else { unreachable!("speech start") };
        assert_eq!(session.next().await.unwrap(), Event::Clear);
        send(&mut peer, json!({"type":"input_audio_buffer.speech_stopped"})).await.unwrap();
        assert_eq!(session.next().await.unwrap(), Event::SpeechStopped);
        send(&mut peer, json!({"type":"response.created","response":{"id":"auto"}})).await.unwrap();
        send(&mut peer, json!({"type":"error","error":{"message":"Conversation already has an active response in progress: auto"}}))
            .await
            .unwrap();
        let tool = |id: &str| json!({"type":"function_call","name":"background_agent","arguments":"{}","call_id":id});
        send(&mut peer, json!({"type":"response.done","response":{"id":"auto","status":"completed","output":[tool("voice")]}}))
            .await
            .unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::ToolCall {started:Some(origin),..} if origin==start));
        session.input.send(Input::ToolResult { id: "voice".into(), output: json!(true), respond: false }).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "conversation.item.create");
        assert_eq!(receive(&mut peer).await.unwrap(), json!({"type":"response.create"}));
        send(&mut peer, json!({"type":"response.created","response":{"id":"retry"}})).await.unwrap();
        send(&mut peer, json!({"type":"response.done","response":{"id":"retry","status":"completed","output":[tool("notice")]}}))
            .await
            .unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::ToolCall { started: None, .. }));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_late_conflict_retires_only_the_competing_turn_and_does_not_mute_new_work() {
    timeout(WITHIN, async {
        let (mut session, mut peer) = connected().await;
        session.input.send(Input::request("Old request".into())).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "conversation.item.create");
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "response.create");
        for id in ["auto", "next"] {
            send(&mut peer, json!({"type":"input_audio_buffer.speech_started"})).await.unwrap();
            assert!(matches!(session.next().await.unwrap(), Event::SpeechStarted { .. }));
            assert_eq!(session.next().await.unwrap(), Event::Clear);
            send(&mut peer, json!({"type":"input_audio_buffer.speech_stopped"})).await.unwrap();
            assert_eq!(session.next().await.unwrap(), Event::SpeechStopped);
            send(&mut peer, json!({"type":"response.created","response":{"id":id}})).await.unwrap();
            send(&mut peer, json!({"type":"response.audio.delta","response_id":id,"delta":"AQI="})).await.unwrap();
            send(&mut peer, json!({"type":"response.done","response":{"id":id,"status":"completed"}})).await.unwrap();
            if id == "auto" {
                send(
                    &mut peer,
                    json!({"type":"error","error":{"message":"Conversation already has an active response in progress: auto"}}),
                )
                .await
                .unwrap();
            } else {
                assert_eq!(session.next().await.unwrap(), Event::Audio { item: None, pcm: vec![1, 2] });
            }
        }
        session.input.send(Input::request("New task".into())).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "conversation.item.create");
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "response.create");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn speech_drops_a_queued_user_reply_but_keeps_a_pending_notice() {
    let (tx, _rx) = mpsc::channel(8);
    for requested in [Some(Instant::now().checked_sub(Duration::from_secs(1)).unwrap()), None] {
        let mut state = State::default();
        state.handle(&json!({"type":"response.created","response":{"id":"a"}}), &tx).await.unwrap();
        state.input(Input::Text { text: "Queued".into(), requested }).unwrap();
        assert!(state.create.is_some());
        state.handle(&json!({"type":"input_audio_buffer.speech_started"}), &tx).await.unwrap();
        assert_eq!(state.create.is_some(), requested.is_none());
        state.handle(&json!({"type":"input_audio_buffer.speech_stopped"}), &tx).await.unwrap();
        state.input(Input::Text { text: "Delayed".into(), requested }).unwrap();
        assert_eq!(state.create.is_some(), requested.is_none());
    }
}

async fn submit_result(session: &Session, peer: &mut Peer, id: &str) {
    session.input.send(Input::ToolResult { id: id.into(), output: json!(true), respond: true }).await.unwrap();
    assert_eq!(receive(peer).await.unwrap()["item"], json!({"type":"function_call_output","call_id":id,"output":"true"}));
}

#[tokio::test]
async fn a_result_from_before_handback_cannot_claim_the_new_owners_reply() {
    let (tx, mut rx) = mpsc::channel(1);
    let mut state = State::default();
    state.pending.insert("old".into(), Some(Instant::now().checked_sub(Duration::from_secs(1)).unwrap()));
    state.input(Input::ClearAudio).unwrap();
    state.handle(&json!({"type":"input_audio_buffer.cleared"}), &tx).await.unwrap();
    assert_eq!(rx.try_recv().unwrap(), Event::InputCleared);
    let owner = Instant::now();
    state.input(Input::Text { text: "Fresh task".into(), requested: Some(owner) }).unwrap();
    let output = state.input(Input::ToolResult { id: "old".into(), output: json!(true), respond: true }).unwrap();
    assert_eq!(output["item"]["call_id"], "old");
    let reply = state.create.unwrap();
    assert_eq!(reply.started, Some(owner));
    assert!(!reply.returning_result);
}

#[tokio::test]
async fn an_interrupted_result_cannot_claim_the_next_spoken_turns_continuation() {
    for arrival in ["speaking", "committed", "answered", "after-new-result"] {
        timeout(WITHIN, async {
            let (mut session, mut peer) = connected().await;
            let task = |id: &str| json!({"type":"function_call","name":"background_agent","call_id":id,"arguments":"{}"});
            let done = |id: &str| json!({"type":"response.done","response":{"id":id,"status":"completed","output":[task(id)]}});
            let old = Instant::now();
            session.input.send(Input::Text { text: "First task".into(), requested: Some(old) }).await.unwrap();
            assert_eq!(receive(&mut peer).await.unwrap()["type"], "conversation.item.create");
            assert_eq!(receive(&mut peer).await.unwrap()["type"], "response.create");
            send(&mut peer, json!({"type":"response.created","response":{"id":"a"}})).await.unwrap();
            send(&mut peer, done("a")).await.unwrap();
            assert!(matches!(session.next().await.unwrap(), Event::ToolCall { id, started: Some(at), .. } if id == "a" && at == old));

            send(&mut peer, json!({"type":"input_audio_buffer.speech_started"})).await.unwrap();
            let Event::SpeechStarted { at, .. } = session.next().await.unwrap() else { unreachable!("speech") };
            assert_eq!(session.next().await.unwrap(), Event::Clear);
            if arrival == "speaking" {
                submit_result(&session, &mut peer, "a").await;
            }
            send(&mut peer, json!({"type":"input_audio_buffer.speech_stopped"})).await.unwrap();
            assert_eq!(session.next().await.unwrap(), Event::SpeechStopped);
            if arrival == "committed" {
                submit_result(&session, &mut peer, "a").await;
            }
            send(&mut peer, json!({"type":"response.created","response":{"id":"b"}})).await.unwrap();
            send(&mut peer, done("b")).await.unwrap();
            assert!(matches!(session.next().await.unwrap(), Event::ToolCall { id, started: Some(start), .. } if id == "b" && start == at));
            if arrival == "answered" {
                submit_result(&session, &mut peer, "a").await;
            }
            submit_result(&session, &mut peer, "b").await;
            if arrival == "after-new-result" {
                submit_result(&session, &mut peer, "a").await;
            }
            assert_eq!(receive(&mut peer).await.unwrap(), json!({"type":"response.create"}));
            send(&mut peer, json!({"type":"response.created","response":{"id":"next"}})).await.unwrap();
            send(&mut peer, done("next")).await.unwrap();
            let Event::ToolCall { id, started, .. } = session.next().await.unwrap() else { unreachable!("continuation") };
            assert_eq!(id, "next");
            assert_eq!(started, Some(at), "{arrival}");
        })
        .await
        .unwrap();
    }
}

#[test]
fn standalone_tls_uses_system_roots_and_an_explicit_provider() {
    assert!(matches!(connector(), Ok(Connector::Rustls(_))));
}

#[tokio::test]
async fn queued_requests_share_the_earliest_cutoff_but_never_quote_the_wrong_turn() {
    timeout(WITHIN, async {
        let (mut session, mut peer) = connected().await;
        let mut words = crate::Handoff::default();
        let a = Instant::now();
        let b = a + Duration::from_millis(1);
        let tool = |id: &str| json!({"type":"function_call","call_id":id,"name":"background_agent","arguments":"{}"});
        words.typed(a, "First task");
        session.input.send(Input::Text { text: "First task".into(), requested: Some(a) }).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "conversation.item.create");
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "response.create");
        send(&mut peer, json!({"type":"response.created","response":{"id":"one"}})).await.unwrap();
        send(&mut peer, json!({"type":"response.done","response":{"status":"completed","output":[tool("job")]}})).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::ToolCall { started: Some(at), .. } if at == a));
        words.typed(b, "Second task");
        session.input.send(Input::Text { text: "Second task".into(), requested: Some(b) }).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "conversation.item.create");
        session.input.send(Input::ToolResult { id: "job".into(), output: json!({}), respond: true }).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "conversation.item.create");
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "response.create");
        send(&mut peer, json!({"type":"response.created","response":{"id":"two"}})).await.unwrap();
        send(&mut peer, json!({"type":"response.done","response":{"status":"completed","output":[tool("another")]}})).await.unwrap();
        let Event::ToolCall { started: Some(at), .. } = session.next().await.unwrap() else { unreachable!("combined") };
        assert_eq!(at, a);
        assert_eq!(words.prompt("Do this", at, |_| true), "Do this");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn delayed_replies_and_tool_continuations_cannot_renew_an_old_request() {
    timeout(WITHIN, async {
        let (mut session, mut peer) = connected().await;
        let request = Instant::now();
        session.input.send(Input::Text { text: "inspect".into(), requested: Some(request) }).await.unwrap();
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "conversation.item.create");
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "response.create");
        let cutoff = Instant::now();
        let tool = |id: &str, name: &str| json!({"type":"function_call","call_id":id,"name":name,"arguments":"{}"});
        let task = tool("task", "background_agent");
        let stop = tool("stop", "stop_device");
        send(&mut peer, json!({"type":"response.created","response":{"id":"first"}})).await.unwrap();
        send(&mut peer, json!({"type":"response.output_item.done","item":task})).await.unwrap();
        send(&mut peer, json!({"type":"response.done","response":{"status":"completed","output":[task,stop]}})).await.unwrap();
        for wanted in ["stop", "task"] {
            let Event::ToolCall { id, started: Some(origin), .. } = session.next().await.unwrap() else { unreachable!("expected a tool") };
            assert_eq!(id, wanted);
            assert_eq!(origin, request);
            assert!(origin <= cutoff);
            session.input.send(Input::ToolResult { id, output: json!({}), respond: wanted == "stop" }).await.unwrap();
            assert_eq!(receive(&mut peer).await.unwrap()["type"], "conversation.item.create");
        }
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "response.create");
        send(&mut peer, json!({"type":"response.created","response":{"id":"second"}})).await.unwrap();
        let late = tool("late", "background_agent");
        send(&mut peer, json!({"type":"response.done","response":{"status":"completed","output":[late]}})).await.unwrap();
        assert!(matches!(session.next().await.unwrap(),Event::ToolCall{started:Some(origin),..} if origin==request));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_notification_cannot_authorize_work_and_duplicate_starts_cannot_undo_interruption() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut state = State::default();
    state.input(Input::Text { text: "A person took over.".into(), requested: None }).unwrap();
    state.requested = state.create.take();
    let call = json!({"type":"function_call","call_id":"id","name":"background_agent","arguments":"{}"});
    for event in [
        json!({"type":"response.created","response":{"id":"notice"}}),
        json!({"type":"response.done","response":{"id":"notice","status":"completed","output":[call]}}),
        json!({"type":"response.created","response":{"id":"talk"}}),
        json!({"type":"input_audio_buffer.speech_started"}),
        json!({"type":"response.created","response":{"id":"talk"}}),
        json!({"type":"response.done","response":{"id":"talk","status":"completed","output":[{"type":"function_call","name":"end_call","arguments":"{}","call_id":"replay"}]}}),
    ] {
        state.handle(&event, &tx).await.unwrap();
    }
    assert!(matches!(rx.try_recv().unwrap(), Event::ToolCall { started: None, .. }));
    assert!(matches!(rx.try_recv().unwrap(), Event::SpeechStarted { .. }));
    assert_eq!(rx.try_recv().unwrap(), Event::Clear);
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn only_a_successful_response_finishes_its_audio_item() {
    for (status, expected) in [("completed", Event::AudioCompleted { item: "intro".into() }), ("cancelled", Event::Clear)] {
        let (tx, mut rx) = mpsc::channel(8);
        let mut state = State::default();
        for event in [
            json!({"type":"response.created","response":{"id":"turn"}}),
            json!({"type":"response.audio.delta","response_id":"turn","item_id":"intro","delta":"AQI="}),
            json!({"type":"response.output_audio_transcript.done","response_id":"turn","item_id":"intro","transcript":"Hello"}),
            json!({"type":"response.done","response":{"id":"older","status":"completed"}}),
            json!({"type":"response.output_audio.delta","response_id":"turn","item_id":"intro","delta":"AwQ="}),
            json!({"type":"response.done","response":{"id":"turn","status":status}}),
            json!({"type":"response.done","response":{"id":"turn","status":"completed"}}),
        ] {
            state.handle(&event, &tx).await.unwrap();
        }
        assert!(matches!(rx.try_recv().unwrap(), Event::Audio { .. }));
        assert!(matches!(rx.try_recv().unwrap(), Event::Transcript { assistant: true, .. }));
        assert_eq!(rx.try_recv().unwrap(), Event::Audio { item: Some("intro".into()), pcm: vec![3, 4] });
        assert_eq!(rx.try_recv().unwrap(), expected);
        assert!(rx.try_recv().is_err());
    }
}
