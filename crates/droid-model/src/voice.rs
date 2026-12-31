//! Run a voice provider on a call thread. The runner owns the device, including its
//! 48 kHz microphone and speaker. Only the optional background agent gets host-authorized
//! tools. Camera frames never cross the voice socket.

use std::collections::VecDeque;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use portos_voice::{Error, Event, Input, Provider, Session};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use crate::delegate::{self, Background, Delegate, VoiceTools};
use crate::greeting::{Greeting, Verdict, identifies_assistant};
use crate::microphone::Microphone;
use crate::{CallSetup, CallState, EndKind, Ended, Model, ModelCall, ModelError, Stop, Timing};

const TICK: Duration = Duration::from_millis(20);
const FRAME: usize = 960;
const _: () = assert!(portos_voice::SAMPLE_RATE * 3 == 48_000);

/// A provider factory gets the instructions and tools for one call. Authentication and the
/// choice of voice belong to the host, as does the model's stable runtime name.
pub struct VoiceModel<P> {
    name: &'static str,
    delegate: Option<Delegate>,
    provider: Box<dyn Fn(String, Vec<Value>) -> P + Send + Sync>,
}

impl<P: Provider> VoiceModel<P> {
    pub fn new(name: &'static str, provider: impl Fn(String, Vec<Value>) -> P + Send + Sync + 'static) -> Self {
        Self { name, provider: Box::new(provider), delegate: None }
    }

    /// Opt into a background agent on this model. The host must also give the call a device.
    #[must_use]
    pub fn with_agent<F>(mut self, run: impl Fn(String, VoiceTools) -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = Result<String, Error>> + Send + 'static,
    {
        self.delegate = Some(Arc::new(move |task, tools| Box::pin(run(task, tools))));
        self
    }
}

fn end_call() -> Value {
    json!({
        "type": "function", "name": "end_call",
        "description": "After saying goodbye, end this call. Optionally leave a short note for the owner.",
        "parameters": {"type":"object", "properties":{"note":{"type":"string","maxLength":500}}, "additionalProperties":false}
    })
}

impl<P: Provider> Model for VoiceModel<P> {
    fn runtime(&self) -> &'static str {
        self.name
    }

    fn calls_again(&self) -> bool {
        false
    }

    fn audio_only(&self) -> bool {
        self.delegate.is_none()
    }

    fn voice_agent(&self) -> bool {
        self.delegate.is_some()
    }

    fn max_text_bytes(&self) -> usize {
        portos_voice::MAX_TEXT_BYTES
    }

    fn export(&self, _: &Path) -> io::Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn import(&self, _: &Path, _: &[u8]) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::InvalidData, "Voice calls have no saved conversation"))
    }

    fn start(&self, mut setup: CallSetup) -> Result<Box<dyn ModelCall>, ModelError> {
        let stop = setup.stop.clone();
        if stop.is_stopped() {
            return Err(ModelError::Ended);
        }
        let mut tools = vec![end_call()];
        let background = match (&self.delegate, &setup.voice_device) {
            (Some(delegate), Some(device)) => {
                tools.extend(delegate::functions());
                Some(Background::new(Arc::clone(device), Arc::clone(delegate)))
            }
            (Some(_), None) => return Err(ModelError::Setup("No device for the voice agent".into())),
            (None, _) => None,
        };
        let handoff = background.as_ref().map(|agent| Arc::clone(&agent.handoff));
        let provider = (self.provider)(std::mem::take(&mut setup.instructions), tools);
        let (opened, opening) = sync_channel(1);
        let (state, latest) = watch::channel(Status::default());
        let run = move || {
            let result =
                tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|_| Error::Disconnected).and_then(|rt| {
                    // The transport's trace includes entire frames. Never put those in a run's log.
                    let result = tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || {
                        rt.block_on(talk(provider, setup, background, &opened, &state))
                    });
                    rt.shutdown_background();
                    result
                });
            let end = match result {
                Ok(why) => why,
                Err(e) => {
                    let refused = matches!(
                        e,
                        Error::Credential
                            | Error::Rejected
                            | Error::PlanRefused
                            | Error::ClientRefused
                            | Error::SignInExpired
                            | Error::SignInDenied
                            | Error::CredentialChanged
                            | Error::AccountStore
                            | Error::Settings
                            | Error::Refused
                    );
                    let error = if refused { ModelError::Refused(e.to_string()) } else { ModelError::OutcomeUnknown(e.to_string()) };
                    let _ = opened.send(Err(error));
                    Ended { why: if refused { EndKind::Refused } else { EndKind::Lost }, reason: e.to_string() }
                }
            };
            state.send_modify(|s| s.call.ended = Some(end));
        };
        let thread = std::thread::Builder::new().name("droid-voice".into()).spawn(run).map_err(|e| ModelError::Setup(e.to_string()))?;
        let result = opening.recv().unwrap_or(Err(ModelError::Ended));
        match result.and_then(|input| if stop.is_stopped() { Err(ModelError::Ended) } else { Ok(input) }) {
            Ok(input) => Ok(Box::new(Call { input, state: latest, stop, thread: Some(thread), handoff })),
            Err(e) => {
                let _ = thread.join();
                Err(e)
            }
        }
    }
}

#[derive(Default)]
struct Status {
    call: CallState,
    hanging_up: bool,
}

struct Call {
    input: mpsc::Sender<Input>,
    handoff: Option<Arc<std::sync::Mutex<portos_voice::Handoff>>>,
    state: watch::Receiver<Status>,
    stop: Stop,
    thread: Option<JoinHandle<()>>,
}

impl ModelCall for Call {
    fn say(&self, text: &str) -> Result<(), ModelError> {
        self.say_with_origin(text, Some(Instant::now()))
    }

    fn say_with_origin(&self, text: &str, requested: Option<Instant>) -> Result<(), ModelError> {
        let status = self.state.borrow();
        if self.stop.is_stopped() || status.hanging_up || status.call.ended.is_some() {
            return Err(ModelError::Ended);
        }
        if text.trim().is_empty() || text.len() > portos_voice::MAX_TEXT_BYTES {
            return Err(ModelError::Setup("Invalid voice input".into()));
        }
        let slot = self.input.try_reserve().map_err(|e| match e {
            mpsc::error::TrySendError::Full(()) => ModelError::Unavailable("The call is behind".into()),
            mpsc::error::TrySendError::Closed(()) => ModelError::Ended,
        })?;
        // Record only accepted requests, before their response can arrive.
        // Disclosure and status lines have no user origin.
        if let (Some(handoff), Some(at)) = (&self.handoff, requested) {
            handoff.lock().unwrap_or_else(std::sync::PoisonError::into_inner).typed(at, text);
        }
        slot.send(Input::Text { text: text.into(), requested });
        Ok(())
    }

    fn state(&self) -> CallState {
        let gone = self.state.has_changed().is_err();
        let mut state = self.state.borrow().call.clone();
        if state.ended.is_none() && gone {
            state.ended = Some(Ended { why: EndKind::Lost, reason: "The voice thread ended".into() });
        }
        state
    }

    fn end(self: Box<Self>) {}
}

impl Drop for Call {
    fn drop(&mut self) {
        self.stop.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Queue short frames, as the provider can produce speech much faster than the device plays it.
#[derive(Default)]
struct Playback {
    permit: Option<u64>,
    item: Option<String>,
    samples: usize,
    queued: VecDeque<i16>,
    previous: Option<i16>,
    through: Option<Instant>,
}

impl Playback {
    fn push(&mut self, item: Option<String>, pcm: &[u8]) -> Result<(), Error> {
        let (pairs, trailing) = pcm.as_chunks::<2>();
        if pairs.is_empty() || !trailing.is_empty() {
            return Err(Error::Protocol);
        }
        // Three output samples per 16-bit input sample, at most thirty seconds waiting.
        if self.queued.len() + 3 * pairs.len() > 30 * 48_000 {
            return Err(Error::Backpressure);
        }
        if self.item != item {
            self.item = item;
            self.samples = 0;
            self.previous = None;
        }
        self.samples += 3 * pairs.len();
        for &pair in pairs {
            let sample = i16::from_le_bytes(pair);
            let previous = self.previous.replace(sample).unwrap_or(sample);
            self.queued.extend([mean(previous, previous, sample), mean(previous, sample, sample), sample]);
        }
        Ok(())
    }

    /// The server may have finished already. Subtract both our queue and the speaker's lead.
    fn clear(&mut self, now: Instant) -> Option<Input> {
        let old = std::mem::take(self);
        let left = old.through.map_or(Duration::ZERO, |at| at.saturating_duration_since(now));
        if old.queued.is_empty() && left.is_zero() {
            return None;
        }
        let sent = old.samples.saturating_sub(old.queued.len()) / 48;
        let played_ms = u64::try_from((sent as u128).saturating_sub(left.as_millis())).unwrap_or_default();
        Some(Input::Truncate { item: old.item?, played_ms })
    }

    fn interrupt(
        &mut self,
        setup: &CallSetup,
        background: &mut Option<Background>,
        state: &watch::Sender<Status>,
        send: impl Fn(Input) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if let Some(device) = &setup.voice_device {
            device.clear_audio();
        }
        if let Some(cancelled) = background.as_mut().and_then(Background::interrupt) {
            send(cancelled)?;
            state.send_modify(|s| s.call.thinking = false);
        }
        if let Some(cut) = self.clear(Instant::now()) {
            send(cut)?;
        }
        Ok(())
    }

    /// Discard old speech even if the person has already handed control back.
    fn paused(&mut self, now: Instant, setup: &CallSetup, send: impl Fn(Input) -> Result<(), Error>) -> Result<bool, Error> {
        let Some(device) = &setup.voice_device else { return Ok(false) };
        let permit = device.permit();
        if (permit.is_none() || self.permit.is_some() && self.permit != permit)
            && let Some(cut) = self.clear(now)
        {
            send(cut)?;
        }
        self.permit = permit;
        Ok(permit.is_none())
    }

    /// None means the speaker rejected a frame. Silence is not evidence
    /// that the device played a disclosure.
    fn play(&mut self, now: Instant, setup: &mut CallSetup) -> Option<bool> {
        if self.queued.is_empty() {
            return Some(false);
        }
        let frame: Vec<_> = self.queued.drain(..FRAME.min(self.queued.len())).collect();
        let left = setup.speaker.as_mut()?(&frame)?;
        let through = now + left;
        self.through = Some(self.through.map_or(through, |at| at.max(through)));
        Some(frame.iter().any(|s| s.unsigned_abs() >= 100))
    }
}

fn mean(a: i16, b: i16, c: i16) -> i16 {
    i16::try_from((i32::from(a) + i32::from(b) + i32::from(c)) / 3).unwrap_or_default()
}

type Opened = SyncSender<Result<mpsc::Sender<Input>, ModelError>>;

async fn ready(session: &mut Session, stop: &Stop, within: Duration) -> Result<bool, Error> {
    let mut clock = tokio::time::interval(TICK);
    let deadline = Instant::now() + within;
    loop {
        tokio::select! {
            event = session.next() => match event? {
                Event::Ready => return Ok(!stop.is_stopped()),
                _ => return Err(Error::Protocol),
            },
            _ = clock.tick() => {
                if stop.is_stopped() {
                    return Ok(false);
                }
                if Instant::now() >= deadline {
                    return Err(Error::Timeout);
                }
            }
        }
    }
}

fn enqueue(input: &mpsc::Sender<Input>, message: Input) -> Result<(), Error> {
    // An end_call may be in flight when the service closes the microphone.
    // Let Session::next drain its remaining events and report the terminal error.
    match input.try_send(message) {
        Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => Ok(()),
        Err(mpsc::error::TrySendError::Full(_)) => Err(Error::Backpressure),
    }
}

fn listen(microphone: &mut Microphone, now: Instant, muted: bool, send: impl Fn(Input) -> Result<(), Error>) -> Result<(), Error> {
    let mut sent = Ok(());
    microphone.frames(now, muted, |frame| {
        if sent.is_ok() {
            let pcm = frame.as_chunks::<3>().0.iter().flat_map(|&[a, b, c]| mean(a, b, c).to_le_bytes()).collect();
            sent = send(Input::Audio(pcm));
        }
    });
    sent
}

fn hangup(
    background: &mut Option<Background>,
    setup: &mut CallSetup,
    state: &watch::Sender<Status>,
    id: String,
    arguments: &Value,
) -> Input {
    if let Some(agent) = background {
        let _ = agent.stop();
    }
    state.send_modify(|s| {
        s.hanging_up = true;
        s.call.thinking = false;
    });
    if let Some(mut tell) = setup.end_call.take() {
        tell(arguments["note"].as_str().unwrap_or_default().trim().chars().take(500).collect());
    }
    Input::ToolResult { id, output: json!({"ok":true}), respond: false }
}

/// The final transcript and every audible frame of the introduction must
/// belong to one provider item. The order of arrival is immaterial.
fn matches_intro(current: &mut Option<String>, prior: Option<&str>, item: Option<&str>) -> bool {
    let Some(id) = item.filter(|id| !id.is_empty() && id.len() <= 256) else { return false };
    Some(id) != prior && current.get_or_insert_with(|| id.to_owned()) == id
}

/// The host may lose the device or cancel while it checks the last outgoing
/// frame. A quick handback has a new permit and needs a fresh introduction.
fn greeting_status(device: &dyn crate::VoiceDevice, permit: u64, stop: &Stop) -> Option<bool> {
    let drained = device.greeting_drained()?;
    (device.permit() == Some(permit) && !stop.is_stopped()).then_some(drained)
}

/// No microphone, visitor tasks, viewers or device tools while this is in
/// progress. The RTC writer must drain the greeting on the device itself.
async fn disclose(session: &mut Session, setup: &mut CallSetup, timing: &Timing) -> Result<bool, Error> {
    let Some(device) = setup.voice_device.clone() else { return Ok(false) };
    let Some(permit) = device.permit() else { return Ok(false) };
    let mut clock = tokio::time::interval(TICK);
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let deadline = Instant::now() + timing.connect;
    let mut greeting = Greeting::for_visit(setup.greeting.take());
    let mut item_id = None;
    let mut prior_item = None;
    enqueue(&session.input, Input::Text { text: greeting.prompt(), requested: None })?;
    let mut playback = Playback::default();
    let mut audible = false;
    let mut completed = false;
    loop {
        tokio::select! {
            event = session.next() => match event? {
                Event::Ready => return Err(Error::Protocol),
                Event::Reconnecting(_) => return Err(Error::Disconnected),
                Event::AudioCompleted { item } => {
                    if completed || item_id.as_ref() != Some(&item) { return Ok(false); }
                    completed = true;
                }
                Event::Audio { item, pcm } => {
                    if completed || !matches_intro(&mut item_id, prior_item.as_deref(), item.as_deref()) { return Ok(false) }
                    playback.push(item, &pcm)?;
                }
                Event::Transcript { item, assistant: true, text } => {
                    if completed || !matches_intro(&mut item_id, prior_item.as_deref(), item.as_deref()) || !identifies_assistant(&text) {
                        return Ok(false);
                    }
                    greeting.said(&text);
                }
                Event::ToolCall { id, .. } => enqueue(&session.input, Input::ToolResult {
                    id, output: json!({"error":"Wait for the automated assistant greeting to finish."}), respond: false,
                })?,
                Event::Clear => return Ok(false),
                Event::TranscriptDelta(_) | Event::Transcript { .. } | Event::SpeechStarted { .. } | Event::SpeechStopped => {}
            },
            _ = clock.tick() => {
                let now = Instant::now();
                if setup.stop.is_stopped() || now >= deadline || device.permit() != Some(permit) {
                    return Ok(false);
                }
                let Some(played) = playback.play(now, setup) else { return Ok(false) };
                if played {
                    audible = true;
                    greeting.spoke();
                }
                if !completed || !playback.queued.is_empty() || playback.through.is_none_or(|end| now < end) {
                    continue;
                }
                if audible && greeting.disclosed() {
                    match greeting_status(device.as_ref(), permit, &setup.stop) {
                        Some(true) => return Ok(true),
                        Some(false) => continue,
                        None => return Ok(false),
                    }
                }
                if playback.through.is_some_and(|end| now.duration_since(end) >= timing.quiet) {
                    match greeting.finished() {
                        Verdict::Ask(text) => {
                            enqueue(&session.input, Input::Text {text, requested: None})?;
                            prior_item = item_id.take();
                            playback = Playback::default();
                            audible = false;
                            completed = false;
                        }
                        Verdict::Refuse | Verdict::Fine => return Ok(false),
                    }
                }
            }
        }
    }
}

fn open_after_disclosure(setup: &mut CallSetup, background: Option<&mut Background>, opened: &Opened, session: &Session) -> Microphone {
    if let Some(agent) = background {
        agent.disclosed();
    }
    let mut microphone = Microphone::new(setup.hears.take(), Instant::now());
    // Throw away every sample that arrived before confirmed disclosure.
    microphone.frames(Instant::now(), true, |_| {});
    let _ = opened.send(Ok(session.input.clone()));
    microphone
}

async fn talk(
    provider: impl Provider,
    mut setup: CallSetup,
    mut background: Option<Background>,
    opened: &Opened,
    state: &watch::Sender<Status>,
) -> Result<Ended, Error> {
    let timing = Timing::default();
    let mut session = Session::start(provider);
    if !ready(&mut session, &setup.stop, timing.connect).await? {
        let _ = opened.send(Err(ModelError::Ended));
        return Ok(hung_up());
    }
    if !disclose(&mut session, &mut setup, &timing).await? {
        let why = "The automated assistant greeting could not be confirmed on the device speaker";
        let _ = opened.send(Err(if setup.stop.is_stopped() { ModelError::Ended } else { ModelError::Refused(why.into()) }));
        return Ok(Ended { why: EndKind::Refused, reason: why.into() });
    }
    let mut clock = tokio::time::interval(TICK);
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let input = session.input.clone();
    let send = |message| enqueue(&input, message);
    let mut microphone = open_after_disclosure(&mut setup, background.as_mut(), opened, &session);
    let mut playback = Playback::default();
    let mut speaking = false;
    let mut goodbye = None;
    loop {
        tokio::select! {
            event = session.next(), if goodbye.is_none() => match event? {
                Event::Ready => return Err(Error::Protocol),
                // A visit must not reconnect after the connection is lost.
                Event::Reconnecting(_) => return Err(Error::Disconnected),
                Event::Audio { item, pcm } => playback.push(item, &pcm)?,
                Event::Clear => playback.interrupt(&setup, &mut background, state, send)?,
                Event::SpeechStopped => {
                    speaking = false;
                    state.send_modify(|s| s.call.speech += 1);
                }
                Event::SpeechStarted { at, item } => {
                    speaking = true;
                    if let Some(cancelled) = background.as_mut().and_then(|agent| agent.spoken(at, item.as_deref())) {
                        send(cancelled)?;
                        state.send_modify(|s| s.call.thinking = false);
                    }
                    state.send_modify(|s| s.call.speech += 1);
                }
                Event::AudioCompleted { .. } | Event::TranscriptDelta(_) => {}
                Event::Transcript { item, assistant, text } => {
                    if let Some(agent) = &mut background {
                        agent.transcript(item.as_deref(), assistant, &text);
                    }
                    state.send_modify(|s| s.call.speech += 1);
                }
                Event::ToolCall { id, name, arguments, started } => {
                    if name == "end_call" {
                        goodbye = Some(Instant::now());
                        let _ = send(hangup(&mut background, &mut setup, state, id, &arguments));
                    } else {
                        let was_busy = background.as_ref().is_some_and(Background::busy);
                        Background::handle(&mut background, id, &name, &arguments, started, send)?;
                        state.send_modify(|s| {
                            s.call.thinking = background.as_ref().is_some_and(Background::busy);
                            s.call.actions += u64::from(!was_busy && s.call.thinking);
                        });
                    }
                }
            },
            reply = Background::next(&mut background) => {
                state.send_modify(|s| s.call.thinking = false);
                send(reply)?;
            }
            _ = clock.tick() => {
                if let Some(agent) = &mut background && agent.invalidated() && let Some(cancelled) = agent.cancel() {
                    send(cancelled)?;
                    state.send_modify(|s| s.call.thinking = false);
                }
                if setup.stop.is_stopped() {
                    return Ok(hung_up());
                }
                let now = Instant::now();
                let paused = playback.paused(now, &setup, send)?;
                let playing = !playback.queued.is_empty();
                if playback.play(now, &mut setup).is_none() {
                    if let Some(agent) = &mut background {
                        let _ = agent.stop();
                    }
                    return Err(Error::Refused);
                }
                if playing || speaking {
                    state.send_modify(|s| s.call.speech += 1);
                }
                let quiet = playback.through.map(|at| now.saturating_duration_since(at));
                if let Some(at) = goodbye {
                    if now.duration_since(at) >= timing.goodbye || (!playing && now > playback.through.unwrap_or(at)) {
                        return Ok(hung_up());
                    }
                    continue;
                }
                // With motion enabled the visitor must be able to interrupt
                // even during the agent's own speech. Use the RTC echo canceller.
                let duplex = setup.voice_device.as_ref().is_some_and(|d| d.duplex());
                listen(&mut microphone, now, paused || !duplex && quiet.is_some_and(|since| since < timing.echo), send)?;
                if let Some(device) = &setup.voice_device {
                    device.listening(if input.is_closed() { None } else { microphone.heard });
                }
            }
        }
    }
}

fn hung_up() -> Ended {
    Ended { why: EndKind::HungUp, reason: "hangup".into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Speaker {
        on_drain: Option<Stop>,
        permit: u64,
    }

    impl crate::VoiceDevice for Speaker {
        fn permit(&self) -> Option<u64> {
            Some(self.permit)
        }

        fn clear_audio(&self) {}

        fn greeting_drained(&self) -> Option<bool> {
            if let Some(stop) = &self.on_drain {
                stop.stop();
            }
            Some(true)
        }
    }

    #[test]
    fn the_device_must_still_be_available_when_the_introduction_finishes() {
        let stop = Stop::new();
        let device = Speaker { on_drain: None, permit: 2 };
        assert_eq!(greeting_status(&device, 2, &stop), Some(true));
        assert_eq!(greeting_status(&device, 1, &stop), None);
        let interrupted = Speaker { on_drain: Some(stop.clone()), ..device };
        assert_eq!(greeting_status(&interrupted, 2, &stop), None);
    }
}
