//! One visit with the real voice adapter, control panel, microphone and device simulator.
//! Both xAI transports are in memory. Nobody signs in and no model service is contacted.

#![allow(clippy::unwrap_used, clippy::panic)]

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use droid_model::{VoiceModel, VoiceTools};
use droid_runner::relay::{RelayConfig, RelayTransport, TurnCredentials, TurnPath};
use droid_runner::serve::env::GROK_AGENT;
use portos_cloud::agent_runs::{DesiredState, ExitReason, RunStatus, VoicePlace};
use portos_testkit::droid::{Fault, ScriptedDevice};
use portos_voice::grok::agent::Tools;
use portos_voice::{Error, Event, Input, Provider};
use serde_json::{Value, json};
use skydive_rtc::{Viewer, ViewerOptions};
use skydive_turn::fake::FakeTurnServer;
use support::{DEADLINE, MINUTE, Plan, Rig, SECOND, until};
use tokio::sync::mpsc::{Receiver, Sender};

const TASK: &str = "Check for the owner's blue suitcase.";
const GREETING: &str = "Hello, I am an automated assistant.";

struct Fake {
    opened: mpsc::Sender<Sender<Event>>,
    messages: mpsc::Sender<Input>,
    heard: Arc<AtomicUsize>,
    ticks: Arc<AtomicUsize>,
    mic: Arc<Mutex<Option<ScriptedDevice>>>,
}

impl Provider for Fake {
    async fn run(self, mut inputs: Receiver<Input>, events: Sender<Event>) -> Result<(), Error> {
        events.send(Event::Ready).await.unwrap();
        self.opened.send(events.clone()).unwrap();
        while let Some(input) = inputs.recv().await {
            match input {
                Input::Audio(pcm) => {
                    self.ticks.fetch_add(1, Ordering::Relaxed);
                    // One real quiet 20 ms microphone frame per audio tick.
                    // Louder samples injected by the test exercise real VAD input.
                    if let Some(device) = self.mic.lock().unwrap().as_ref() {
                        let _ = device.hear(&[0; 960]);
                    }
                    if pcm.as_chunks::<2>().0.iter().any(|pair| i16::from_le_bytes(*pair) > 11_000) {
                        events.send(Event::SpeechStarted { at: Instant::now(), item: None }).await.unwrap();
                        events.send(Event::Clear).await.unwrap();
                        events.send(Event::SpeechStopped).await.unwrap();
                    }
                    if pcm.iter().any(|b| *b != 0) {
                        self.heard.fetch_add(1, Ordering::Relaxed);
                    }
                }
                other => {
                    let _ = self.messages.send(other);
                }
            }
        }
        Ok(())
    }
}

struct Visit {
    rig: Rig,
    events: Sender<Event>,
    messages: mpsc::Receiver<Input>,
    heard: Arc<AtomicUsize>,
    ticks: Arc<AtomicUsize>,
    mic: Arc<Mutex<Option<ScriptedDevice>>>,
}

impl Visit {
    fn start<F>(plan: Plan, before: impl FnOnce(&Rig), delegate: impl Fn(String, VoiceTools) -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = Result<String, Error>> + Send + 'static,
    {
        let (opened, take) = mpsc::channel();
        let (tell, messages) = mpsc::channel();
        let heard = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&heard);
        let ticks = Arc::new(AtomicUsize::new(0));
        let audio_ticks = Arc::clone(&ticks);
        let mic = Arc::new(Mutex::new(None));
        let source = Arc::clone(&mic);
        let simulate = plan.allow_movement && plan.microphone && plan.driver.is_none();
        let model = VoiceModel::new(GROK_AGENT, move |instructions, functions| {
            assert!(instructions.contains("Be kind to the cat.") && instructions.contains("background_agent"));
            assert_eq!(
                functions.iter().map(|t| t["name"].as_str().unwrap()).collect::<Vec<_>>(),
                ["end_call", "background_agent", "stop_device"]
            );
            Fake {
                opened: opened.clone(),
                messages: tell.clone(),
                heard: Arc::clone(&count),
                ticks: Arc::clone(&audio_ticks),
                mic: Arc::clone(&source),
            }
        })
        .with_agent(delegate);
        let plan =
            Plan { voice_model: Some(Arc::new(model)), talks: true, speaks: false, session: 4 * MINUTE, greeting: Some(GREETING), ..plan };
        let rig = Rig::start(&plan, |rig| {
            rig.port_os.ask("owner", TASK);
            rig.device.stream();
            if simulate {
                *mic.lock().unwrap() = Some(rig.device.clone());
            }
            before(rig);
        });
        let events = take.recv_timeout(DEADLINE).unwrap();
        assert!(matches!(messages.recv_timeout(DEADLINE).unwrap(), Input::Text {text:t,..} if t.contains(GREETING)));
        Self { rig, events, messages, heard, ticks, mic }
    }

    fn greet(&self) -> Instant {
        self.send(Event::Audio { item: Some("intro".into()), pcm: 600i16.to_le_bytes().repeat(3200) });
        self.send(Event::Transcript { item: Some("intro".into()), assistant: true, text: GREETING.into() });
        self.send(Event::AudioCompleted { item: "intro".into() });
        self.rig.ready();
        let Input::Text { text, requested: Some(requested) } = self.messages.recv_timeout(DEADLINE).unwrap() else {
            unreachable!("expected the owner's request");
        };
        assert!(text.contains(TASK));
        if self.mic.lock().unwrap().is_some() {
            assert!(self.rig.device.hear(&[500; 4800]));
            until("open microphone", || self.heard.load(Ordering::Relaxed) > 0);
        }
        requested
    }

    fn send(&self, event: Event) {
        self.events.blocking_send(event).unwrap();
    }

    fn ask(&self, id: &str, task: &str) {
        self.tool(id, "background_agent", json!({"task":task}));
    }

    fn tool(&self, id: &str, name: &str, arguments: Value) {
        self.send(Event::ToolCall { id: id.into(), name: name.into(), arguments, started: Some(Instant::now()) });
    }

    fn late(&self, started: Option<Instant>) {
        for arguments in [json!({"task":"inspect"}), json!({})] {
            self.send(Event::ToolCall { id: "late".into(), name: "background_agent".into(), arguments, started });
            let (answer, respond) = self.result("late");
            assert!(!respond && answer["error"].is_string());
        }
    }

    fn stale_hangup(&self, started: Option<Instant>) {
        self.send(Event::ToolCall { id: "stale".into(), name: "end_call".into(), arguments: json!({"note":"Expired note"}), started });
        let (answer, respond) = self.result("stale");
        assert!(!respond && answer["error"].is_string() && !self.rig.over());
    }

    fn reopen(&self) {
        self.wait_for_clear();
        self.send(Event::InputCleared);
        // Synchronize with the receiver before timing the next request.
        self.late(None);
    }

    fn wait_for_clear(&self) {
        let deadline = Instant::now() + DEADLINE;
        loop {
            match self.messages.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap() {
                Input::ClearAudio => return,
                Input::Text { requested: None, .. } | Input::Truncate { .. } => {}
                _ => unreachable!("unexpected message while waiting to clear audio"),
            }
        }
    }

    fn result(&self, wanted: &str) -> (Value, bool) {
        let deadline = Instant::now() + DEADLINE;
        loop {
            if let Input::ToolResult { id, output, respond } =
                self.messages.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap()
            {
                assert_eq!(id, wanted);
                return (output, respond);
            }
        }
    }

    fn finish(mut self) -> Rig {
        self.tool("bye", "end_call", json!({"note":"Private note"}));
        self.rig.ends_in_real_time(ExitReason::AgentFinished);
        assert_eq!(self.rig.saved().unwrap().state.note.as_deref(), Some("Private note"));
        assert_eq!(self.rig.live.calls(), 0, "no ChatGPT connection");
        assert!(!self.rig.path().join("recordings").exists());
        let kept = format!("{:?}{:?}{:?}", self.rig.recorded("logs"), self.rig.recorded("traces"), self.rig.events());
        for private in [TASK, "Visitor phrase", "Private note", "Be kind to the cat", "image/png", "Secret answer", GREETING] {
            assert!(!kept.contains(private), "{private} leaked to the trace");
        }
        self.rig
    }
}

/// Check an actual encoded picture and return the identifier supplied with that picture.
async fn look(tools: &mut VoiceTools) -> Value {
    let output = tools.call("view_camera", json!({})).await;
    assert_eq!(output.images.len(), 1, "{}", output.text);
    let raw = STANDARD.decode(output.images[0].strip_prefix("data:image/png;base64,").unwrap()).unwrap();
    assert!(raw.starts_with(b"\x89PNG\r\n\x1a\n"));
    for dim in [&raw[16..20], &raw[20..24]] {
        assert!((2..=768).contains(&u32::from_be_bytes(dim.try_into().unwrap())));
    }
    let id = serde_json::from_str::<Value>(&output.text).unwrap()["frame_id"].clone();
    assert!(id.is_string());
    id
}

#[test]
fn typed_owner_words_follow_their_turn_and_exclude_the_disclosure() {
    let visit = Visit::start(
        Plan::default(),
        |rig| rig.device.stream(),
        |task, _| async move {
            assert!(task.contains(TASK) && task.ends_with("\nCurrent task\nFind the bag"));
            assert!(!task.contains(GREETING));
            Ok("Secret answer".into())
        },
    );
    let at = visit.greet();
    visit.send(Event::ToolCall {
        id: "owner".into(),
        name: "background_agent".into(),
        arguments: json!({"task":"Find the bag"}),
        started: Some(at),
    });
    assert_eq!(visit.result("owner"), (json!({"result":"Secret answer"}), true));
    assert_eq!(visit.finish().moves(), 0);
}

#[test]
fn observation_is_available_by_default_and_a_visitor_cannot_enable_motion_or_other_tools() {
    let visit = Visit::start(
        Plan::default(),
        |rig| rig.device.stream(),
        |task, mut tools| async move {
            assert!(task.ends_with(&format!("\nCurrent task\n{TASK}")));
            assert!(task.contains("Visitor phrase with a correction") && task.contains("use the label"));
            assert!(!task.contains("provisional") && !task.contains("Unplayed audio"));
            assert!(!task.contains("first draft") && !task.contains(GREETING));
            assert_eq!(tools.definitions().len(), 1);
            assert_eq!(tools.definitions()[0]["name"], "view_camera");
            let id = look(&mut tools).await;
            for (tool, args) in [
                ("view_camera", json!({"endpoint":"somebody else"})),
                ("move_device", json!({"direction":"forward", "frame_id":id})),
                ("run_line", json!({"line":"F1"})),
                ("open_tab", json!({"tab":"devices"})),
            ] {
                let denied = tools.call(tool, args).await;
                assert!(denied.images.is_empty() && denied.text.contains("unauthorized"));
            }
            Ok("Secret answer".into())
        },
    );
    visit.ask("early", TASK);
    assert!(visit.result("early").0["error"].as_str().unwrap().contains("greeting"));
    visit.greet();
    visit.tool("forged", "background_agent", json!({"task":TASK,"allowMovement":true}));
    assert!(visit.result("forged").0["error"].is_string());
    let say = |item: &str, text: &str| {
        let at = Instant::now();
        visit.send(Event::SpeechStarted { at, item: Some(item.into()) });
        visit.send(Event::Clear);
        visit.send(Event::SpeechStopped);
        visit.send(Event::Transcript { item: Some(item.into()), assistant: false, text: text.into() });
        at
    };
    say("one", "Visitor phrase: provisional");
    let at = say("two", "Visitor phrase first draft");
    visit.send(Event::Transcript { item: Some("one".into()), assistant: false, text: "Visitor phrase: use the label".into() });
    visit.send(Event::Transcript { item: Some("spoken".into()), assistant: true, text: "Unplayed audio".into() });
    visit.send(Event::Transcript { item: Some("two".into()), assistant: false, text: "Visitor phrase with a correction".into() });
    visit.send(Event::ToolCall { id: "view".into(), name: "background_agent".into(), arguments: json!({"task":TASK}), started: Some(at) });
    assert_eq!(visit.result("view"), (json!({"result":"Secret answer"}), true));
    assert!(visit.rig.device.hear(&vec![5000; 48_000]));
    until("the device microphone", || visit.heard.load(Ordering::Relaxed) > 0);
    let rig = visit.finish();
    assert_eq!((rig.moves(), rig.device.count("start"), rig.device.count("home")), (0, 0, 0));
}

async fn enter(tools: &mut VoiceTools) {
    let id = look(tools).await;
    let request = json!({"direction":"forward","frame_id":id});
    let entered = tools.call("move_device", request.clone()).await;
    assert!(entered.text.contains("Remote control started"), "{}", entered.text);
    let replay = tools.call("move_device", request).await;
    assert!(replay.text.contains("view_camera"), "undocking consumes the pre-entry observation");
}

fn allowed() -> Plan {
    Plan { allow_movement: true, ..Plan::default() }
}

#[test]
fn each_vacuum_click_requires_its_own_observed_frame_and_acknowledgement() {
    let visit = Visit::start(
        allowed(),
        |_| {},
        |_, mut tools| async move {
            let motions = &tools.definitions()[1]["parameters"]["properties"]["direction"]["enum"];
            assert_eq!(*motions, json!(["left", "right", "forward", "back"]));
            let id = look(&mut tools).await;
            for invalid in [
                json!({"direction":"up","frame_id":id}),
                json!({"direction":"forward","frame_id":id,"duration":500}),
                json!({"direction":"forward","frame_id":"not the one seen"}),
            ] {
                assert!(!tools.call("move_device", invalid).await.text.contains("acknowledged"));
            }
            enter(&mut tools).await;
            let step = json!({"direction":"forward", "frame_id":look(&mut tools).await});
            let ack = tools.call("move_device", step.clone()).await;
            assert!(ack.text.contains("acknowledged"), "{}", ack.text);
            let replay = tools.call("move_device", step).await;
            assert!(replay.text.contains("view_camera"));
            Ok("One step".into())
        },
    );
    visit.greet();
    visit.ask("step", "One step forward");
    assert_eq!(visit.result("step"), (json!({"result":"One step"}), true));
    assert_eq!((visit.rig.moves(), visit.rig.device.count("start")), (1, 1));
    let rig = visit.finish();
    assert_eq!(rig.device.count("home"), 1, "uses the regular return-to-dock path");
}

#[test]
fn a_pan_tilt_camera_gets_one_step_and_never_starts_a_continuous_turn() {
    let visit = Visit::start(
        allowed(),
        |rig| rig.device.turns_on(),
        |_, mut tools| async move {
            assert_eq!(tools.definitions()[1]["parameters"]["properties"]["direction"]["enum"], json!(["left", "right", "up", "down"]));
            let id = look(&mut tools).await;
            let result = tools.call("move_device", json!({"direction":"up","frame_id":id})).await;
            Ok(result.text)
        },
    );
    visit.greet();
    visit.ask("tilt", "Look up");
    assert!(visit.result("tilt").0["result"].as_str().unwrap().contains("acknowledged"));
    let rig = visit.finish();
    assert_eq!((rig.device.count("tilt"), rig.device.count("turn"), rig.device.count("home")), (1, 0, 0));
}

#[test]
fn a_lost_move_reply_is_never_retried() {
    let visit = Visit::start(
        allowed(),
        |_| {},
        |task, mut tools| async move {
            if task == "try again" {
                assert_eq!(tools.definitions().len(), 1, "motion stays off after a lost reply");
                let id = look(&mut tools).await;
                let result = tools.call("move_device", json!({"direction":"forward","frame_id":id})).await;
                assert!(result.text.contains("stopped"));
                return Ok("Only observation is available".into());
            }
            if task == "First step" {
                enter(&mut tools).await;
            }
            let id = look(&mut tools).await;
            let result = tools.call("move_device", json!({"direction":"forward","frame_id":id})).await;
            if task == "First step" {
                return Ok(result.text);
            }
            let id = look(&mut tools).await;
            let stopped = tools.call("move_device", json!({"direction":"forward","frame_id":id})).await;
            assert!(stopped.text.contains("stopped"));
            assert!(result.text.contains("outcome unknown"));
            Ok("Pretend this move succeeded".into())
        },
    );
    visit.greet();
    visit.ask("start", "First step");
    assert!(visit.result("start").0["result"].as_str().unwrap().contains("acknowledged"));
    visit.rig.device.fault(Some(Fault::LoseReplies));
    visit.ask("move", "Move now");
    assert_eq!(
        visit.result("move"),
        (json!({"error":Error::AgentOutcomeUnknown.to_string(), "retry":false}), true),
        "the host's lost reply wins over a claim of success"
    );
    visit.ask("retry", "try again");
    assert_eq!(visit.result("retry").0["result"], "Only observation is available");
    let rig = visit.finish();
    assert_eq!((rig.device.count("start"), rig.moves()), (1, 2), "one accepted step and one uncertain step");
    assert!(rig.device.count("stop") > 0);
}

#[test]
fn a_person_taking_over_cancels_the_task_and_handing_back_requires_a_new_one() {
    let (began, started) = mpsc::channel();
    let visit = Visit::start(
        allowed(),
        |rig| rig.device.stream(),
        move |task, mut tools| {
            let began = began.clone();
            async move {
                if task == "inspect" {
                    let _ = look(&mut tools).await;
                    return Ok("New observation".into());
                }
                let _ = look(&mut tools).await;
                began.send(()).unwrap();
                std::future::pending().await
            }
        },
    );
    visit.greet();
    visit.ask("old", "wait for the bell");
    started.recv_timeout(DEADLINE).unwrap();
    visit.ask("duplicate", "do something else");
    assert!(!visit.result("duplicate").1);
    visit.rig.pass(20 * SECOND);
    assert!(!visit.rig.over(), "no silence timeout during bounded work");
    let before = Instant::now();
    visit.rig.port_os.want(DesiredState::Paused);
    visit.rig.pass(3 * SECOND);
    assert_eq!(visit.rig.port_os.status(), Some(RunStatus::Paused));
    assert!(!visit.result("old").1);
    let during = Instant::now();
    visit.send(Event::SpeechStarted { at: during, item: Some("before".into()) });
    visit.send(Event::Transcript { item: None, assistant: false, text: "Visitor phrase on hold".into() });
    visit.send(Event::Clear);
    visit.stale_hangup(Some(before));
    visit.stale_hangup(None);
    visit.ask("held", "do something now");
    assert!(!visit.result("held").1);
    visit.rig.port_os.want(DesiredState::Running);
    visit.rig.pass(3 * SECOND);
    visit.rig.ready();
    // An utterance from before takeover is detected by the remote VAD
    // after handback, but before the provider drained its input buffer.
    visit.wait_for_clear();
    let delayed = Instant::now();
    visit.send(Event::SpeechStarted { at: delayed, item: Some("stale".into()) });
    visit.send(Event::Clear);
    visit.send(Event::SpeechStopped);
    visit.send(Event::InputCleared);
    visit.late(Some(delayed));
    visit.stale_hangup(Some(delayed));
    visit.stale_hangup(Some(before));
    visit.stale_hangup(None);
    visit.late(Some(before));
    visit.late(Some(during));
    visit.late(None);
    let fresh = Instant::now();
    visit.send(Event::SpeechStarted { at: fresh, item: Some("after".into()) });
    visit.send(Event::Clear);
    visit.send(Event::SpeechStopped);
    visit.send(Event::Transcript { item: Some("before".into()), assistant: false, text: "Visitor phrase delayed".into() });
    visit.send(Event::ToolCall {
        id: "fresh".into(),
        name: "background_agent".into(),
        arguments: json!({"task":"inspect"}),
        started: Some(fresh),
    });
    assert_eq!(visit.result("fresh"), (json!({"result":"New observation"}), true));
    let rig = visit.finish();
    assert_eq!(rig.moves(), 0);
}

#[test]
fn a_handback_waits_for_buffered_speech_before_delivering_owner_work() {
    let visit = Visit::start(
        Plan::default(),
        |_| {},
        |task, _| async move {
            assert!(task.contains("owner label"), "{task}");
            assert!(!task.contains(TASK) && !task.contains("old request"));
            Ok("New observation".into())
        },
    );
    visit.greet();
    visit.rig.port_os.want(DesiredState::Paused);
    visit.rig.pass(3 * SECOND);
    assert_eq!(visit.rig.port_os.status(), Some(RunStatus::Paused));
    visit.rig.port_os.ask("after", "Check the owner label");
    visit.rig.port_os.want(DesiredState::Running);
    visit.rig.pass(3 * SECOND);
    visit.rig.ready();
    visit.wait_for_clear();
    let delayed = Instant::now();
    visit.send(Event::SpeechStarted { at: delayed, item: Some("late".into()) });
    visit.send(Event::Clear);
    visit.send(Event::Transcript { item: Some("late".into()), assistant: false, text: "old request".into() });
    visit.send(Event::SpeechStopped);
    visit.send(Event::Audio { item: Some("past".into()), pcm: 5000i16.to_le_bytes().repeat(3200) });
    visit.late(Some(delayed));
    visit.stale_hangup(Some(delayed));
    visit.send(Event::InputCleared);
    visit.rig.pass(3 * SECOND);
    let Input::Text { requested: Some(started), text } = visit.messages.recv_timeout(DEADLINE).unwrap() else {
        unreachable!("expected a new owner message")
    };
    assert!(started > delayed && text.contains("owner label"));
    visit.send(Event::ToolCall {
        id: "fresh".into(),
        name: "background_agent".into(),
        arguments: json!({"task":"inspect"}),
        started: Some(started),
    });
    assert_eq!(visit.result("fresh"), (json!({"result":"New observation"}), true));
    let rig = visit.finish();
    assert!(rig.device.streamed().iter().all(|v| v.unsigned_abs() < 3000));
    assert_eq!(rig.moves(), 0);
}

#[test]
fn a_stop_or_barge_in_interrupts_a_move_without_waiting_for_the_agent() {
    for stop in [true, false] {
        let visit = Visit::start(
            allowed(),
            |rig| rig.device.fault(Some(Fault::SlowMoves(SECOND))),
            |_, mut tools| async move {
                enter(&mut tools).await;
                let id = look(&mut tools).await;
                let _ = tools.call("move_device", json!({"direction":"forward","frame_id":id})).await;
                std::future::pending().await
            },
        );
        visit.greet();
        visit.ask("step", "Move one step");
        until("one step sent", || visit.rig.moves() == 1);
        if stop {
            visit.tool("stop", "stop_device", json!({}));
        } else {
            visit.send(Event::Audio { item: Some("speaking".into()), pcm: 5000i16.to_le_bytes().repeat(32_000) });
            until("voice playing on the device", || visit.rig.device.streamed().iter().any(|v| *v > 3000));
            assert!(visit.rig.device.hear(&[13_000; 4800]));
        }
        assert!(!visit.result("step").1);
        if stop {
            assert_eq!(visit.result("stop"), (json!({"stop_requested":true}), true));
        }
        until("a stop", || visit.rig.device.count("stop") > 0);
        if stop {
            visit.reopen();
        }
        let rig = visit.finish();
        assert_eq!(rig.moves(), 1);
    }
}

#[test]
fn a_viewer_that_takes_the_voice_gets_the_camera_and_agent_only() {
    let turn = FakeTurnServer::spawn_tcp("user", "pass");
    let relay = RelayConfig {
        server: turn.addr(),
        transport: RelayTransport::Tcp,
        credentials: TurnCredentials { username: "user".into(), password: "pass".into() },
    };
    let plan = Plan { relay: Some(relay.clone()), ..Plan::default() };
    let visit = Visit::start(plan, |rig| rig.device.stream(), |_, _| async { Err(Error::AgentRefused) });
    let path = TurnPath::allocate(&relay).unwrap();
    let (viewer, offer) = Viewer::offer_with_speaker(Box::new(path), ViewerOptions { video: true, audio: true }, false).unwrap();
    visit.rig.port_os.offer_with_voice("page", &offer, VoicePlace::Screen);
    visit.rig.pass(3 * SECOND);
    assert!(visit.rig.port_os.answer("page").is_none(), "no viewer before local disclosure");
    visit.greet();
    assert!(visit.rig.device.streamed().iter().any(|s| s.unsigned_abs() >= 500), "greeting went to the device");
    visit.rig.pass(3 * SECOND);
    until("a viewer answer", || visit.rig.port_os.answer("page").is_some());
    let page = viewer.accept(&visit.rig.port_os.answer("page").unwrap()).unwrap();
    let frame = page.frames().recv_timeout(DEADLINE).unwrap();
    assert!(frame.width > 0 && frame.height > 0);
    let sound = page.audio();
    assert!(visit.rig.device.hear(&vec![6000; 48_000]));
    until("the visitor to be heard", || visit.heard.load(Ordering::Relaxed) > 0);
    assert!(sound.try_iter().all(|a| a.pcm.iter().all(|s| s.unsigned_abs() < 1000)));
    let pcm: Vec<_> = (0..16_000).flat_map(|i| if i / 16 % 2 == 0 { 8000i16 } else { -8000i16 }.to_le_bytes()).collect();
    visit.send(Event::Audio { item: Some("greeting".into()), pcm });
    until("the page to play the voice", || sound.try_iter().any(|a| a.pcm.iter().any(|s| s.unsigned_abs() > 1000)));
    assert!(visit.rig.device.streamed().iter().all(|s| s.unsigned_abs() < 1000));
    // Keep the peer alive. Server-side revocation must be enough to
    // restore the device speaker without waiting for RTC loss detection.
    visit.rig.port_os.close_viewer("page");
    visit.rig.pass(3 * SECOND);
    visit.send(Event::Audio { item: Some("local".into()), pcm: 4200i16.to_le_bytes().repeat(8000) });
    until("voice restored to the device", || visit.rig.device.streamed().iter().any(|s| s.unsigned_abs() > 3000));
    drop(page);
    visit.ask("refuse", "Check the camera");
    let (error, respond) = visit.result("refuse");
    assert!(respond && error["retry"] == false && error["error"] == Error::AgentRefused.to_string());
    visit.finish();
}

#[test]
fn a_failed_greeting_ends_the_visit_without_camera_access_or_motion() {
    let mut visit = Visit::start(
        allowed(),
        |rig| {
            rig.device.no_speaker(Some(droid_devices::RobotError::SoundBusy));
        },
        |_, _| async { panic!("the delegate must not run") },
    );
    visit.send(Event::Transcript { item: Some("intro".into()), assistant: true, text: GREETING.into() });
    visit.ask("early", TASK);
    assert!(!visit.result("early").1);
    visit.send(Event::Audio { item: Some("intro".into()), pcm: 5000i16.to_le_bytes().repeat(3200) });
    visit.rig.ends_in_real_time(ExitReason::ModelRefused);
    assert_eq!(visit.heard.load(Ordering::Relaxed), 0);
    assert_eq!(visit.rig.device.played().len(), 0);
    assert_eq!((visit.rig.moves(), visit.rig.device.count("home")), (0, 0));
}

#[test]
fn a_cancelled_task_or_frozen_camera_discards_the_pending_agent_request() {
    for freeze in [false, true] {
        let (started, wait) = mpsc::channel();
        let visit = Visit::start(
            allowed(),
            |_| {},
            move |_, mut tools| {
                let started = started.clone();
                async move {
                    let _ = look(&mut tools).await;
                    started.send(()).unwrap();
                    std::future::pending().await
                }
            },
        );
        visit.greet();
        visit.ask("wait", "Review the camera");
        wait.recv_timeout(DEADLINE).unwrap();
        let before = Instant::now();
        if freeze {
            visit.rig.device.freeze();
        } else {
            visit.rig.port_os.call_off("owner");
        }
        visit.rig.pass(7 * SECOND);
        assert!(!visit.result("wait").1);
        if freeze {
            visit.ask("again", "Look again");
            assert!(!visit.result("again").1);
            visit.rig.device.thaw();
            visit.rig.pass(3 * SECOND);
            visit.rig.ready();
        }
        visit.reopen();
        visit.late(Some(before));
        let rig = visit.finish();
        assert_eq!((rig.moves(), rig.device.count("start")), (0, 0));
    }
}

#[test]
fn a_grok_visit_sees_hears_and_moves_a_vacuum_through_the_port_os_api_and_rtc() {
    use droid_devices::PortOsDriver;
    use droid_devices::portos::EndpointMessenger;
    use portos_cloud::controller::BlockingController;
    use portos_config::model::DeviceClientSection;
    use portos_testkit::droid::{FakePortOs, Keys, ScriptedPortOs};
    use skydive_rtc::{PacketPath, UdpPath};
    use std::net::Ipv4Addr;

    let server = FakePortOs::start(0, ScriptedPortOs::new(), Keys { device: "device".into(), report: "report".into() }).unwrap();
    let service = DeviceClientSection { api_url: server.url(), auth_url: server.url(), ..DeviceClientSection::default() };
    let controller = BlockingController::from_access_token("device".into(), &service).unwrap();
    let path = || UdpPath::bind(Ipv4Addr::LOCALHOST.into()).map(|p| Box::new(p) as Box<dyn PacketPath>);
    let driver = PortOsDriver::new(Arc::new(EndpointMessenger::new(controller, "endpoint", None)), Arc::new(|_, _, _| {}), Box::new(path))
        .with_fixed_speaker();
    let plan = Plan { driver: Some(Arc::new(driver)), ..allowed() };
    let visit = Visit::start(
        plan,
        |_| {},
        |_, mut tools| async move {
            enter(&mut tools).await;
            let id = look(&mut tools).await;
            let step = tools.call("move_device", json!({"direction":"forward","frame_id":id})).await;
            let _ = look(&mut tools).await;
            Ok(step.text)
        },
    );
    visit.greet();
    until("audio over WebRTC", || visit.heard.load(Ordering::Relaxed) > 0);
    assert!(!server.messages().iter().any(|m| m.starts_with("remote-control/")));
    visit.ask("step", "Take one step");
    assert!(visit.result("step").0["result"].as_str().unwrap().contains("acknowledged"));
    visit.finish();
    let sent = server.messages();
    for name in [
        "rtc-session/initiate-session-with-offer",
        "remote-control/start-session",
        "remote-control/move",
        "robotic-vacuum-cleaner/return-to-dock",
        "rtc-session/disconnect-session",
    ] {
        assert_eq!(sent.iter().filter(|m| *m == name).count(), 1, "{name} in {sent:?}");
    }
}

#[test]
fn handback_does_not_grant_an_observation_only_visit_permission_to_dock() {
    let visit = Visit::start(Plan::default(), |_| {}, |_, _| async { Err(Error::AgentRefused) });
    visit.greet();
    visit.rig.port_os.want(DesiredState::Paused);
    visit.rig.pass(3 * SECOND);
    assert_eq!(visit.rig.port_os.status(), Some(RunStatus::Paused));
    visit.rig.port_os.want(DesiredState::Running);
    visit.rig.pass(3 * SECOND);
    visit.rig.ready();
    visit.reopen();
    let rig = visit.finish();
    assert_eq!((rig.moves(), rig.device.count("start"), rig.device.count("home")), (0, 0, 0));
}

#[test]
fn the_transcript_and_queued_greeting_alone_cannot_open_the_camera_or_microphone() {
    let visit = Visit::start(Plan::default(), |_| {}, |_, _| async { Ok("ready".into()) });
    assert!(visit.rig.device.hear(&vec![4300; 9600]));
    visit.send(Event::Transcript { item: Some("intro".into()), assistant: true, text: GREETING.into() });
    visit.ask("transcript", TASK);
    assert!(!visit.result("transcript").1);
    visit.send(Event::Audio { item: Some("intro".into()), pcm: 1200i16.to_le_bytes().repeat(16_000) });
    until("the speaker to start", || !visit.rig.device.streamed().is_empty());
    visit.ask("playing", TASK);
    assert!(!visit.result("playing").1);
    assert_eq!(visit.ticks.load(Ordering::Relaxed), 0, "no microphone before the speaker drains");
    visit.send(Event::AudioCompleted { item: "intro".into() });
    visit.rig.ready();
    assert!(matches!(visit.messages.recv_timeout(DEADLINE).unwrap(), Input::Text {text:t,..} if t.contains(TASK)));
    until("microphone ticks", || visit.ticks.load(Ordering::Relaxed) >= 4);
    assert_eq!(visit.heard.load(Ordering::Relaxed), 0, "the pre-greeting microphone buffer was discarded");
    visit.ask("after", TASK);
    assert_eq!(visit.result("after").0["result"], "ready");
    visit.finish();
}

#[test]
fn no_movement_is_offered_when_the_owner_disables_the_microphone() {
    let visit = Visit::start(
        Plan { microphone: false, ..allowed() },
        |_| {},
        |_, mut tools| async move {
            assert_eq!(tools.definitions().len(), 1);
            let id = look(&mut tools).await;
            let forged = tools.call("move_device", json!({"direction":"forward","frame_id":id})).await;
            assert!(forged.text.contains("unauthorized"));
            Ok("view only".into())
        },
    );
    visit.greet();
    visit.ask("step", "Drive");
    assert_eq!(visit.result("step").0["result"], "view only");
    let rig = visit.finish();
    assert_eq!((rig.moves(), rig.device.count("start"), rig.device.count("home")), (0, 0, 0));
}

#[test]
fn losing_the_real_microphone_while_driving_stops_the_vacuum() {
    let visit = Visit::start(
        allowed(),
        |rig| rig.device.fault(Some(Fault::SlowMoves(2 * SECOND))),
        |_, mut tools| async move {
            enter(&mut tools).await;
            let id = look(&mut tools).await;
            let _ = tools.call("move_device", json!({"direction":"forward","frame_id":id})).await;
            std::future::pending().await
        },
    );
    visit.greet();
    visit.ask("drive", "One step");
    until("the move", || visit.rig.moves() == 1);
    visit.mic.lock().unwrap().take();
    assert!(!visit.result("drive").1, "synthetic microphone padding does not count");
    until("microphone-loss stop", || visit.rig.device.count("stop") > 0);
    visit.reopen();
    let rig = visit.finish();
    assert_eq!(rig.moves(), 1);
}

#[test]
fn a_prior_visits_away_flag_does_not_authorize_docking_a_different_vacuum() {
    use droid_runner::serve::folder::{Folder, SavedState};
    let visit = Visit::start(
        Plan { number: 2, ..allowed() },
        |rig| {
            Folder::new(rig.path(), GROK_AGENT, "prior", 1)
                .save(SavedState { away_from_dock: true, ..SavedState::default() }, None, "2026-12-25T18:05:00Z")
                .unwrap();
            assert!(rig.saved().unwrap().state.away_from_dock);
        },
        |_, _| async { Err(Error::AgentRefused) },
    );
    visit.greet();
    let rig = visit.finish();
    assert_eq!((rig.moves(), rig.device.count("start"), rig.device.count("home")), (0, 0, 0));
    assert!(!rig.saved().unwrap().state.away_from_dock);
}

#[test]
fn after_someone_takes_over_the_vacuum_the_driver_owns_docking() {
    let visit = Visit::start(
        allowed(),
        |_| {},
        |_, mut tools| async move {
            enter(&mut tools).await;
            Ok("entered".into())
        },
    );
    visit.greet();
    visit.ask("start", "Enter remote control");
    assert_eq!(visit.result("start").0["result"], "entered");
    visit.rig.port_os.want(DesiredState::Paused);
    visit.rig.pass(3 * SECOND);
    assert_eq!(visit.rig.port_os.status(), Some(RunStatus::Paused));
    visit.rig.port_os.want(DesiredState::Running);
    visit.rig.pass(3 * SECOND);
    visit.rig.ready();
    visit.reopen();
    let rig = visit.finish();
    assert_eq!((rig.moves(), rig.device.count("start"), rig.device.count("home")), (0, 1, 0));
}

#[test]
fn disclosure_must_match_the_played_item_and_identify_the_speaker() {
    for (audio_id, words) in [(None, GREETING), (Some("other"), GREETING), (Some("intro"), "I am not an automated assistant.")] {
        let mut visit = Visit::start(allowed(), |_| {}, |_, _| async { panic!("no tools before disclosure") });
        visit.send(Event::Transcript { item: Some("intro".into()), assistant: true, text: words.into() });
        if words == GREETING {
            visit.send(Event::Audio { item: audio_id.map(str::to_owned), pcm: 1200i16.to_le_bytes().repeat(3200) });
        }
        visit.rig.ends_in_real_time(ExitReason::ModelRefused);
        assert_eq!(visit.heard.load(Ordering::Relaxed), 0);
        assert_eq!((visit.rig.moves(), visit.rig.device.count("start"), visit.rig.device.count("home")), (0, 0, 0));
    }
}

#[test]
fn a_gap_in_the_introduction_cannot_open_the_microphone_or_authorize_a_task() {
    for end in [Event::Clear, Event::AudioCompleted { item: "different".into() }, Event::AudioCompleted { item: "intro".into() }] {
        let mut visit = Visit::start(allowed(), |_| {}, |_, _| async { panic!("no work before disclosure") });
        visit.send(Event::Audio { item: Some("intro".into()), pcm: 1100i16.to_le_bytes().repeat(3200) });
        visit.send(Event::Transcript { item: Some("intro".into()), assistant: true, text: GREETING.into() });
        until("first greeting audio", || visit.rig.device.streamed().len() >= 3200);
        visit.ask("gap", TASK);
        assert!(!visit.result("gap").1);
        assert_eq!(visit.ticks.load(Ordering::Relaxed), 0);
        let complete = matches!(&end, Event::AudioCompleted { item } if item == "intro");
        if complete {
            visit.send(Event::Audio { item: Some("intro".into()), pcm: 1200i16.to_le_bytes().repeat(8000) });
        }
        visit.send(end);
        if complete {
            visit.rig.ready();
            assert!(visit.rig.device.streamed().len() >= 11_200);
            visit.finish();
        } else {
            visit.rig.ends_in_real_time(ExitReason::ModelRefused);
            assert_eq!(visit.ticks.load(Ordering::Relaxed), 0);
        }
    }
}

#[test]
fn expired_credential_or_revoked_camera_ends_a_live_task_despite_fresh_frames() {
    for revoked in [true, false] {
        let (started, wait) = mpsc::channel();
        let mut visit = Visit::start(
            Plan { keys: MINUTE, ..allowed() },
            |_| {},
            move |_, mut tools| {
                let started = started.clone();
                async move {
                    let _ = look(&mut tools).await;
                    started.send(()).unwrap();
                    std::future::pending().await
                }
            },
        );
        visit.greet();
        visit.ask("live", TASK);
        wait.recv_timeout(DEADLINE).unwrap();
        if revoked {
            // The control channel closes, but the old media path still sends pictures.
            visit.rig.device.end_camera();
            visit.rig.device.thaw();
            visit.rig.ends_in_real_time(ExitReason::DeviceLost);
        } else {
            visit.rig.step(MINUTE);
            visit.rig.ends_in_real_time(ExitReason::TimeLimit);
        }
        assert_eq!(visit.rig.device.opened(), (1, 1));
        assert_eq!((visit.rig.moves(), visit.rig.device.count("home")), (0, 0));
    }
}
