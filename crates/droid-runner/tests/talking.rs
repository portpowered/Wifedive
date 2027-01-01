//! A droid's run on GPT-Live: a visit through a simulated camera, with a fake `OpenAI` service on loopback behind a
//! scripted Port OS. The run's clock is the test's; the call's is the real one.

#![allow(clippy::unwrap_used, clippy::panic)]

mod support;

use std::time::{Duration, Instant};

use droid_devices::Camera as _;
use droid_model::ModelError;
use droid_runner::relay::{RelayConfig, RelayTransport, TurnCredentials, TurnPath};
use droid_runner::serve::folder::EventKind;
use portos_cloud::agent_runs::{DesiredState, ExitReason, RunStatus, Usage, UsagePart, UsageUnit, VoicePlace};
use portos_testkit::gpt_live::Answer;
use serde_json::json;
use skydive_rtc::{Viewer, ViewerOptions};
use skydive_turn::fake::FakeTurnServer;
use support::{MINUTE, Plan, Rig, SECOND, until};
use time::format_description::well_known::Rfc3339;

const GREETING: &str = "Hello, I am an automated assistant.";

/// A run that a flow started, on a camera whose speaker takes sound as it comes.
fn plan() -> Plan {
    Plan { talks: true, by_flow: true, greeting: Some(GREETING), session: MINUTE * 4, max_time: Some(MINUTE * 3), ..Plan::default() }
}

fn visit(before: impl FnOnce(&Rig)) -> Rig {
    let rig = Rig::start(&plan(), |rig| {
        rig.device.drives(false);
        rig.device.stream();
        rig.port_os.ask("t1", "greet the visitor");
        before(rig);
    });
    rig.ready();
    rig
}

/// The run's end when nobody waits for the call to open.
fn ends_unopened(answer: Answer, reason: ExitReason) -> Rig {
    let mut rig = Rig::start(&plan(), |rig| rig.live.answer_with(answer));
    // Another try would come after a second of real time.
    rig.ends_in_real_time(reason);
    assert_eq!(rig.live.calls(), 1, "never repeated: the first may exist");
    rig
}

/// Somebody speaks, and the run knows.
fn speaks(rig: &Rig) {
    rig.live.visitor_says("Hm. ");
    // The answer to this shows that what came before it was read.
    let answers = rig.live.events().len();
    rig.live.call_function("nothing", "{}");
    rig.live.wait_for("the call to hear it", |live| live.events().len() >= answers + 2);
    rig.step(Duration::ZERO);
}

/// How loud the loudest sample is that the device played.
fn loudest(rig: &Rig) -> u16 {
    rig.device.streamed().iter().map(|x| x.unsigned_abs()).max().unwrap_or_default()
}

#[test]
fn a_visitor_is_seen_heard_and_answered_and_the_note_is_kept() {
    let mut rig = visit(|_| {});
    let camera = rig.device.sim().latest().unwrap();
    rig.live.wait_for("pictures", |live| live.pictures().len() > 1);
    let seen = *rig.live.pictures().last().unwrap();
    let shape = |w: u32, h: u32| (f64::from(w) / f64::from(h) * 10.0).round();
    assert_eq!(shape(seen.width, seen.height).to_bits(), shape(camera.width, camera.height).to_bits(), "the camera's picture and no panel");
    assert!(rig.device.hear(&vec![6000; 48_000]));
    rig.live.wait_for("the visitor to be heard", |live| live.heard().iter().any(|h| h.loud()));

    rig.live.say(GREETING, SECOND);
    until("the greeting on the camera's speaker", || loudest(&rig) > 3000);
    let billed_so_far = |ms| Usage { part: UsagePart::Voice, unit: UsageUnit::Milliseconds, quantity: ms };
    rig.live.send(json!({"type": "session.usage.updated", "usage": {"seconds": 15}}));
    until("the cost so far", || {
        rig.step(Duration::from_millis(10));
        rig.port_os.usage() == [billed_so_far(15_000)]
    });
    let usage = json!({"input_tokens": 100, "input_tokens_details": {"cached_tokens": 60, "cache_write_tokens": 30}, "output_tokens": 7});
    rig.live.send_nested(&json!({"type": "response.completed", "response": {"id": "resp_1", "usage": usage}}));
    rig.live.set_billed(17);
    rig.live.say("Goodbye.", SECOND / 2);
    rig.live.end_call("  Said hello ");
    rig.live.wait_for("the goodbye", |live| !live.speaking());
    let exit = rig.ends_in_real_time(ExitReason::AgentFinished);
    assert_eq!(exit.message, "The agent hung up");
    let thought = |unit, quantity| Usage { part: UsagePart::Thinking, unit, quantity };
    let all = [
        billed_so_far(17_000),
        thought(UsageUnit::InputTokens, 10),
        thought(UsageUnit::CachedInputTokens, 60),
        thought(UsageUnit::CacheWriteInputTokens, 30),
        thought(UsageUnit::OutputTokens, 7),
    ];
    assert_eq!(rig.port_os.usage(), all, "the last report has the final totals");
    assert_eq!(rig.saved().unwrap().state.note.as_deref(), Some("Said hello"));
    assert_eq!((rig.live.calls(), rig.live.instructions()), (1, vec![]), "Port OS has told it about its first task");
    assert!(!rig.path().join("recordings").exists(), "a visitor is not recorded");
    let kept = format!("{:?}{:?}{:?}", rig.recorded("logs"), rig.recorded("traces"), rig.events());
    for private in ["Goodbye", "automated", "Said hello", "ice-pwd"] {
        assert!(!kept.contains(private), "{private} in {kept}");
    }
}

#[test]
fn fifteen_silent_seconds_end_the_call() {
    let mut rig = visit(|_| {});
    rig.pass(SECOND * 13);
    speaks(&rig);
    rig.pass(SECOND * 13);
    assert!(!rig.over(), "somebody spoke in between");
    rig.pass(SECOND * 3);
    rig.ends(ExitReason::AgentFinished);
    assert_eq!(rig.saved().unwrap().state.note.as_deref(), Some("Nobody spoke"));
}

#[test]
fn time_counts_from_the_call_and_the_agent_is_told_half_a_minute_before_the_end() {
    let mut rig = visit(|rig| {
        // Later than the end the run was started with.
        let ends = rig.env.session_expires_at + MINUTE;
        rig.live.set_ends_at(&ends.format(&Rfc3339).unwrap());
    });
    let closing = |rig: &Rig| rig.live.instructions().iter().any(|t| t.contains("30 seconds"));
    let mut passed = 0;
    while !closing(&rig) {
        speaks(&rig);
        rig.pass(SECOND * 5);
        passed += 5;
        // What the run has just told the agent goes out right after the answer to the first of these.
        speaks(&rig);
        speaks(&rig);
        assert!(!rig.over() && passed < 300, "{passed}");
    }
    assert!((265..=275).contains(&passed), "told after {passed} s of 300");
    speaks(&rig);
    rig.pass(SECOND * 10);
    speaks(&rig);
    assert!(!rig.over());
    rig.pass(SECOND * 12);
    rig.ends(ExitReason::TimeLimit);
}

#[test]
fn a_call_that_is_lost_or_does_not_open_ends_the_session() {
    let mut rig = visit(|_| {});
    rig.live.drop_connection();
    rig.ends_in_real_time(ExitReason::ModelLost);
    assert_eq!(rig.live.calls(), 1, "another call would know nothing of the visit");

    ends_unopened(Answer::Refuse(ModelError::Refused("no".into())), ExitReason::ModelRefused);
    ends_unopened(Answer::Refuse(ModelError::OutcomeUnknown("no answer".into())), ExitReason::ModelLost);
    ends_unopened(Answer::Garbage("no SDP".into()), ExitReason::ModelLost);
    let mut rig = Rig::start(&plan(), |rig| rig.live.answer_with(Answer::NotStarted));
    rig.live.wait_for("the call to be placed", |live| live.calls() == 1);
    rig.pass(SECOND * 61);
    let exit = rig.ends(ExitReason::ModelLost);
    assert!(exit.message.contains("within a minute"), "{exit:?}");
}

#[test]
fn a_service_that_ends_the_call_says_how_the_session_ends() {
    for (why, reason) in [("expired", ExitReason::TimeLimit), ("content", ExitReason::ModelRefused)] {
        let mut rig = visit(|_| {});
        rig.live.close(why);
        rig.ends_in_real_time(reason);
        assert_eq!(rig.live.calls(), 1);
    }
    let mut rig = visit(|_| {});
    for _ in 0..2 {
        let asked = rig.live.instructions().len();
        rig.live.say("Hi there.", SECOND / 5);
        until("a verdict", || rig.live.instructions().len() > asked || !rig.live.connected());
    }
    let exit = rig.ends_in_real_time(ExitReason::ModelRefused);
    assert!(exit.message.contains("automated assistant"), "{exit:?}");
}

#[test]
fn a_container_that_is_told_to_stop_asks_for_no_other() {
    let mut rig = visit(|_| {});
    rig.stop.stop();
    let exit = rig.ends(ExitReason::InternalError);
    assert_eq!(exit.message, "The container was told to stop");
    assert_eq!(rig.live.events_of("session.close").len(), 1, "the call is not left open");
}

#[test]
fn a_call_that_port_os_is_not_ready_for_is_asked_for_again() {
    let rig = visit(|rig| rig.port_os.not_ready(2));
    assert_eq!((rig.port_os.still_not_ready(), rig.live.calls()), (0, 1));

    let never = || {
        let rig = Rig::start(&plan(), |rig| rig.port_os.not_ready(usize::MAX));
        until("the first refusal", || rig.port_os.still_not_ready() < usize::MAX);
        rig
    };
    let mut rig = never();
    rig.pass(SECOND * 61);
    rig.ends(ExitReason::ModelLost);
    assert_eq!(rig.live.calls(), 0);
    let mut rig = never();
    rig.port_os.want(DesiredState::Ended);
    rig.pass(SECOND * 3);
    rig.ends(ExitReason::UserStopped);
    assert_eq!(rig.live.calls(), 0);
}

#[test]
fn a_task_that_comes_before_the_call_opens_is_told_once_it_has() {
    let rig = visit(|rig| rig.port_os.ask("t2", "ask for their name"));
    rig.pass(SECOND);
    rig.live.wait_for("the second task", |live| !live.instructions().is_empty());
    let told = rig.live.instructions();
    assert!(told.len() == 1 && told[0].contains("ask for their name"), "Port OS has told it about the first: {told:?}");
}

#[test]
fn a_later_task_is_told_and_nothing_is_said_while_a_person_has_the_camera() {
    let mut rig = visit(|_| {});
    rig.port_os.ask("t2", "ask for their name");
    rig.pass(SECOND * 3);
    rig.live.wait_for("the task", |live| live.instructions().iter().any(|t| t.contains("ask for their name")));
    rig.port_os.want(DesiredState::Paused);
    rig.pass(SECOND * 3);
    assert_eq!(rig.port_os.status(), Some(RunStatus::Paused));
    let before = rig.device.streamed().len();
    rig.live.say(GREETING, SECOND / 2);
    rig.live.wait_for("it to be said", |live| !live.speaking());
    rig.pass(SECOND * 20);
    assert!(!rig.over(), "silence does not count while nobody can be heard");
    assert!(rig.device.streamed()[before..].iter().all(|x| x.unsigned_abs() < 100));
    rig.port_os.want(DesiredState::Ended);
    rig.ends(ExitReason::UserStopped);
    assert_eq!(rig.saved().unwrap().state.note, None);
    assert!(!rig.wrote(EventKind::Error, "could not be heard"));
    let kept = format!("{:?}{:?}", rig.recorded("logs"), rig.recorded("traces"));
    assert!(!kept.contains("ask for their name"), "{kept}");
}

#[test]
fn a_speaker_that_takes_whole_sounds_only_is_noted_once() {
    let mut rig = Rig::start(&plan(), |rig| rig.device.drives(false));
    rig.ready();
    rig.live.say(GREETING, SECOND / 2);
    rig.live.end_call("");
    rig.ends_in_real_time(ExitReason::AgentFinished);
    assert_eq!(rig.events().iter().filter(|e| e.summary.contains("could not be heard")).count(), 1);
    assert_eq!(rig.saved().unwrap().state.note, None, "an empty note is none");
}

#[test]
fn a_page_that_has_the_voice_hears_all_of_it_and_the_camera_nothing_until_the_page_is_gone() {
    let turn = FakeTurnServer::spawn_tcp("user", "pass");
    let relay = RelayConfig {
        server: turn.addr(),
        transport: RelayTransport::Tcp,
        credentials: TurnCredentials { username: "user".into(), password: "pass".into() },
    };
    let mut plan = plan();
    plan.relay = Some(relay.clone());
    let rig = Rig::start(&plan, |rig| {
        rig.device.drives(false);
        rig.device.stream();
    });
    rig.ready();
    let path = TurnPath::allocate(&relay).unwrap();
    let (viewer, offer) = Viewer::offer_with_speaker(Box::new(path), ViewerOptions { video: false, audio: true }, false).unwrap();
    rig.port_os.offer_with_voice("page", &offer, VoicePlace::Screen);
    rig.pass(SECOND * 3);
    until("the page to be answered", || rig.port_os.answer("page").is_some());
    let page = viewer.accept(&rig.port_os.answer("page").unwrap()).unwrap();
    until("the page to be connected", || page.connected() && rig.port_os.answer("page").is_some());
    let sound = page.audio();
    let loud = |pcm: &[i16]| pcm.iter().filter(|x| x.unsigned_abs() > 1000).count();

    // The visitor is loud all the while: a page hears the agent and nobody else.
    assert!(rig.device.hear(&vec![6000; 48_000]));
    rig.live.wait_for("the visitor to be heard", |live| live.heard().iter().any(|h| h.loud()));
    assert_eq!(sound.try_iter().map(|c| loud(&c.pcm)).sum::<usize>(), 0);

    rig.live.say(GREETING, SECOND);
    let mut heard = 0;
    until("the page to hear the greeting", || {
        heard += sound.try_iter().map(|c| loud(&c.pcm)).sum::<usize>();
        heard > 24_000
    });
    rig.live.wait_for("the greeting's end", |live| !live.speaking());
    assert_eq!(loud(&rig.device.streamed()), 0, "the camera is silent");

    drop(page);
    let gone = Instant::now();
    until("the camera to speak again", || {
        if !rig.live.speaking() {
            rig.live.say("Are you there?", SECOND / 5);
        }
        loudest(&rig) > 3000
    });
    assert!(gone.elapsed() < SECOND * 6, "after {:?}", gone.elapsed());
}

mod audio_only {
    use std::sync::{Arc, mpsc};
    use std::time::Instant;

    use droid_model::VoiceModel;
    use droid_runner::serve::env::GROK_VOICE;
    use portos_cloud::agent_runs::TaskStatus;
    use portos_voice::{Error, Event, Input, Provider};
    use serde_json::{Value, json};
    use tokio::sync::mpsc::{Receiver, Sender};

    use super::*;

    #[derive(Clone, Copy)]
    enum Feed {
        All,
        Commands,
    }

    /// A service in memory. Most tests inspect the real session channels directly.
    struct Fake(mpsc::Sender<(Receiver<Input>, Sender<Event>)>, Feed);
    impl Provider for Fake {
        async fn run(self, mut input: Receiver<Input>, events: Sender<Event>) -> Result<(), Error> {
            if matches!(self.1, Feed::All) {
                self.0.send((input, events)).unwrap();
                return std::future::pending().await;
            }
            // During handback the test waits for device playback and the control plane.
            // Keep consuming 20 ms microphone frames then, just as the provider does.
            let (commands, reader) = tokio::sync::mpsc::channel(16);
            self.0.send((reader, events)).unwrap();
            while let Some(item) = input.recv().await {
                if !matches!(item, Input::Audio(_)) && commands.send(item).await.is_err() {
                    break;
                }
            }
            Ok(())
        }
    }

    fn direct() -> (Rig, Receiver<Input>, Sender<Event>) {
        streaming(Feed::All)
    }

    fn streaming(feed: Feed) -> (Rig, Receiver<Input>, Sender<Event>) {
        direct_with(false, feed, |rig| {
            rig.device.drives(false);
            rig.device.stream();
        })
    }

    fn direct_with(allow_talkback: bool, feed: Feed, prepare: impl FnOnce(&Rig)) -> (Rig, Receiver<Input>, Sender<Event>) {
        let (give, take) = mpsc::channel();
        let model = VoiceModel::new(GROK_VOICE, move |instructions: String, tools: Vec<Value>| {
            assert!(instructions.contains("Be kind to the cat.") && instructions.contains("audio-only"));
            assert_eq!(tools.len(), 1);
            assert_eq!(tools[0]["name"], "end_call");
            Fake(give.clone(), feed)
        });
        let plan = Plan { voice_model: Some(Arc::new(model)), speaks: false, allow_talkback, ..plan() };
        let rig = Rig::start(&plan, |rig| {
            prepare(rig);
            rig.port_os.ask("t1", "greet the visitor");
        });
        let (input, events) = take.recv_timeout(10 * SECOND).unwrap();
        (rig, input, events)
    }

    fn greet(rig: &Rig, events: &Sender<Event>) {
        events.blocking_send(Event::Ready).unwrap();
        events.blocking_send(Event::Audio { item: Some("intro".into()), pcm: 900i16.to_le_bytes().repeat(3200) }).unwrap();
        events.blocking_send(Event::Transcript { item: Some("intro".into()), assistant: true, text: GREETING.into() }).unwrap();
        events.blocking_send(Event::AudioCompleted { item: "intro".into() }).unwrap();
        rig.ready();
        until("the greeting on the device", || loudest(rig) >= 500);
    }

    fn next(input: &mut Receiver<Input>, wanted: impl Fn(&Input) -> bool) -> Input {
        let end = Instant::now() + 5 * SECOND;
        loop {
            assert!(Instant::now() < end, "no matching voice input");
            match input.try_recv() {
                Ok(item) if wanted(&item) => return item,
                Ok(_) => {}
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => std::thread::park_timeout(Duration::from_millis(5)),
                Err(e) => panic!("voice input ended: {e}"),
            }
        }
    }

    #[test]
    fn a_provider_hears_the_device_plays_its_voice_and_hangs_up_without_a_second_call() {
        let (mut rig, mut inputs, events) = direct();
        greet(&rig, &events);
        let is_text = |i: &Input| matches!(i, Input::Text { .. });
        assert!(matches!(next(&mut inputs, is_text), Input::Text {text:t,..} if t.contains(GREETING)));
        assert!(matches!(next(&mut inputs, is_text), Input::Text {text:t,..} if t.contains("greet the visitor")));
        assert!(rig.device.hear(&vec![6000; 48_000]));
        let mic = next(&mut inputs, |i| matches!(i, Input::Audio(pcm) if pcm.iter().any(|b| *b != 0)));
        assert!(matches!(mic, Input::Audio(pcm) if pcm.len() == 640 && pcm.ends_with(&6000i16.to_le_bytes())));
        let say = |e| events.blocking_send(e).unwrap();
        say(Event::SpeechStarted { at: std::time::Instant::now(), item: None });
        say(Event::SpeechStopped);
        say(Event::Transcript { item: Some("intro".into()), assistant: true, text: GREETING.into() });
        say(Event::Audio { item: None, pcm: 4500i16.to_le_bytes().repeat(3200) });
        say(Event::ToolCall { started: None, id: "hangup".into(), name: "end_call".into(), arguments: json!({"note":"Said hello"}) });
        let result = next(&mut inputs, |i| matches!(i, Input::ToolResult { .. }));
        assert!(matches!(result, Input::ToolResult {id, respond:false, ..} if id == "hangup"));
        rig.ends_in_real_time(ExitReason::AgentFinished);
        assert!(loudest(&rig) > 3000);
        assert_eq!(rig.saved().unwrap().state.note.as_deref(), Some("Said hello"));
        assert!(!rig.path().join("recordings").exists());
        assert!(events.is_closed());
        assert_eq!(rig.live.calls(), 0);
        let kept = format!("{:?}{:?}{:?}", rig.recorded("logs"), rig.recorded("traces"), rig.events());
        for private in ["automated", "greet the visitor", "Said hello", "Be kind to the cat"] {
            assert!(!kept.contains(private), "{private} in {kept}");
        }
    }

    #[test]
    fn an_audio_only_handback_drops_old_speech_before_releasing_new_owner_text() {
        let (mut rig, mut inputs, events) = streaming(Feed::Commands);
        greet(&rig, &events);
        next(&mut inputs, |i| matches!(i, Input::Text {text:t,..} if t.contains("greet the visitor")));
        let old = Instant::now();
        let stale_end = |input: &mut Receiver<Input>, started| {
            events
                .blocking_send(Event::ToolCall {
                    started,
                    id: "delayed".into(),
                    name: "end_call".into(),
                    arguments: json!({"note":"Expired visit"}),
                })
                .unwrap();
            let reply = next(input, |i| matches!(i, Input::ToolResult { .. }));
            assert!(matches!(reply, Input::ToolResult {id, output, respond:false} if id == "delayed" && output["error"].is_string()));
        };
        rig.port_os.want(DesiredState::Paused);
        rig.pass(3 * SECOND);
        assert_eq!(rig.port_os.status(), Some(RunStatus::Paused));
        stale_end(&mut inputs, Some(old));
        stale_end(&mut inputs, None);
        rig.port_os.ask("new", "Read this label aloud");
        rig.port_os.want(DesiredState::Running);
        rig.pass(3 * SECOND);
        rig.ready();
        let pending = next(&mut inputs, |i| matches!(i, Input::ClearAudio | Input::Text { requested: Some(_), .. }));
        assert_eq!(pending, Input::ClearAudio);
        stale_end(&mut inputs, Some(Instant::now()));
        events.blocking_send(Event::Audio { item: Some("old".into()), pcm: 6500i16.to_le_bytes().repeat(3200) }).unwrap();
        let now = Instant::now();
        events.blocking_send(Event::InputCleared).unwrap();
        loop {
            assert!(now.elapsed() < 5 * SECOND && !rig.over(), "waiting for the new owner task");
            rig.step(Duration::from_millis(100));
            if let Ok(Input::Text { requested: Some(at), text }) = inputs.try_recv() {
                assert!(at > now && text.contains("Read this label aloud"));
                break;
            }
        }
        stale_end(&mut inputs, Some(old));
        stale_end(&mut inputs, None);
        events.blocking_send(Event::Audio { item: Some("new".into()), pcm: 2500i16.to_le_bytes().repeat(3200) }).unwrap();
        until("fresh speech", || loudest(&rig) > 1400);
        rig.port_os.want(DesiredState::Ended);
        rig.ends(ExitReason::UserStopped);
        assert!(loudest(&rig) < 4000);
        assert_eq!(rig.moves(), 0);
    }

    #[test]
    fn an_audio_only_visit_rejects_even_unsolicited_agent_calls() {
        let (mut rig, mut inputs, events) = direct();
        greet(&rig, &events);
        events.blocking_send(Event::Transcript { item: Some("intro".into()), assistant: true, text: GREETING.into() }).unwrap();
        for name in ["background_agent", "view_camera", "move_device", "stop_device"] {
            events
                .blocking_send(Event::ToolCall {
                    started: None,
                    id: name.into(),
                    name: name.into(),
                    arguments: json!({"task":"look and move"}),
                })
                .unwrap();
            assert_eq!(
                next(&mut inputs, |i| matches!(i, Input::ToolResult { .. })),
                Input::ToolResult { id: name.into(), output: json!({"error":"unknown tool"}), respond: true }
            );
        }
        events.blocking_send(Event::ToolCall { started: None, id: "bye".into(), name: "end_call".into(), arguments: json!({}) }).unwrap();
        rig.ends_in_real_time(ExitReason::AgentFinished);
        assert_eq!((rig.moves(), rig.device.count("start"), rig.device.count("home")), (0, 0, 0));
    }

    #[test]
    fn an_audio_only_visit_cannot_fall_back_to_a_second_camera_preview() {
        for enabled in [false, true] {
            let (mut rig, mut inputs, events) = direct_with(enabled, Feed::All, |_| {});
            events.blocking_send(Event::Ready).unwrap();
            next(&mut inputs, |i| matches!(i, Input::Text {text:t,..} if t.contains(GREETING)));
            events.blocking_send(Event::Transcript { item: Some("intro".into()), assistant: true, text: GREETING.into() }).unwrap();
            events.blocking_send(Event::Audio { item: Some("intro".into()), pcm: 4000i16.to_le_bytes().repeat(3200) }).unwrap();
            rig.ends_in_real_time(ExitReason::ModelRefused);
            assert_eq!(rig.device.played().len(), 0);
            assert!(inputs.try_recv().is_err(), "no microphone or tasks without disclosure");
            assert_eq!((rig.moves(), rig.device.count("start"), rig.device.count("home")), (0, 0, 0));
        }
    }

    #[test]
    fn a_voice_hangup_survives_a_closed_microphone_and_no_acknowledgement() {
        let (mut rig, mut inputs, events) = direct();
        greet(&rig, &events);
        next(&mut inputs, |i| matches!(i, Input::Text {text:t,..} if t.contains("greet the visitor")));
        // The provider stopped reading. Its last audio and end_call may still be in flight.
        drop(inputs);
        events.blocking_send(Event::Audio { item: None, pcm: 4500i16.to_le_bytes().repeat(3200) }).unwrap();
        until("the last words", || loudest(&rig) > 3000);
        events
            .blocking_send(Event::ToolCall { started: None, id: "bye".into(), name: "end_call".into(), arguments: json!({"note":"Bye"}) })
            .unwrap();
        drop(events);
        rig.ends_in_real_time(ExitReason::AgentFinished);
        assert_eq!(rig.saved().unwrap().state.note.as_deref(), Some("Bye"));
    }

    #[test]
    fn a_voice_task_too_long_with_its_prefix_is_dropped_once_and_the_next_arrives() {
        let (mut rig, mut inputs, events) = direct();
        greet(&rig, &events);
        next(&mut inputs, |i| matches!(i, Input::Text {text:t,..} if t.contains("greet the visitor")));
        rig.port_os.ask("long", &"x".repeat(portos_voice::MAX_TEXT_BYTES));
        rig.port_os.ask("short", "ask their name");
        rig.pass(3 * SECOND);
        let told = next(&mut inputs, |i| matches!(i, Input::Text { .. }));
        assert!(matches!(told,Input::Text {text, requested:Some(_)} if text=="Task 3: ask their name"));
        events.blocking_send(Event::ToolCall { started: None, id: "bye".into(), name: "end_call".into(), arguments: json!({}) }).unwrap();
        rig.ends_in_real_time(ExitReason::AgentFinished);
        assert_eq!(rig.events().iter().filter(|e| e.summary.contains("too long for the model")).count(), 1);
        let tasks = rig.saved().unwrap().state.tasks;
        assert_eq!(tasks[1].status, TaskStatus::Dropped);
        assert_eq!(tasks[2].status, TaskStatus::Done);
    }

    #[test]
    fn a_visit_does_not_resume_after_losing_the_voice_connection() {
        let (mut rig, _inputs, events) = direct();
        greet(&rig, &events);
        events.blocking_send(Event::Reconnecting(true)).unwrap();
        rig.ends_in_real_time(ExitReason::ModelLost);
        assert!(events.is_closed());
    }

    #[test]
    fn a_stop_cancels_a_voice_session_waiting_to_open() {
        let (mut rig, _inputs, events) = direct();
        rig.stop.stop();
        rig.ends_in_real_time(ExitReason::InternalError);
        assert!(events.is_closed());
    }
}
