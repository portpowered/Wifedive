//! Bind an authenticated avatar connection to one voice provider session.
//! Only the factory knows which provider and secret the instance selected.

use super::{AbortOnDrop, Actor, Arc, Context, Done, Event, RpcError, Settings, Voice, error_codes, json, mpsc, typed};
use crate::avatar::{Gestures, voice::Socket};
use crate::settings::GROK_KEY;
use futures_util::future::BoxFuture;
use portos_voice::{Error, Event as Output, Input, Session, grok};
use serde_json::Value;
use tokio_tungstenite::tungstenite::Message;

pub(super) mod delegation;
use delegation::{Agent, Presentation, Work};
use grok::agent::Source;

type Opened = (Session, Option<Agent>);
pub(super) type Factory = Arc<dyn Fn(Option<Presentation>) -> BoxFuture<'static, Result<Opened, Error>> + Send + Sync>;

pub(super) async fn source(settings: &Settings, ctx: Option<&Context>, private: Option<std::path::PathBuf>) -> Result<Source, Error> {
    if settings.grok_auth == "account" {
        Ok(Source::Account(private.ok_or(Error::SignInExpired)?))
    } else {
        Ok(Source::Key(ctx.ok_or(Error::Credential)?.secret(GROK_KEY).await.map_err(|_| Error::Credential)?))
    }
}

pub(super) fn factory(
    settings: &Settings,
    paths: &super::Paths,
    ctx: Option<Context>,
    private: Option<std::path::PathBuf>,
) -> Option<Factory> {
    if settings.voice != Voice::Grok {
        return None;
    }
    let portos = paths.portos.clone();
    let home = paths.portos_home.clone();
    let settings = settings.clone();
    Some(Arc::new(move |avatar| {
        let (portos, home, settings, ctx, private) = (portos.clone(), home.clone(), settings.clone(), ctx.clone(), private.clone());
        Box::pin(async move {
            let source = source(&settings, ctx.as_ref(), private).await?;
            let agent = match avatar {
                Some(view) if settings.grok_agent() => {
                    let grok = crate::delegate::Grok::new(source.clone(), &settings, portos, home)?;
                    Some(Agent::grok(grok, view))
                }
                Some(view) if settings.delegate_provider == "chatgpt" => view.brain.map(Agent::chatgpt),
                _ => None,
            };
            let config = config(&settings, agent.is_some());
            let session = match source {
                Source::Account(dir) => Session::start(grok::profile::AccountVoice::new(dir, config)),
                Source::Key(key) => {
                    let ctx = ctx.ok_or(Error::Credential)?;
                    // The delegate and voice use the same key. Re-read it on
                    // reconnect and refuse a change instead of crossing users.
                    let mut first = Some(key);
                    Session::start(grok::Grok::with_key_resolver(config, move || {
                        let first = first.take();
                        let ctx = ctx.clone();
                        async move {
                            match first {
                                Some(key) => Ok(key),
                                None => ctx.secret(GROK_KEY).await.map_err(|_| Error::Credential),
                            }
                        }
                    }))
                }
            };
            Ok((session, agent))
        })
    }))
}

fn config(settings: &Settings, delegate: bool) -> grok::Config {
    let instruction = if delegate {
        "For requests to act, see the screen or an enabled camera, control devices, or work on the computer, call background_agent right away. Send the user's goal and constraints. Wait for its result before claiming success. Give a concise spoken answer. If the user asks to stop the task, call cancel_task. Never retry an action with an uncertain outcome."
    } else {
        "This call has no background agent or device access."
    };
    let mut config = grok::Config {
        model: settings.grok_model.clone(),
        voice: settings.grok_voice.clone(),
        instructions: Some(format!(
            "{}\nYou are {} in a voice call. Answer conversationally. {instruction} Use only the tools offered to you. Use gesture for requested avatar expressions and end_call to hang up.",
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
    if delegate {
        config.tools.push(grok::agent::background_tool());
        config.tools.push(json!({"type":"function","name":"cancel_task","description":"Stop the running background task on request.",
            "parameters":{"type":"object","properties":{},"additionalProperties":false}}));
    }
    config
}

pub(super) enum Update {
    Activity,
    Working(bool),
    Ready,
    Closed(Option<RpcError>),
}

pub(super) fn failure(error: Error) -> RpcError {
    match error {
        Error::Credential => typed(
            error_codes::UNAVAILABLE,
            "GROK_KEY_REQUIRED",
            "Set a valid xAI API key with `portos secrets set agent xai-api-key` (read from stdin), then call again.",
        ),
        Error::AgentOutcomeUnknown => typed(error_codes::OUTCOME_UNKNOWN, error.reason(), error.to_string()),
        Error::AgentRefused
        | Error::Rejected
        | Error::ClientRefused
        | Error::SignInExpired
        | Error::SignInDenied
        | Error::AccountStore
        | Error::CredentialChanged
        | Error::PlanRefused
        | Error::Settings => typed(error_codes::UNAVAILABLE, error.reason(), error.to_string()),
        Error::CallActive | Error::AgentInterrupted => typed(error_codes::CONFLICT, error.reason(), error.to_string()),
        Error::Timeout => typed(error_codes::TIMEOUT, "CALL_TIMEOUT", error.to_string()),
        _ => typed(error_codes::UNAVAILABLE, "CALL_FAILED", error.to_string()),
    }
}

impl Actor {
    pub(super) fn start_stream(&mut self, session: String, mut socket: Socket, done: &mpsc::Sender<Done>) {
        let Some(open) = self.stream.clone() else { return };
        if self.machine.session() != Some(&session) || self.text_session() || self.stream_task.is_some() {
            return;
        }
        self.call_up = true;
        self.handle(Event::Activity);
        let done = done.clone();
        let gestures = self.avatar.gestures();
        // A published assistant route cannot grant remote callers access
        // to local devices through the droid's MCP connection.
        let avatar = self.presentation();
        let mut queued = self.avatar.queued_text(session.clone());
        let mut meter = crate::grok_usage::Meter::new(self.data.clone());
        let mut checking_account = self.settings.grok_auth == "account";
        self.stream_task = Some(AbortOnDrop(tokio::spawn(async move {
            let notify = |event| done.send(Done::Stream { session: session.clone(), event });
            let mut work = Work::default();
            let result = async {
                let (mut call, agent) = open(avatar).await?;
                work = Work::new(agent);
                let mut item = None;
                let slow = tokio::time::sleep(std::time::Duration::from_secs(3));
                tokio::pin!(slow);
                loop {
                    tokio::select! {
                        () = &mut slow, if checking_account => {
                            checking_account = false;
                            let ready_ms = grok::profile::AccountVoice::READY_TIMEOUT.as_millis();
                            socket.send(text(json!({"type":"preparing","ready_ms":ready_ms}))).await?;
                        }
                        result = work.completion() => {
                            enqueue(&call, result)?;
                            notify(Update::Working(work.active())).await.map_err(|_| Error::Disconnected)?;
                        }
                        input = socket.read(&mut queued) => {
                            let Some(input) = input? else { return Ok(()) };
                            work.input(&input);
                            enqueue(&call, input)?;
                        }
                        output = call.next() => {
                            let output = output?;
                            if matches!(output, Output::Ready) {
                                checking_account = false;
                            }
                            meter.observe(&output);
                            let event = relay(&mut socket, &call, &gestures, &mut item, &mut work, output).await?;
                            if let Some(event) = event {
                                notify(event).await.map_err(|_| Error::Disconnected)?;
                            }
                        }
                    }
                }
            }
            .await;
            let error = result.err().map(|e| failure(work.terminal_error(e)));
            drop(work);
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
            Update::Working(on) => self.handle(Event::Working(on)),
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
    work: &mut Work,
    output: Output,
) -> Result<Option<Update>, Error> {
    let working = work.activity(&output);
    let message = match output {
        Output::Ready => {
            socket.send(text(json!({"type":"ready"}))).await?;
            return Ok(Some(Update::Ready));
        }
        Output::Reconnecting(on) => {
            socket.send(text(json!({"type":"reconnecting","active":on}))).await?;
            return Ok(Some(Update::Working(working)));
        }
        Output::AudioCompleted { .. } | Output::InputCleared => return Ok(None),
        Output::SpeechStarted { .. } | Output::SpeechStopped => return Ok(Some(Update::Working(working))),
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
        Output::Transcript { assistant: true, text, .. } => json!({"type":"transcript_done","text":text}),
        Output::Transcript { assistant: false, .. } => return Ok(Some(Update::Activity)),
        Output::ToolCall { id, name, arguments, started } => {
            if !work.accepting(&name, started) {
                enqueue(
                    call,
                    Input::ToolResult { id, output: json!({"ok":false,"error":"This turn has ended. Do not retry."}), respond: false },
                )?;
                return Ok(None);
            }
            if name == "background_agent" {
                if let Some(refused) = work.submit(id, &arguments, started) {
                    enqueue(call, refused)?;
                }
                return Ok(Some(Update::Working(work.active())));
            }
            let cancelled = if matches!(name.as_str(), "cancel_task" | "end_call") {
                if let Some(cancelled) = work.cancel() {
                    enqueue(call, cancelled)?;
                    true
                } else {
                    false
                }
            } else {
                false
            };
            let ok = match name.as_str() {
                "cancel_task" => cancelled,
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
            return Ok(Some(Update::Working(work.active())));
        }
    };
    socket.send(text(message)).await?;
    Ok(Some(Update::Activity))
}
