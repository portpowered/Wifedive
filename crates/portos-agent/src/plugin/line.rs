//! The avatar's input line. Wifedive uses the Skydive call link. The
//! local delegate can take a turn directly without opening a voice call.

use tokio::sync::{mpsc, oneshot};

use super::{Actor, Done, Event, Origin};
use crate::avatar::{Line, line::Command};
use crate::wifedive::view::Phase;

impl Actor {
    /// The local line only appears while idle or in the person's own
    /// session. Only the Skydive call link reports a microphone level.
    pub(super) fn line(&self) -> Option<Line> {
        if self.line.scope.is_some() {
            return matches!(self.machine.origin(), None | Some(Origin::User | Origin::Wake))
                .then_some(Line { mic: self.machine.session().is_some() && self.stream.is_some() && !self.text_session(), ..self.line });
        }
        self.link.as_ref().map(|_| Line {
            scope: None,
            // A live call (however it began: Talk, the wake word, or typed text) shows Stop.
            mic: self.line.mic || self.call.up().is_some_and(|(_, phase)| phase != Phase::Ended),
            level: self.call.mic_level(),
            hotkey_worker: self.call.hotkey.map(|(worker, _)| worker),
            hotkey_chord: self.call.hotkey.map(|(_, chord)| chord),
        })
    }

    /// The actor owns the text conversation until session end. A voice
    /// call's delegate lives separately inside its stream.
    pub(super) fn text_session(&self) -> bool {
        self.line.scope.is_some() && self.conversation.is_some()
    }

    /// Check ownership and scope in the actor, at the point of dispatch.
    /// A stale page cannot join a newer call, turn an external conversation
    /// into a local one, or cause a delayed Stop to cancel a later task.
    pub(super) fn local_line(&mut self, scope: u64, command: Command, done: &mpsc::Sender<Done>) -> bool {
        let Some(line) = self.line().filter(|line| line.scope == Some(scope)) else { return false };
        match command {
            Command::Say(text) if line.mic => self.start(Some(text), Origin::User, done).is_ok(),
            Command::Say(text) => self.try_handle(Event::StartSession { text: Some(text), origin: Origin::User }, done).is_ok(),
            Command::Stop if self.machine.session().is_some() => {
                self.hung_up();
                true
            }
            Command::Stop | Command::Mic(_) => false,
        }
    }

    /// Enter: the typed text goes into the call; `said` gets whether it
    /// did. The text itself is never logged. A failure shows as the error
    /// card, as Talk's does (and the page keeps the text).
    pub(super) fn line_say(&mut self, text: &str, said: oneshot::Sender<bool>) {
        if self.link.is_none() {
            eprintln!("agent: unscoped text ignored outside Wifedive");
            let _ = said.send(false);
            return;
        }
        // The call is starting as the text is submitted, not when the route first says so.
        if self.call.begin_start() {
            self.apply(Vec::new(), None);
        }
        let Some(link) = &self.link else { return };
        let (own, processes) = self.own_targets();
        link.say(text, (&own, &processes), self.call.seen(), said);
    }

    /// The microphone button: the line shows it on (the level meter and
    /// Stop) or off.
    pub(super) fn line_mic(&mut self, on: bool) {
        if self.link.is_none() {
            eprintln!("agent: microphone flag ignored outside Wifedive");
            return;
        }
        self.line.mic = on;
        self.apply(Vec::new(), None);
    }

    /// Stop: the call ends (`end-call`, once) and so does the session, as
    /// End call ends them; the line is back to the microphone.
    pub(super) fn line_stop(&mut self) {
        if self.link.is_none() {
            eprintln!("agent: unscoped stop ignored outside Wifedive");
            return;
        }
        self.hung_up();
        self.apply(Vec::new(), None);
    }
}
