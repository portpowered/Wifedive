//! The input line under the droid with `voice = "wifedive"`
//! (`assets/inputline.js`, [`crate::avatar::line`]): the actor's side of its
//! three commands. Enter sends the typed text through the call link
//! ([`crate::wifedive::CallLink::say`]); Stop ends the call through it, as End call does; the
//! microphone, until the call's audio lands (wiring plan, Task 24), only
//! flips what the line shows. With another voice there is no line, and a
//! stray command is logged and does nothing.

use tokio::sync::oneshot;

use super::Actor;
use crate::avatar::Line;
use crate::wifedive::view::Phase;

impl Actor {
    /// What the page's input line shows: with wifedive only. The level is
    /// the microphone's, as the route reports it (`micLevel`); 0 (the meter
    /// sits still) with no call open.
    pub(super) fn line(&self) -> Option<Line> {
        self.link.as_ref().map(|_| Line {
            // A live call (however it began: Talk, the wake word, or typed text) shows Stop.
            mic: self.line.mic || self.call.up().is_some_and(|(_, phase)| phase != Phase::Ended),
            level: self.call.mic_level(),
            hotkey_worker: self.call.hotkey.map(|(worker, _)| worker),
            hotkey_chord: self.call.hotkey.map(|(_, chord)| chord),
        })
    }

    /// Enter: the typed text goes into the call; `said` gets whether it
    /// did. The text itself is never logged. A failure shows as the error
    /// card, as Talk's does (and the page keeps the text).
    pub(super) fn line_say(&mut self, text: &str, said: oneshot::Sender<bool>) {
        if self.link.is_none() {
            eprintln!("agent: typed text ignored: the input line is wifedive's");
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
            eprintln!("agent: microphone ignored: the input line is wifedive's");
            return;
        }
        self.line.mic = on;
        self.apply(Vec::new(), None);
    }

    /// Stop: the call ends (`end-call`, once) and so does the session, as
    /// End call ends them; the line is back to the microphone.
    pub(super) fn line_stop(&mut self) {
        if self.link.is_none() {
            eprintln!("agent: stop ignored: the input line is wifedive's");
            return;
        }
        self.hung_up();
        self.apply(Vec::new(), None);
    }
}
