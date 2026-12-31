//! Process avatar requests, call events, and completed turns.

use super::{
    Actor, AvatarRequest, BrainEvent, CallText, Cmd, Deadlines, Done, Event, Instant, MachineError, Opening, Origin, Paths, STILL_STARTING,
    Said, State, TICK, Value, Voice, list_voices, machine_error, mpsc, oneshot,
};

impl Actor {
    pub(super) async fn run(
        mut self,
        paths: Paths,
        deadlines: Deadlines,
        mut cmds: mpsc::Receiver<Cmd>,
        mut requests: mpsc::Receiver<AvatarRequest>,
        mut wakes: mpsc::Receiver<()>,
        mut link_events: mpsc::Receiver<crate::wifedive::Event>,
    ) {
        let (done_tx, mut done) = mpsc::channel::<Done>(16);
        let (events_tx, mut events) = mpsc::channel::<BrainEvent>(64);
        if self.settings.needs_codex() {
            self.start_codex(paths, deadlines, events_tx, &done_tx);
        } else {
            self.data = paths.codex_home.parent().map(std::path::Path::to_owned);
            self.tray = Some(crate::tray::Tray::beside(&paths.portos, &paths.portos_home));
            self.publish();
        }
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                Some(cmd) = cmds.recv() => self.command(cmd, &done_tx),
                Some(req) = requests.recv() => self.request(req, &done_tx),
                Some(()) = wakes.recv() => self.wake_word(&done_tx),
                Some(event) = events.recv() => self.brain_event(event, &done_tx),
                Some(event) = link_events.recv() => self.link_event(event),
                Some(d) = done.recv() => {
                    self.done(d, &done_tx);
                    self.settle_clicks(&done_tx);
                }
                _ = tick.tick() => {
                    self.settle_clicks(&done_tx);
                    if self.calls_pending > 0 || (self.stream_task.is_some() && !self.call_connected) {
                        self.handle(Event::Activity);
                    }
                    let _ = self.try_handle(Event::Tick, &done_tx);
                    self.recover_refusal(false);
                }
            }
        }
    }

    pub(super) fn command(&mut self, cmd: Cmd, done: &mpsc::Sender<Done>) {
        match cmd {
            Cmd::Start { text, origin, reply } => {
                if self.brain.is_none() && self.stream.is_none() && self.external.is_none() {
                    let _ = reply.send(Err(MachineError::NotReady));
                    return;
                }
                let r = self.start(text, origin, done);
                let _ = reply.send(r);
            }
            // The wifedive call's session ends the call.
            Cmd::End { id, reply } if self.call_session(&id) => {
                self.call_end();
                let _ = reply.send(Ok(()));
            }
            Cmd::End { id, reply } => {
                let _ = reply.send(self.try_handle(Event::EndSession(id), done));
            }
            Cmd::Show { sign_in, reply } => {
                if sign_in && self.settings.needs_codex() {
                    self.request_sign_in(done);
                }
                self.shown += 1;
                self.next_show = Some(self.shown);
                self.apply(Vec::new(), None);
                let _ = reply.send(());
            }
            Cmd::ListVoices { reply } if self.stream.is_some() => {
                let _ = reply.send(Ok(super::Catalogue::fallback()));
            }
            Cmd::ListVoices { reply } => match self.brain.clone() {
                Some(brain) => {
                    let data = self.data.clone();
                    tokio::spawn(async move {
                        let _ = reply.send(list_voices(&brain, data).await);
                    });
                }
                None => {
                    let _ = reply.send(Err(machine_error(MachineError::NotReady)));
                }
            },
        }
    }

    /// `start-session`. Another agent's session is the one a click on Talk
    /// opens for the voice: with a voice, the page makes its call, and the
    /// text goes into that call. On GPT-Live the brain answers the text
    /// first (a turn), and the voice says the answer: as the call opens, or
    /// into the call that is up. On the Realtime API the page sends the
    /// text into the call, and the voice answers it. With `voice = "off"`
    /// the text is a turn whose reply is shown.
    pub(super) fn start(
        &mut self,
        text: Option<String>,
        origin: Origin,
        done: &mpsc::Sender<Done>,
    ) -> Result<(String, String), MachineError> {
        let voice = self.settings.voice;
        let remote = (self.stream.is_some() && !self.text_session()) || (origin == Origin::PortOs && voice.codex_call());
        let asleep = self.machine.session().is_none();
        // The last text is still waiting for its call.
        if (self.stream.is_some() || self.external.is_some())
            && origin == Origin::PortOs
            && matches!(self.machine.origin(), Some(Origin::User | Origin::Wake))
        {
            return Err(MachineError::Busy);
        }
        if remote && text.is_some() && self.waiting_for_call() {
            return Err(MachineError::Busy);
        }
        match (voice, text) {
            (Voice::Realtime | Voice::Grok, Some(text)) if remote => {
                self.try_handle(Event::Join(origin), done)?;
                self.call_texts += 1;
                let session = self.machine.session().unwrap_or_default().to_owned();
                self.call_text = Some((session, CallText { id: self.call_texts, text, requested: Instant::now() }));
                eprintln!("agent: text waits for the voice call");
            }
            (Voice::Live, Some(text)) if remote => {
                self.try_handle(Event::StartSession { text: Some(text.clone()), origin }, done)?;
                let session = self.machine.session().unwrap_or_default().to_owned();
                self.answer_in_call = Some((session, text));
            }
            (_, text) => self.try_handle(Event::StartSession { text, origin }, done)?,
        }
        // The sound a click on Talk makes, for a session that opens.
        if remote && asleep {
            self.woken += 1;
            self.next_wake = Some(self.woken);
        }
        self.apply(Vec::new(), None);
        Ok((self.machine.session().unwrap_or_default().to_owned(), self.machine.state().as_str().to_owned()))
    }

    /// `/v1/call-text`: the page sent [`Actor::call_text`] into the call.
    pub(super) fn call_text_sent(&mut self, id: u64) {
        if self.call_text.as_ref().is_some_and(|(_, t)| t.id == id) {
            eprintln!("agent: the page sent text into the voice call");
            self.call_text = None;
        }
        self.handle(Event::Activity);
    }

    /// Another agent's text is waiting for this session's call.
    pub(super) fn waiting_for_call(&self) -> bool {
        let session = self.machine.session();
        let this = |s: &String| Some(s.as_str()) == session;
        self.opening.as_ref().is_some_and(|(s, _)| this(s)) || self.call_text.as_ref().is_some_and(|(s, _)| this(s))
    }

    pub(super) fn request(&mut self, req: AvatarRequest, done: &mpsc::Sender<Done>) {
        match req {
            // A click on a surface's button: a turn, as if the user said it.
            AvatarRequest::Action { text, external, reply } => {
                let started = if self.stream.is_some() || self.external.is_some() {
                    let origin = if external { Origin::PortOs } else { Origin::User };
                    self.start(Some(text), origin, done).map(|_| ())
                } else if self.brain.is_some() || self.external.is_some() {
                    self.try_handle(Event::StartSession { text: Some(text), origin: Origin::User }, done)
                } else {
                    Err(MachineError::NotReady)
                };
                let _ = reply.send(started);
            }
            // wifedive's call is not Codex's: it never waits for Codex.
            AvatarRequest::Wake { press, reply } if self.link.is_some() => self.call_start(Some(reply), press),
            // A click while Codex is starting waits for it, a while.
            AvatarRequest::Wake { reply, .. } if self.codex_starting() => {
                eprintln!("agent: a click waits for codex to start");
                self.held.push((Instant::now() + self.starting_click, reply));
            }
            AvatarRequest::Wake { reply, .. } => {
                let _ = reply.send(self.wake(Origin::User, done));
            }
            AvatarRequest::Tray { action, reply } => {
                let tray = self.tray.clone();
                tokio::spawn(async move {
                    let answer = match (tray, action) {
                        (None, _) => Err(crate::tray::NOT_INSTALLED.to_owned()),
                        (Some(tray), None) => Ok(tray.status().await),
                        (Some(tray), Some(action)) => tray.act(action).await,
                    };
                    if let Err(why) = &answer {
                        eprintln!("agent: tray action {action:?} not done: {why}");
                    }
                    let _ = reply.send(answer);
                });
            }
            AvatarRequest::Tasks { cursor, reply } => crate::wifedive::CallLink::read_tasks(self.link.as_ref(), cursor, reply),
            // A late report from a previous call must not interrupt or
            // change the state of a typed turn.
            AvatarRequest::Speaking(_) | AvatarRequest::CallUp | AvatarRequest::Ended if self.text_session() => {}
            AvatarRequest::Speaking(on) => self.handle(Event::Speaking(on)),
            AvatarRequest::CallTextSent(id) => self.call_text_sent(id),
            AvatarRequest::CallUp => self.on_call_up(),
            AvatarRequest::Stream { session, socket } => self.start_stream(session, *socket, done),
            AvatarRequest::StreamEnded(session) => {
                if self.stream.is_some() && !self.text_session() && self.machine.session() == Some(&session) {
                    self.hung_up();
                }
            }
            AvatarRequest::Ended if self.external.is_some() => self.hung_up(),
            AvatarRequest::Ended => {
                // The peer going away does not end Codex's side of the call.
                self.end_call();
                self.handle(Event::CallEnded);
            }
            // End call: the session ends whatever it is doing (a turn is
            // interrupted), as `end-session` ends it.
            AvatarRequest::Hotkey(report) => self.hotkey_report(report),
            AvatarRequest::HangUp => self.hung_up(),
            AvatarRequest::Dismissed => self.recover_refusal(true),
            AvatarRequest::LocalLine { scope, command, reply } => {
                let _ = reply.send(self.local_line(scope, command, done));
            }
            AvatarRequest::Say { text, reply } => self.line_say(&text, reply),
            AvatarRequest::Mic { on } => self.line_mic(on),
            AvatarRequest::Stop => self.line_stop(),
            AvatarRequest::Call { sdp, reply } => self.request_call(sdp, reply, done),
        }
    }

    fn request_call(&mut self, sdp: String, reply: oneshot::Sender<Result<String, String>>, done: &mpsc::Sender<Done>) {
        let refused = if self.brain.is_none() {
            Some("Codex isn't ready")
        } else if self.settings.voice == Voice::Off {
            Some("the voice is off")
        } else if !self.settings.voice.codex_call() {
            Some("wifedive makes its own call, not the page")
        } else if self.machine.session().is_none() {
            Some("the session ended before the call started")
        } else {
            None
        };
        let (Some(brain), None) = (self.brain.clone(), refused) else {
            let why = refused.unwrap_or("Codex isn't ready");
            eprintln!("agent: voice call refused: {why}");
            let _ = reply.send(Err(why.to_owned()));
            return;
        };
        self.call_up = true;
        self.call_connected = false;
        self.words = Said::default();
        // Setting the call up is not the user being quiet: the
        // session does not idle out while Codex answers, and its
        // idle time counts from when they can talk. A slow window
        // or a slow answer does not close it first.
        self.calls_pending += 1;
        self.handle(Event::Activity);
        let (voice, speaker) = (self.settings.voice, self.settings.voice_name.clone());
        eprintln!("agent: voice call requested");
        let done = done.clone();
        let delegate = self.delegate();
        let evidence = self.realtime_evidence.clone().filter(|_| voice == Voice::Realtime);
        tokio::spawn(async move {
            let answer = if let Some(agent) = delegate {
                brain.call_with_agent(&sdp, speaker.as_deref(), agent).await
            } else {
                brain.call(&sdp, voice, speaker.as_deref()).await
            };
            // The stock Codex refusing the Realtime API: the droid's
            // status says so until the setting or Codex changes.
            let mut problem = None;
            if let Err(e) = &answer {
                eprintln!("agent: voice call failed: {}", e.message);
                let reason = e.data.as_ref().and_then(|d| d.get("reason")).and_then(Value::as_str);
                if reason == Some(crate::codex::REALTIME_NEEDS_PATCHED_CODEX) {
                    problem = Some(e.message.clone());
                }
            }
            // What the doctor tells of `voice = "realtime"`: a call
            // Codex answered, or the stock Codex's refusal.
            if let Some((codex, data)) = evidence
                && (answer.is_ok() || problem.is_some())
            {
                let refusal = problem.clone();
                let _ = tokio::task::spawn_blocking(move || crate::doctor::record_realtime(&data, &codex, refusal)).await;
            }
            let _ = done.send(Done::CallSettled(problem)).await;
            let answer = answer.map_err(|e| e.message);
            let _ = reply.send(answer);
        });
    }

    /// End call: the session ends whatever it is doing, as `end-session`
    /// ends it; with wifedive, its call too.
    pub(super) fn hung_up(&mut self) {
        eprintln!("agent: the user hung up");
        self.line.mic = false;
        self.call_end();
        if let Some(id) = self.machine.session().map(str::to_owned) {
            self.handle(Event::EndSession(id));
        } else {
            self.end_call();
            self.handle(Event::CallEnded);
        }
    }

    /// Plays the gestures the droid said it makes (see [`crate::said`]).
    pub(super) fn play_said(&self, play: Vec<&'static str>) {
        for name in play {
            eprintln!("agent: the droid said it makes gesture {name}");
            if let Err(e) = self.avatar.gestures().show(name) {
                eprintln!("agent: gesture {name}: {}", e.message);
            }
        }
    }

    /// The page's call is connected: an answer waiting for it goes in now.
    /// Given at the call's start instead (`initialItems`), GPT-Live took
    /// some 17 seconds to say it; put into the call once it is up, it says
    /// it at once.
    pub(super) fn on_call_up(&mut self) {
        if !self.call_up {
            return;
        }
        self.call_connected = true;
        self.handle(Event::CallConnected);
        let session = self.machine.session().map(str::to_owned);
        if let Some(opening) = self.opening.take().filter(|(s, _)| Some(s) == session.as_ref()).map(|(_, o)| o) {
            self.say_in_call(opening);
        }
    }

    /// GPT-Live says another agent's text's answer in the call that is up.
    pub(super) fn say_in_call(&self, opening: Opening) {
        let Some(brain) = self.brain.clone() else { return };
        eprintln!("agent: the answer to another agent's text goes into the voice call");
        tokio::spawn(async move {
            if let Err(e) = brain.answer_in_call(opening).await {
                eprintln!("agent: the answer did not reach the voice call: {}", e.message);
            }
        });
    }

    pub(super) fn end_call(&mut self) {
        self.call_connected = false;
        self.stream_task = None;
        self.external_job = None;
        self.conversation = None;
        if std::mem::take(&mut self.call_up)
            && let Some(brain) = self.brain.clone()
        {
            tokio::spawn(async move { brain.end_call().await });
        }
    }

    /// Answers the clicks waiting for Codex: each is taken (or refused, as
    /// any click) once Codex is up, or refused once it has waited too long.
    pub(super) fn settle_clicks(&mut self, done: &mpsc::Sender<Done>) {
        if self.held.is_empty() {
            return;
        }
        if !self.codex_starting() {
            for (_, reply) in std::mem::take(&mut self.held) {
                let _ = reply.send(self.wake(Origin::User, done));
            }
            return;
        }
        let now = Instant::now();
        let (late, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.held).into_iter().partition(|(by, _)| *by <= now);
        self.held = waiting;
        for (_, reply) in late {
            eprintln!("agent: wake ignored: {STILL_STARTING}");
            let _ = reply.send(Err(STILL_STARTING.to_owned()));
        }
    }

    /// The wake word was heard. With wifedive it starts a call; nobody
    /// clicked, so a failure shows as the error card ([`Actor::call_start`]).
    /// The droid's other refusals, such as Codex not ready, stay quiet.
    pub(super) fn wake_word(&mut self, done: &mpsc::Sender<Done>) {
        let _ = self.wake(Origin::Wake, done);
    }

    /// A wake (a click or the wake word): the session it opens or finds, or
    /// why the droid cannot take it, which the worker logs. With wifedive,
    /// a call starts, and a failure shows on the error card.
    pub(super) fn wake(&mut self, origin: Origin, done: &mpsc::Sender<Done>) -> Result<(), String> {
        if self.link.is_some() {
            self.call_start(None, None);
            return Ok(());
        }
        let taken = if self.brain.is_some() || self.stream.is_some() || self.external.is_some() {
            self.try_handle(Event::Wake(origin), done)
        } else {
            Err(MachineError::NotReady)
        };
        taken.map_err(|_| {
            let why = match self.machine.state() {
                State::Setup(_) if self.brain.is_some() => "Sign in to ChatGPT first",
                _ => "Codex isn't ready",
            };
            eprintln!("agent: wake ignored: {why}");
            why.to_owned()
        })
    }
}
