//! Grok Speech to Speech. The endpoint is fixed so credentials cannot be
//! redirected by instance configuration or sent over an insecure socket.
use super::{Error, Event, Input, Provider, SAMPLE_RATE};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest, http::HeaderValue, protocol::WebSocketConfig};
use tokio_tungstenite::{Connector, WebSocketStream, connect_async_tls_with_config};

pub mod account;
pub mod agent;
mod credential;
pub mod profile;
pub use credential::{Access, valid_voice, validate_for, validate_for_async, validate_key, validate_key_async};

pub const DEFAULT_VOICE: &str = "eve";
pub const DEFAULT_MODEL: &str = "grok-voice-latest";
pub const MODELS: &[&str] = &[DEFAULT_MODEL, "grok-voice-3.0"];
pub const VOICES: &[&str] = &[
    DEFAULT_VOICE,
    "ara",
    "leo",
    "rex",
    "sal",
    "carina",
    "zagan",
    "helix",
    "orion",
    "luna",
    "iris",
    "altair",
    "zenith",
    "perseus",
    "helios",
    "lux",
    "kepler",
    "rigel",
    "cosmo",
    "celeste",
    "ursa",
    "sirius",
    "lumen",
    "castor",
    "naksh",
    "atlas",
    "aurora",
    "liora",
];

const WITHIN: Duration = Duration::from_secs(10);

/// The host supplies each function's name, description and JSON Schema.
#[derive(Clone)]
#[allow(clippy::struct_excessive_bools)] // Independent provider options.
pub struct Config {
    pub voice: Option<String>,
    pub model: Option<String>,
    pub instructions: Option<String>,
    pub reasoning_effort: Option<String>,
    pub tools: Vec<Value>,
    pub speed: f64,
    pub web_search: bool,
    pub x_search: bool,
    pub live_transcript: bool,
    pub resumption: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            voice: None,
            model: None,
            instructions: None,
            reasoning_effort: Some("none".into()),
            tools: Vec::new(),
            speed: 1.0,
            web_search: true,
            x_search: true,
            live_transcript: true,
            resumption: true,
        }
    }
}

pub struct Grok {
    key: String,
    config: Config,
}

impl Grok {
    #[must_use]
    pub fn new(key: String, config: Config) -> Self {
        Self { key, config }
    }

    fn request(&self) -> Result<tokio_tungstenite::tungstenite::http::Request<()>, Error> {
        let model = self.config.model.as_deref().unwrap_or(DEFAULT_MODEL);
        if !MODELS.contains(&model)
            || self.config.voice.as_deref().is_some_and(|v| !valid_voice(v))
            || !(0.7..=1.5).contains(&self.config.speed)
            || self.config.reasoning_effort.as_deref().is_some_and(|v| !matches!(v, "none" | "high"))
        {
            return Err(Error::Settings);
        }
        let key = self.key.trim();
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Error::Credential);
        }
        let mut auth = HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| Error::Credential)?;
        auth.set_sensitive(true);
        let mut request = format!("wss://api.grok.com/v1/realtime?model={model}").into_client_request().map_err(|_| Error::Settings)?;
        request.headers_mut().insert("Authorization", auth);
        Ok(request)
    }
}

// Select ring explicitly, including when the embedding process has its own
// default TLS provider. Trust the same OS roots as the rest of Port OS.
fn connector() -> Result<Connector, Error> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if roots.is_empty() {
        return Err(Error::Disconnected);
    }
    let tls = rustls::ClientConfig::builder_with_provider(rustls::crypto::ring::default_provider().into())
        .with_safe_default_protocol_versions()
        .map_err(|_| Error::Disconnected)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Connector::Rustls(tls.into()))
}

mod resume;

impl Provider for Grok {
    async fn run(self, inputs: mpsc::Receiver<Input>, events: mpsc::Sender<Event>) -> Result<(), Error> {
        Box::pin(Self::with_key_resolver(self.config, move || std::future::ready(Ok(self.key.clone()))).run(inputs, events)).await
    }
}

impl Grok {
    async fn connect(
        &self,
        conversation: Option<String>,
    ) -> Result<WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>, Error> {
        let limit = 2 * 1024 * 1024;
        let config = WebSocketConfig::default().max_frame_size(Some(limit)).max_message_size(Some(limit));
        let mut request = self.request()?;
        if let Some(id) = conversation {
            // The server supplies an opaque id. Encode it as one query value.
            let mut url = reqwest::Url::parse(&request.uri().to_string()).map_err(|_| Error::Settings)?;
            url.query_pairs_mut().append_pair("conversation_id", &id);
            *request.uri_mut() = url.as_str().parse().map_err(|_| Error::Protocol)?;
        }
        let tls = tokio::task::spawn_blocking(connector).await.map_err(|_| Error::Disconnected)??;
        let (stream, _) = connect_async_tls_with_config(request, Some(config), true, Some(tls)).await.map_err(|e| match e {
            tokio_tungstenite::tungstenite::Error::Http(r) => match r.status().as_u16() {
                401 => Error::Rejected,
                403 => Error::PlanRefused,
                _ => Error::Refused,
            },
            _ => Error::Disconnected,
        })?;
        Ok(stream)
    }
}

fn update(config: &Config) -> Value {
    let format = json!({"type":"audio/pcm","rate":SAMPLE_RATE});
    let mut session = json!({
        "voice":config.voice.as_deref().unwrap_or(DEFAULT_VOICE),
        "output_modalities":["audio"],
        "turn_detection":{"type":"server_vad","threshold":0.85,"prefix_padding_ms":333,"silence_duration_ms":500},
        "audio":{
            "input":{"format":format,"transcription":{"model":"grok-transcribe"}},
            "output":{"format":format,"speed":config.speed}
        }
    });
    if let Some(text) = &config.instructions {
        session["instructions"] = json!(text);
    }
    if let Some(effort) = &config.reasoning_effort {
        session["reasoning"] = json!({"effort":effort});
    }
    if !config.live_transcript
        && let Some(input) = session["audio"]["input"].as_object_mut()
    {
        input.remove("transcription");
    }
    if config.resumption {
        session["resumption"] = json!({"enabled":true});
    }
    let mut tools = config.tools.clone();
    if config.web_search {
        tools.push(json!({"type":"web_search"}));
    }
    if config.x_search {
        tools.push(json!({"type":"x_search"}));
    }
    if !tools.is_empty() {
        session["tools"] = json!(tools);
        session["tool_choice"] = json!("auto");
    }
    json!({"type":"session.update","session":session})
}

async fn send<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut WebSocketStream<S>, message: Value) -> Result<(), Error> {
    timeout(WITHIN, stream.send(Message::Text(message.to_string().into())))
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|_| Error::Disconnected)
}

async fn receive<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut WebSocketStream<S>) -> Result<Value, Error> {
    loop {
        match stream.next().await {
            Some(Ok(Message::Text(text))) => {
                let value: Value = serde_json::from_str(&text).map_err(|_| Error::Protocol)?;
                return match value["type"].as_str() {
                    Some(_) => Ok(value),
                    None => Err(Error::Protocol),
                };
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            _ => return Err(Error::Disconnected),
        }
    }
}

async fn emit(events: &mpsc::Sender<Event>, event: Event) -> Result<(), Error> {
    timeout(WITHIN, events.send(event)).await.map_err(|_| Error::Backpressure)?.map_err(|_| Error::Disconnected)
}

#[derive(Default, PartialEq)]
enum Phase {
    #[default]
    Waiting,
    Playing,
    Interrupted,
    Finished,
}

/// A notice can solicit speech, but only a fresh user turn allows new
/// delegated work. Acknowledgements and result continuations keep that turn.
#[derive(Clone, Copy, Default)]
struct Reply {
    started: Option<Instant>,
    // This request needs an acknowledgement only if it returns a tool result.
    returning_result: bool,
}

/// A committed VAD turn can still be waiting for response.created when
/// the input buffer is cleared. Do not let it consume a fresh request.
#[derive(Default, PartialEq)]
enum Flush {
    #[default]
    Initial,
    Clearing,
    Draining,
    Cleared,
}

impl Flush {
    fn pending(&self) -> bool {
        matches!(self, Self::Clearing | Self::Draining)
    }
}

#[derive(Default)]
struct State {
    active: bool,
    flush: Flush,
    create: Option<Reply>,
    requested: Option<Reply>,
    // A result can arrive after the interrupting speech has ended, even
    // on a different socket. Keep the cutoff for the whole call.
    interrupted_at: Option<Instant>,
    speaking: Option<Instant>,
    // A second utterance can start before the first automatic response
    // arrives. Keep every committed turn until its response is identified.
    spoken: VecDeque<Instant>,
    competing_speech: Option<Reply>,
    announced: HashSet<String>,
    response: Option<String>,
    audio_item: Option<String>,
    phase: Phase,
    started: Option<Instant>,
    // Multiple event types can report the same call. Wait for successful
    // response completion and only execute each call id once.
    calls: Vec<Value>,
    delivered: HashSet<String>,
    pending: HashMap<String, Option<Instant>>,
}

impl State {
    fn input(&mut self, input: Input) -> Result<Value, Error> {
        match input {
            Input::Audio(pcm) if !pcm.is_empty() && pcm.len() <= 96_000 && pcm.len().is_multiple_of(2) => {
                Ok(json!({"type":"input_audio_buffer.append","audio":STANDARD.encode(pcm)}))
            }
            Input::ClearAudio if !self.flush.pending() => {
                self.flush = Flush::Clearing;
                self.calls.clear();
                self.audio_item = None;
                self.create = None;
                self.interrupted_at = Some(Instant::now());
                // An already sent response.create still has a reply to
                // identify. Do not let it consume an automatic response.
                self.started = None;
                self.phase = if self.active { Phase::Interrupted } else { Phase::Finished };
                Ok(json!({"type":"input_audio_buffer.clear"}))
            }
            Input::Text { text, requested } if !text.trim().is_empty() && text.len() <= super::MAX_TEXT_BYTES => {
                self.request(Reply { started: requested, returning_result: false });
                Ok(
                    json!({"type":"conversation.item.create","item":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}}),
                )
            }
            Input::ToolResult { id, output, respond } => {
                let started = self.pending.remove(&id).ok_or(Error::InvalidInput)?;
                // A quiet tool (for example a gesture) may finish after a
                // spoken task in the same response. Preserve that reply.
                if respond {
                    self.request(Reply { started, returning_result: true });
                }
                Ok(
                    json!({"type":"conversation.item.create","item":{"type":"function_call_output","call_id":id,"output":output.to_string()}}),
                )
            }
            Input::Truncate { item, played_ms } if !item.is_empty() && item.len() <= 256 => {
                Ok(json!({"type":"conversation.item.truncate","item_id":item,"content_index":0,"audio_end_ms":played_ms}))
            }
            _ => Err(Error::InvalidInput),
        }
    }

    fn request(&mut self, reply: Reply) {
        // Still send the conversation item, but never restore a reply that
        // a new utterance or change of control has already interrupted.
        if reply.started.zip(self.interrupted_at).is_some_and(|(at, cutoff)| at < cutoff) {
            return;
        }
        // Several inputs can share a reply. A later one must not renew a
        // cancelled turn that was waiting for a tool result or an active reply.
        let queued = self.create.get_or_insert_default();
        queued.started = queued.started.into_iter().chain(reply.started).min();
        queued.returning_result |= reply.returning_result;
    }

    fn collect(&mut self, item: &Value) -> Result<(), Error> {
        if item["status"].as_str().is_some_and(|s| s != "completed") {
            return Ok(());
        }
        if self.calls.len() >= 128 || item.to_string().len() > 65_536 {
            return Err(Error::Protocol);
        }
        self.calls.push(item.clone());
        Ok(())
    }

    async fn finish(&mut self, response: &Value, events: &mpsc::Sender<Event>) -> Result<(), Error> {
        self.active = false;
        let started = self.started.take();
        let audio_item = self.audio_item.take();
        let interrupted = self.phase == Phase::Interrupted;
        self.phase = Phase::Finished;
        if interrupted || matches!(response["status"].as_str(), Some("cancelled" | "canceled")) {
            self.calls.clear();
            if !interrupted && audio_item.is_some() {
                emit(events, Event::Clear).await?;
            }
            return Ok(());
        }
        if response["status"] != "completed" {
            return Err(Error::Refused);
        }
        for item in response["output"].as_array().into_iter().flatten().filter(|i| i["type"] == "function_call") {
            self.collect(item)?;
        }
        // A turn may include both a request for work and a stop. Deliver
        // controls first, before the host can poll a new delegate.
        self.calls.sort_by_key(|item| match item["name"].as_str() {
            Some("end_call") => 0,
            Some("stop_device" | "cancel_task") => 1,
            _ => 2,
        });
        for item in self.calls.drain(..) {
            let id = item["call_id"].as_str().filter(|s| !s.is_empty() && s.len() <= 256).ok_or(Error::Protocol)?.to_owned();
            if self.delivered.len() >= 4096 || self.pending.len() >= 128 {
                return Err(Error::Protocol);
            }
            if !self.delivered.insert(id.clone()) {
                continue;
            }
            let name = item["name"].as_str().ok_or(Error::Protocol)?.to_owned();
            let arguments: Value = serde_json::from_str(item["arguments"].as_str().ok_or(Error::Protocol)?).map_err(|_| Error::Protocol)?;
            if !arguments.is_object() {
                return Err(Error::Protocol);
            }
            self.pending.insert(id.clone(), started);
            emit(events, Event::ToolCall { id, name, arguments, started }).await?;
        }
        // An audio delta or final transcript alone is insufficient to
        // unlock a device. Any tools requested during the greeting must
        // reach the host while it is still waiting for completion.
        if let Some(item) = audio_item {
            emit(events, Event::AudioCompleted { item }).await?;
        }
        Ok(())
    }

    async fn created(&mut self, response: Option<&str>, events: &mpsc::Sender<Event>) -> Result<(), Error> {
        if let Some(id) = response {
            if id.len() > 256 || self.announced.len() >= 4096 {
                return Err(Error::Protocol);
            }
            if !self.announced.insert(id.into()) {
                return Ok(());
            }
        }
        if self.audio_item.take().is_some() && self.phase != Phase::Interrupted {
            emit(events, Event::Clear).await?;
        }
        self.calls.clear();
        let requested = self.requested.take();
        self.competing_speech = requested.filter(|_| !self.spoken.is_empty());
        self.started = match requested {
            Some(reply) => reply.started,
            None => self.spoken.pop_front(),
        };
        // A delayed acknowledgement cannot undo an interruption. If an
        // explicit request lost to VAD, wait for the conflict to identify
        // the response before permitting its sound or tools.
        let stale = self.flush.pending()
            || self.speaking.is_some()
            || !self.spoken.is_empty()
            || (requested.is_some() && self.phase == Phase::Interrupted)
            || (self.flush == Flush::Cleared && requested.is_none() && self.started.is_none());
        self.phase = if stale { Phase::Interrupted } else { Phase::Playing };
        self.response = response.map(str::to_owned);
        self.active = true;
        self.finish_clear(events).await
    }

    async fn finish_clear(&mut self, events: &mpsc::Sender<Event>) -> Result<(), Error> {
        if self.flush != Flush::Draining || !self.spoken.is_empty() {
            return Ok(());
        }
        // The delayed response now has its own identity and is
        // interrupted. New response.create waits for its done.
        self.flush = Flush::Cleared;
        emit(events, Event::InputCleared).await
    }

    async fn conflict(&mut self, e: &Value, events: &mpsc::Sender<Event>) -> Result<(), Error> {
        // Text or tool results can race an automatic VAD response.
        // Defer only response creation. Never resend the original item.
        let message = e["error"]["message"].as_str().or_else(|| e["error"].as_str()).unwrap_or_default();
        if let Some(conflict) = message.strip_prefix("Conversation already has an active response in progress:") {
            let id = conflict.trim();
            let interrupted = self.phase == Phase::Interrupted;
            if self.announced.contains(id) && (self.requested.is_some() || self.response.as_deref() != Some(id)) {
                return Ok(());
            }
            let retry = if let Some(requested) = self.requested.take() {
                requested
            } else if let Some(original) = self.competing_speech
                && self.response.as_deref().is_none_or(|current| current == id)
            {
                self.competing_speech = None;
                let speech = self.spoken.pop_front();
                if !self.active {
                    // The conflict can arrive after response.done. Retire
                    // that automatic turn without replaying either request.
                    return self.finish_clear(events).await;
                }
                self.started = speech;
                if self.spoken.is_empty() && self.speaking.is_none() && !self.flush.pending() {
                    self.phase = Phase::Playing;
                }
                original
            } else {
                // A late error cannot reopen a completed turn.
                return Ok(());
            };
            // Retry notices, not user work interrupted by fresh speech.
            if !self.flush.pending() && (!interrupted || retry.started.is_none()) {
                self.request(retry);
            }
            return self.finish_clear(events).await;
        }
        Err(Error::Refused)
    }

    async fn handle(&mut self, e: &Value, events: &mpsc::Sender<Event>) -> Result<(), Error> {
        let kind = e["type"].as_str().ok_or(Error::Protocol)?;
        let response = e["response_id"].as_str().or_else(|| e["response"]["id"].as_str());
        if kind.starts_with("response.") && kind != "response.created" {
            let stale = matches!((response, self.response.as_deref()), (Some(a), Some(b)) if a != b);
            if stale || self.phase == Phase::Finished || (self.phase == Phase::Interrupted && kind != "response.done") {
                return Ok(());
            }
        }
        let event = match kind {
            "error" => return self.conflict(e, events).await,
            "response.created" => return self.created(response, events).await,
            "input_audio_buffer.cleared" if self.flush == Flush::Clearing => {
                self.speaking = None;
                if !self.spoken.is_empty() {
                    self.flush = Flush::Draining;
                    return Ok(());
                }
                self.flush = Flush::Cleared;
                Event::InputCleared
            }
            "input_audio_buffer.speech_started" => {
                // Server VAD already cancels the response. Its late audio and
                // tool calls must not reach the next turn.
                if self.active {
                    self.phase = Phase::Interrupted;
                }
                self.calls.clear();
                // Keep the start, even if control changes during the silence
                // before the server sends speech_stopped.
                let at = *self.speaking.get_or_insert_with(Instant::now);
                self.interrupted_at = self.interrupted_at.max(Some(at));
                // A typed item may already be in the conversation while
                // response.create waits for the previous response to finish.
                if self.create.is_some_and(|reply| reply.started.is_some_and(|old| old <= at)) {
                    self.create = None;
                }
                let item = e["item_id"].as_str().filter(|s| !s.is_empty() && s.len() <= 256).map(str::to_owned);
                emit(events, Event::SpeechStarted { at, item }).await?;
                Event::Clear
            }
            "input_audio_buffer.speech_stopped" => {
                if let Some(at) = self.speaking.take() {
                    if self.spoken.len() >= 128 {
                        return Err(Error::Protocol);
                    }
                    self.spoken.push_back(at);
                }
                Event::SpeechStopped
            }
            "response.output_audio.delta" | "response.audio.delta" => {
                let delta = e["delta"].as_str().or_else(|| e["data"].as_str()).ok_or(Error::Protocol)?;
                let pcm = STANDARD.decode(delta).map_err(|_| Error::Protocol)?;
                if pcm.is_empty() || !pcm.len().is_multiple_of(2) {
                    return Err(Error::Protocol);
                }
                let item = e["item_id"].as_str().map(str::to_owned);
                self.audio_item.clone_from(&item);
                Event::Audio { item, pcm }
            }
            "response.output_audio_transcript.delta" | "response.audio_transcript.delta" => {
                Event::TranscriptDelta(e["delta"].as_str().ok_or(Error::Protocol)?.to_owned())
            }
            "response.output_audio_transcript.done"
            | "response.audio_transcript.done"
            | "conversation.item.input_audio_transcription.completed" => {
                let Some(text) = e["transcript"].as_str() else { return Ok(()) };
                Event::Transcript {
                    item: e["item_id"].as_str().map(str::to_owned),
                    assistant: kind.starts_with("response."),
                    text: text.to_owned(),
                }
            }
            "response.function_call_arguments.done" if e.get("name").is_some() => return self.collect(e),
            "response.output_item.done" if e["item"]["type"] == "function_call" => return self.collect(&e["item"]),
            "response.done" => return self.finish(&e["response"], events).await,
            _ => return Ok(()),
        };
        emit(events, event).await
    }
}

#[cfg(test)]
mod tests;
