//! The droid's state machine. Pure: events in, effects out, no I/O. The
//! state names are Echo's screen-pack state names, so the VRM character's
//! poses follow them directly.

use std::time::{Duration, Instant};

/// What the droid is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// Not ready: Codex is missing or signed out.
    Setup(String),
    Idle,
    /// A session is live and waiting for the user.
    Listening,
    /// An agent turn is running.
    Thinking,
    /// The reply is being spoken (or shown).
    Speaking,
    Error(String),
}

impl State {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            State::Setup(_) => "setup",
            State::Idle => "idle",
            State::Listening => "listening",
            State::Thinking => "thinking",
            State::Speaking => "speaking",
            State::Error(_) => "error",
        }
    }
}

/// Who started the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// The wake word.
    Wake,
    /// A click on the droid.
    User,
    /// A Port OS message (another agent, a script).
    PortOs,
}

impl Origin {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::Wake => "wake",
            Origin::User => "user",
            Origin::PortOs => "port-os",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    SetupNeeded(String),
    SetupDone,
    Wake(Origin),
    StartSession {
        text: Option<String>,
        origin: Origin,
    },
    /// Another agent starts or joins a session whose text the voice call
    /// takes, not a turn: a session opens listening, or the live one goes
    /// on as it is. Busy while a turn runs, as [`Event::StartSession`].
    Join(Origin),
    EndSession(String),
    TurnFinished(String),
    /// The turn finished and its reply goes to the voice call, which says
    /// it: no caption, and the session listens until the voice speaks.
    TurnHandedOff,
    /// The voice started or stopped speaking.
    Speaking(bool),
    /// Something happened in the call (speech, a transcript): not idle.
    Activity,
    /// Codex started (`true`) or finished (`false`) work the call asked for
    /// (a turn on the call's thread): the call does not idle out while it
    /// runs, however quiet, for at most [`WORK_MAX`].
    Working(bool),
    CallEnded,
    /// The window's voice call is up: unless [`Machine::hang_up_when_quiet`],
    /// the session does not idle out while it lasts. Only the user hanging
    /// up, or the agent ([`Event::HangUp`]), ends it.
    CallConnected,
    /// The agent hung up (its `end_call` tool): the session ends once its
    /// goodbye has played ([`HANG_UP_QUIET`], at most [`HANG_UP_WAIT`]).
    HangUp,
    Failed(String),
    Tick,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    Show(State),
    Caption(String),
    RunTurn { session: String, text: String },
    EndCall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MachineError {
    /// A turn is running; it was not queued.
    Busy,
    NotFound,
    /// Setup is not finished.
    NotReady,
}

struct Session {
    id: String,
    origin: Origin,
    since: Instant,
}

/// The longest the voice may be reported speaking with no news from the
/// call (a flag, a transcript): a page that went away mid-reply cannot leave
/// the droid in `speaking`.
pub const VOICE_STALE: Duration = Duration::from_mins(2);

/// The longest work the call asked for ([`Event::Working`]) keeps a quiet
/// call up: a turn whose end never comes cannot keep it up for good.
pub const WORK_MAX: Duration = Duration::from_mins(15);

/// After the agent hangs up, how long the voice must have been quiet before
/// the session ends: its goodbye is not cut off between two words.
pub const HANG_UP_QUIET: Duration = Duration::from_secs(1);
/// The longest the agent's goodbye may go on: the session then ends anyway.
pub const HANG_UP_WAIT: Duration = Duration::from_secs(6);

/// The agent hung up at `asked`; the voice has been quiet since `quiet`
/// (none while it speaks).
#[derive(Debug, Clone, Copy)]
struct HangUp {
    asked: Instant,
    quiet: Option<Instant>,
}

/// How long a reply that is only shown stays in `speaking`.
#[must_use]
pub fn caption_hold(reply: &str) -> Duration {
    let chars = u64::try_from(reply.chars().count()).unwrap_or(u64::MAX);
    Duration::from_millis(chars.saturating_mul(50).clamp(2_000, 15_000))
}

pub struct Machine {
    state: State,
    session: Option<Session>,
    idle_after: Duration,
    hold: Duration,
    next: u64,
    /// The page last said the droid's voice is audible: `speaking` then
    /// waits for the voice to stop rather than for the caption hold.
    voice_on: bool,
    /// The agent hung up; the session ends once the voice is quiet.
    hang_up: Option<HangUp>,
    /// Codex is doing work the call asked for ([`Event::Working`]).
    working: bool,
    /// The session whose voice call is up ([`Event::CallConnected`]).
    call: Option<String>,
    /// A quiet call ends after `idle_after`, as a session without one does
    /// (the `hang_up_when_quiet` setting).
    hang_up_when_quiet: bool,
}

impl Machine {
    #[must_use]
    pub fn new(idle_after: Duration) -> Self {
        Self {
            state: State::Idle,
            session: None,
            idle_after,
            hold: Duration::ZERO,
            next: 0,
            voice_on: false,
            hang_up: None,
            working: false,
            call: None,
            hang_up_when_quiet: false,
        }
    }

    /// Whether a quiet voice call ends after the idle time (`true`) or stays
    /// up until someone hangs up (`false`, the default).
    #[must_use]
    pub fn hang_up_when_quiet(mut self, on: bool) -> Self {
        self.hang_up_when_quiet = on;
        self
    }

    #[must_use]
    pub fn state(&self) -> &State {
        &self.state
    }

    #[must_use]
    pub fn session(&self) -> Option<&str> {
        self.session.as_ref().map(|s| s.id.as_str())
    }

    #[must_use]
    pub fn origin(&self) -> Option<Origin> {
        self.session.as_ref().map(|s| s.origin)
    }

    fn go(&mut self, state: State, out: &mut Vec<Effect>) {
        if self.state != state {
            self.state = state.clone();
            out.push(Effect::Show(state));
        }
    }

    fn open(&mut self, origin: Origin, now: Instant) -> String {
        self.next += 1;
        let id = format!("s-{}", self.next);
        self.session = Some(Session { id: id.clone(), origin, since: now });
        self.voice_on = false;
        self.hang_up = None;
        id
    }

    /// [`Event::Join`].
    fn join(&mut self, ready: bool, origin: Origin, now: Instant, out: &mut Vec<Effect>) -> Result<(), MachineError> {
        if !ready {
            return Err(MachineError::NotReady);
        }
        if self.state == State::Thinking {
            return Err(MachineError::Busy);
        }
        if self.session.is_none() {
            self.open(origin, now);
            self.go(State::Listening, out);
        }
        self.touch(now);
        Ok(())
    }

    /// [`Event::TurnHandedOff`].
    fn handed_off(&mut self, now: Instant, out: &mut Vec<Effect>) {
        if self.session.is_some() {
            self.touch(now);
            if self.state == State::Thinking {
                self.go(State::Listening, out);
            }
        }
    }

    /// [`Event::Working`].
    fn working(&mut self, on: bool, now: Instant) {
        self.working = on && self.session.is_some();
        self.touch(now);
    }

    fn touch(&mut self, now: Instant) {
        if let Some(s) = &mut self.session {
            s.since = now;
        }
    }

    fn close(&mut self, out: &mut Vec<Effect>) {
        self.hang_up = None;
        if self.session.take().is_some() {
            out.push(Effect::EndCall);
        }
        self.go(State::Idle, out);
    }

    fn tick(&mut self, now: Instant, out: &mut Vec<Effect>) {
        if self.hung_up(now) {
            self.close(out);
            return;
        }
        let since = self.session.as_ref().map(|s| now.saturating_duration_since(s.since));
        match (&self.state, since) {
            // A shown reply holds for its caption; a spoken one until
            // the voice stops, or goes quiet for too long.
            (State::Speaking, Some(t)) if (!self.voice_on && t >= self.hold) || t >= VOICE_STALE => {
                self.voice_on = false;
                self.touch(now);
                self.go(State::Listening, out);
            }
            (State::Listening, Some(t))
                if t >= self.idle_after && (!self.working || t >= WORK_MAX) && (self.hang_up_when_quiet || !self.in_call()) =>
            {
                self.close(out);
            }
            _ => {}
        }
    }

    fn connected(&mut self, now: Instant) {
        self.call = self.session.as_ref().map(|s| s.id.clone());
        self.touch(now);
    }

    /// The session's voice call is up.
    fn in_call(&self) -> bool {
        self.call.is_some() && self.call.as_deref() == self.session()
    }

    /// The agent hung up and its goodbye is over (or has gone on too long).
    fn hung_up(&self, now: Instant) -> bool {
        self.hang_up.filter(|_| self.session.is_some()).is_some_and(|h| {
            let quiet = h.quiet.is_some_and(|q| now.saturating_duration_since(q) >= HANG_UP_QUIET);
            quiet || now.saturating_duration_since(h.asked) >= HANG_UP_WAIT
        })
    }

    pub fn handle(&mut self, event: Event, now: Instant) -> Result<Vec<Effect>, MachineError> {
        let mut out = Vec::new();
        let ready = !matches!(self.state, State::Setup(_));
        match event {
            Event::SetupNeeded(reason) => {
                self.session = None;
                out.push(Effect::Caption(reason.clone()));
                self.go(State::Setup(reason), &mut out);
            }
            Event::SetupDone => {
                if !ready {
                    self.go(State::Idle, &mut out);
                }
            }
            Event::Wake(origin) => {
                if !ready {
                    return Err(MachineError::NotReady);
                }
                // A live session ignores the wake word: no second session.
                if self.session.is_none() {
                    self.open(origin, now);
                    self.go(State::Listening, &mut out);
                }
            }
            Event::StartSession { text, origin } => {
                if !ready {
                    return Err(MachineError::NotReady);
                }
                if self.state == State::Thinking {
                    return Err(MachineError::Busy);
                }
                let session = match &self.session {
                    Some(s) => s.id.clone(),
                    None => self.open(origin, now),
                };
                self.touch(now);
                match text {
                    Some(text) => {
                        self.go(State::Thinking, &mut out);
                        out.push(Effect::RunTurn { session, text });
                    }
                    None => self.go(State::Listening, &mut out),
                }
            }
            Event::Join(origin) => self.join(ready, origin, now, &mut out)?,
            Event::TurnHandedOff => self.handed_off(now, &mut out),
            Event::EndSession(id) => {
                if self.session() != Some(id.as_str()) {
                    return Err(MachineError::NotFound);
                }
                self.close(&mut out);
            }
            Event::TurnFinished(reply) => {
                if self.session.is_some() {
                    self.touch(now);
                    self.hold = caption_hold(&reply);
                    out.push(Effect::Caption(reply));
                    self.go(State::Speaking, &mut out);
                }
            }
            Event::Speaking(on) => {
                if self.session.is_some() {
                    self.voice_on = on;
                    self.touch(now);
                    if let Some(h) = &mut self.hang_up {
                        h.quiet = (!on).then_some(now);
                    }
                    if on {
                        self.go(State::Speaking, &mut out);
                    } else if self.state == State::Speaking {
                        // The voice stopped (or the user cut it off): back to
                        // listening. A turn still running stays `thinking`.
                        self.go(State::Listening, &mut out);
                    }
                }
            }
            Event::Activity => self.touch(now),
            Event::CallConnected => self.connected(now),
            Event::Working(on) => self.working(on, now),
            Event::CallEnded => {
                if self.session.is_some() && self.state != State::Thinking {
                    self.session = None;
                    self.go(State::Idle, &mut out);
                }
            }
            Event::HangUp => {
                if self.session.is_none() {
                    return Err(MachineError::NotFound);
                }
                self.hang_up = Some(HangUp { asked: now, quiet: (!self.voice_on).then_some(now) });
            }
            Event::Failed(reason) => {
                if self.session.take().is_some() {
                    out.push(Effect::EndCall);
                }
                out.push(Effect::Caption(reason.clone()));
                self.go(State::Error(reason), &mut out);
            }
            Event::Tick => self.tick(now, &mut out),
        }
        // Work belongs to its call: a call that ended takes it along.
        self.working &= self.session.is_some();
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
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
        assert_eq!(
            m.handle(Event::TurnFinished("Done.".into()), t).unwrap(),
            [Effect::Caption("Done.".into()), Effect::Show(State::Speaking)]
        );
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
}
