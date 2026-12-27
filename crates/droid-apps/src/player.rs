//! Plays whole sounds without waiting for the speaker.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use crate::app::Host;

pub const BUSY: &str = "The speaker is busy or cannot be reached";

type Answer = Result<(), String>;

/// A robot can take many seconds to answer a sound, and the panel must not stand still for that: then it
/// is asked on a thread of its own, and the answer comes later.
pub struct Player {
    answers: (Sender<Answer>, Receiver<Answer>),
    asking: bool,
}

impl Default for Player {
    fn default() -> Player {
        Player { answers: channel(), asking: false }
    }
}

impl Player {
    /// Plays `sound`. Answers with what came of it, or `None` when [`Player::answer`] will.
    pub fn play(&mut self, sound: Vec<i16>, host: &Host) -> Option<Answer> {
        if self.asking {
            return Some(Err(BUSY.to_owned()));
        }
        if host.sound.connected() {
            return Some(host.sound.play(&sound).map_err(|e| e.to_string()));
        }
        let (speaker, answers) = (Arc::clone(&host.sound), self.answers.0.clone());
        let ask = move || _ = answers.send(speaker.play(&sound).map_err(|e| e.to_string()));
        match std::thread::Builder::new().name("droid-sound".into()).spawn(ask) {
            Ok(_) => {
                self.asking = true;
                None
            }
            Err(e) => Some(Err(e.to_string())),
        }
    }

    #[cfg(test)]
    pub fn asking(&self) -> bool {
        self.asking
    }

    /// The answer to the last sound, once.
    pub fn answer(&mut self) -> Option<Answer> {
        let answer = self.answers.1.try_recv().ok()?;
        self.asking = false;
        Some(answer)
    }

    /// Waits for the answer to a sound that is still being asked for.
    pub fn last_answer(&mut self, limit: Duration) -> Option<Answer> {
        std::mem::take(&mut self.asking)
            .then(|| self.answers.1.recv_timeout(limit).unwrap_or_else(|_| Err("no answer before the end".to_owned())))
    }
}
