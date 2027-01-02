//! Serialize Codex commands, recover stalled children and run turns and calls.

use super::calls::{bounded, call_params, direct_call_params, start_call, with_live_instructions, with_opening};
use super::launch::kill_tree;
use super::tools::{aside, camera_tool, end_call_tool, gesture_tool, surface_tools};
use super::usage::Input;
use super::{
    Answer, BrainEvent, Catalogue, ClientError, Cmd, Error, FALLBACK_REALTIME_VOICES, HISTORY_RECOVERY_MESSAGE, Login, Opening, Owner,
    Path, Reply, RpcError, TURN_TIMEOUT, VOICES_TIMEOUT, Value, Voice, client_error, error_codes, exited, json, mpsc, refused, rpc_error,
    timed_out, turn_error, typed,
};
use crate::voices;
use portos_codex::protocol::ThreadStartResult;
use portos_codex::{RealtimeStart, ThreadStart, client};
use tokio::time::Instant;

/// `thread/start`: an ephemeral thread in `cwd`, with the droid's tools.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ThreadParams<'a> {
    #[serde(flatten)]
    base: ThreadStart<'a>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    dynamic_tools: Vec<Value>,
    /// The model, when the droid picks it ([`Owner::thread_model`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    /// The droid's own settings again ([`own_settings`]), as overrides:
    /// Codex layers a project's `.codex/config.toml` over its home's, and
    /// the droid's folder may hold the person's own (`~/.codex`).
    #[serde(skip_serializing_if = "serde_json::Map::is_empty")]
    config: serde_json::Map<String, Value>,
}

/// The settings the droid writes in its Codex home's `config.toml`
/// ([`super::home::config_toml`]) that no other Codex config may change: the
/// model, its effort and its service tier.
fn own_settings(codex_home: &Path) -> serde_json::Map<String, Value> {
    const KEYS: [&str; 3] = ["model", "model_reasoning_effort", "service_tier"];
    let Some(config) = std::fs::read_to_string(codex_home.join("config.toml")).ok().and_then(|t| t.parse::<toml::Table>().ok()) else {
        return serde_json::Map::new();
    };
    KEYS.iter().filter_map(|k| Some(((*k).to_owned(), Value::String(config.get(*k)?.as_str()?.to_owned())))).collect()
}

impl Owner {
    pub(super) async fn run(mut self, mut cmds: mpsc::Receiver<Cmd>, mut answers: mpsc::UnboundedReceiver<Answer>) {
        loop {
            tokio::select! {
                // Drain an already buffered stop or hangup before polling
                // the next tool or beginning another queued task.
                biased;
                cmd = cmds.recv() => match cmd {
                    Some(cmd) => self.command(cmd).await,
                    None => break,
                },
                // A tool's answer; the IO writes it on its next turn round.
                // One for a Codex since restarted is dropped.
                Some((generation, id, answer)) = answers.recv() => {
                    if generation == self.tools.generation {
                        let _ = self.io.respond(&id, &answer);
                    }
                }
                input = super::usage::next(&mut self.io, self.usage_read.as_ref()), if self.alive => match input {
                    Input::Usage(reply) => self.finish_usage(reply),
                    Input::Event(Ok(message)) => {
                        let thread = self.thread.clone();
                        let heard = self.watch(&message);
                        aside(&self.forward, &mut self.tools, true, thread.as_deref(), &mut self.io, message);
                        if let Some((thread, heard)) = heard {
                            self.hear(&thread, heard).await;
                        }
                    }
                    Input::Event(Err(_)) => {
                        self.reset_direct();
                        self.cancel_usage();
                        self.alive = false;
                        let _ = self.forward.send(BrainEvent::Exited("codex app-server closed its output".into()));
                    }
                },
                answer = self.inbox.next() => self.external_answer(answer).await,
            }
            self.check_usage();
            if let Some(method) = self.late.take()
                && self.alive
            {
                let _ = self.restart(method).await;
            }
        }
    }

    async fn end_call(&mut self) {
        if let Some(thread) = &self.thread {
            const METHOD: &str = "thread/realtime/stop";
            let r = client::stop_call(&mut self.io, thread).await.map_err(|e| client_error(METHOD, e));
            let _ = self.noted(METHOD, r);
        }
        self.reset_direct();
    }

    async fn read_account(&mut self, reply: Reply<bool>) {
        // Reading the account changes nothing: asked again of a
        // fresh Codex when this one does not answer.
        let mut r = self.signed_in().await;
        if r.as_ref().is_err_and(timed_out) && self.restart("account/read").await.is_ok() {
            r = self.signed_in().await;
        }
        let r = self.noted("account/read", r);
        let _ = reply.send(r);
    }

    async fn login(&mut self, reply: Reply<Login>) {
        const METHOD: &str = "account/login/start";
        let r = match client::start_device_login(&mut self.io).await {
            Ok(login) => Ok(Login { url: login.url, code: login.code.expose().clone() }),
            Err(ClientError::Unexpected) => Err(typed(error_codes::INTERNAL_ERROR, "CODEX_LOGIN_UNEXPECTED", "unexpected sign-in reply")),
            Err(e) => Err(client_error(METHOD, e)),
        };
        let r = self.noted(METHOD, r);
        let _ = reply.send(r);
    }

    async fn run_turn(&mut self, text: &str, generation: u64, reply: &mut Reply<String>) -> Result<String, RpcError> {
        // Only a turn that was never sent is late (`NotSent`).
        // A sent turn is `OUTCOME_UNKNOWN` and never resent.
        if reply.is_closed() || *self.cancel.borrow() != generation {
            return Err(turn_error(super::TurnError::OutcomeUnknown(Error::Cancelled), std::time::Duration::ZERO));
        }
        let thread = self.thread().await?;
        let r = self.turn(&thread, text, generation, reply).await;
        self.noted("turn/start", r)
    }

    async fn command(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Usage(usage, reply) => self.request_usage(usage, reply),
            Cmd::SignedIn(reply) => self.read_account(reply).await,
            Cmd::Login(reply) => self.login(reply).await,
            Cmd::Turn(text, generation, mut reply) => {
                let result = self.run_turn(&text, generation, &mut reply).await;
                if reply.send(result).is_err() {
                    self.reset_thread();
                }
            }
            Cmd::Call(offer, voice, speaker, opening, agent, reply) => {
                self.reset_direct();
                let r = match self.thread().await {
                    Ok(thread) => {
                        let r = self.call(&thread, &offer, voice, speaker.as_deref(), opening.as_ref()).await;
                        if self.direct_call.is_some() {
                            self.inbox.set(agent);
                        }
                        self.noted("thread/realtime/start", r)
                    }
                    Err(e) => Err(e),
                };
                // A thread Codex no longer takes calls on: the next call
                // starts a new one.
                if r.as_ref().is_err_and(|e| e.message.contains(HISTORY_RECOVERY_MESSAGE)) {
                    self.reset_thread();
                }
                let _ = reply.send(r);
            }
            Cmd::AnswerInCall(opening, reply) => {
                let r = self.answer_in_call(&opening).await;
                let _ = reply.send(r);
            }
            Cmd::EndCall(reply) => {
                self.end_call().await;
                let _ = reply.send(());
            }
            Cmd::NewThread => self.reset_thread(),
            Cmd::LiveInstructions(text) => self.live_instructions = text,
            Cmd::Direct { on, screen } => {
                self.direct = on;
                self.direct_screen = on && screen;
            }
            Cmd::ListVoices(reply) => {
                let _ = reply.send(self.list_voices().await);
            }
            Cmd::ForgetThread(thread) => {
                if self.thread.as_deref() == Some(thread.as_str()) {
                    self.reset_thread();
                }
            }
        }
    }

    /// Notes that Codex did not answer `method` in time, when `r` says so:
    /// it is restarted once the command has its answer.
    pub(super) fn noted<T>(&mut self, method: &'static str, r: Result<T, RpcError>) -> Result<T, RpcError> {
        if r.as_ref().is_err_and(timed_out) {
            self.late = Some(method);
        }
        r
    }

    /// `thread/realtime/listVoices`, answered within [`VOICES_TIMEOUT`]; the
    /// list is kept for the calls from now on.
    async fn list_voices(&mut self) -> Result<Catalogue, RpcError> {
        const METHOD: &str = voices::METHOD;
        self.voices_asked = true;
        let id = self.io.begin_request(METHOD, &json!({})).map_err(|e| rpc_error(METHOD, e))?;
        let Ok(reply) = tokio::time::timeout(VOICES_TIMEOUT.min(self.launch.deadlines.request), self.io.wait_reply_detailed(&id)).await
        else {
            self.io.cancel(&id);
            return Err(rpc_error(METHOD, Error::Deadline));
        };
        let reply = reply.map_err(|e| match e.remote {
            Some(remote) => refused(METHOD, &remote),
            None => rpc_error(METHOD, e.error),
        })?;
        let catalogue = Catalogue::from_codex(&reply)
            .ok_or_else(|| typed(error_codes::INTERNAL_ERROR, "CODEX_VOICES_UNEXPECTED", "codex listed no voices"))?;
        self.voices = Some(catalogue.clone());
        Ok(catalogue)
    }

    /// The voices a call may name: Codex's, asked once if they were not,
    /// or `None` when Codex could not list them.
    async fn known_voices(&mut self) -> Option<&Catalogue> {
        if self.voices.is_none()
            && !self.voices_asked
            && let Err(e) = self.list_voices().await
        {
            eprintln!("agent: codex did not list its voices: {}", e.message);
        }
        self.voices.as_ref()
    }

    async fn signed_in(&mut self) -> Result<bool, RpcError> {
        match client::signed_in(&mut self.io).await {
            Err(ClientError::Refused(e)) if super::usage::auth_required(&e) => Ok(false),
            result => result.map_err(|e| client_error("account/read", e)),
        }
    }

    fn reset_thread(&mut self) {
        self.reset_direct();
        self.thread = None;
    }

    /// Kills this Codex, with what it started, and starts a fresh one; the
    /// conversation's thread was this Codex's and is gone with it. When no
    /// Codex starts, the droid is told it exited.
    pub(super) async fn restart(&mut self, method: &str) -> Result<(), RpcError> {
        self.cancel_usage();
        self.reset_thread();
        self.late = None;
        let mut slot = self.child.lock().await;
        if slot.stopped {
            return Err(exited());
        }
        eprintln!("agent: codex could not complete {method}; restarting it");
        if let Some(old) = slot.child.take() {
            kill_tree(old).await;
        }
        match self.launch.start(self.launch.deadlines.initialize).await {
            Ok((child, io)) => {
                slot.child = Some(child);
                self.io = io;
                self.alive = true;
                self.tools.generation += 1;
                eprintln!("agent: codex restarted");
                Ok(())
            }
            Err(e) => {
                eprintln!("agent: codex did not start again: {}", e.message);
                self.io.close(Error::Disconnected);
                self.alive = false;
                let _ =
                    self.forward.send(BrainEvent::Exited(format!("codex did not answer {method}, and did not start again: {}", e.message)));
                Err(e)
            }
        }
    }

    /// The conversation's thread, started if there is none. A Codex that
    /// does not answer `thread/start` is restarted and asked once more.
    async fn thread(&mut self) -> Result<String, RpcError> {
        if let Some(id) = &self.thread {
            return Ok(id.clone());
        }
        let mut r = self.start_thread().await;
        if r.as_ref().is_err_and(timed_out) && self.restart("thread/start").await.is_ok() {
            r = self.start_thread().await;
        }
        let id = self.noted("thread/start", r)?;
        self.tools.calls = portos_inference::CallLedger::default();
        self.thread = Some(id.clone());
        Ok(id)
    }

    /// The model a thread runs on, chosen once. The `model` setting (in
    /// Codex's `config.toml`) when there is one: Codex uses it, so `None`.
    /// Otherwise the default of the models Codex lists for the account
    /// (`model/list`): a thread started with no model runs on Codex's own
    /// default, which an account may not have (Codex 0.171's
    /// `gpt-6.3-astra` with a `ChatGPT` account), and then every turn
    /// fails. `None` too when Codex lists none.
    async fn thread_model(&mut self) -> Option<String> {
        if self.model_chosen {
            return self.model.clone();
        }
        let configured = std::fs::read_to_string(self.launch.codex_home.join("config.toml"))
            .ok()
            .and_then(|text| text.parse::<toml::Table>().ok())
            .is_some_and(|config| config.get("model").is_some_and(toml::Value::is_str));
        let model = if configured { None } else { self.listed_default_model().await };
        if let Some(model) = &model {
            eprintln!("agent: codex threads run on {model}, Codex's default for this account");
        }
        self.model.clone_from(&model);
        self.model_chosen = true;
        model
    }

    /// The default of the models Codex lists (`model/list`), or the first
    /// it shows; `None` when it lists none or does not answer.
    async fn listed_default_model(&mut self) -> Option<String> {
        const METHOD: &str = "model/list";
        let id = self.io.begin_request(METHOD, &json!({})).ok()?;
        let Ok(reply) = tokio::time::timeout(self.launch.deadlines.thread_start, self.io.wait_reply_detailed(&id)).await else {
            self.io.cancel(&id);
            eprintln!("agent: codex did not answer {METHOD} in time");
            return None;
        };
        let reply = reply.ok()?;
        let models = reply.get("data").and_then(Value::as_array)?;
        let shown = || models.iter().filter(|m| m.get("hidden").and_then(Value::as_bool) != Some(true));
        let pick = shown().find(|m| m.get("isDefault").and_then(Value::as_bool) == Some(true)).or_else(|| shown().next())?;
        pick.get("model").or_else(|| pick.get("id")).and_then(Value::as_str).map(str::to_owned)
    }

    /// `thread/start`, answered within [`Deadlines::thread_start`].
    async fn start_thread(&mut self) -> Result<String, RpcError> {
        const METHOD: &str = "thread/start";
        let mut dynamic_tools = if self.tools.surfaces.is_some() { surface_tools() } else { Vec::new() };
        if self.tools.camera.is_some() {
            dynamic_tools.push(camera_tool());
        }
        if let Some(gestures) = &self.tools.gestures {
            dynamic_tools.push(gesture_tool(gestures));
        }
        if self.tools.hang_up {
            dynamic_tools.push(end_call_tool());
        }
        let model = self.thread_model().await;
        let config = own_settings(&self.launch.codex_home);
        let params = ThreadParams { base: ThreadStart::ephemeral().in_dir(&self.cwd), dynamic_tools, model, config };
        let id = self.io.begin_request(METHOD, &params).map_err(|e| rpc_error(METHOD, e))?;
        let Ok(reply) = tokio::time::timeout(self.launch.deadlines.thread_start, self.io.wait_reply_detailed(&id)).await else {
            self.io.cancel(&id);
            return Err(rpc_error(METHOD, Error::Deadline));
        };
        let reply = reply.map_err(|e| match e.remote {
            Some(remote) => refused(METHOD, &remote),
            None => rpc_error(METHOD, e.error),
        })?;
        serde_json::from_value::<ThreadStartResult>(reply)
            .map(|started| started.thread.id)
            .map_err(|_| typed(error_codes::INTERNAL_ERROR, "CODEX_THREAD_UNEXPECTED", "unexpected thread/start reply"))
    }

    async fn turn(&mut self, thread: &str, text: &str, generation: u64, reply: &mut Reply<String>) -> Result<String, RpcError> {
        let mut cancel = self.cancel.subscribe();
        // Starting a thread can take longer than the call. Do not submit
        // work cancelled while queued or while thread/start was in flight.
        if reply.is_closed() || *cancel.borrow() != generation {
            return Err(turn_error(super::TurnError::OutcomeUnknown(Error::Cancelled), std::time::Duration::ZERO));
        }
        let cancelled = async move {
            tokio::select! {
                _ = cancel.changed() => {},
                () = reply.closed() => {},
            }
        };
        let started = Instant::now();
        let forward = self.forward.clone();
        // The IO is the turn's until it ends, so no tool answer could be
        // written before then: a tool call in a text turn is answered at once.
        let tools = &mut self.tools;
        let done = client::run_turn_until(&mut self.io, thread, text, TURN_TIMEOUT, cancelled, |io, message| {
            aside(&forward, tools, false, Some(thread), io, message);
        })
        .await;
        // The turn's own `turn/completed` is read by the turn, not here: its
        // end is reported however it ended.
        let _ = self.forward.send(BrainEvent::Working(false));
        done.map_err(|e| turn_error(e, started.elapsed()))
    }

    /// [`CodexBrain::answer_in_call`]: `appendText` then `appendSpeech`, each
    /// answered within [`Deadlines::request`]. Neither is a turn, and a
    /// Codex late with one is restarted like any other.
    async fn answer_in_call(&mut self, opening: &Opening) -> Result<(), RpcError> {
        const TEXT: &str = "thread/realtime/appendText";
        const SPEECH: &str = "thread/realtime/appendSpeech";
        let Some(thread) = self.thread.clone() else {
            return Err(typed(error_codes::UNAVAILABLE, "CALL_NOT_UP", "no voice call is up"));
        };
        let r = self.append(TEXT, &json!({"threadId": thread, "role": "user", "text": opening.text})).await;
        self.noted(TEXT, r)?;
        let r = self.append(SPEECH, &json!({"threadId": thread, "text": bounded(&opening.answer)})).await;
        self.noted(SPEECH, r)
    }

    /// A request whose reply carries nothing, answered within
    /// [`Deadlines::request`]; Codex's messages meanwhile wait for the IO's
    /// next turn round.
    pub(super) async fn append(&mut self, method: &'static str, params: &Value) -> Result<(), RpcError> {
        let id = self.io.begin_request(method, params).map_err(|e| rpc_error(method, e))?;
        // Once queued, a direct turn or injection can have run even without
        // a reply. An explicit refusal below is still definitive.
        let mut lost = |error| {
            if matches!(method, "turn/start" | "thread/inject_items") {
                if matches!(error, Error::Deadline) {
                    self.late = Some(method);
                }
                typed(
                    error_codes::OUTCOME_UNKNOWN,
                    super::CODEX_LOST,
                    format!("Codex did not confirm {method}. Check whether the agent acted before asking again."),
                )
            } else {
                rpc_error(method, error)
            }
        };
        let Ok(reply) = tokio::time::timeout(self.launch.deadlines.request, self.io.wait_reply_detailed(&id)).await else {
            self.io.cancel(&id);
            return Err(lost(Error::Deadline));
        };
        reply.map(|_| ()).map_err(|e| match e.remote {
            Some(remote) => refused(method, &remote),
            None => lost(e.error),
        })
    }

    async fn call(
        &mut self,
        thread: &str,
        offer: &str,
        voice: Voice,
        speaker: Option<&str>,
        opening: Option<&Opening>,
    ) -> Result<String, RpcError> {
        let start = if voice == Voice::Realtime {
            // The Realtime API on the Platform route: Echo's patch 0005.
            let known = self.known_voices().await;
            let speaker =
                speaker.filter(|s| known.map_or_else(|| FALLBACK_REALTIME_VOICES.contains(s), |c| c.realtime_has(s))).unwrap_or("marin");
            RealtimeStart::realtime(thread, offer, "gpt-realtime-2.1", speaker, "low")
        } else {
            RealtimeStart::new(thread, offer)
        };
        // GPT-Live: a voice Codex does not list is left out, so the
        // account's voice speaks rather than the call failing. Without a
        // list from Codex, the voice goes as it is.
        let speaker = match (voice, &self.voices, speaker) {
            (Voice::Live, Some(c), Some(s)) if !c.live_has(s) => {
                eprintln!("agent: codex does not list the voice {s:?} for GPT-Live; the account's voice speaks");
                None
            }
            _ => speaker,
        };
        let direct = self.direct && voice == Voice::Live;
        let tools = (self.tools.camera.is_some(), self.tools.gestures.is_some(), self.tools.hang_up);
        let mut params = if direct { direct_call_params(&start, speaker) } else { call_params(&start, voice, speaker, tools) };
        with_live_instructions(&mut params, voice, self.live_instructions.as_deref());
        with_opening(&mut params, voice, opening);
        let forward = self.forward.clone();
        let tools = &mut self.tools;
        let within = self.launch.deadlines.request;
        let r =
            start_call(&mut self.io, &params, thread, within, |io, message| aside(&forward, tools, true, Some(thread), io, message)).await;
        if r.is_ok() {
            eprintln!("codex note: thread/realtime/sdp{}", if direct { " (direct)" } else { "" });
        }
        self.direct_call = (direct && r.is_ok()).then(|| thread.to_owned());
        r
    }
}
