//! Bind an authenticated avatar connection to one voice provider session.
//! Only the factory knows which provider and secret the instance selected.

use super::{AbortOnDrop, Actor, Arc, Context, Done, Event, RpcError, Settings, Voice, error_codes, json, mpsc, typed};
use crate::avatar::{Gestures, voice::Socket};
use crate::settings::GROK_KEY;
use futures_util::future::BoxFuture;
use portos_voice::{Error, Event as Output, Input, Session, grok};
use serde_json::Value;
use tokio_tungstenite::tungstenite::Message;

pub(super) type Factory = Arc<dyn Fn() -> BoxFuture<'static, Result<Session, Error>> + Send + Sync>;

pub(super) fn factory(settings: &Settings, ctx: Option<Context>, private: Option<std::path::PathBuf>) -> Option<Factory> {
    if settings.voice != Voice::Grok {
        return None;
    }
    let config = grok::Config {
        model: settings.grok_model.clone(),
        voice: settings.grok_voice.clone(),
        instructions: Some(format!(
            "{}\nYou are {} in a voice call. Answer conversationally. You have no screen, camera, or local device access. Use only the tools offered to you. Use gesture for requested avatar expressions and end_call to hang up.",
            settings.grok_instructions.as_deref().unwrap_or("Keep spoken replies short."),
            settings.name
        )),
        speed: settings.grok_speed,
        web_search: settings.grok_web_search,
        x_search: settings.grok_x_search,
        live_transcript: settings.grok_live_transcript,
        resumption: settings.grok_resumption,
        reasoning_effort: settings.grok_reasoning_effort.clone(),
        tools: vec![
            json!({"type":"function","name":"gesture","description":"Move the avatar when the user requests a gesture.",
                "parameters":{"type":"object","properties":{"name":{"type":"string","enum":["wave","nod","shake_head","thumbs_up","happy","sad","surprised","thinking"]}},"required":["name"]}}),
            json!({"type":"function","name":"end_call","description":"Hang up when the user asks to stop or says goodbye.",
                "parameters":{"type":"object","properties":{}}}),
        ],
    };
    if settings.grok_auth == "account" {
        return Some(Arc::new(move || {
            let private = private.clone();
            let config = config.clone();
            Box::pin(async move {
                let dir = private.ok_or(Error::SignInExpired)?;
                Ok(Session::start(grok::profile::AccountVoice::new(dir, config)))
            })
        }));
    }
    Some(Arc::new(move || {
        let ctx = ctx.clone();
        let config = config.clone();
        Box::pin(async move {
            let ctx = ctx.ok_or(Error::Credential)?;
            Ok(Session::start(grok::Grok::with_key_resolver(config, move || {
                let ctx = ctx.clone();
                async move { ctx.secret(GROK_KEY).await.map_err(|_| Error::Credential) }
            })))
        })
    }))
}

pub(super) enum Update {
    Activity,
    Speech(bool),
    Ready,
    Closed(Option<RpcError>),
}

fn failure(error: Error) -> RpcError {
    match error {
        Error::Credential => typed(
            error_codes::UNAVAILABLE,
            "GROK_KEY_REQUIRED",
            "Set a valid xAI API key with `portos secrets set agent xai-api-key` (read from stdin), then call again.",
        ),
        Error::Rejected
        | Error::ClientRefused
        | Error::SignInExpired
        | Error::SignInDenied
        | Error::AccountStore
        | Error::CredentialChanged
        | Error::PlanRefused
        | Error::Settings => typed(error_codes::UNAVAILABLE, error.reason(), error.to_string()),
        Error::CallActive => typed(error_codes::CONFLICT, error.reason(), error.to_string()),
        Error::Timeout => typed(error_codes::TIMEOUT, "CALL_TIMEOUT", error.to_string()),
        _ => typed(error_codes::UNAVAILABLE, "CALL_FAILED", error.to_string()),
    }
}

impl Actor {
    pub(super) fn start_stream(&mut self, session: String, mut socket: Socket, done: &mpsc::Sender<Done>) {
        let Some(open) = self.stream.clone() else { return };
        if self.machine.session() != Some(&session) || self.stream_task.is_some() {
            return;
        }
        self.call_up = true;
        self.handle(Event::Activity);
        let done = done.clone();
        let gestures = self.avatar.gestures();
        self.stream_task = Some(AbortOnDrop(tokio::spawn(async move {
            let notify = |event| done.send(Done::Stream { session: session.clone(), event });
            let result = async {
                let mut call = open().await?;
                let mut item = None;
                loop {
                    tokio::select! {
                        input = socket.read() => {
                            let Some(input) = input? else { return Ok(()) };
                            enqueue(&call, input)?;
                        }
                        output = call.next() => {
                            let event = relay(&mut socket, &call, &gestures, &mut item, output?).await?;
                            if let Some(event) = event {
                                notify(event).await.map_err(|_| Error::Disconnected)?;
                            }
                        }
                    }
                }
            }
            .await;
            let error = result.err().map(failure);
            if let Some(e) = &error {
                let _ = socket.send(text(json!({"type":"error","message":e.message,"error":e}))).await;
            }
            let _ = notify(Update::Closed(error)).await;
        })));
    }

    pub(super) fn stream_update(&mut self, session: &str, event: Update) {
        if self.machine.session() != Some(session) || self.stream_task.is_none() {
            return;
        }
        match event {
            Update::Activity => self.handle(Event::Activity),
            Update::Speech(on) => self.handle(Event::Working(on)),
            Update::Ready => self.on_call_up(),
            Update::Closed(None) => self.hung_up(),
            Update::Closed(Some(error)) => self.fail(super::code(&error), error.message),
        }
    }
}

fn text(v: Value) -> Message {
    Message::Text(v.to_string().into())
}

fn enqueue(call: &Session, input: Input) -> Result<(), Error> {
    call.input.try_send(input).map_err(|e| match e {
        mpsc::error::TrySendError::Full(_) => Error::Backpressure,
        mpsc::error::TrySendError::Closed(_) => Error::Disconnected,
    })
}

async fn relay(
    socket: &mut Socket,
    call: &Session,
    gestures: &Gestures,
    item: &mut Option<String>,
    output: Output,
) -> Result<Option<Update>, Error> {
    let message = match output {
        Output::Ready => {
            socket.send(text(json!({"type":"ready"}))).await?;
            return Ok(Some(Update::Ready));
        }
        Output::Reconnecting(on) => {
            socket.send(text(json!({"type":"reconnecting","active":on}))).await?;
            return Ok(Some(Update::Speech(on)));
        }
        Output::Speech(on) => return Ok(Some(Update::Speech(on))),
        Output::Audio { item: id, pcm } => {
            if id != *item {
                socket.send(text(json!({"type":"item","id":id}))).await?;
                *item = id;
            }
            socket.send(Message::Binary(pcm.into())).await?;
            return Ok(None);
        }
        Output::Clear => {
            *item = None;
            json!({"type":"clear"})
        }
        Output::TranscriptDelta(delta) => {
            socket.send(text(json!({"type":"transcript","delta":delta}))).await?;
            return Ok(None);
        }
        Output::Transcript { assistant: true, text } => json!({"type":"transcript_done","text":text}),
        Output::Transcript { assistant: false, .. } => return Ok(Some(Update::Activity)),
        Output::ToolCall { id, name, arguments } => {
            let ok = match name.as_str() {
                "end_call" => true,
                "gesture" => arguments["name"].as_str().is_some_and(|g| gestures.show(g).is_ok()),
                _ => false,
            };
            enqueue(call, Input::ToolResult { id, output: json!({"ok":ok}), respond: name != "end_call" })?;
            if name == "end_call" {
                // The server can finish seconds ahead of the speaker. Let the
                // avatar drain the last reply before its socket closes.
                socket.send(text(json!({"type":"hangup"}))).await?;
            }
            return Ok(Some(Update::Activity));
        }
    };
    socket.send(text(message)).await?;
    Ok(Some(Update::Activity))
}
