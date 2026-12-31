//! One agent conversation per call. A job runs alongside microphone input,
//! playback, barge-in and reconnects. Dropping a job drops all its futures.
use super::{Arc, BoxFuture, Error, Input, Value, json};
use crate::{
    avatar::{Camera, Gestures},
    codex::CodexBrain,
    delegate::Grok,
    surface::Surfaces,
};
use std::time::Instant;
use tokio::sync::Mutex;

type ResultFuture = BoxFuture<'static, Result<String, Error>>;
type Ask = Arc<dyn Fn(String, Instant) -> ResultFuture + Send + Sync>;

#[derive(Clone)]
pub(in crate::plugin) struct Presentation {
    pub camera: Option<Camera>,
    pub gestures: Gestures,
    pub surfaces: Surfaces,
    pub brain: Option<Arc<CodexBrain>>,
}

pub(in crate::plugin) struct Agent {
    ask: Ask,
    brain: Option<Arc<CodexBrain>>,
}

impl Agent {
    pub(super) fn grok(grok: Grok, avatar: Presentation) -> Self {
        let agent = Arc::new(Mutex::new(grok.with_avatar(avatar.camera, avatar.gestures, avatar.surfaces)));
        let ask: Ask = Arc::new(move |task, requested| {
            let agent = Arc::clone(&agent);
            Box::pin(async move { agent.lock().await.task_requested(task, requested).await })
        });
        Self { ask, brain: None }
    }

    pub(super) fn chatgpt(brain: Arc<CodexBrain>) -> Self {
        let delegate = Arc::clone(&brain);
        let ask: Ask = Arc::new(move |task, _| {
            let brain = Arc::clone(&delegate);
            Box::pin(async move { brain.turn(&task).await.map_err(|_| Error::AgentOutcomeUnknown) })
        });
        Self { ask, brain: Some(brain) }
    }

    #[cfg(test)]
    pub(in crate::plugin) fn synthetic(ask: Ask) -> Self {
        Self { ask, brain: None }
    }
}

struct Pending {
    id: String,
    started: Instant,
    result: ResultFuture,
}

#[derive(Default)]
#[allow(clippy::struct_excessive_bools)] // Independent input, transport, hangup and reply states overlap.
pub(super) struct Work {
    agent: Option<Agent>,
    pending: Option<Pending>,
    cancelled_at: Option<Instant>,
    latest_speech: Option<Instant>,
    handoff: portos_voice::Handoff,
    speech: bool,
    reconnecting: bool,
    ending: bool,
    awaiting_speech: bool,
}

impl Work {
    pub(super) fn new(agent: Option<Agent>) -> Self {
        Self { agent, ..Self::default() }
    }

    pub(super) fn input(&mut self, input: &Input) {
        if self.agent.is_some()
            && let Input::Text { text, requested: Some(at) } = input
        {
            self.handoff.typed(*at, text);
        }
    }

    pub(super) fn activity(&mut self, event: &super::Output) -> bool {
        match event {
            super::Output::SpeechStarted { at, item } => {
                self.speech = true;
                self.latest_speech = Some(*at);
                self.awaiting_speech = false;
                self.handoff.speech_started(*at, item.as_deref());
            }
            super::Output::SpeechStopped => self.speech = false,
            super::Output::Reconnecting(on) => self.reconnecting = *on,
            super::Output::Transcript { item, assistant, text } => {
                if *assistant {
                    self.awaiting_speech = false;
                }
                if self.agent.is_some() {
                    self.handoff.transcript(item.as_deref(), *assistant, text);
                }
            }
            _ => {}
        }
        self.active()
    }

    pub(super) fn active(&self) -> bool {
        self.speech || self.reconnecting || self.pending.is_some()
    }

    pub(super) fn terminal_error(&self, error: Error) -> Error {
        if self.pending.is_some() || self.awaiting_speech { Error::AgentOutcomeUnknown } else { error }
    }

    pub(super) fn accepting(&mut self, name: &str, started: Option<Instant>) -> bool {
        if self.ending || started.zip(self.latest_speech).is_some_and(|(origin, latest)| origin < latest) {
            return false;
        }
        self.ending = name == "end_call";
        true
    }

    pub(super) fn submit(&mut self, id: String, arguments: &Value, started: Option<Instant>) -> Option<Input> {
        let Some(started) = started.filter(|at| self.cancelled_at.is_none_or(|cutoff| *at > cutoff)) else {
            return Some(Input::ToolResult { id, output: json!({"ok":false,"error":"Expired request. Do not repeat."}), respond: false });
        };
        let refused = |message| Input::ToolResult { id: id.clone(), output: json!({"ok":false,"error":message}), respond: true };
        let Some(agent) = &self.agent else { return Some(refused("The agent is disabled for this call.")) };
        if self.pending.is_some() {
            return Some(refused("The agent is busy. Wait for the pending result. Do not repeat the action."));
        }
        let Some(task) = arguments["task"].as_str().map(str::trim).filter(|s| !s.is_empty() && s.len() <= portos_voice::MAX_TEXT_BYTES)
        else {
            return Some(refused("A task is required."));
        };
        self.pending = Some(Pending { id, started, result: (agent.ask)(self.handoff.prompt(task, started, |_| true), started) });
        None
    }

    pub(super) fn cancel(&mut self) -> Option<Input> {
        self.cancelled_at = Some(Instant::now());
        self.handoff.clear();
        let pending = self.pending.take()?;
        self.awaiting_speech = true;
        if let Some(brain) = self.agent.as_ref().and_then(|a| a.brain.clone()) {
            tokio::spawn(async move { brain.new_thread().await });
        }
        Some(Input::ToolResult {
            id: pending.id,
            output: json!({"ok":false, "error":"Cancelled. Check the result before repeating an action.", "reason":"OUTCOME_UNKNOWN"}),
            respond: false,
        })
    }

    // Cancel-safe: select! only drops a reborrow of the running future.
    pub(super) async fn completion(&mut self) -> Input {
        let Some(job) = self.pending.as_mut() else { return std::future::pending().await };
        let answer = job.result.as_mut().await;
        // Complete the function item, but never resurrect a superseded
        // response or invite the same turn to retry interrupted input.
        let respond = self.latest_speech.is_none_or(|at| job.started >= at) && answer != Err(Error::AgentInterrupted);
        let output = match answer {
            Ok(answer) => {
                let mut end = answer.len().min(16_384);
                while !answer.is_char_boundary(end) {
                    end -= 1;
                }
                json!({"ok":true,"answer":&answer[..end]})
            }
            Err(error) => json!({"ok":false,"error":error.to_string(),"reason":error.reason()}),
        };
        let id = job.id.clone();
        self.pending = None;
        self.awaiting_speech = respond;
        Input::ToolResult { id, output, respond }
    }
}

#[tokio::test]
async fn an_interrupted_delegate_requires_new_input_even_when_the_function_id_changes() {
    let first = Instant::now();
    let fresh = first + std::time::Duration::from_secs(1);
    let agent = Agent::synthetic(Arc::new(move |_, at| {
        Box::pin(async move { if at == fresh { Ok("new request".into()) } else { Err(Error::AgentInterrupted) } })
    }));
    let mut work = Work::new(Some(agent));
    for (id, at) in [("first", first), ("followup", first), ("new", fresh)] {
        assert!(work.submit(id.into(), &json!({"task":"act"}), Some(at)).is_none());
        let Input::ToolResult { output, respond, .. } = work.completion().await else { unreachable!() };
        assert_eq!(respond, at == fresh);
        assert_eq!(output["ok"], at == fresh);
        if !respond {
            assert_eq!(output["reason"], "USER_ACTIVE");
        }
    }
}

#[tokio::test]
async fn a_result_after_new_speech_closes_the_tool_without_requesting_an_old_reply() {
    let mut work = Work::new(Some(Agent::synthetic(Arc::new(|_, _| Box::pin(async { Ok("done".into()) })))));
    let first = Instant::now();
    let fresh = first + std::time::Duration::from_secs(1);
    let args = json!({"task":"read"});
    assert!(work.submit("old".into(), &args, Some(first)).is_none());
    work.activity(&super::Output::SpeechStarted { at: fresh, item: None });
    assert!(matches!(work.completion().await, Input::ToolResult { respond: false, .. }));
    assert_eq!(work.terminal_error(Error::Disconnected), Error::Disconnected);
    work.activity(&super::Output::SpeechStopped);
    assert!(work.submit("new".into(), &args, Some(fresh)).is_none());
    assert!(matches!(work.completion().await, Input::ToolResult { respond: true, .. }));
    work.activity(&super::Output::SpeechStarted { at: fresh + std::time::Duration::from_secs(1), item: None });
    assert_eq!(work.terminal_error(Error::Disconnected), Error::Disconnected);
}

#[test]
fn speech_blocks_late_actions_and_hangups_from_the_previous_turn() {
    let mut work = Work::default();
    let old = Instant::now();
    let at = old + std::time::Duration::from_secs(1);
    work.activity(&super::Output::SpeechStarted { at, item: None });
    work.activity(&super::Output::SpeechStopped);
    assert!(!work.accepting("end_call", Some(old)));
    assert!(!work.accepting("background_agent", Some(old)));
    assert!(work.accepting("background_agent", Some(at)));
    assert!(work.accepting("end_call", Some(at)));
}

#[test]
fn cancel_blocks_late_actions_including_the_acknowledgement_until_a_new_request() {
    let agent = Agent::synthetic(Arc::new(|_, _| Box::pin(std::future::pending())));
    let mut work = Work::new(Some(agent));
    let args = json!({"task":"inspect"});
    let old = Instant::now();
    assert!(work.cancel().is_none());
    for started in [None, Some(old)] {
        assert!(matches!(work.submit("stale".into(), &args, started), Some(Input::ToolResult { respond: false, .. })));
    }
    assert!(!work.active());
    let fresh = old + std::time::Duration::from_secs(5);
    assert!(work.submit("fresh".into(), &args, Some(fresh)).is_none());
    assert!(work.active());
    assert!(matches!(work.cancel(), Some(Input::ToolResult { respond: false, .. })));
}
