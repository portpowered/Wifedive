//! One background task at a time. Poll it beside the voice transport so cancellation drops
//! its HTTP request and its access to the device before the visit can continue.

use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use portos_voice::grok::agent::{self, Output, Tools};
use portos_voice::{Error, Input, MAX_TEXT_BYTES};
use serde_json::{Value, json};

/// The host owns the device and the authority to use it. Every hold or cancellation
/// invalidates the current permit permanently, including across a quick handback.
pub trait VoiceDevice: Send + Sync {
    fn permit(&self) -> Option<u64>;
    /// Atomically check that control has been uninterrupted since the response
    /// began and return the permit to validate at every device action.
    fn response_permit(&self, _started: Instant) -> Option<u64> {
        None
    }
    /// Let the host release queued owner tasks only when the provider
    /// has accepted audio from the current period of uninterrupted control.
    fn accepting_tasks(&self, _since: Option<Instant>) {}
    /// Discard buffered playback when the user speaks over it.
    fn clear_audio(&self);
    /// None means the device could not play the greeting.
    fn greeting_drained(&self) -> Option<bool>;
    /// Whether speech must be heard during playback so a person can stop motion.
    fn duplex(&self) -> bool {
        false
    }
    /// Timestamp of the last device microphone frame forwarded to the voice.
    fn listening(&self, _heard: Option<std::time::Instant>) {}
    /// Audio-only devices have no motion or tools.
    fn stop(&self) {}
    fn tools(&self, _permit: u64) -> Option<VoiceTools> {
        None
    }
    /// A lost device reply overrides any success claimed by the model.
    fn outcome_unknown(&self) -> bool {
        false
    }
}

// Erase the concrete host type at the Model boundary. Keep borrowing the tools until
// each call completes so two commands cannot run concurrently.
type Answer<'a> = Pin<Box<dyn Future<Output = Output> + Send + 'a>>;

trait Host: Send {
    fn definitions(&self) -> Vec<Value>;
    fn invoke<'a>(&'a mut self, name: &'a str, arguments: Value) -> Answer<'a>;
}

impl<T: Tools> Host for T {
    fn definitions(&self) -> Vec<Value> {
        Tools::definitions(self)
    }

    fn invoke<'a>(&'a mut self, name: &'a str, arguments: Value) -> Answer<'a> {
        Box::pin(self.call(name, arguments))
    }
}

/// The tools authorized for a single agent task.
pub struct VoiceTools(Box<dyn Host>);

impl VoiceTools {
    pub fn new(tools: impl Tools + 'static) -> Self {
        Self(Box::new(tools))
    }
}

impl Tools for VoiceTools {
    fn definitions(&self) -> Vec<Value> {
        self.0.definitions()
    }

    async fn call(&mut self, name: &str, arguments: Value) -> Output {
        self.0.invoke(name, arguments).await
    }
}

type Work = Pin<Box<dyn Future<Output = Result<String, Error>> + Send>>;
pub(super) type Delegate = Arc<dyn Fn(String, VoiceTools) -> Work + Send + Sync>;

struct Job {
    id: String,
    permit: u64,
    unknown_before: bool,
    work: Work,
}

/// Both kinds of direct call share the same control and microphone boundary.
/// Only calls with a delegate can collect turn context or use device tools.
pub(super) struct DeviceCall {
    device: Arc<dyn VoiceDevice>,
    delegate: Option<Delegate>,
    job: Option<Job>,
    disclosed_at: Option<Instant>,
    accept_after: Option<Instant>,
    latest_speech: Option<Instant>,
    pub(super) handoff: Arc<Mutex<portos_voice::Handoff>>,
    transcript_since: Option<Instant>,
    // A server can detect speech from before a hold after handback. Only
    // reopen speech after the provider has drained the old audio.
    recording_since: Option<Instant>,
    clearing_since: Option<Instant>,
}

pub(super) fn functions() -> [Value; 2] {
    [
        agent::background_tool(),
        json!({
            "type":"function","name":"stop_device",
            "description":"Immediately stop this device and cancel the current task. Use when asked to stop or unsure.",
            "parameters":{"type":"object","properties":{},"additionalProperties":false}
        }),
    ]
}

fn result(id: String, output: Value, respond: bool) -> Input {
    Input::ToolResult { id, output, respond }
}

impl DeviceCall {
    pub(super) fn new(device: Arc<dyn VoiceDevice>, delegate: Option<Delegate>) -> Self {
        Self {
            device,
            delegate,
            job: None,
            disclosed_at: None,
            accept_after: None,
            latest_speech: None,
            handoff: Arc::default(),
            transcript_since: None,
            recording_since: None,
            clearing_since: None,
        }
    }

    pub(super) fn disclosed(&mut self) {
        self.disclosed_at = Some(Instant::now());
        self.accept_after = self.disclosed_at;
        self.recording_since = self.disclosed_at;
        self.device.accepting_tasks(self.recording_since);
    }

    pub(super) fn recording(&self) -> bool {
        self.recording_since.and_then(|at| self.device.response_permit(at)).is_some()
    }

    /// A pause and handback can both happen between ticks. Check continuous
    /// control independently of both the playback queue and local muting.
    pub(super) fn microphone_open(&mut self, now: Instant, send: impl Fn(Input) -> Result<(), Error>) -> Result<bool, Error> {
        if self.recording() {
            return Ok(true);
        }
        if let Some(sent) = self.clearing_since {
            if now.saturating_duration_since(sent) > Duration::from_secs(5) {
                return Err(Error::Timeout);
            }
        } else if self.device.response_permit(now).is_some() {
            // Playback on this tick can span a handback. Only request a
            // clear if its timestamp can authorize the acknowledgement.
            self.transcript_since = None;
            self.handoff.lock().unwrap_or_else(PoisonError::into_inner).restrict(|at| self.device.response_permit(at).is_some());
            send(Input::ClearAudio)?;
            self.clearing_since = Some(now);
        }
        Ok(false)
    }

    pub(super) fn cleared(&mut self) {
        // A second loss of control while waiting invalidates this flush too.
        self.recording_since = self.clearing_since.take();
        self.accept_after = Some(Instant::now());
        self.device.accepting_tasks(self.recording_since);
    }

    pub(super) fn busy(&self) -> bool {
        self.job.is_some()
    }

    pub(super) fn invalidated(&self) -> bool {
        self.job.as_ref().is_some_and(|job| self.device.permit() != Some(job.permit))
    }

    /// Drop a running task before acknowledging a stop or returning control to the visitor.
    pub(super) fn cancel(&mut self) -> Option<Input> {
        let job = self.job.take()?;
        Some(result(job.id, json!({"error":"Interrupted. Outcome unknown. Do not repeat the task."}), false))
    }

    pub(super) fn spoken(&mut self, at: Instant, item: Option<&str>) -> Option<Input> {
        self.latest_speech = Some(at);
        self.delegate.as_ref()?;
        let interrupted = self.interrupt();
        if !self.recording() {
            self.accept_after = Some(self.accept_after.map_or(at, |old| old.max(at)));
            self.transcript_since = None;
            return interrupted;
        }
        // Clear on an external hold, even across an immediate handback.
        // A playback Clear also revokes action permits, but leaves the
        // uninterrupted-control cutoff intact. Check the previous turn against it.
        let mut words = self.handoff.lock().unwrap_or_else(PoisonError::into_inner);
        if self.transcript_since.is_some() && self.context_permit().is_none() {
            words.restrict(|origin| self.device.response_permit(origin).is_some());
        }
        self.transcript_since = Some(at);
        if self.context_permit().is_some() {
            words.speech_started(at, item);
        }
        interrupted
    }

    fn context_permit(&self) -> Option<u64> {
        self.transcript_since.and_then(|since| self.device.response_permit(since))
    }

    /// Consent is scoped to the uninterrupted portion of this visit.
    /// Exclude the automated disclosure, media while held and prior owners.
    pub(super) fn transcript(&mut self, item: Option<&str>, assistant: bool, text: &str) {
        if self.context_permit().is_some() {
            self.handoff.lock().unwrap_or_else(PoisonError::into_inner).transcript(item, assistant, text);
        }
    }

    pub(super) fn interrupt(&mut self) -> Option<Input> {
        if self.busy() {
            self.handoff.lock().unwrap_or_else(PoisonError::into_inner).clear();
            self.device.stop();
            self.cancel()
        } else {
            None
        }
    }

    pub(super) fn stop(&mut self) -> Option<Input> {
        self.accept_after = Some(Instant::now());
        self.handoff.lock().unwrap_or_else(PoisonError::into_inner).clear();
        self.transcript_since = None;
        self.recording_since = None;
        self.device.accepting_tasks(None);
        self.device.stop();
        self.cancel()
    }

    pub(super) fn handle(
        background: &mut Option<Self>,
        id: String,
        name: &str,
        args: &Value,
        started: Option<Instant>,
        send: impl Fn(Input) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let reply = match (name, background) {
            ("stop_device", Some(agent)) if agent.delegate.is_some() => {
                if let Some(cancelled) = agent.stop() {
                    send(cancelled)?;
                }
                result(id, json!({"stop_requested":true}), true)
            }
            ("background_agent", Some(agent)) => {
                let Some(reply) = agent.start(id, args, started) else { return Ok(()) };
                reply
            }
            _ => result(id, json!({"error":"unknown tool"}), true),
        };
        send(reply)
    }

    // A response may complete while held or after the device has changed hands.
    // Check the whole turn, including the time spent waiting for the input clear.
    fn permitted(&self, started: Option<Instant>) -> Option<(Instant, u64)> {
        let at = started?;
        if at <= self.accept_after? || self.latest_speech.is_some_and(|latest| at < latest) || !self.recording() {
            return None;
        }
        self.device.response_permit(at).map(|permit| (at, permit))
    }

    pub(super) fn may_hang_up(&self, started: Option<Instant>) -> bool {
        // A service notice has no user timestamp. It may finish the original
        // visit, but is never evidence of consent after a loss of control.
        match started {
            Some(_) => self.permitted(started).is_some(),
            None => self.recording() && self.disclosed_at.and_then(|at| self.device.response_permit(at)).is_some(),
        }
    }

    /// No unbounded queue of commands. A new request must be made after a task is done.
    fn start(&mut self, id: String, arguments: &Value, started: Option<Instant>) -> Option<Input> {
        let reject = |reason: &str| json!({"error":reason});
        let Some(delegate) = &self.delegate else {
            return Some(result(id, reject("unknown tool"), true));
        };
        let Some((started, permit)) = self.permitted(started) else {
            return Some(result(id, reject("The device is unavailable. Do not retry."), false));
        };
        let task = arguments["task"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= MAX_TEXT_BYTES && arguments.as_object().is_some_and(|m| m.len() == 1));
        let Some(task) = task else {
            return Some(result(id, reject("Provide a single non-empty task."), true));
        };
        if self.busy() {
            return Some(result(id, reject("A task is already running. Wait for its result."), false));
        }
        let Some(tools) = self.device.tools(permit) else {
            return Some(result(id, reject("No device tools."), true));
        };
        let prompt = self
            .handoff
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .prompt(task, started, |at| self.device.response_permit(at) == Some(permit));
        let work = delegate(prompt, tools);
        // When both are ready the deadline wins, even if polling the next
        // provider reply would immediately dispatch another device action.
        let work = Box::pin(async move {
            tokio::select! {
                biased;
                () = tokio::time::sleep(Duration::from_secs(60)) => Err(Error::AgentOutcomeUnknown),
                result = work => result,
            }
        });
        self.job = Some(Job { id, permit, unknown_before: self.device.outcome_unknown(), work });
        None
    }

    /// Only the original task has a result to speak. While held, never report a stale success.
    pub(super) async fn next(background: &mut Option<Self>) -> Input {
        let Some(this) = background else { return std::future::pending().await };
        let Some(job) = &mut this.job else { return std::future::pending().await };
        let answer = job.work.as_mut().await;
        let done = if !job.unknown_before && this.device.outcome_unknown() { Err(Error::AgentOutcomeUnknown) } else { answer };
        let id = std::mem::take(&mut job.id);
        let valid = this.device.permit() == Some(job.permit);
        this.job = None;
        let output = match done {
            Ok(text) if valid => json!({"result":text}),
            Err(e) if valid => {
                this.device.stop();
                json!({"error":e.to_string(),"retry":false})
            }
            _ => json!({"error":"Interrupted. Outcome unknown. Do not repeat the task."}),
        };
        result(id, output, valid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Handback(Mutex<Instant>);

    impl VoiceDevice for Handback {
        fn permit(&self) -> Option<u64> {
            Some(1)
        }

        fn response_permit(&self, started: Instant) -> Option<u64> {
            (started > *self.0.lock().unwrap()).then_some(1)
        }

        fn greeting_drained(&self) -> Option<bool> {
            Some(true)
        }

        fn clear_audio(&self) {}
    }

    #[test]
    fn a_tick_that_started_before_handback_cannot_begin_the_audio_clear() -> Result<(), Error> {
        let tick = Instant::now();
        let handback = tick + Duration::from_millis(1);
        let device = Arc::new(Handback(Mutex::new(handback)));
        let mut call = DeviceCall::new(device.clone(), None);
        call.recording_since = Some(tick);
        let unexpected = |_| panic!("no clear expected");
        let clear = |input| {
            assert!(matches!(input, Input::ClearAudio));
            Ok(())
        };

        // The speaker was draining when the owner gave control back.
        assert!(!call.microphone_open(tick, unexpected)?);
        assert!(!call.microphone_open(handback, unexpected)?);
        let next = handback + Duration::from_millis(20);
        assert!(!call.microphone_open(next, clear)?);
        assert_eq!(call.clearing_since, Some(next));
        assert!(!call.microphone_open(next, unexpected)?);

        // A second takeover during the clear must still invalidate the reply.
        *device.0.lock().unwrap() = next;
        call.cleared();
        assert!(!call.recording());
        let fresh = next + Duration::from_millis(20);
        assert!(!call.microphone_open(fresh, clear)?);
        call.cleared();
        assert!(call.microphone_open(fresh, unexpected)?);
        *device.0.lock().unwrap() = fresh;
        assert!(!call.recording());
        assert!(!call.microphone_open(fresh, unexpected)?);
        Ok(())
    }
}
