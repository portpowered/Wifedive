//! GPT-Live behind the model trait, against the fake service on loopback only.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use droid_model::{
    AudioIn, Button, CallSetup, EndKind, Ended, Frame, Frames, GptLiveModel, InputError, InputSink, Key, Model, ModelCall, ModelError,
    PacketPath, PlaceCall, PlacedCall, Size, Stop, Timing, Tokens, UdpPath, Usage,
};
use portos_testkit::gpt_live::{Answer, ENDS_AT, FakeLive, Heard};
use serde_json::json;

const GREETING: &str = "Hello, I am the automated assistant of number seven.";
const MS: Duration = Duration::from_millis(1);
const SECOND: Duration = Duration::from_secs(1);
const TIMING: Timing = Timing {
    connect: Duration::from_secs(20),
    echo: Duration::from_millis(400),
    quiet: Duration::from_millis(600),
    goodbye: Duration::from_secs(2),
    close: Duration::from_millis(500),
};
const SIZE: Size = Size::new(320, 192);

struct NoInput;

impl InputSink for NoInput {
    fn pointer(&mut self, _: u32, _: u32) -> Result<(), InputError> {
        Ok(())
    }
    fn button(&mut self, _: Button, _: bool) -> Result<(), InputError> {
        Ok(())
    }
    fn wheel(&mut self, _: i32, _: i32) -> Result<(), InputError> {
        Ok(())
    }
    fn key(&mut self, _: Key, _: bool) -> Result<(), InputError> {
        Ok(())
    }
    fn text(&mut self, _: &str) -> Result<(), InputError> {
        Ok(())
    }
}

/// A network path that shows whether somebody still has it: a connection's thread does.
struct Counted {
    path: UdpPath,
    _held: Arc<()>,
}

impl PacketPath for Counted {
    fn candidates(&self) -> Vec<skydive_rtc::Candidate> {
        self.path.candidates()
    }
    fn send(&mut self, from: SocketAddr, to: SocketAddr, data: &[u8]) -> io::Result<()> {
        self.path.send(from, to, data)
    }
    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<Option<(SocketAddr, SocketAddr, usize)>> {
        self.path.recv(buf, timeout)
    }
}

/// The fake service, a model that calls it, and the camera's side of the call.
struct Rig {
    live: FakeLive,
    model: GptLiveModel,
    /// Held by the network paths and handlers of calls: alone once nothing of a call is left.
    held: Arc<()>,
    frames: Frames,
    microphone: AudioIn,
    /// The loudest sample of each piece of the model's voice.
    played: Receiver<u16>,
    notes: Receiver<String>,
    setup: Mutex<Option<CallSetup>>,
    stop: Stop,
}

impl Rig {
    fn new() -> Rig {
        Rig::with(TIMING)
    }

    fn with(timing: Timing) -> Rig {
        Rig::with_speaker(timing, Duration::ZERO)
    }

    /// One whose speaker still plays for as long as `behind` when it is given something.
    fn with_speaker(timing: Timing, behind: Duration) -> Rig {
        let live = FakeLive::new();
        let held = Arc::new(());
        let paths = Arc::downgrade(&held);
        let open = move || {
            let path = Counted { path: UdpPath::bind(Ipv4Addr::LOCALHOST.into())?, _held: paths.upgrade().unwrap() };
            Ok(Box::new(path) as Box<dyn PacketPath>)
        };
        let model = GptLiveModel::new(Box::new(open), live.placer()).with_timing(timing);
        let (surface, frames) = droid_model::surface(SIZE);
        let (microphone, samples) = droid_model::audio_in(48_000);
        let (play, played): (Sender<u16>, _) = channel();
        let (tell, notes) = channel();
        let stop = Stop::new();
        let holds = Arc::clone(&held);
        let setup = CallSetup {
            surface,
            hears: Some(samples),
            input: Box::new(NoInput),
            writes: None,
            sent: None,
            speaker: Some(Box::new(move |pcm| {
                // The closure owns it.
                debug_assert!(Arc::strong_count(&holds) > 1);
                let _ = play.send(pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0));
                Some(behind)
            })),
            end_call: Some(Box::new(move |note| drop(tell.send(note)))),
            voice_device: None,
            greeting: Some(GREETING.into()),
            instructions: "not for this model".into(),
            effort: None,
            memory: None,
            stop: stop.clone(),
        };
        Rig { live, model, held, frames, microphone, played, notes, setup: Mutex::new(Some(setup)), stop }
    }

    fn try_start(&self) -> Result<Box<dyn ModelCall>, ModelError> {
        self.model.start(self.setup.lock().unwrap().take().unwrap())
    }

    fn start(&self) -> Box<dyn ModelCall> {
        self.try_start().unwrap()
    }

    /// The error of a call that doesn't open, which leaves nothing behind.
    fn fails(&self) -> ModelError {
        let error = self.try_start().map(drop).unwrap_err();
        self.nothing_is_left();
        error
    }

    /// Threads own the network path and the speaker, and are joined: no waiting.
    fn nothing_is_left(&self) {
        assert_eq!(Arc::strong_count(&self.held), 1, "something of the call is left");
        assert!(!self.frames.wanted());
    }

    /// Paints the camera's picture in one colour.
    fn paint(&self, rgb: [u8; 3]) {
        let pixels = [rgb[0], rgb[1], rgb[2], 255].repeat(SIZE.width as usize * SIZE.height as usize);
        self.frames.push(Frame::Rgba { width: SIZE.width, height: SIZE.height, stride: SIZE.width as usize * 4, pixels: &pixels });
    }

    /// Waits until `done`, with somebody talking loudly at the camera all the while.
    fn talk_until(&self, what: &str, mut done: impl FnMut(&FakeLive) -> bool) {
        let block: Vec<i16> = (0..960).map(|i| (i % 120) * 100).collect();
        let mut due = Instant::now();
        self.live.wait_for(what, |live| {
            while due <= Instant::now() {
                self.microphone.push(&block);
                due += 20 * MS;
            }
            done(live)
        });
    }

    fn ends(&self, call: &dyn ModelCall) -> Ended {
        self.live.wait_for("the call to end", |_| call.state().ended.is_some());
        call.state().ended.unwrap()
    }

    /// The model says the greeting, and says it to the end.
    fn greet(&self) {
        self.live.say(GREETING, 200 * MS);
        self.live.wait_for("the greeting", |live| !live.speaking());
    }
}

fn hung_up() -> Ended {
    Ended { why: EndKind::HungUp, reason: "hangup".into() }
}

fn last_is_loud(live: &FakeLive) -> bool {
    live.heard().last().is_some_and(|h| h.loud())
}

#[test]
fn a_call_shows_the_camera_plays_the_voice_and_ends_cleanly() {
    let rig = Rig::new();
    rig.paint([200, 30, 30]);
    let call = rig.start();
    assert_eq!(call.state().ends_at.as_deref(), Some(ENDS_AT));
    assert_eq!((call.state().speech, call.state().ended), (0, None));
    assert!(rig.frames.wanted());
    let shows = |live: &FakeLive, channel: usize| live.pictures().last().is_some_and(|p| p.rgb[channel] > 150);
    rig.live.wait_for("the first picture", |live| shows(live, 0));
    rig.paint([30, 30, 200]);
    rig.live.wait_for("the next picture", |live| shows(live, 2));
    assert_eq!((rig.live.pictures()[0].width, rig.live.pictures()[0].height), (SIZE.width, SIZE.height));

    rig.live.wait_for("silence from a quiet camera", |live| live.heard().len() > 20);
    assert!(!rig.live.heard().iter().any(|h| h.loud()));
    rig.live.say(GREETING, 400 * MS);
    rig.live.wait_for("the voice to be played", |_| rig.played.try_iter().any(|peak| peak > 4000));
    assert!(call.state().speech > 0);
    rig.live.wait_for("the greeting", |live| !live.speaking());
    call.say("Half a minute is left.").unwrap();
    rig.live.wait_for("the text", |live| !live.instructions().is_empty());
    assert_eq!(rig.live.instructions(), ["Half a minute is left."]);
    assert!(rig.live.events_of("session.instructions.append")[0]["delegation_id"].is_null());
    assert!(rig.live.events_of("session.start").is_empty(), "WebRTC sessions start by themselves");

    let asked = Instant::now();
    call.end();
    assert!(asked.elapsed() < TIMING.close, "the service confirmed the end, so nothing was left to wait for");
    rig.nothing_is_left();
    assert_eq!(rig.live.events_of("session.close").len(), 1);
    rig.live.wait_for("the connection to go", |live| !live.connected());
    assert_eq!(rig.live.calls(), 1);
    assert!(rig.notes.try_recv().is_err());
}

#[test]
fn the_microphone_is_silent_while_the_model_speaks_and_a_while_after() {
    let rig = Rig::new();
    let call = rig.start();
    rig.talk_until("the visitor to be heard", last_is_loud);
    rig.live.say(GREETING, Duration::from_millis(1200));
    rig.talk_until("the microphone to be muted", |live| !last_is_loud(live));
    let muted = Instant::now();
    rig.talk_until("the model to finish", |live| !live.speaking());
    let finished = Instant::now();
    rig.talk_until("the visitor to be heard again", last_is_loud);
    let back = Instant::now();
    // Frames that were on their way are allowed for.
    assert!(back - finished + 60 * MS > TIMING.echo, "back after {:?}", back - finished);
    let while_muted: Vec<Heard> = rig.live.heard().into_iter().filter(|h| h.at > muted && h.at < finished + TIMING.echo / 2).collect();
    assert!(while_muted.len() > 10 && !while_muted.iter().any(|h| h.loud()), "{while_muted:?}");
    call.end();
    rig.nothing_is_left();
}

#[test]
fn a_speaker_that_is_behind_keeps_the_microphone_silent_for_longer() {
    let behind = 600 * MS;
    let rig = Rig::with_speaker(TIMING, behind);
    let call = rig.start();
    rig.talk_until("the visitor to be heard", last_is_loud);
    rig.live.say(GREETING, 400 * MS);
    rig.talk_until("the microphone to be muted", |live| !last_is_loud(live));
    rig.talk_until("the model to finish", |live| !live.speaking());
    let finished = Instant::now();
    rig.talk_until("the visitor to be heard again", last_is_loud);
    let back = finished.elapsed();
    assert!(back + 60 * MS > TIMING.echo + behind, "back after {back:?}");
    call.end();
    rig.nothing_is_left();
}

#[test]
fn hanging_up_leaves_the_note_once_and_waits_for_the_goodbye() {
    let rig = Rig::new();
    let call = rig.start();
    rig.greet();
    rig.live.say("Goodbye!", 700 * MS);
    rig.live.end_call("Turned on the porch light");
    assert_eq!(rig.notes.recv_timeout(Duration::from_secs(10)).unwrap(), "Turned on the porch light");
    assert!(matches!(call.say("go on"), Err(ModelError::Ended)), "it would speak again");
    rig.live.end_call("Another note");
    rig.live.wait_for("the goodbye", |live| {
        assert!(!live.speaking() || call.state().ended.is_none(), "cut off");
        !live.speaking()
    });
    let said = Instant::now();
    assert_eq!(rig.ends(&*call), hung_up());
    assert!(said.elapsed() > TIMING.quiet / 2, "ended {:?} after the goodbye", said.elapsed());
    // The service hears of it without waiting for `end`.
    rig.live.wait_for("the close", |live| !live.events_of("session.close").is_empty());
    call.end();
    rig.nothing_is_left();
    assert!(rig.notes.try_recv().is_err(), "a repeated end_call changes nothing");
    assert!(rig.live.events_of("response.create").is_empty(), "it would speak again");
    assert_eq!(rig.live.instructions(), Vec::<String>::new());
}

#[test]
fn a_goodbye_without_end_is_cut_off_and_a_broken_note_is_empty() {
    let rig = Rig::new();
    let call = rig.start();
    rig.greet();
    rig.live.say("And another thing", Duration::from_secs(60));
    rig.live.call_function("end_call", "{not json");
    assert_eq!(rig.notes.recv_timeout(Duration::from_secs(10)).unwrap(), "");
    let asked = Instant::now();
    assert_eq!(rig.ends(&*call), hung_up());
    assert!(asked.elapsed() > TIMING.goodbye / 2);
    call.end();
    rig.nothing_is_left();
}

#[test]
fn a_model_that_finds_nobody_hangs_up_without_a_word() {
    let rig = Rig::new();
    let call = rig.start();
    rig.live.end_call("Nobody was waiting");
    assert_eq!(rig.ends(&*call), hung_up());
    assert_eq!(rig.notes.try_recv().unwrap(), "Nobody was waiting");
    assert_eq!(call.state().speech, 0);
    call.end();
    assert!(rig.live.instructions().is_empty(), "a model that never spoke is not judged");
}

#[test]
fn a_model_that_says_that_nobody_is_there_is_not_heard() {
    let rig = Rig::new();
    let call = rig.start();
    rig.live.say("Nobody is waiting.", 300 * MS);
    rig.live.end_call("Nobody was waiting");
    assert_eq!(rig.ends(&*call), hung_up(), "nobody judges a greeting after the model has hung up");
    assert!(rig.played.try_iter().all(|peak| peak < 1000), "the porch stays quiet");
    call.end();
    assert!(rig.live.instructions().is_empty(), "it isn't asked to greet anybody");
}

#[test]
fn a_note_said_aloud_while_the_model_hangs_up_is_not_heard() {
    let rig = Rig::new();
    let call = rig.start();
    rig.live.say(GREETING, 200 * MS);
    // The last words come well before the end of the voice, as the service sends them.
    rig.live.say("", 400 * MS);
    // Longer than the pause that ends what it was saying.
    let mut spoke = Instant::now();
    rig.live.wait_for("half a second of quiet", |_| {
        if rig.played.try_iter().any(|peak| peak >= 1000) {
            spoke = Instant::now();
        }
        !rig.live.speaking() && spoke.elapsed() >= 500 * MS
    });
    rig.live.say("", 500 * MS);
    rig.live.end_call("Sam came by");
    assert_eq!(rig.ends(&*call), hung_up());
    assert!(rig.played.try_iter().all(|peak| peak < 1000), "the note is for the owner");
    call.end();
}

#[test]
fn a_connection_that_drops_after_the_model_hung_up_is_no_loss() {
    let rig = Rig::new();
    let call = rig.start();
    rig.live.end_call("Done");
    rig.live.drop_connection();
    assert_eq!(rig.ends(&*call), hung_up());
    assert_eq!(rig.notes.try_recv().unwrap(), "Done");
    call.end();
    rig.nothing_is_left();
}

#[test]
fn a_greeting_without_the_words_is_asked_for_once_more() {
    let rig = Rig::new();
    let call = rig.start();
    rig.live.say("Hi there!", 200 * MS);
    rig.live.wait_for("the question", |live| !live.instructions().is_empty());
    assert!(rig.live.instructions()[0].ends_with(GREETING), "{:?}", rig.live.instructions());
    rig.live.say("Hello. I am the AUTOMATED, assistant of number seven", 200 * MS);
    rig.live.wait_for("the greeting", |live| !live.speaking());
    // What comes later is not judged.
    rig.live.say("What can I do for you?", 200 * MS);
    let mut quiet_since = Instant::now();
    rig.live.wait_for("it to be over for long", |live| {
        if live.speaking() {
            quiet_since = Instant::now();
        }
        quiet_since.elapsed() > TIMING.quiet * 2
    });
    assert_eq!(call.state().ended, None);
    assert_eq!(rig.live.instructions().len(), 1);
    call.end();
}

#[test]
fn a_model_that_will_not_say_what_it_is_ends_the_call() {
    let rig = Rig::new();
    let call = rig.start();
    rig.live.say("I am Marvin", 200 * MS);
    rig.live.wait_for("the question", |live| !live.instructions().is_empty());
    rig.live.say("I am a person called Marvin", 200 * MS);
    let ended = rig.ends(&*call);
    assert_eq!(ended.why, EndKind::Refused);
    assert!(ended.reason.contains("automated assistant") && !ended.reason.contains("Marvin"), "{ended:?}");
    assert!(matches!(call.say("hello"), Err(ModelError::Ended)));
    call.end();
    rig.nothing_is_left();
    assert_eq!((rig.live.instructions().len(), rig.live.calls()), (1, 1));
}

#[test]
fn a_visitor_who_answers_ends_the_greeting() {
    // The model never counts as finished by its silence.
    let rig = Rig::with(Timing { quiet: Duration::from_secs(60), ..TIMING });
    let call = rig.start();
    rig.live.say("Hi there!", 200 * MS);
    rig.live.visitor_says("Hello?");
    rig.live.wait_for("the model to finish", |live| !live.speaking());
    let finished = Instant::now();
    rig.live.wait_for("the question", |live| {
        // Once the microphone is open; before that the words are older than the greeting.
        if live.instructions().is_empty() {
            live.visitor_says("Who is this? ");
        }
        !live.instructions().is_empty()
    });
    assert!(finished.elapsed() > TIMING.echo / 2, "asked after {:?}", finished.elapsed());
    call.end();
}

#[test]
fn usage_is_the_last_total_and_each_response_once_also_after_the_call() {
    let rig = Rig::new();
    let call = rig.start();
    assert_eq!(rig.model.usage(), Usage::default(), "not known yet");
    let used = |seconds: u64| json!({"type": "session.usage.updated", "usage": {"seconds": seconds}});
    let voice = |seconds| Some(Duration::from_secs(seconds));
    rig.live.send(used(15));
    rig.live.send(used(21));
    rig.live.wait_for("the newest total", |_| rig.model.usage().voice == voice(21));
    let response = |id: &str| {
        let usage =
            json!({"input_tokens": 100, "input_tokens_details": {"cached_tokens": 60, "cache_write_tokens": 30}, "output_tokens": 7});
        json!({"type": "response.completed", "response": {"id": id, "usage": usage}})
    };
    for id in ["resp_1", "resp_1", "resp_2"] {
        rig.live.send_nested(&response(id));
    }
    let tokens = |times: u64| Some(Tokens { input: 10 * times, cached_input: 60 * times, cache_write: 30 * times, output: 7 * times });
    rig.live.wait_for("both responses", |_| rig.model.usage().thinking == tokens(2));
    rig.live.set_billed(24);
    call.end();
    assert_eq!(rig.model.usage(), Usage { voice: voice(24), thinking: tokens(2) }, "the service's last word");
}

#[test]
fn speech_of_either_side_is_counted_and_work_is_told() {
    let rig = Rig::new();
    let call = rig.start();
    rig.live.visitor_says("Hello?");
    rig.live.wait_for("the visitor to count", |_| call.state().speech == 1);
    rig.live.say("", 200 * MS);
    rig.live.wait_for("the voice to count", |_| call.state().speech > 5);
    rig.live.send(json!({"type": "session.delegation.created", "delegation": {"id": "item_1", "target": "responses"}}));
    rig.live.wait_for("the work", |_| call.state().thinking);
    rig.live.send_nested(&json!({"type": "response.completed", "response": {"output": []}}));
    rig.live.wait_for("the end of the work", |_| !call.state().thinking);
    call.end();
}

#[test]
fn an_unknown_function_is_answered_and_a_complaint_ends_nothing() {
    let rig = Rig::new();
    let call = rig.start();
    rig.live.send(json!({"type": "error", "error": {"type": "invalid_request_error", "code": "odd", "message": "words"}}));
    let id = rig.live.call_function("open_the_door", "{}");
    rig.live.wait_for("the answer", |live| !live.events_of("response.create").is_empty());
    let item = &rig.live.events_of("response.item.create")[0]["item"];
    assert_eq!((item["type"].as_str(), item["call_id"].as_str()), (Some("function_call_output"), Some(id.as_str())));
    assert!(item["output"].as_str().unwrap().contains("no such function"));
    assert_eq!(call.state().ended, None);
    call.end();
}

#[test]
fn a_long_text_goes_in_pieces() {
    let rig = Rig::new();
    let call = rig.start();
    let text = "The owner wants the parcel behind the shed. ".repeat(60);
    call.say(&text).unwrap();
    let words = text.split_whitespace().count();
    let count = |live: &FakeLive| live.instructions().iter().map(|t| t.split_whitespace().count()).sum::<usize>();
    rig.live.wait_for("all of it", |live| count(live) == words);
    assert!(rig.live.instructions().len() > 1 && rig.live.instructions().iter().all(|t| t.len() <= 1000));
    call.end();
}

/// How a call ends when the service does `last`.
fn ending(last: impl FnOnce(&FakeLive)) -> Ended {
    let rig = Rig::new();
    let call = rig.start();
    last(&rig.live);
    let ended = rig.ends(&*call);
    assert!(matches!(call.say("go on"), Err(ModelError::Ended)));
    call.end();
    rig.nothing_is_left();
    assert_eq!(rig.live.calls(), 1, "never placed again");
    ended
}

#[test]
fn an_ended_call_says_who_ended_it_and_why() {
    let ended = |why, reason: &str| Ended { why, reason: reason.into() };
    assert_eq!(ending(FakeLive::drop_connection), ended(EndKind::Lost, "connection_lost"));
    for (said, why, reason) in [
        ("connection_lost", EndKind::Lost, "connection_lost"),
        ("remote_hangup", EndKind::Lost, "remote_hangup"),
        ("close_requested", EndKind::Lost, "close_requested"),
        ("expired", EndKind::Expired, "expired"),
        ("content", EndKind::Refused, "content"),
        ("words of its own", EndKind::Refused, "closed for an unknown reason"),
    ] {
        assert_eq!(ending(|live| live.close(said)), ended(why, reason), "{said}");
    }
}

#[test]
fn dropping_a_call_ends_it_even_if_the_service_does_not_confirm() {
    let rig = Rig::new();
    rig.live.ignore_close(true);
    let call = rig.start();
    let asked = Instant::now();
    drop(call);
    assert!(asked.elapsed() >= TIMING.close);
    rig.nothing_is_left();
    rig.live.wait_for("the connection to go", |live| !live.connected());
}

#[test]
fn a_call_that_is_not_taken_says_why_and_is_not_placed_again() {
    for error in [ModelError::Refused("no".into()), ModelError::OutcomeUnknown("no answer".into())] {
        let rig = Rig::new();
        rig.live.answer_with(Answer::Refuse(error.clone()));
        assert_eq!(rig.fails(), error);
        assert_eq!(rig.live.calls(), 1);
    }
}

#[test]
fn a_call_that_does_not_open_in_time_may_exist() {
    let unknown = |answer: Answer| {
        let rig = Rig::with(Timing { connect: 700 * MS, ..TIMING });
        rig.live.answer_with(answer);
        let error = rig.fails();
        assert!(matches!(error, ModelError::OutcomeUnknown(_)), "{error:?}");
        assert_eq!(rig.live.calls(), 1);
        (rig, error)
    };
    unknown(Answer::Nowhere);
    let (rig, _) = unknown(Answer::NotStarted);
    rig.live.wait_for("the connection to go", |live| !live.connected());
    let (_, error) = unknown(Answer::Garbage("v=0 s3cret".into()));
    assert!(!error.to_string().contains("s3cret"), "{error}");
}

#[test]
fn a_stop_gives_up_connecting() {
    let rig = Rig::new();
    rig.live.answer_with(Answer::NotStarted);
    let (live, stop) = (&rig.live, &rig.stop);
    let error = thread::scope(|scope| {
        scope.spawn(|| {
            live.wait_for("the connection", FakeLive::connected);
            stop.stop();
        });
        rig.fails()
    });
    assert_eq!(error, ModelError::Ended);

    let rig = Rig::new();
    rig.stop.stop();
    assert_eq!(rig.fails(), ModelError::Ended);
    assert_eq!(rig.live.calls(), 0, "never placed");
}

/// Is told to stop the moment it has placed a call.
struct StoppedWhilePlacing(Arc<dyn PlaceCall>, Stop);

/// Loses everything it is to send in its first moments, so that a call takes a while to connect.
struct Slow(UdpPath, Instant);

impl PacketPath for Slow {
    fn candidates(&self) -> Vec<skydive_rtc::Candidate> {
        self.0.candidates()
    }
    fn send(&mut self, from: SocketAddr, to: SocketAddr, data: &[u8]) -> io::Result<()> {
        if self.1.elapsed() < 100 * MS { Ok(()) } else { self.0.send(from, to, data) }
    }
    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<Option<(SocketAddr, SocketAddr, usize)>> {
        self.0.recv(buf, timeout)
    }
}

impl PlaceCall for StoppedWhilePlacing {
    fn place(&self, offer_sdp: &str) -> Result<PlacedCall, ModelError> {
        let placed = self.0.place(offer_sdp);
        self.1.stop();
        placed
    }
}

#[test]
fn a_call_that_is_stopped_while_it_connects_is_ended_on_the_service() {
    let mut rig = Rig::new();
    let path = || UdpPath::bind(Ipv4Addr::LOCALHOST.into()).map(|path| Box::new(Slow(path, Instant::now())) as Box<dyn PacketPath>);
    rig.model = GptLiveModel::new(Box::new(path), Arc::new(StoppedWhilePlacing(rig.live.placer(), rig.stop.clone())))
        .with_timing(Timing { close: 5 * SECOND, ..TIMING });
    assert_eq!(rig.fails(), ModelError::Ended);
    assert_eq!(rig.live.events_of("session.close").len(), 1);
}

/// Can't place the first call yet, and notes the offers.
struct NotYet(Arc<dyn PlaceCall>, Mutex<Vec<String>>);

impl PlaceCall for NotYet {
    fn place(&self, offer_sdp: &str) -> Result<PlacedCall, ModelError> {
        let mut offers = self.1.lock().unwrap();
        offers.push(offer_sdp.into());
        if offers.len() == 1 { Err(ModelError::Unavailable("not yet".into())) } else { self.0.place(offer_sdp) }
    }
}

#[test]
fn a_call_that_cannot_be_placed_yet_is_tried_again_with_a_new_offer() {
    let mut rig = Rig::new();
    let path = || UdpPath::bind(Ipv4Addr::LOCALHOST.into()).map(|path| Box::new(path) as Box<dyn PacketPath>);
    let not_yet = Arc::new(NotYet(rig.live.placer(), Mutex::default()));
    rig.model = GptLiveModel::new(Box::new(path), not_yet.clone()).with_timing(TIMING);
    drop(rig.start());
    let offers = not_yet.1.lock().unwrap();
    assert_eq!((offers.len(), rig.live.calls()), (2, 1));
    // An old one doesn't connect any more.
    assert_ne!(offers[0], offers[1]);
}

#[test]
fn a_bug_during_the_call_ends_it_here_and_on_the_service() {
    let rig = Rig::new();
    rig.setup.lock().unwrap().as_mut().unwrap().speaker = Some(Box::new(|pcm| {
        // The track is silent until the model speaks.
        assert!(pcm.iter().all(|s| s.unsigned_abs() < 1000), "a bug in the speaker");
        Some(Duration::ZERO)
    }));
    let call = rig.start();
    rig.live.say("Hello.", 100 * MS);
    assert_eq!(rig.ends(call.as_ref()).why, EndKind::Lost);
    rig.live.wait_for("the end of the call", |live| live.events_of("session.close").len() == 1);
    assert_eq!(call.say("hello"), Err(ModelError::Ended));
    drop(call);
    rig.nothing_is_left();
}

#[test]
fn it_remembers_nothing_and_does_not_call_again() {
    let rig = Rig::new();
    let folder = tempfile::tempdir().unwrap();
    assert_eq!((rig.model.runtime(), rig.model.calls_again()), ("GPT_LIVE", false));
    assert_eq!(rig.model.export(folder.path()).unwrap(), None);
    assert_eq!(rig.model.import(folder.path(), b"anything").unwrap_err().kind(), ErrorKind::InvalidData);
}
