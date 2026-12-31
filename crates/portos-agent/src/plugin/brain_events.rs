//! Translate Codex events and completed turns into droid state.

use super::{Actor, BrainEvent, Done, Event, Opening, Origin, Role, Said, Say, TURN_CANCELLED, Value, code, mpsc};

impl Actor {
    pub(super) fn brain_event(&mut self, event: BrainEvent, done: &mpsc::Sender<Done>) {
        match event {
            BrainEvent::Transcript { role, text } => {
                if let Some(role) = Role::from_codex(&role) {
                    let play = self.words.done(role, &text);
                    self.play_said(play);
                }
                if role == "assistant" && !text.trim().is_empty() {
                    self.frame.caption = Some(text);
                    self.frame.caption_spoken = true;
                }
                self.handle(Event::Activity);
            }
            BrainEvent::Working(on) => self.handle(Event::Working(on)),
            BrainEvent::TranscriptDelta { role, text } => {
                if let Some(role) = Role::from_codex(&role) {
                    let play = self.words.delta(role, &text);
                    self.play_said(play);
                }
                self.handle(Event::Activity);
            }
            BrainEvent::CallClosed { thread, reason } => self.codex_call_closed(thread, reason),
            BrainEvent::LoginCompleted { success } => self.login_completed(success, done),
            // The brain called `end_call`: the session ends once the
            // droid's goodbye has played (the machine's ticks).
            BrainEvent::HangUp => {
                eprintln!("agent: the droid hangs up");
                self.handle(Event::HangUp);
            }
            BrainEvent::DirectFailed(error) => {
                let reason = code(&error);
                if reason.as_deref() == Some(crate::codex::CODEX_LOST) {
                    self.direct_warning = Some(error.message.clone());
                }
                self.fail(reason, error.message);
            }
            BrainEvent::Exited(why) => self.codex_exited(&why),
        }
    }

    fn codex_call_closed(&mut self, thread: String, reason: Option<String>) {
        // Only the close of the call that is up ends it: Codex also
        // closes a call it replaces with the one being set up, and
        // reports again the close of a call already hung up.
        let current = self.call_up && self.calls_pending == 0;
        let spoiled = reason.as_deref() == Some(crate::codex::HISTORY_RECOVERY_REQUIRED);
        // A call Codex ended on its side (a lost connection) can
        // leave its thread taking no more calls until it is reloaded:
        // the next call starts a new thread. Not while a call is
        // being set up on it.
        if (current || spoiled)
            && self.calls_pending == 0
            && let Some(brain) = self.brain.clone()
        {
            tokio::spawn(async move { brain.forget_thread(thread).await });
        }
        if current {
            eprintln!("agent: Codex ended the voice call ({})", reason.as_deref().unwrap_or("no reason"));
            self.words = Said::default();
            self.call_up = false;
            self.call_connected = false;
            if self.external.is_some() {
                self.hung_up();
            } else {
                self.handle(Event::CallEnded);
            }
        }
    }

    pub(super) fn done(&mut self, d: Done, done: &mpsc::Sender<Done>) {
        match d {
            Done::Stream { session, event } => self.stream_update(&session, event),
            Done::CallSettled(problem) => {
                self.calls_pending = self.calls_pending.saturating_sub(1);
                if let Some(problem) = problem
                    && !self.problems.contains(&problem)
                {
                    self.problems.push(problem);
                }
                self.handle(Event::Activity);
            }
            Done::Starting { attempt, why } => self.starting_codex(attempt, why),
            Done::Brain(brain) => self.brain_started(brain, done),
            Done::Signed(result) => self.sign_in_result(result),
            Done::Turn { session, result } => {
                if self.machine.session() != Some(session.as_str()) {
                    return;
                }
                let in_call = self.answer_in_call.take().filter(|(s, _)| *s == session).map(|(_, text)| text);
                match result {
                    // Another agent's text on GPT-Live: the voice says the
                    // answer, in the call that is up or as the call opens.
                    Ok(reply) if let Some(text) = in_call => {
                        let answer = if reply.trim().is_empty() { "Done.".to_owned() } else { reply };
                        let opening = Opening { text, answer };
                        if self.call_connected {
                            self.say_in_call(opening);
                        } else {
                            eprintln!("agent: the answer to another agent's text waits for the voice call");
                            self.opening = Some((session, opening));
                        }
                        self.handle(Event::TurnHandedOff);
                    }
                    Ok(reply) => {
                        // Another agent started this session: the user is
                        // not looking, so come forward and show the reply.
                        if self.machine.origin() == Some(Origin::PortOs) && !reply.trim().is_empty() {
                            self.said += 1;
                            self.next_say = Some(Say { id: self.said, text: reply.clone() });
                        }
                        self.handle(Event::TurnFinished(reply));
                    }
                    // The call was hung up during the turn, which stopped it:
                    // the session ends, as a hang-up between turns ends it.
                    Err(e) if e.data.as_ref().and_then(|d| d.get("reason")).and_then(Value::as_str) == Some(TURN_CANCELLED) => {
                        self.handle(Event::EndSession(session));
                    }
                    Err(e) => self.fail(code(&e), e.message.clone()),
                }
            }
        }
    }
}
