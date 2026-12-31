//! Apply droid state transitions and publish the resulting page and route state.

use super::{Actor, Done, Effect, Event, Frame, Instant, MachineError, Origin, State, Status, mpsc, refusal_over};
use crate::codex::CODEX_LOST;

impl Actor {
    /// The droid failed: the "error" state, with the caption `message` and
    /// the page's `reason` (`code`).
    pub(super) fn fail(&mut self, code: Option<String>, message: String) {
        self.failure = code;
        self.failed_at = Some(Instant::now());
        self.handle(Event::Failed(message));
    }

    /// A failure of the wifedive call link is shown as an error for
    /// [`REFUSAL_SHOWN`], or until its card is closed (`dismissed`); then the
    /// droid is asleep again. An uncertain direct request never times out.
    pub(super) fn recover_refusal(&mut self, dismissed: bool) {
        if dismissed && self.direct_warning.take().is_some() {
            if self.failure.as_deref() == Some(CODEX_LOST) {
                self.failure = None;
                self.handle(Event::Recover);
            } else {
                self.publish();
            }
            return;
        }
        let in_error = matches!(self.machine.state(), State::Error(_));
        // `voice = "wifedive"`: the call link is there.
        let wifedive = self.link.is_some();
        if refusal_over(self.failure.as_deref(), wifedive, in_error, self.failed_at, Instant::now(), dismissed) {
            self.failure = None;
            self.handle(Event::Recover);
        }
    }

    /// Handles an event nobody waits on: a refusal is not an error here.
    pub(super) fn handle(&mut self, event: Event) {
        if let Ok(effects) = self.machine.handle(event, Instant::now()) {
            self.apply(effects, None);
        }
    }

    pub(super) fn try_handle(&mut self, event: Event, done: &mpsc::Sender<Done>) -> Result<(), MachineError> {
        let effects = self.machine.handle(event, Instant::now())?;
        self.apply(effects, Some(done));
        Ok(())
    }

    pub(super) fn apply(&mut self, effects: Vec<Effect>, done: Option<&mpsc::Sender<Done>>) {
        // A reply to say is in the one frame that carries it, so a page that
        // connects later does not say it again.
        self.frame.say = self.next_say.take();
        self.frame.show = self.next_show.take();
        self.frame.wake = self.next_wake.take();
        for effect in effects {
            match effect {
                Effect::Show(state) => {
                    if matches!(state, State::Idle | State::Thinking) || (self.stream.is_some() && self.frame.state == "error") {
                        self.frame.caption = None;
                        self.frame.caption_spoken = false;
                    }
                    state.as_str().clone_into(&mut self.frame.state);
                }
                Effect::Caption(text) => {
                    self.frame.caption = Some(text);
                    self.frame.caption_spoken = false;
                }
                Effect::RunTurn { session, text } => {
                    if let (Some(agent), Some(done)) = (self.delegate(), done) {
                        self.external_turn(agent, session, text, done.clone());
                    } else if let (Some(brain), Some(done)) = (self.brain.clone(), done) {
                        let done = done.clone();
                        tokio::spawn(async move {
                            let result = brain.turn(&text).await;
                            let _ = done.send(Done::Turn { session, result }).await;
                        });
                    } else {
                        // Not reachable: a turn needs a ready machine, and
                        // the machine is ready only with a brain.
                        self.frame.caption = Some("Codex is not available".into());
                        self.frame.caption_spoken = false;
                    }
                }
                Effect::EndCall => {
                    self.end_call();
                    if let Some(brain) = self.brain.clone() {
                        tokio::spawn(async move { brain.new_thread().await });
                    }
                }
            }
        }
        self.publish();
    }

    /// Show the warning in route status and on the page without changing
    /// setup's readiness checks or losing its own caption.
    fn visible_frame(&mut self) -> Frame {
        if self.frame.session.is_some() && self.direct_warning.take().is_some() {
            self.frame.caption = None;
        }
        let mut frame = self.frame.clone();
        if let Some(message) = &self.direct_warning {
            "error".clone_into(&mut frame.state);
            frame.reason = Some(CODEX_LOST.into());
            frame.caption = Some(message.clone());
            frame.caption_spoken = false;
        }
        frame
    }

    pub(super) fn publish(&mut self) {
        // What waited for a session's call goes with the session.
        let session = self.machine.session().map(str::to_owned);
        if session.is_none() {
            self.conversation = None;
            self.external_job = None;
        }
        let this = |s: &String| Some(s) == session.as_ref();
        if !self.answer_in_call.as_ref().is_some_and(|(s, _)| this(s)) {
            self.answer_in_call = None;
        }
        if !self.opening.as_ref().is_some_and(|(s, _)| this(s)) {
            self.opening = None;
        }
        if !self.call_text.as_ref().is_some_and(|(s, _)| this(s)) {
            self.call_text = None;
        }
        self.frame.call_text = self.call_text.as_ref().map(|(_, t)| t.clone());
        if self.frame.session != session
            && let Some(scope) = &mut self.line.scope
        {
            *scope += 1;
        }
        let state = self.machine.state();
        self.frame.state = state.as_str().to_owned();
        self.frame.session = session;
        self.frame.reason = if matches!(state, State::Error(_)) { self.failure.clone() } else { None };
        self.frame.login = self.login.clone();
        // The page starts a call on any listening frame. A text-only
        // session stays silent even after its caption's hold expires.
        self.frame.pcm = self.stream.is_some() && !self.text_session();
        self.frame.voice = self.frame.pcm || (self.settings.voice.codex_call() && self.brain.is_some());
        let external = self.settings.grok_agent() && self.machine.origin() == Some(Origin::PortOs);
        self.frame.camera = self.settings.sees() && !self.text_session() && !external;
        self.frame.camera_stills = self.settings.stills();
        self.frame.wake_word = self.wake_loop.is_some();
        self.frame.sounds = self.settings.sounds;
        self.frame.starting = self.codex_starting();
        self.frame.line = self.line();
        let asleep = matches!(state, State::Idle | State::Error(_));
        self.show_call();
        let frame = self.visible_frame();
        let _ = self.paused.send(self.frame.session.is_some() || !asleep);
        let status = Status {
            state: frame.state.clone(),
            session: frame.session.clone(),
            origin: self.machine.origin().map(|o| o.as_str().to_owned()),
            caption: frame.caption.clone(),
            login: self.login.clone(),
            problem: self.problem(),
        };
        self.avatar.publish(frame);
        self.status.send_if_modified(|s| {
            let changed = *s != status;
            *s = status;
            changed
        });
    }
}
