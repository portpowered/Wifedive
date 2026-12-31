//! A direct GPT Live call can use an independent agent. Its work is polled
//! alongside the Codex socket, so a slow tool never blocks audio or hangup.
//! The entire inbox and conversation belong to exactly one call.
use super::super::{BrainEvent, Owner, RpcError, error_codes, typed};
use super::{Heard, Spoken, same_words};
use futures_util::future::BoxFuture;
use std::{collections::VecDeque, sync::Arc, time::Instant};

pub(crate) struct Answer {
    pub text: String,
    pub hang_up: bool,
}

type Job = BoxFuture<'static, Result<Answer, RpcError>>;
pub(crate) type Respond = Arc<dyn Fn(String, Instant) -> Job + Send + Sync>;

#[derive(Default)]
pub(in crate::codex) struct Inbox {
    respond: Option<Respond>,
    waiting: VecDeque<Spoken>,
    active: Option<Job>,
    ending: bool,
}

impl Inbox {
    pub(in crate::codex) fn set(&mut self, agent: Option<Respond>) {
        self.discard();
        self.ending = false;
        self.respond = agent;
    }

    pub(super) fn enabled(&self) -> bool {
        self.respond.is_some()
    }

    fn push(&mut self, line: Spoken) -> bool {
        if !self.enabled() || self.waiting.len() + usize::from(self.active.is_some()) >= 8 {
            return false;
        }
        self.waiting.push_back(line);
        true
    }

    fn discard(&mut self) -> bool {
        self.waiting.clear();
        self.active.take().is_some()
    }

    pub(in crate::codex) async fn next(&mut self) -> Result<Answer, RpcError> {
        // Construct only the active job. Losing select! drops the reborrow
        // while a stop command drops the job itself, including its tool.
        if self.active.is_none()
            && let (Some(respond), Some(line)) = (&self.respond, self.waiting.pop_front())
        {
            self.active = Some(respond(line.text, line.requested));
        }
        let Some(job) = self.active.as_mut() else { return std::future::pending().await };
        let result = job.as_mut().await;
        self.active = None;
        result
    }
}

#[tokio::test]
async fn a_delayed_handoff_keeps_the_original_input_time() {
    let mut inbox = Inbox::default();
    let requested = Instant::now().checked_sub(std::time::Duration::from_secs(1)).unwrap();
    inbox.set(Some(Arc::new(move |text, at| {
        assert_eq!(at, requested);
        Box::pin(async move { Ok(Answer { text, hang_up: false }) })
    })));
    assert!(inbox.push(Spoken { text: "resume".into(), requested }));
    assert_eq!(inbox.next().await.unwrap().text, "resume");
}

impl Owner {
    /// Match complete utterances only. "Stop the music" and "cancel my
    /// appointment" are requests for the agent, not a local interruption.
    pub(super) fn preempt(&mut self, heard: &Heard) -> Option<Answer> {
        if !self.inbox.enabled() || self.inbox.ending {
            return None;
        }
        let (Heard::User(line) | Heard::Replace { line: Some(line), .. }) = heard else { return None };
        let words = same_words(&line.text);
        let words = words.strip_prefix("please ").unwrap_or(&words);
        let words = words.strip_suffix(" please").unwrap_or(words);
        let hang_up = match words {
            "stop" | "cancel" | "stop now" | "stop that" | "cancel that" | "stop the task" | "cancel the task" => false,
            "hang up" | "hangup" | "hang up now" | "end call" | "end the call" => true,
            _ => return None,
        };
        self.pending_line = None;
        let running = self.inbox.discard();
        self.inbox.ending = hang_up;
        let _ = self.forward.send(BrainEvent::Working(false));
        let text = if running {
            "Stopped. An action may already have gone through. Check before asking again."
        } else if hang_up {
            "Goodbye."
        } else {
            "Stopped."
        };
        Some(Answer { text: text.into(), hang_up })
    }

    pub(super) fn enqueue(&mut self, line: Spoken) {
        if self.inbox.ending {
            return;
        }
        if self.inbox.push(line) {
            let _ = self.forward.send(BrainEvent::Working(true));
        } else {
            self.reset_direct();
            let error = typed(error_codes::OUTCOME_UNKNOWN, "GROK_AGENT_BUSY", "The agent is overloaded. Check any pending actions.");
            let _ = self.forward.send(BrainEvent::DirectFailed(error));
        }
    }

    pub(in crate::codex) async fn external_answer(&mut self, result: Result<Answer, RpcError>) {
        let Some(thread) = self.direct_call.clone() else { return };
        if self.inbox.waiting.is_empty() {
            let _ = self.forward.send(BrainEvent::Working(false));
        }
        match result {
            Ok(answer) => {
                self.hear(&thread, Heard::Brain(answer.text)).await;
                if answer.hang_up && self.direct_call.is_some() {
                    self.inbox.discard();
                    self.inbox.ending = true;
                    let _ = self.forward.send(BrainEvent::HangUp);
                }
            }
            Err(error) if error.code == error_codes::CONFLICT && error.data.as_ref().is_some_and(|d| d["reason"] == "USER_ACTIVE") => {
                // Refusing a pre-takeover request must not end the call or
                // discard a fresh request behind it.
                if self.inbox.waiting.is_empty() {
                    self.hear(&thread, Heard::Brain("I stopped computer control. Ask again when you're ready.".into())).await;
                }
            }
            Err(error) => {
                self.reset_direct();
                let _ = self.forward.send(BrainEvent::DirectFailed(error));
            }
        }
    }
}
