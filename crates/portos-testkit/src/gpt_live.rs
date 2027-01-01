//! A fake `OpenAI` Live service on loopback, for a `GptLiveModel` and whatever drives one.
//!
//! [`FakeLive::placer`] stands in for the Port OS API: it takes an offer and answers it with a real
//! WebRTC peer on 127.0.0.1. After that the test plays the model and the visitor, at any time and from
//! any thread:
//!
//! ```no_run
//! # use std::{net::Ipv4Addr, time::Duration};
//! # use droid_model::{GptLiveModel, UdpPath};
//! # use portos_testkit::gpt_live::FakeLive;
//! let live = FakeLive::new();
//! let model = GptLiveModel::new(Box::new(|| Ok(Box::new(UdpPath::bind(Ipv4Addr::LOCALHOST.into())?))), live.placer());
//! // ... model.start(setup) ...
//! live.say("Hello, I am an automated assistant.", Duration::from_secs(1));
//! live.wait_for("the microphone to be heard", |live| live.heard().last().is_some_and(|h| h.loud()));
//! live.visitor_says("Bye!");
//! live.end_call("Said hello");
//! ```
//!
//! What the test tells it to do goes to the call that is open, or waits for the next one. It answers
//! `session.close` as the service does, and nothing else by itself. Dropping it ends its call and joins
//! its threads.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::VecDeque;
use std::net::Ipv4Addr;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use droid_model::{ModelError, PlaceCall, PlacedCall, UdpPath};
use serde_json::{Value, json};
use skydive_rtc::{Answerer, AnswererSession, AudioChunk, VideoFrame};

/// When every call ends at the latest, unless [`FakeLive::set_ends_at`] says otherwise.
pub const ENDS_AT: &str = "2099-01-01T00:00:00Z";
/// One frame of sound: 20 ms at 48 kHz.
const FRAME: usize = 960;
const FRAME_TIME: Duration = Duration::from_millis(20);
/// How often the fake looks at everything.
const TICK: Duration = Duration::from_millis(2);
/// How long [`FakeLive::wait_for`] waits.
const LIMIT: Duration = Duration::from_secs(30);

/// What the fake does with the next calls.
#[derive(Debug, Clone, Default)]
pub enum Answer {
    /// Answers and starts the session.
    #[default]
    Start,
    /// Doesn't take the call: `place` returns this. Also for an API that gave no answer in time
    /// ([`ModelError::OutcomeUnknown`]).
    Refuse(ModelError),
    /// Answers, but nobody is where the answer says.
    Nowhere,
    /// Answers and connects, but never sends `session.started`.
    NotStarted,
    /// Gives this in place of an answer.
    Garbage(String),
}

/// A picture that arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Picture {
    pub at: Instant,
    pub width: u32,
    pub height: u32,
    /// The colour in the middle.
    pub rgb: [u8; 3],
}

/// 20 ms of sound that arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Heard {
    pub at: Instant,
    /// The loudest sample.
    pub peak: u16,
}

impl Heard {
    /// Not silence. The codec turns silence into silence, or nearly.
    #[must_use]
    pub fn loud(self) -> bool {
        self.peak > 300
    }
}

/// A message from the client.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientEvent {
    pub at: Instant,
    pub body: Value,
}

/// Something for the model to say.
struct Speech {
    /// Frames of sound left.
    frames: usize,
    /// Each piece of the transcript, and with how many frames left it goes.
    words: VecDeque<(usize, String)>,
}

#[derive(Default)]
#[allow(clippy::struct_excessive_bools)] // what a test may ask for at any time, not a state machine
struct State {
    answer: Answer,
    ends_at: Option<String>,
    /// What `session.closed` says that the session is billed for.
    billed: Option<u64>,
    offers: usize,
    /// Events for the client, sent once the session has started.
    outbox: VecDeque<Value>,
    speech: VecDeque<Speech>,
    /// Let the connection go once the outbox is empty.
    drop: bool,
    ignores_close: bool,
    stop: bool,
    pictures: Vec<Picture>,
    heard: Vec<Heard>,
    events: Vec<ClientEvent>,
    connected: bool,
    /// The newest call's thread.
    call: Option<JoinHandle<()>>,
}

type Board = Arc<Mutex<State>>;

fn lock(board: &Board) -> MutexGuard<'_, State> {
    board.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The fake service: one call at a time, and a test that plays both the model and the visitor.
pub struct FakeLive {
    board: Board,
}

impl Default for FakeLive {
    fn default() -> Self {
        Self::new()
    }
}

/// Before the call, or at any time.
impl FakeLive {
    #[must_use]
    pub fn new() -> FakeLive {
        FakeLive { board: Board::default() }
    }

    /// Places calls with this service, as the API would. Another call ends the one before it.
    #[must_use]
    pub fn placer(&self) -> Arc<dyn PlaceCall> {
        Arc::new(Placer(Arc::clone(&self.board)))
    }

    /// What happens to calls placed from now on.
    pub fn answer_with(&self, answer: Answer) {
        lock(&self.board).answer = answer;
    }

    /// The end of the call that placing one from now on returns ([`ENDS_AT`]).
    pub fn set_ends_at(&self, time: &str) {
        lock(&self.board).ends_at = Some(time.to_owned());
    }

    /// The seconds that a session is billed for when it ends from now on. Without it the service doesn't tell.
    pub fn set_billed(&self, seconds: u64) {
        lock(&self.board).billed = Some(seconds);
    }

    /// Whether `session.close` gets no answer from now on.
    pub fn ignore_close(&self, ignore: bool) {
        lock(&self.board).ignores_close = ignore;
    }
}

/// What the model and the service do.
impl FakeLive {
    /// The model speaks: a tone for `time`, after what it is saying already, and `words` as its
    /// transcript, spread over it word by word. No words: only the tone. No time: only the words.
    pub fn say(&self, words: &str, time: Duration) {
        let frames = usize::try_from(time.as_millis() / FRAME_TIME.as_millis()).unwrap();
        let words: Vec<&str> = words.split_inclusive(' ').filter(|w| !w.is_empty()).collect();
        let count = words.len().max(1);
        let words = words.iter().enumerate().map(|(i, w)| (frames - frames * i / count, (*w).to_owned())).collect();
        lock(&self.board).speech.push_back(Speech { frames, words });
    }

    /// Whether the model still has something to say.
    #[must_use]
    pub fn speaking(&self) -> bool {
        !lock(&self.board).speech.is_empty()
    }

    /// The transcript of something the visitor says.
    pub fn visitor_says(&self, words: &str) {
        self.send(json!({"type": "session.input_transcript.delta", "delta": words, "start_ms": 0, "end_ms": 200}));
    }

    /// The model hangs up with this note. As often as it is called, each time as a call of its own.
    pub fn end_call(&self, note: &str) {
        self.call_function("end_call", &json!({ "note": note }).to_string());
    }

    /// The model calls the function `name`, with `arguments` as text that need not be JSON. Returns the
    /// call's ID.
    #[allow(clippy::must_use_candidate)]
    pub fn call_function(&self, name: &str, arguments: &str) -> String {
        static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let call_id = format!("call_{}", CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        let item = json!({"type": "function_call", "id": "fc_1", "call_id": call_id, "name": name, "arguments": arguments,
            "status": "completed"});
        self.send_nested(&json!({"type": "response.output_item.done", "output_index": 0, "item": item}));
        call_id
    }

    /// Something the model behind the voice does, in the envelope that such events come in.
    pub fn send_nested(&self, event: &Value) {
        self.send(json!({"type": "response.event", "delegation_id": "item_1", "event": event}));
    }

    /// Any event, as it is.
    pub fn send(&self, event: Value) {
        lock(&self.board).outbox.push_back(event);
    }

    /// The service ends the session for `reason` and lets the connection go.
    pub fn close(&self, reason: &str) {
        let mut state = lock(&self.board);
        let event = closed(reason, state.billed);
        state.outbox.push_back(event);
        state.drop = true;
    }

    /// The connection goes without a word about why, after the events that are still to be sent.
    pub fn drop_connection(&self) {
        lock(&self.board).drop = true;
    }
}

/// What the client did. All of it is kept over several calls.
impl FakeLive {
    /// How many calls were placed, the refused ones included.
    #[must_use]
    pub fn calls(&self) -> usize {
        lock(&self.board).offers
    }

    /// Whether a call is connected now.
    #[must_use]
    pub fn connected(&self) -> bool {
        lock(&self.board).connected
    }

    #[must_use]
    pub fn pictures(&self) -> Vec<Picture> {
        lock(&self.board).pictures.clone()
    }

    #[must_use]
    pub fn heard(&self) -> Vec<Heard> {
        lock(&self.board).heard.clone()
    }

    #[must_use]
    pub fn events(&self) -> Vec<ClientEvent> {
        lock(&self.board).events.clone()
    }

    /// The bodies of the client's events of one type.
    #[must_use]
    pub fn events_of(&self, kind: &str) -> Vec<Value> {
        lock(&self.board).events.iter().filter(|e| e.body["type"] == kind).map(|e| e.body.clone()).collect()
    }

    /// The texts that the client told the model, in order.
    #[must_use]
    pub fn instructions(&self) -> Vec<String> {
        self.events_of("session.instructions.append").iter().map(|e| e["content"].as_str().unwrap_or_default().to_owned()).collect()
    }

    /// Waits until `done`.
    ///
    /// # Panics
    /// It isn't after 30 seconds.
    pub fn wait_for(&self, what: &str, mut done: impl FnMut(&FakeLive) -> bool) {
        let deadline = Instant::now() + LIMIT;
        while !done(self) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5)); // a poll interval inside a deadline loop
        }
    }
}

impl Drop for FakeLive {
    fn drop(&mut self) {
        end_call_thread(&self.board);
    }
}

/// Stops the open call, if there is one, and joins its thread.
fn end_call_thread(board: &Board) {
    let thread = {
        let mut state = lock(board);
        state.stop = true;
        state.call.take()
    };
    if let Some(thread) = thread {
        let _ = thread.join();
    }
}

fn closed(reason: &str, billed: Option<u64>) -> Value {
    json!({"type": "session.closed", "reason": reason, "usage": billed.map(|seconds| json!({ "seconds": seconds }))})
}

struct Placer(Board);

impl PlaceCall for Placer {
    fn place(&self, offer_sdp: &str) -> Result<PlacedCall, ModelError> {
        let board = &self.0;
        let (answer, ends_at) = {
            let mut state = lock(board);
            state.offers += 1;
            (state.answer.clone(), state.ends_at.clone().unwrap_or_else(|| ENDS_AT.into()))
        };
        match answer {
            Answer::Refuse(error) => return Err(error),
            Answer::Garbage(answer_sdp) => return Ok(PlacedCall { answer_sdp, ends_at }),
            Answer::Start | Answer::Nowhere | Answer::NotStarted => {}
        }
        end_call_thread(board);
        let (session, answer_sdp) = Answerer::answer(Box::new(UdpPath::bind(Ipv4Addr::LOCALHOST.into()).unwrap()), offer_sdp).unwrap();
        if matches!(answer, Answer::Nowhere) {
            return Ok(PlacedCall { answer_sdp, ends_at });
        }
        let starts = !matches!(answer, Answer::NotStarted);
        let mut state = lock(board);
        (state.stop, state.drop) = (false, false);
        let call = Call::new(session, Arc::clone(board), starts);
        state.call = Some(std::thread::Builder::new().name("fake-live".into()).spawn(move || call.run()).unwrap());
        Ok(PlacedCall { answer_sdp, ends_at })
    }
}

/// One call, on its thread.
struct Call {
    session: AnswererSession,
    board: Board,
    frames: Receiver<VideoFrame>,
    sound: Receiver<AudioChunk>,
    texts: Receiver<String>,
    /// `session.started` is still to be sent.
    starts: bool,
    started: bool,
    next_frame: Instant,
    samples: u32,
}

impl Call {
    fn new(session: AnswererSession, board: Board, starts: bool) -> Call {
        let (frames, sound, texts) = (session.frames(), session.audio(), session.texts());
        Call { session, board, frames, sound, texts, starts, started: false, next_frame: Instant::now(), samples: 0 }
    }

    fn run(mut self) {
        while !self.session.gone() && self.step() {
            std::thread::sleep(TICK); // pacing, not a wait for state
        }
        // Lets the connection go before the test is told that it has.
        let board = Arc::clone(&self.board);
        drop(self);
        lock(&board).connected = false;
    }

    /// False once the call is to end.
    fn step(&mut self) -> bool {
        self.record();
        let board = Arc::clone(&self.board);
        let mut state = lock(&board);
        if state.stop {
            return false;
        }
        state.connected = self.session.connected();
        if !self.session.channel_open() {
            return true;
        }
        if self.starts {
            self.starts = false;
            self.started = true;
            self.session.send_text(json!({"type": "session.started", "event_id": "event_1", "session": {"id": "live_1"}}).to_string());
        }
        if self.started {
            for event in state.outbox.drain(..) {
                self.session.send_text(event.to_string());
            }
        }
        if state.drop {
            // What was just queued still goes, before the goodbye.
            return false;
        }
        while self.next_frame <= Instant::now() {
            self.next_frame += FRAME_TIME;
            let tone = self.started && speak(&mut state, &self.session);
            let frame: Vec<i16> = (0..FRAME).map(|_| if tone { self.sample() } else { 0 }).collect();
            self.session.push_audio(&frame);
        }
        true
    }

    /// The next sample of a tone of 440 Hz.
    fn sample(&mut self) -> i16 {
        self.samples = (self.samples + 1) % 48_000;
        #[allow(clippy::cast_possible_truncation)]
        let sample = ((f64::from(self.samples) * 440.0 * std::f64::consts::TAU / 48_000.0).sin() * 8000.0) as i16;
        sample
    }

    fn record(&self) {
        let mut state = lock(&self.board);
        for frame in self.frames.try_iter() {
            let middle = (frame.height / 2 * frame.width + frame.width / 2) as usize * 4;
            let rgb = [frame.rgba[middle], frame.rgba[middle + 1], frame.rgba[middle + 2]];
            state.pictures.push(Picture { at: frame.received, width: frame.width, height: frame.height, rgb });
        }
        for chunk in self.sound.try_iter() {
            let peak = chunk.pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
            state.heard.push(Heard { at: chunk.received, peak });
        }
        for text in self.texts.try_iter() {
            let body: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }));
            if body["type"] == "session.close" && !state.ignores_close {
                let event = closed("close_requested", state.billed);
                state.outbox.push_back(event);
                state.speech.clear();
            }
            state.events.push(ClientEvent { at: Instant::now(), body });
        }
    }
}

/// Says the next 20 ms of what the model has to say. False when it is silent.
fn speak(state: &mut State, session: &AnswererSession) -> bool {
    let Some(speech) = state.speech.front_mut() else { return false };
    while speech.words.front().is_some_and(|(left, _)| *left >= speech.frames) {
        let (_, words) = speech.words.pop_front().unwrap();
        session.send_text(json!({"type": "session.output_transcript.delta", "delta": words, "start_ms": 0, "end_ms": 200}).to_string());
    }
    let sounds = speech.frames > 0;
    if speech.frames <= 1 {
        state.speech.pop_front();
    } else {
        speech.frames -= 1;
    }
    sounds
}
