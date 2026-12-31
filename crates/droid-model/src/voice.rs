//! Run an audio-only provider on a call thread. The runner owns the device, including its
//! 48 kHz microphone and speaker. Only 16 kHz mono PCM, instructions and the hangup tool cross
//! the provider boundary. There is no camera, panel or saved conversation on that side.

use std::collections::VecDeque;
use std::io;
use std::path::Path;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use portos_voice::{Error, Event, Input, Provider, Session};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use crate::greeting::{Greeting, Verdict};
use crate::microphone::Microphone;
use crate::{CallSetup, CallState, EndKind, Ended, Model, ModelCall, ModelError, Stop, Timing};

const TICK: Duration = Duration::from_millis(20);
const FRAME: usize = 960;
const _: () = assert!(portos_voice::SAMPLE_RATE * 3 == 48_000);

/// A provider factory gets the instructions and tools for one call. Authentication and the
/// choice of voice belong to the host, as does the model's stable runtime name.
pub struct VoiceModel<P> {
    name: &'static str,
    provider: Box<dyn Fn(String, Vec<Value>) -> P + Send + Sync>,
}

impl<P: Provider> VoiceModel<P> {
    pub fn new(name: &'static str, provider: impl Fn(String, Vec<Value>) -> P + Send + Sync + 'static) -> Self {
        Self { name, provider: Box::new(provider) }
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
        true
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
        let provider = (self.provider)(std::mem::take(&mut setup.instructions), vec![end_call()]);
        let (opened, opening) = sync_channel(1);
        let (state, latest) = watch::channel(Status::default());
        let run = move || {
            let result =
                tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|_| Error::Disconnected).and_then(|rt| {
                    // The transport's trace includes entire frames. Never put those in a run's log.
                    let result = tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || {
                        rt.block_on(talk(provider, setup, &opened, &state))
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
        match opening.recv().unwrap_or(Err(ModelError::Ended)) {
            Ok(input) => Ok(Box::new(Call { input, state: latest, stop, thread: Some(thread) })),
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
    state: watch::Receiver<Status>,
    stop: Stop,
    thread: Option<JoinHandle<()>>,
}

impl ModelCall for Call {
    fn say(&self, text: &str) -> Result<(), ModelError> {
        let status = self.state.borrow();
        if self.stop.is_stopped() || status.hanging_up || status.call.ended.is_some() {
            return Err(ModelError::Ended);
        }
        if text.trim().is_empty() || text.len() > portos_voice::MAX_TEXT_BYTES {
            return Err(ModelError::Setup("Invalid voice input".into()));
        }
        self.input.try_send(Input::Text(text.into())).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => ModelError::Unavailable("The call is behind".into()),
            mpsc::error::TrySendError::Closed(_) => ModelError::Ended,
        })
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

    fn play(&mut self, now: Instant, setup: &mut CallSetup) {
        let frame: Vec<_> = self.queued.drain(..FRAME.min(self.queued.len())).collect();
        let left = setup.speaker.as_mut().map_or(Duration::ZERO, |speaker| speaker(&frame));
        self.through = Some(now + left);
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

async fn talk(provider: impl Provider, mut setup: CallSetup, opened: &Opened, state: &watch::Sender<Status>) -> Result<Ended, Error> {
    let timing = Timing::default();
    let mut session = Session::start(provider);
    if !ready(&mut session, &setup.stop, timing.connect).await? {
        let _ = opened.send(Err(ModelError::Ended));
        return Ok(hung_up());
    }
    let mut clock = tokio::time::interval(TICK);
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let input = session.input.clone();
    // The provider may have sent end_call just before closing. Let Session::next drain its
    // events and report the terminal error rather than losing the note on a microphone write.
    let send = |message| match input.try_send(message) {
        Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => Ok(()),
        Err(mpsc::error::TrySendError::Full(_)) => Err(Error::Backpressure),
    };
    let mut greeting = Greeting::new(setup.greeting.take());
    send(Input::Text(greeting.prompt()))?;
    let _ = opened.send(Ok(session.input.clone()));
    let mut microphone = Microphone::new(setup.hears.take(), Instant::now());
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
                Event::Clear => {
                    if let Some(cut) = playback.clear(Instant::now()) {
                        send(cut)?;
                    }
                }
                Event::Speech(on) => {
                    speaking = on;
                    state.send_modify(|s| s.call.speech += 1);
                }
                Event::TranscriptDelta(text) => greeting.said(&text),
                Event::Transcript { assistant, text } => {
                    if assistant { greeting.said(&text); }
                    state.send_modify(|s| s.call.speech += 1);
                }
                Event::ToolCall { id, name, arguments } => {
                    if name == "end_call" {
                        state.send_modify(|s| s.hanging_up = true);
                        goodbye = Some(Instant::now());
                        if let Some(mut tell) = setup.end_call.take() {
                            tell(arguments["note"].as_str().unwrap_or_default().trim().chars().take(500).collect());
                        }
                        let _ = send(Input::ToolResult { id, output: json!({"ok":true}), respond: false });
                    } else {
                        send(Input::ToolResult { id, output: json!({"error":"unknown tool"}), respond: true })?;
                    }
                }
            },
            _ = clock.tick() => {
                if setup.stop.is_stopped() {
                    return Ok(hung_up());
                }
                let now = Instant::now();
                let playing = !playback.queued.is_empty();
                if playing {
                    playback.play(now, &mut setup);
                    greeting.spoke();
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
                if !playing && quiet.is_some_and(|since| since >= timing.quiet) {
                    match greeting.finished() {
                        Verdict::Fine => {}
                        Verdict::Ask(text) => send(Input::Text(text))?,
                        Verdict::Refuse => return Ok(Ended { why: EndKind::Refused, reason: "Missing automated assistant greeting".into() }),
                    }
                }
                let mut sent = Ok(());
                microphone.frames(now, quiet.is_some_and(|since| since < timing.echo), |frame| {
                    let pcm = frame.as_chunks::<3>().0.iter().flat_map(|&[a,b,c]| mean(a,b,c).to_le_bytes()).collect();
                    if sent.is_ok() {
                        sent = send(Input::Audio(pcm));
                    }
                });
                sent?;
            }
        }
    }
}

fn hung_up() -> Ended {
    Ended { why: EndKind::HungUp, reason: "hangup".into() }
}
