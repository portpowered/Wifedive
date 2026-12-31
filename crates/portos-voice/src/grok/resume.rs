//! A reconnect belongs to one call. Its conversation id is discarded when
//! that call ends, including when the host switches providers or accounts.
use super::{Config, DEFAULT_MODEL, DEFAULT_VOICE, Error, Event, Grok, Input, Phase, Provider, State, WITHIN, emit, receive, send, update};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::WebSocketStream;

const MAX_RETRIES: u32 = 5;

struct Resolved<F> {
    config: Config,
    resolve: F,
}

impl Grok {
    /// Resolve a fresh credential before opening each socket. The callback
    /// stays in the host and can read a rotated key without restarting it.
    pub fn with_key_resolver<F, Fut>(config: Config, resolve: F) -> impl Provider
    where
        F: FnMut() -> Fut + Send + 'static,
        Fut: Future<Output = Result<String, Error>> + Send,
    {
        Resolved { config, resolve }
    }
}

impl<F, Fut> Provider for Resolved<F>
where
    F: FnMut() -> Fut + Send + 'static,
    Fut: Future<Output = Result<String, Error>> + Send,
{
    async fn run(mut self, inputs: mpsc::Receiver<Input>, events: mpsc::Sender<Event>) -> Result<(), Error> {
        let identity = Arc::new(OnceLock::new());
        drive(&self.config, inputs, events, |id| {
            let identity = Arc::clone(&identity);
            let config = self.config.clone();
            let key = (self.resolve)();
            open_socket(async move {
                let key = key.await?;
                // A replacement API key may belong to a different account.
                // Never attach an existing conversation to that account.
                bind_key(&identity, &key)?;
                Grok::new(key, config).connect(id).await
            })
        })
        .await
    }
}

// A key lookup and handshake share the usual short timeout. Account grants
// resolve separately and apply this limit to each handshake, including the
// single retry after a 401.
pub(super) async fn open_socket<T>(open: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
    timeout(WITHIN, open).await.map_err(|_| Error::Timeout)?
}

pub(super) fn bind_key(identity: &OnceLock<String>, key: &str) -> Result<(), Error> {
    if identity.get_or_init(|| key.to_owned()) == key { Ok(()) } else { Err(Error::CredentialChanged) }
}

#[derive(Default)]
struct Call {
    id: Option<String>,
    state: State,
}

impl Call {
    // A lost result reply is unsafe to retry. An interrupted reply that
    // was never requested must not block resumption of a later turn.
    fn returning_result(&self) -> bool {
        self.state.create.is_some_and(|reply| reply.returning_result) || self.state.requested.is_some_and(|reply| reply.returning_result)
    }

    fn remember(&mut self, event: &Value) -> Result<(), Error> {
        let Some(id) = event["conversation"]["id"].as_str().filter(|id| !id.is_empty() && id.len() <= 256) else {
            return Ok(());
        };
        if self.id.as_deref().is_some_and(|previous| previous != id) {
            return Err(Error::Protocol);
        }
        self.id = Some(id.to_owned());
        Ok(())
    }

    async fn configure<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        stream: &mut WebSocketStream<S>,
        config: &Config,
    ) -> Result<(), Error> {
        // A returning socket starts blank. Any turn before the full update
        // can lose the old history. Replayed conversation.item.created
        // messages are context only and never produce audio or actions.
        send(stream, update(config)).await?;
        loop {
            let event = receive(stream).await?;
            match event["type"].as_str() {
                Some("conversation.created") if config.resumption => self.remember(&event)?,
                Some("session.updated") => return check_settings(config, &event["session"]),
                Some("error") => return Err(Error::Refused),
                _ => {}
            }
        }
    }

    async fn pump<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        mut stream: WebSocketStream<S>,
        config: &Config,
        inputs: &mut mpsc::Receiver<Input>,
        unsent: &mut VecDeque<Input>,
        events: &mpsc::Sender<Event>,
    ) -> Result<(), Error> {
        let mut acknowledge_by = None;
        loop {
            tokio::select! {
                () = async {
                    match acknowledge_by {
                        Some(deadline) => tokio::time::sleep_until(deadline).await,
                        None => std::future::pending().await,
                    }
                } => return Err(Error::AgentOutcomeUnknown),
                input = async {
                    if unsent.is_empty() { inputs.recv().await } else { unsent.pop_front() }
                } => {
                    let Some(input) = input else { return Ok(()) };
                    let tool = matches!(&input, Input::ToolResult { .. });
                    let message = self.state.input(input)?;
                    if let Err(e) = send(&mut stream, message).await {
                        return Err(if tool { Error::AgentOutcomeUnknown } else { e });
                    }
                }
                event = receive(&mut stream) => {
                    let event = event?;
                    if config.resumption && event["type"] == "conversation.created" {
                        self.remember(&event)?;
                    } else {
                        self.state.handle(&event, events).await?;
                        // Only a matching acknowledgement or conflict consumes
                        // the request. A replayed event cannot cancel its timer.
                        if self.state.requested.is_none() {
                            acknowledge_by = None;
                        }
                    }
                }
            }
            if !self.state.active
                && self.state.speaking.is_none()
                && self.state.spoken.is_empty()
                && !self.state.flush.pending()
                && self.state.pending.is_empty()
                && let Some(reply) = self.state.create.take()
            {
                self.state.requested = Some(reply);
                send(&mut stream, json!({"type":"response.create"})).await?;
                if reply.returning_result {
                    acknowledge_by = Some(tokio::time::Instant::now() + WITHIN);
                }
                self.state.active = true;
            }
        }
    }

    fn reset_playback(&mut self) {
        // Only completed, delivered calls survive a broken socket. Never
        // promote a partial call or repeat a response.create after a drop.
        self.state = State {
            delivered: std::mem::take(&mut self.state.delivered),
            announced: std::mem::take(&mut self.state.announced),
            pending: std::mem::take(&mut self.state.pending),
            interrupted_at: self.state.interrupted_at,
            phase: Phase::Finished,
            ..State::default()
        };
    }
}

fn check_settings(config: &Config, session: &Value) -> Result<(), Error> {
    // Some ignored settings get a successful session.updated. Check fields
    // the server echoes, allowing a versioned resolution of the latest alias.
    let voice = config.voice.as_deref().unwrap_or(DEFAULT_VOICE);
    let model = config.model.as_deref().unwrap_or(DEFAULT_MODEL);
    for direction in ["input", "output"] {
        let format = &session["audio"][direction]["format"];
        if format.get("type").is_some_and(|t| t != "audio/pcm") || format.get("rate").is_some_and(|r| r != crate::SAMPLE_RATE) {
            return Err(Error::Settings);
        }
    }
    if session["voice"].as_str().is_some_and(|v| !v.eq_ignore_ascii_case(voice))
        || session["model"].as_str().is_some_and(|m| m != model && !(model == DEFAULT_MODEL && m.starts_with("grok-voice-")))
        || (config.live_transcript && session["audio"]["input"]["transcription"]["model"].as_str().is_some_and(|m| m != "grok-transcribe"))
    {
        return Err(Error::Settings);
    }
    Ok(())
}

pub(super) async fn drive<S, F, Fut>(
    config: &Config,
    mut inputs: mpsc::Receiver<Input>,
    events: mpsc::Sender<Event>,
    mut open: F,
) -> Result<(), Error>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnMut(Option<String>) -> Fut,
    Fut: Future<Output = Result<WebSocketStream<S>, Error>>,
{
    let mut call = Call::default();
    // The opener bounds its own credential resolution and socket handshake.
    let mut stream = open(None).await?;
    timeout(WITHIN, call.configure(&mut stream, config)).await.map_err(|_| Error::Timeout)??;
    emit(&events, Event::Ready).await?;

    // Text and tool results submitted during a disconnect have never
    // been sent. Remove each before writing it, even if the write fails.
    let mut queued = VecDeque::new();
    let mut attempts = 0;
    loop {
        match call.pump(stream, config, &mut inputs, &mut queued, &events).await {
            Err(Error::Disconnected | Error::Timeout) if call.returning_result() => return Err(Error::AgentOutcomeUnknown),
            Err(Error::Disconnected | Error::Timeout) if call.id.is_some() && attempts < MAX_RETRIES => {}
            done => return done,
        }
        emit(&events, Event::Clear).await?;
        emit(&events, Event::SpeechStopped).await?;
        emit(&events, Event::Reconnecting(true)).await?;
        call.reset_playback();

        // The microphone keeps running while we wait. Drain it so the host
        // never blocks and old PCM cannot play back as a new question.
        let reconnect = async {
            loop {
                sleep(Duration::from_secs(1 << attempts)).await;
                attempts += 1;
                let attempt = async {
                    let mut socket = open(call.id.clone()).await?;
                    timeout(WITHIN, call.configure(&mut socket, config)).await.map_err(|_| Error::Timeout)??;
                    Ok(socket)
                };
                match attempt.await {
                    Err(Error::Disconnected | Error::Timeout) if attempts < MAX_RETRIES => {}
                    result => return result,
                }
            }
        };
        tokio::pin!(reconnect);
        stream = loop {
            tokio::select! {
                biased;
                input = inputs.recv() => match input {
                    None => return Ok(()),
                    Some(Input::Audio(_)) => {}
                    // The host cut off queued audio on Clear. Tell the resumed
                    // conversation what it actually played before the next turn.
                    Some(cut @ Input::Truncate { .. }) if queued.len() < inputs.max_capacity() => queued.push_front(cut),
                    Some(item) if queued.len() < inputs.max_capacity() => queued.push_back(item),
                    Some(_) => return Err(Error::Backpressure),
                },
                result = &mut reconnect => break result?,
            }
        };
        emit(&events, Event::Reconnecting(false)).await?;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::Session;
    use tokio::io::{DuplexStream, duplex};
    use tokio_tungstenite::tungstenite::protocol::Role;

    type Peer = WebSocketStream<DuplexStream>;
    type Attempt = (Option<String>, Peer);

    #[tokio::test(start_paused = true)]
    async fn stalled_key_lookup_still_has_the_short_socket_deadline() {
        let start = tokio::time::Instant::now();
        let mut session = Session::start(Grok::with_key_resolver(Config::default(), std::future::pending));
        assert_eq!(session.next().await, Err(Error::Timeout));
        assert_eq!(start.elapsed(), WITHIN);
    }

    struct Fake(Config, mpsc::UnboundedSender<Attempt>);

    impl Provider for Fake {
        async fn run(self, inputs: mpsc::Receiver<Input>, events: mpsc::Sender<Event>) -> Result<(), Error> {
            drive(&self.0, inputs, events, |id| {
                let attempts = self.1.clone();
                async move {
                    let (a, b) = duplex(8192);
                    let peer = WebSocketStream::from_raw_socket(b, Role::Server, None).await;
                    attempts.send((id, peer)).map_err(|_| Error::Disconnected)?;
                    Ok(WebSocketStream::from_raw_socket(a, Role::Client, None).await)
                }
            })
            .await
        }
    }

    async fn first(config: Config) -> (Session, Peer, mpsc::UnboundedReceiver<Attempt>) {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut session = Session::start(Fake(config.clone(), tx));
        let (id, mut peer) = rx.recv().await.unwrap();
        assert_eq!(id, None);
        assert_eq!(receive(&mut peer).await.unwrap(), update(&config));
        send(&mut peer, json!({"type":"conversation.created","conversation":{"id":"conv-1"}})).await.unwrap();
        send(&mut peer, json!({"type":"session.updated"})).await.unwrap();
        assert_eq!(session.next().await.unwrap(), Event::Ready);
        (session, peer, rx)
    }

    #[tokio::test(start_paused = true)]
    async fn pending_result_survives_disconnect_but_audio_and_replayed_calls_do_not() {
        timeout(Duration::from_secs(30), async {
            let config = Config { voice: Some("ara".into()), ..Config::default() };
            let (mut session, mut peer, mut rx) = first(config.clone()).await;
            let call = json!({"type":"function_call","name":"jump","arguments":"{}","call_id":"job"});
            send(&mut peer, json!({"type":"response.done","response":{"status":"completed","output":[call]}})).await.unwrap();
            assert_eq!(
                session.next().await.unwrap(),
                Event::ToolCall { started: None, id: "job".into(), name: "jump".into(), arguments: json!({}) }
            );
            drop(peer);
            assert_eq!(session.next().await.unwrap(), Event::Clear);
            assert_eq!(session.next().await.unwrap(), Event::SpeechStopped);
            assert_eq!(session.next().await.unwrap(), Event::Reconnecting(true));
            for _ in 0..80 {
                session.input.send(Input::Audio(vec![0, 1])).await.unwrap();
            }
            session.input.send(Input::Truncate { item: "greeting".into(), played_ms: 123 }).await.unwrap();
            session.input.send(Input::ToolResult { id: "job".into(), output: json!(true), respond: true }).await.unwrap();
            let (id, mut peer) = rx.recv().await.unwrap();
            assert_eq!(id.as_deref(), Some("conv-1"));
            assert_eq!(receive(&mut peer).await.unwrap(), update(&config));
            send(&mut peer, json!({"type":"conversation.created","conversation":{"id":"conv-1"}})).await.unwrap();
            send(&mut peer, json!({"type":"session.updated","session":{"voice":"Ara"}})).await.unwrap();
            send(&mut peer, json!({"type":"conversation.item.created","item":call})).await.unwrap();
            assert_eq!(session.next().await.unwrap(), Event::Reconnecting(false));
            assert_eq!(
                receive(&mut peer).await.unwrap(),
                json!({"type":"conversation.item.truncate","item_id":"greeting","content_index":0,"audio_end_ms":123})
            );
            assert_eq!(receive(&mut peer).await.unwrap()["item"], json!({"type":"function_call_output","call_id":"job","output":"true"}));
            assert_eq!(receive(&mut peer).await.unwrap(), json!({"type":"response.create"}));
            send(&mut peer, json!({"type":"response.created","response":{"id":"r2"}})).await.unwrap();
            send(&mut peer, json!({"type":"response.done","response":{"status":"completed","output":[call]}})).await.unwrap();
            send(&mut peer, json!({"type":"input_audio_buffer.speech_stopped"})).await.unwrap();
            assert_eq!(session.next().await.unwrap(), Event::SpeechStopped);

            // After the reply was acknowledged, a later reconnect
            // must not submit the result or its response request again.
            drop(peer);
            let (_, mut peer) = rx.recv().await.unwrap();
            assert_eq!(receive(&mut peer).await.unwrap(), update(&config));
            send(&mut peer, json!({"type":"session.updated"})).await.unwrap();
            session.input.send(Input::request("new question".into())).await.unwrap();
            assert_eq!(receive(&mut peer).await.unwrap()["item"]["content"][0]["text"], "new question");
        })
        .await
        .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn an_interrupted_result_neither_requests_speech_nor_blocks_reconnect() {
        for arrival in ["queued", "speaking", "answered", "resumed"] {
            timeout(WITHIN * 2, async {
                let (mut session, mut peer, mut attempts) = first(Config::default()).await;
                let task = |id: &str| json!({"type":"function_call","name":"jump","call_id":id,"arguments":"{}"});
                let answer = || Input::ToolResult { id: "job".into(), output: json!(true), respond: true };
                session.input.send(Input::request("First task".into())).await.unwrap();
                assert_eq!(receive(&mut peer).await.unwrap()["type"], "conversation.item.create");
                assert_eq!(receive(&mut peer).await.unwrap()["type"], "response.create");
                send(&mut peer, json!({"type":"response.created","response":{"id":"a"}})).await.unwrap();
                send(&mut peer, json!({"type":"response.done","response":{"status":"completed","output":[task("job"),task("quiet")]}}))
                    .await
                    .unwrap();
                for expected in ["job", "quiet"] {
                    assert!(matches!(session.next().await.unwrap(), Event::ToolCall { id, .. } if id == expected));
                }
                // A second pending tool keeps the queued reply from being sent.
                if arrival == "queued" {
                    session.input.send(answer()).await.unwrap();
                    assert_eq!(receive(&mut peer).await.unwrap()["item"]["call_id"], "job");
                }
                send(&mut peer, json!({"type":"input_audio_buffer.speech_started"})).await.unwrap();
                assert!(matches!(session.next().await.unwrap(), Event::SpeechStarted { .. }));
                assert_eq!(session.next().await.unwrap(), Event::Clear);
                if arrival == "speaking" {
                    session.input.send(answer()).await.unwrap();
                    assert_eq!(receive(&mut peer).await.unwrap()["item"]["call_id"], "job");
                }
                session.input.send(Input::ToolResult { id: "quiet".into(), output: json!(true), respond: false }).await.unwrap();
                assert_eq!(receive(&mut peer).await.unwrap()["item"]["call_id"], "quiet");
                send(&mut peer, json!({"type":"input_audio_buffer.speech_stopped"})).await.unwrap();
                assert_eq!(session.next().await.unwrap(), Event::SpeechStopped);
                send(&mut peer, json!({"type":"response.created","response":{"id":"b"}})).await.unwrap();
                send(&mut peer, json!({"type":"response.audio.delta","item_id":"b","delta":"AQI="})).await.unwrap();
                send(&mut peer, json!({"type":"response.done","response":{"id":"b","status":"completed"}})).await.unwrap();
                assert!(matches!(session.next().await.unwrap(), Event::Audio { .. }));
                assert_eq!(session.next().await.unwrap(), Event::AudioCompleted { item: "b".into() });
                if arrival == "resumed" {
                    drop(peer);
                    peer = resume_call(&mut session, &mut attempts).await;
                }
                if matches!(arrival, "answered" | "resumed") {
                    session.input.send(answer()).await.unwrap();
                    assert_eq!(receive(&mut peer).await.unwrap()["item"]["call_id"], "job");
                }
                // The next input must be the next wire message, with no stale
                // response.create before it and nothing replayed on reconnect.
                session.input.send(Input::Audio(vec![0, 1])).await.unwrap();
                assert_eq!(receive(&mut peer).await.unwrap()["type"], "input_audio_buffer.append", "{arrival}");
                drop(peer);
                let mut peer = resume_call(&mut session, &mut attempts).await;
                session.input.send(Input::request("Fresh task".into())).await.unwrap();
                assert_eq!(receive(&mut peer).await.unwrap()["item"]["content"][0]["text"], "Fresh task");
                assert_eq!(receive(&mut peer).await.unwrap()["type"], "response.create");
            })
            .await
            .unwrap();
        }
    }

    async fn resume_call(session: &mut Session, attempts: &mut mpsc::UnboundedReceiver<Attempt>) -> Peer {
        assert_eq!(session.next().await.unwrap(), Event::Clear);
        assert_eq!(session.next().await.unwrap(), Event::SpeechStopped);
        assert_eq!(session.next().await.unwrap(), Event::Reconnecting(true));
        let (id, mut peer) = attempts.recv().await.unwrap();
        assert_eq!(id.as_deref(), Some("conv-1"));
        assert_eq!(receive(&mut peer).await.unwrap()["type"], "session.update");
        send(&mut peer, json!({"type":"session.updated"})).await.unwrap();
        assert_eq!(session.next().await.unwrap(), Event::Reconnecting(false));
        peer
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_tool_write_or_lost_reply_is_never_silently_retried() {
        for loss in ["write", "disconnect", "no-ack"] {
            let (mut session, mut peer, mut attempts) = first(Config::default()).await;
            let call = json!({"type":"function_call","name":"background_agent","arguments":"{}","call_id":"job"});
            send(&mut peer, json!({"type":"response.created","response":{"id":"first"}})).await.unwrap();
            send(&mut peer, json!({"type":"response.done","response":{"status":"completed","output":[call]}})).await.unwrap();
            assert!(matches!(session.next().await.unwrap(), Event::ToolCall { .. }));
            // A result larger than the pipe blocks until the peer drains it.
            let output = json!("x".repeat(16_384));
            session.input.send(Input::ToolResult { id: "job".into(), output, respond: true }).await.unwrap();
            if loss != "write" {
                assert_eq!(receive(&mut peer).await.unwrap()["item"]["call_id"], "job");
                assert_eq!(receive(&mut peer).await.unwrap()["type"], "response.create");
                if loss == "disconnect" {
                    drop(peer);
                } else {
                    // A duplicate announcement cannot acknowledge a new request.
                    send(&mut peer, json!({"type":"response.created","response":{"id":"first"}})).await.unwrap();
                }
            }
            let terminal = timeout(WITHIN * 2, session.next()).await.unwrap();
            assert_eq!(terminal, Err(Error::AgentOutcomeUnknown), "{loss}");
            assert!(attempts.try_recv().is_err());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn disconnected_session_attempts_at_most_five_reconnects() {
        let (mut session, peer, mut rx) = first(Config::default()).await;
        let start = tokio::time::Instant::now();
        drop(peer);
        assert_eq!(session.next().await.unwrap(), Event::Clear);
        assert_eq!(session.next().await.unwrap(), Event::SpeechStopped);
        assert_eq!(session.next().await.unwrap(), Event::Reconnecting(true));
        for _ in 0..5 {
            let (id, mut peer) = rx.recv().await.unwrap();
            assert_eq!(id.as_deref(), Some("conv-1"));
            assert_eq!(receive(&mut peer).await.unwrap()["type"], "session.update");
        }
        assert_eq!(session.next().await.unwrap_err(), Error::Disconnected);
        assert_eq!(start.elapsed(), Duration::from_secs(31));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn opting_out_ignores_conversation_id_and_ends_on_first_disconnect() {
        let (mut session, peer, mut rx) = first(Config { resumption: false, ..Config::default() }).await;
        drop(peer);
        assert_eq!(session.next().await.unwrap_err(), Error::Disconnected);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn missing_id_or_rejected_session_cannot_start_a_different_conversation() {
        for (reply, result) in [
            (json!({"type":"session.updated"}), Ok(Event::Ready)),
            (json!({"type":"session.updated","session":{"voice":"ara"}}), Err(Error::Settings)),
            (json!({"type":"error","error":{"message":"private"}}), Err(Error::Refused)),
        ] {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let mut session = Session::start(Fake(Config::default(), tx));
            let (_, mut peer) = rx.recv().await.unwrap();
            assert_eq!(receive(&mut peer).await.unwrap()["type"], "session.update");
            send(&mut peer, reply).await.unwrap();
            drop(peer);
            assert_eq!(session.next().await, result);
            if result.is_ok() {
                assert_eq!(session.next().await.unwrap_err(), Error::Disconnected);
            }
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn never_resume_with_a_different_api_key() {
        let identity = OnceLock::new();
        assert_eq!(bind_key(&identity, "first"), Ok(()));
        assert_eq!(bind_key(&identity, "second"), Err(Error::CredentialChanged));
        assert_eq!(bind_key(&identity, "first"), Ok(()));
    }

    #[test]
    fn mismatched_session_settings_are_refused() {
        let config = Config::default();
        assert_eq!(check_settings(&config, &json!({"audio":{"output":{"format":{"rate":24000}}}})), Err(Error::Settings));
        assert_eq!(check_settings(&config, &json!({"audio":{"input":{"format":{"type":"audio/pcmu"}}}})), Err(Error::Settings));
        assert_eq!(check_settings(&config, &json!({"voice":"ara"})), Err(Error::Settings));
        assert_eq!(check_settings(&config, &json!({"model":"some-other-model"})), Err(Error::Settings));
        assert_eq!(check_settings(&config, &json!({"audio":{"input":{"transcription":{"model":"other"}}}})), Err(Error::Settings));
        assert_eq!(check_settings(&config, &json!({"voice":"Eve","model":"grok-voice-3.0"})), Ok(()));
    }
}
