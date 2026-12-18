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
    /// The error has been shown long enough, or its card was closed: back
    /// to idle. Only from the error state.
    Recover,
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

    fn wake(&mut self, ready: bool, origin: Origin, now: Instant, out: &mut Vec<Effect>) -> Result<(), MachineError> {
        if !ready {
            return Err(MachineError::NotReady);
        }
        // A live session ignores the wake word: no second session.
        if self.session.is_none() {
            self.open(origin, now);
            self.go(State::Listening, out);
        }
        Ok(())
    }

    fn start_session(
        &mut self,
        ready: bool,
        origin: Origin,
        text: Option<String>,
        now: Instant,
        out: &mut Vec<Effect>,
    ) -> Result<(), MachineError> {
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
                self.go(State::Thinking, out);
                out.push(Effect::RunTurn { session, text });
            }
            None => self.go(State::Listening, out),
        }
        Ok(())
    }

    fn speaking(&mut self, on: bool, now: Instant, out: &mut Vec<Effect>) {
        if self.session.is_some() {
            self.voice_on = on;
            self.touch(now);
            if let Some(h) = &mut self.hang_up {
                h.quiet = (!on).then_some(now);
            }
            if on {
                self.go(State::Speaking, out);
            } else if self.state == State::Speaking {
                // The voice stopped (or the user cut it off): back to
                // listening. A turn still running stays `thinking`.
                self.go(State::Listening, out);
            }
        }
    }

    fn turn_finished(&mut self, reply: String, now: Instant, out: &mut Vec<Effect>) {
        if self.session.is_some() {
            self.touch(now);
            self.hold = caption_hold(&reply);
            out.push(Effect::Caption(reply));
            self.go(State::Speaking, out);
        }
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
            Event::Wake(origin) => self.wake(ready, origin, now, &mut out)?,
            Event::StartSession { text, origin } => self.start_session(ready, origin, text, now, &mut out)?,
            Event::Join(origin) => self.join(ready, origin, now, &mut out)?,
            Event::TurnHandedOff => self.handed_off(now, &mut out),
            Event::EndSession(id) => {
                if self.session() != Some(id.as_str()) {
                    return Err(MachineError::NotFound);
                }
                self.close(&mut out);
            }
            Event::TurnFinished(reply) => self.turn_finished(reply, now, &mut out),
            Event::Speaking(on) => self.speaking(on, now, &mut out),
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
            Event::Recover if matches!(self.state, State::Error(_)) => self.go(State::Idle, &mut out),
            Event::Recover => {}
            Event::Tick => self.tick(now, &mut out),
        }
        // Work belongs to its call: a call that ended takes it along.
        self.working &= self.session.is_some();
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
