//! The thread of one call.

use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use skydive::Pictures;
use skydive_rtc::{AudioChunk, CallerSession};

use super::events::{ClientEvents, ServerEvent};
use super::gate::Gate;
use super::{Timing, lock};
use crate::greeting::{Greeting, Verdict};
use crate::microphone::Microphone;
use crate::{CallSetup, CallState, EndKind, Ended, ModelError, OnEndCall, Speaker, Stop, Tokens, Usage};

/// How often the call looks at everything when the service says nothing.
const TICK: Duration = Duration::from_millis(5);
/// The level (RMS) from which sound is a voice. The track carries silence too, with a little noise.
const VOICE: f64 = 200.0;

/// What the calls of one model have used, which outlives them.
#[derive(Default)]
pub(super) struct Meter {
    /// Of the calls before this one.
    before: Usage,
    usage: Usage,
    /// Responses already counted.
    counted: HashSet<String>,
}

impl Meter {
    pub(super) fn usage(&self) -> Usage {
        self.usage
    }

    fn next_call(&mut self) {
        self.before = self.usage;
    }

    /// The running total of this call. It never goes back.
    fn talked(&mut self, total: Duration) {
        let total = self.before.voice.unwrap_or_default() + total;
        self.usage.voice = self.usage.voice.max(Some(total));
    }

    fn thought(&mut self, response: String, tokens: Tokens) {
        if self.counted.insert(response) {
            let sum = self.usage.thinking.get_or_insert_default();
            sum.input += tokens.input;
            sum.cached_input += tokens.cached_input;
            sum.cache_write += tokens.cache_write;
            sum.output += tokens.output;
        }
    }
}

/// What the call's thread shares with the call.
pub(super) struct Shared {
    state: Mutex<CallState>,
    stop: AtomicBool,
    /// The model has hung up, or the call has ended.
    over: AtomicBool,
    meter: Arc<Mutex<Meter>>,
}

impl Shared {
    pub(super) fn new(ends_at: String, meter: Arc<Mutex<Meter>>) -> Shared {
        lock(&meter).next_call();
        let state = CallState { ends_at: Some(ends_at), ..CallState::default() };
        Shared { state: Mutex::new(state), stop: AtomicBool::new(false), over: AtomicBool::new(false), meter }
    }

    pub(super) fn state(&self) -> MutexGuard<'_, CallState> {
        lock(&self.state)
    }

    pub(super) fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    pub(super) fn over(&self) -> bool {
        self.over.load(Ordering::Acquire)
    }
}

pub(super) struct Session {
    connection: CallerSession,
    texts: Receiver<String>,
    sound: Receiver<AudioChunk>,
    pictures: Pictures,
    microphone: Microphone,
    speaker: Option<Speaker>,
    end_call: Option<OnEndCall>,
    said: Receiver<String>,
    events: ClientEvents,
    greeting: Greeting,
    gate: Gate,
    timing: Timing,
    shared: Arc<Shared>,
    started: bool,
    /// The service has confirmed the end.
    closed: bool,
    channel_was_open: bool,
    /// When the model's voice last sounds: what has come may still have to be played.
    voice_at: Option<Instant>,
    /// When the model last spoke, by its voice or its words.
    spoke_at: Option<Instant>,
    /// When the model hung up.
    hung_up_at: Option<Instant>,
    /// Calls of functions that don't exist, already answered.
    answered: portos_inference::CallLedger,
}

fn ended(why: EndKind, reason: &str) -> Ended {
    Ended { why, reason: reason.into() }
}

/// Whether to report a successful opening. A stop and `session.started` can arrive in the same step.
fn check_opening(stop: &Stop, started: bool, end: Option<&Ended>, deadline: Instant) -> Result<bool, ModelError> {
    if stop.is_stopped() {
        return Err(ModelError::Ended);
    }
    if started {
        return Ok(true);
    }
    if let Some(Ended { why, reason }) = end {
        return Err(if *why == EndKind::Refused {
            ModelError::Refused(reason.clone())
        } else {
            ModelError::OutcomeUnknown(reason.clone())
        });
    }
    if Instant::now() >= deadline {
        return Err(ModelError::OutcomeUnknown("the call did not open in time".into()));
    }
    Ok(false)
}

impl Session {
    pub(super) fn new(connection: CallerSession, setup: CallSetup, said: Receiver<String>, timing: Timing, shared: Arc<Shared>) -> Session {
        Session {
            texts: connection.texts(),
            sound: connection.audio(),
            connection,
            pictures: setup.surface.pictures(),
            microphone: Microphone::new(setup.hears, Instant::now()),
            speaker: setup.speaker,
            end_call: setup.end_call,
            said,
            events: ClientEvents::default(),
            greeting: Greeting::new(setup.greeting),
            gate: Gate::default(),
            timing,
            shared,
            started: false,
            closed: false,
            channel_was_open: false,
            voice_at: None,
            spoke_at: None,
            hung_up_at: None,
            answered: portos_inference::CallLedger::default(),
        }
    }

    /// Runs the call to its end, and ends it on the service whatever happens here. Tells `opened` when
    /// the service has started it, or why not.
    pub(super) fn run(mut self, stop: &Stop, opened: &SyncSender<Result<(), ModelError>>) {
        let end = catch_unwind(AssertUnwindSafe(|| self.talk(stop, opened))).unwrap_or_else(|_| {
            tracing::error!("the GPT-Live call's thread panicked");
            Ok(Some(ended(EndKind::Lost, "a bug in the runner")))
        });
        if let Ok(Some(end)) = &end {
            tracing::info!(why = ?end.why, reason = end.reason, "the GPT-Live call has ended");
            self.shared.over.store(true, Ordering::Release);
            let mut state = self.shared.state();
            state.thinking = false;
            state.ended = Some(end.clone());
        }
        self.hang_up();
        drop(self);
        if let Err(error) = end {
            let _ = opened.send(Err(error));
        }
    }

    /// Talks until the call ends by itself, or is stopped (`None`). The error is that of a call that did
    /// not open.
    fn talk(&mut self, stop: &Stop, opened: &SyncSender<Result<(), ModelError>>) -> Result<Option<Ended>, ModelError> {
        let deadline = Instant::now() + self.timing.connect;
        let mut end = None;
        while !check_opening(stop, self.started, end.as_ref(), deadline)? {
            end = self.step();
        }
        let _ = opened.send(Ok(()));
        while end.is_none() && !self.shared.stop.load(Ordering::Acquire) {
            end = self.step();
        }
        Ok(end)
    }

    /// Asks the service to end the call, if it can still be asked, and waits a moment for it to. A call
    /// that is still connecting gets that moment too: the service has it already.
    fn hang_up(&mut self) {
        let connecting = Instant::now();
        while !self.channel_was_open && !self.connection.channel_open() && !self.connection.gone() {
            if connecting.elapsed() >= self.timing.close {
                return;
            }
            std::thread::sleep(TICK); // a poll interval inside a deadline loop
        }
        let close = self.events.close();
        if self.closed || self.send(vec![close]).is_err() {
            return;
        }
        let deadline = Instant::now() + self.timing.close;
        while let Ok(text) = self.texts.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            let event = ServerEvent::read(&text);
            self.count(&event);
            if matches!(event, ServerEvent::Closed { .. }) {
                return;
            }
        }
    }

    fn send(&self, texts: Vec<String>) -> Result<(), skydive_rtc::RtcError> {
        texts.into_iter().try_for_each(|text| self.connection.send_text(text))
    }

    /// Everything once: waits a moment for the service, then passes on what there is. Says how the
    /// call ended when it has.
    fn step(&mut self) -> Option<Ended> {
        // Looked at first: what the service said before it went is still read.
        let open = self.connection.channel_open();
        let gone = self.connection.gone() || (self.channel_was_open && !open);
        self.channel_was_open |= open;
        let mut next = self.texts.recv_timeout(TICK).ok();
        while let Some(text) = next {
            if let Some(end) = self.on_event(ServerEvent::read(&text)) {
                return Some(end);
            }
            next = self.texts.try_recv().ok();
        }
        if gone {
            return Some(self.lost("connection_lost"));
        }
        let now = Instant::now();
        self.play(now);
        for text in self.said.try_iter().collect::<Vec<_>>() {
            if self.hung_up_at.is_none() {
                self.tell(&text);
            }
        }
        if let Some(rgba) = self.pictures.take() {
            let size = self.pictures.size();
            self.connection.push_frame(rgba, size.width, size.height);
        }
        let echo = self.voice_at.is_some_and(|at| now.duration_since(at) < self.timing.echo);
        self.microphone.frames(now, echo || !self.started, |frame| self.connection.push_audio(frame));
        self.look_at_the_clock(now)
    }

    /// Plays the model's voice, and notes when it speaks.
    fn play(&mut self, now: Instant) {
        for chunk in self.sound.try_iter().collect::<Vec<_>>() {
            let loud = level(&chunk.pcm) >= VOICE;
            let piece = self.gate.take(&chunk.pcm, loud);
            let heard = piece.is_some();
            let left = piece.map_or(Duration::ZERO, |pcm| self.speak(&pcm));
            // Nothing is waited for that nobody hears, once the model has hung up.
            if loud && (heard || self.hung_up_at.is_none()) {
                self.spoke_at = Some(now + left);
                if heard {
                    // It sounds until then, and what counts from its end does not begin before.
                    self.voice_at = self.spoke_at;
                }
                self.greeting.spoke();
                self.shared.state().speech += 1;
            }
        }
    }

    /// Gives the speaker `pcm`; for how long it still plays.
    fn speak(&mut self, pcm: &[i16]) -> Duration {
        self.speaker.as_mut().and_then(|speaker| speaker(pcm)).unwrap_or_default()
    }

    fn look_at_the_clock(&mut self, now: Instant) -> Option<Ended> {
        let since = |at: Instant| now.saturating_duration_since(at);
        if let Some(at) = self.hung_up_at {
            // It may say goodbye before or after it hangs up.
            let quiet = since(self.spoke_at.map_or(at, |spoke| spoke.max(at)));
            return (quiet >= self.timing.quiet || since(at) >= self.timing.goodbye).then(|| ended(EndKind::HungUp, "hangup"));
        }
        if self.spoke_at.is_some_and(|at| since(at) >= self.timing.quiet) { self.judge_greeting() } else { None }
    }

    fn judge_greeting(&mut self) -> Option<Ended> {
        match self.greeting.finished() {
            Verdict::Fine => None,
            Verdict::Ask(text) => {
                tracing::warn!("the agent did not say that it is an automated assistant: asking once more");
                self.tell(&text);
                None
            }
            Verdict::Refuse => Some(ended(EndKind::Refused, "the agent did not say that it is an automated assistant")),
        }
    }

    fn tell(&mut self, text: &str) {
        let texts = self.events.instructions(text);
        if let Err(e) = self.send(texts) {
            tracing::warn!("the model was not told something: {e}");
        }
    }

    /// Adds what the service says that the call has used.
    fn count(&self, event: &ServerEvent) {
        match event {
            ServerEvent::Used(total) | ServerEvent::Closed { used: Some(total), .. } => lock(&self.shared.meter).talked(*total),
            ServerEvent::Thought { response, tokens } => lock(&self.shared.meter).thought(response.clone(), *tokens),
            _ => {}
        }
    }

    fn on_event(&mut self, event: ServerEvent) -> Option<Ended> {
        self.count(&event);
        match event {
            ServerEvent::Started => self.started = true,
            ServerEvent::Closed { reason, .. } => {
                self.closed = true;
                return Some(match reason.as_str() {
                    // The first comes when whoever placed the call ended it.
                    "close_requested" => self.lost("close_requested"),
                    "connection_lost" => self.lost("connection_lost"),
                    "remote_hangup" => self.lost("remote_hangup"),
                    _ if self.hung_up_at.is_some() => ended(EndKind::HungUp, "hangup"),
                    "expired" => ended(EndKind::Expired, "expired"),
                    "content" => ended(EndKind::Refused, "content"),
                    _ => ended(EndKind::Refused, "closed for an unknown reason"),
                });
            }
            ServerEvent::Heard => {
                self.shared.state().speech += 1;
                // Words can come after the model began to speak and be older than that. Once the
                // microphone is open again, they are an answer to what it said.
                let open = self.spoke_at.is_some_and(|at| at.elapsed() >= self.timing.echo);
                if open && self.hung_up_at.is_none() {
                    return self.judge_greeting();
                }
            }
            ServerEvent::Said(words) => {
                self.spoke_at = self.spoke_at.max(Some(Instant::now()));
                self.greeting.said(&words);
                let now = Instant::now();
                if let Some(pcm) = self.gate.said(&words, self.greeting.begun()) {
                    let left = self.speak(&pcm);
                    self.spoke_at = Some(now + left);
                    self.voice_at = self.spoke_at;
                }
                self.shared.state().speech += 1;
            }
            ServerEvent::Working(working) => self.shared.state().thinking = working,
            ServerEvent::Thought { .. } => self.shared.state().thinking = false,
            ServerEvent::EndCall { note } => {
                if self.hung_up_at.is_none() {
                    self.hung_up_at = Some(Instant::now());
                    self.shared.over.store(true, Ordering::Release);
                    if let Some(end_call) = &mut self.end_call {
                        end_call(note);
                    }
                }
            }
            // The model would speak again if it went on after it has hung up.
            ServerEvent::Unknown { call_id } => {
                if self.hung_up_at.is_none() && self.answered.reserve(&call_id) {
                    tracing::warn!("the model called a function that doesn't exist");
                    let texts = self.events.no_such_function(&call_id);
                    if let Err(e) = self.send(texts.into()) {
                        tracing::warn!("the model got no answer to a function call: {e}");
                    }
                }
            }
            ServerEvent::Error(code) => tracing::warn!(code, "GPT-Live complained"),
            ServerEvent::Used(_) | ServerEvent::Other => {}
        }
        None
    }

    /// The end of a connection that dropped. After the model has hung up nothing is lost by it.
    fn lost(&self, reason: &str) -> Ended {
        if self.hung_up_at.is_some() { ended(EndKind::HungUp, "hangup") } else { ended(EndKind::Lost, reason) }
    }
}

/// The root mean square of `pcm`.
fn level(pcm: &[i16]) -> f64 {
    let sum: f64 = pcm.iter().map(|&s| f64::from(s).powi(2)).sum();
    #[allow(clippy::cast_precision_loss)] // at most a few thousand samples
    let mean = sum / pcm.len().max(1) as f64;
    mean.sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_calls_add_up_and_a_total_never_goes_back() {
        let (mut meter, seconds) = (Meter::default(), Duration::from_secs);
        meter.next_call();
        meter.talked(seconds(20));
        meter.talked(seconds(15));
        assert_eq!(meter.usage().voice, Some(seconds(20)));
        meter.next_call();
        meter.talked(seconds(15));
        assert_eq!(meter.usage().voice, Some(seconds(35)));
    }

    #[test]
    fn a_stop_wins_when_the_service_starts_in_the_same_step() {
        let stop = Stop::new();
        let deadline = Instant::now() + Timing::default().connect;
        assert_eq!(check_opening(&stop, true, None, deadline), Ok(true));
        stop.stop();
        assert_eq!(check_opening(&stop, true, None, deadline), Err(ModelError::Ended));
    }
}
