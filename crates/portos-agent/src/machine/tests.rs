#![allow(clippy::unwrap_used)]
use super::*;

const IDLE: Duration = Duration::from_secs(30);

fn m() -> (Machine, Instant) {
    (Machine::new(IDLE), Instant::now())
}

#[test]
fn the_agent_hangs_up_once_its_goodbye_has_played() {
    let (mut m, t) = m();
    let ms = |n| t + Duration::from_millis(n);
    assert_eq!(m.handle(Event::HangUp, t), Err(MachineError::NotFound), "no session, nothing to hang up");
    m.handle(Event::Wake(Origin::User), t).unwrap();
    m.handle(Event::Speaking(true), t).unwrap();
    m.handle(Event::HangUp, ms(100)).unwrap();
    // Still saying goodbye: the session stays.
    assert_eq!(m.handle(Event::Tick, ms(2_000)).unwrap(), []);
    m.handle(Event::Speaking(false), ms(2_500)).unwrap();
    // A pause between two words is not the end of it.
    assert_eq!(m.handle(Event::Tick, ms(3_000)).unwrap(), []);
    assert_eq!(m.handle(Event::Tick, ms(3_500)).unwrap(), [Effect::EndCall, Effect::Show(State::Idle)]);
    assert_eq!(m.session(), None);

    // A goodbye that does not stop: the session ends after HANG_UP_WAIT.
    m.handle(Event::Wake(Origin::User), t).unwrap();
    m.handle(Event::Speaking(true), t).unwrap();
    m.handle(Event::HangUp, t).unwrap();
    assert_eq!(m.handle(Event::Tick, t + HANG_UP_WAIT.saturating_sub(Duration::from_millis(1))).unwrap(), []);
    assert_eq!(m.handle(Event::Tick, t + HANG_UP_WAIT).unwrap(), [Effect::EndCall, Effect::Show(State::Idle)]);

    // Quiet already: it ends once HANG_UP_QUIET has passed. A new
    // session does not inherit a hang-up.
    m.handle(Event::Wake(Origin::User), t).unwrap();
    m.handle(Event::HangUp, t).unwrap();
    m.handle(Event::CallEnded, t).unwrap();
    m.handle(Event::Wake(Origin::User), t).unwrap();
    assert_eq!(m.handle(Event::Tick, t + HANG_UP_QUIET).unwrap(), []);
    m.handle(Event::HangUp, t).unwrap();
    assert_eq!(m.handle(Event::Tick, t + HANG_UP_QUIET).unwrap(), [Effect::EndCall, Effect::Show(State::Idle)]);
}

/// A connected call stays up however quiet, until someone hangs up;
/// with `hang_up_when_quiet` it idles out. A session whose call is not
/// up yet still idles out.
#[test]
fn a_connected_call_stays_up_until_someone_hangs_up() {
    let (mut m, t) = m();
    m.handle(Event::Wake(Origin::User), t).unwrap();
    m.handle(Event::CallConnected, t).unwrap();
    assert_eq!(m.handle(Event::Tick, t + IDLE * 100).unwrap(), [], "a quiet call stays");
    m.handle(Event::HangUp, t + IDLE * 100).unwrap();
    assert_eq!(m.handle(Event::Tick, t + IDLE * 100 + HANG_UP_QUIET).unwrap(), [Effect::EndCall, Effect::Show(State::Idle)]);

    // The next session has no call up yet: it idles out.
    m.handle(Event::Wake(Origin::User), t).unwrap();
    assert_eq!(m.handle(Event::Tick, t + IDLE).unwrap(), [Effect::EndCall, Effect::Show(State::Idle)]);

    let (m2, t) = self::m();
    let mut m2 = m2.hang_up_when_quiet(true);
    m2.handle(Event::Wake(Origin::User), t).unwrap();
    m2.handle(Event::CallConnected, t).unwrap();
    assert_eq!(m2.handle(Event::Tick, t + IDLE).unwrap(), [Effect::EndCall, Effect::Show(State::Idle)]);
}

/// A quiet call stays up while Codex works on what it asked for, and
/// idles out as usual once the work ends; never for more than `WORK_MAX`.
#[test]
fn a_call_does_not_idle_out_while_codex_works() {
    let (mut m, t) = m();
    let s = |n| t + Duration::from_secs(n);
    m.handle(Event::Wake(Origin::User), t).unwrap();
    m.handle(Event::Working(true), s(5)).unwrap();
    assert_eq!(m.handle(Event::Tick, s(5) + IDLE * 4).unwrap(), [], "working: the call stays");
    assert_eq!(m.session(), Some("s-1"));
    // The work ends: the idle time counts from then.
    m.handle(Event::Working(false), s(200)).unwrap();
    assert_eq!(m.handle(Event::Tick, s(199) + IDLE).unwrap(), []);
    assert_eq!(m.handle(Event::Tick, s(200) + IDLE).unwrap(), [Effect::EndCall, Effect::Show(State::Idle)]);

    // Work whose end never comes keeps a quiet call up for `WORK_MAX`.
    m.handle(Event::Wake(Origin::User), t).unwrap();
    m.handle(Event::Working(true), t).unwrap();
    assert_eq!(m.handle(Event::Tick, t + WORK_MAX.saturating_sub(Duration::from_secs(1))).unwrap(), []);
    assert_eq!(m.handle(Event::Tick, t + WORK_MAX).unwrap(), [Effect::EndCall, Effect::Show(State::Idle)]);

    // A new call does not inherit the work of the last one.
    m.handle(Event::Wake(Origin::User), t).unwrap();
    assert_eq!(m.handle(Event::Tick, t + IDLE).unwrap(), [Effect::EndCall, Effect::Show(State::Idle)]);
}

#[test]
fn wake_from_idle_listens() {
    let (mut m, t) = m();
    assert_eq!(m.handle(Event::Wake(Origin::Wake), t).unwrap(), [Effect::Show(State::Listening)]);
    assert_eq!(m.session(), Some("s-1"));
    assert_eq!(m.origin(), Some(Origin::Wake));
}

#[test]
fn start_with_text_runs_turn_then_speaks_then_idles() {
    let (mut m, t) = m();
    let fx = m.handle(Event::StartSession { text: Some("turn off the light".into()), origin: Origin::PortOs }, t).unwrap();
    assert_eq!(fx, [Effect::Show(State::Thinking), Effect::RunTurn { session: "s-1".into(), text: "turn off the light".into() }]);
    let fx = m.handle(Event::TurnFinished("Done.".into()), t).unwrap();
    assert_eq!(fx, [Effect::Caption("Done.".into()), Effect::Show(State::Speaking)]);
    let t2 = t + caption_hold("Done.");
    assert_eq!(m.handle(Event::Tick, t2).unwrap(), [Effect::Show(State::Listening)]);
    assert_eq!(m.handle(Event::Tick, t2 + IDLE.checked_sub(Duration::from_millis(1)).unwrap()).unwrap(), []);
    assert_eq!(m.handle(Event::Tick, t2 + IDLE).unwrap(), [Effect::EndCall, Effect::Show(State::Idle)]);
    assert_eq!(m.session(), None);
}

#[test]
fn second_start_while_thinking_is_busy() {
    let (mut m, t) = m();
    m.handle(Event::StartSession { text: Some("one".into()), origin: Origin::PortOs }, t).unwrap();
    assert_eq!(m.handle(Event::StartSession { text: Some("two".into()), origin: Origin::PortOs }, t), Err(MachineError::Busy));
}

#[test]
fn start_in_live_session_reuses_it() {
    let (mut m, t) = m();
    m.handle(Event::Wake(Origin::Wake), t).unwrap();
    let fx = m.handle(Event::StartSession { text: Some("hi".into()), origin: Origin::PortOs }, t).unwrap();
    assert!(fx.contains(&Effect::RunTurn { session: "s-1".into(), text: "hi".into() }));
}

#[test]
fn wake_during_session_is_ignored() {
    let (mut m, t) = m();
    m.handle(Event::Wake(Origin::Wake), t).unwrap();
    assert_eq!(m.handle(Event::Wake(Origin::Wake), t).unwrap(), []);
    m.handle(Event::StartSession { text: Some("x".into()), origin: Origin::User }, t).unwrap();
    assert_eq!(m.handle(Event::Wake(Origin::Wake), t).unwrap(), []);
    assert_eq!(m.session(), Some("s-1"));
}

#[test]
fn end_unknown_session_is_not_found() {
    let (mut m, t) = m();
    assert_eq!(m.handle(Event::EndSession("s-9".into()), t), Err(MachineError::NotFound));
    m.handle(Event::Wake(Origin::User), t).unwrap();
    assert_eq!(m.handle(Event::EndSession("s-1".into()), t).unwrap(), [Effect::EndCall, Effect::Show(State::Idle)]);
}

#[test]
fn recover_leaves_only_the_error_state() {
    let (mut m, t) = m();
    assert_eq!(m.handle(Event::Recover, t).unwrap(), [], "idle stays idle");
    m.handle(Event::Failed("refused".into()), t).unwrap();
    assert_eq!(m.handle(Event::Recover, t).unwrap(), [Effect::Show(State::Idle)]);
    assert_eq!(m.state(), &State::Idle);
    m.handle(Event::Wake(Origin::User), t).unwrap();
    assert_eq!(m.handle(Event::Recover, t).unwrap(), [], "a call is not ended by it");
}

#[test]
fn failure_shows_error_and_recovers_on_wake() {
    let (mut m, t) = m();
    m.handle(Event::StartSession { text: Some("x".into()), origin: Origin::User }, t).unwrap();
    let fx = m.handle(Event::Failed("codex exited".into()), t).unwrap();
    assert_eq!(fx, [Effect::EndCall, Effect::Caption("codex exited".into()), Effect::Show(State::Error("codex exited".into()))]);
    assert_eq!(m.handle(Event::Wake(Origin::Wake), t).unwrap(), [Effect::Show(State::Listening)]);
}

#[test]
fn setup_blocks_wake() {
    let (mut m, t) = m();
    m.handle(Event::SetupNeeded("sign in".into()), t).unwrap();
    assert_eq!(m.state().as_str(), "setup");
    assert_eq!(m.handle(Event::Wake(Origin::Wake), t), Err(MachineError::NotReady));
    assert_eq!(m.handle(Event::StartSession { text: None, origin: Origin::PortOs }, t), Err(MachineError::NotReady));
    assert_eq!(m.handle(Event::SetupDone, t).unwrap(), [Effect::Show(State::Idle)]);
    assert!(m.handle(Event::Wake(Origin::Wake), t).is_ok());
}

#[test]
fn voice_drives_speaking_and_call_end_idles() {
    let (mut m, t) = m();
    m.handle(Event::Wake(Origin::Wake), t).unwrap();
    assert_eq!(m.handle(Event::Speaking(true), t).unwrap(), [Effect::Show(State::Speaking)]);
    // A voice reply is not timed out by the caption hold.
    assert_eq!(m.handle(Event::Tick, t + Duration::from_secs(20)).unwrap(), []);
    assert_eq!(m.handle(Event::Speaking(false), t).unwrap(), [Effect::Show(State::Listening)]);
    assert_eq!(m.handle(Event::CallEnded, t).unwrap(), [Effect::Show(State::Idle)]);
}

#[test]
fn a_barge_in_leaves_speaking_at_once() {
    let (mut m, t) = m();
    m.handle(Event::Wake(Origin::User), t).unwrap();
    m.handle(Event::Speaking(true), t).unwrap();
    // The user talks over the droid: the page reports the voice stopped.
    assert_eq!(m.handle(Event::Speaking(false), t + Duration::from_millis(300)).unwrap(), [Effect::Show(State::Listening)]);
    assert_eq!(m.state(), &State::Listening);
    // The next reply speaks again.
    assert_eq!(m.handle(Event::Speaking(true), t + Duration::from_secs(2)).unwrap(), [Effect::Show(State::Speaking)]);
}

#[test]
fn a_shown_reply_in_a_voice_session_is_not_stuck_in_speaking() {
    let (mut m, t) = m();
    m.handle(Event::Wake(Origin::User), t).unwrap();
    m.handle(Event::Speaking(true), t).unwrap();
    m.handle(Event::Speaking(false), t).unwrap();
    // A text turn in the same session: its reply is shown, not spoken,
    // so it holds for the caption and then listens again.
    m.handle(Event::StartSession { text: Some("hi".into()), origin: Origin::PortOs }, t).unwrap();
    assert_eq!(m.handle(Event::TurnFinished("Done.".into()), t).unwrap(), [Effect::Caption("Done.".into()), Effect::Show(State::Speaking)]);
    assert_eq!(m.handle(Event::Tick, t + caption_hold("Done.")).unwrap(), [Effect::Show(State::Listening)]);
}

#[test]
fn a_voice_that_never_reports_stopping_times_out() {
    let (mut m, t) = m();
    m.handle(Event::Wake(Origin::User), t).unwrap();
    m.handle(Event::Speaking(true), t).unwrap();
    assert_eq!(m.handle(Event::Tick, t + VOICE_STALE.checked_sub(Duration::from_secs(1)).unwrap()).unwrap(), []);
    assert_eq!(m.handle(Event::Tick, t + VOICE_STALE).unwrap(), [Effect::Show(State::Listening)]);
}

#[test]
fn a_reply_longer_than_the_stale_limit_speaks_while_the_page_says_so() {
    // The page sends the flag again every 30 s while the voice plays.
    let (mut m, t) = m();
    m.handle(Event::Wake(Origin::User), t).unwrap();
    m.handle(Event::Speaking(true), t).unwrap();
    let mut at = t;
    for _ in 0..8 {
        at += Duration::from_secs(30);
        m.handle(Event::Speaking(true), at).unwrap();
        assert_eq!(m.handle(Event::Tick, at).unwrap(), []);
    }
    assert!(at - t > VOICE_STALE);
    assert_eq!(m.state(), &State::Speaking);
    assert_eq!(m.handle(Event::Tick, at + VOICE_STALE).unwrap(), [Effect::Show(State::Listening)]);
}

#[test]
fn a_join_opens_a_session_or_leaves_the_live_one_as_it_is() {
    let (mut m, t) = m();
    assert_eq!(m.handle(Event::Join(Origin::PortOs), t).unwrap(), [Effect::Show(State::Listening)]);
    assert_eq!((m.session(), m.origin()), (Some("s-1"), Some(Origin::PortOs)));
    // The droid speaking in the call: it goes on speaking.
    m.handle(Event::Speaking(true), t).unwrap();
    assert_eq!(m.handle(Event::Join(Origin::PortOs), t).unwrap(), []);
    assert_eq!((m.state(), m.session()), (&State::Speaking, Some("s-1")));
    // A turn running: busy.
    m.handle(Event::StartSession { text: Some("x".into()), origin: Origin::User }, t).unwrap();
    assert_eq!(m.handle(Event::Join(Origin::PortOs), t), Err(MachineError::Busy));
    m.handle(Event::SetupNeeded("sign in".into()), t).unwrap();
    assert_eq!(m.handle(Event::Join(Origin::PortOs), t), Err(MachineError::NotReady));
}

#[test]
fn a_turn_handed_to_the_call_listens_without_a_caption() {
    let (mut m, t) = m();
    m.handle(Event::StartSession { text: Some("hi".into()), origin: Origin::PortOs }, t).unwrap();
    assert_eq!(m.handle(Event::TurnHandedOff, t).unwrap(), [Effect::Show(State::Listening)]);
    // The session idles out from then, as after any reply.
    let later = t + Duration::from_secs(10);
    m.handle(Event::TurnHandedOff, later).unwrap();
    assert_eq!(m.handle(Event::Tick, later + IDLE.checked_sub(Duration::from_millis(1)).unwrap()).unwrap(), []);
    assert_eq!(m.handle(Event::Tick, later + IDLE).unwrap(), [Effect::EndCall, Effect::Show(State::Idle)]);
    assert_eq!(m.handle(Event::TurnHandedOff, later).unwrap(), [], "no session, nothing to hand off");
}

#[test]
fn a_stray_stop_does_not_end_thinking() {
    let (mut m, t) = m();
    m.handle(Event::StartSession { text: Some("x".into()), origin: Origin::User }, t).unwrap();
    assert_eq!(m.handle(Event::Speaking(false), t).unwrap(), []);
    assert_eq!(m.state(), &State::Thinking);
}
