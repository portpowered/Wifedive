//! A speaker that writes to memory, for benches and tests: mixed as on a [`Desk`](crate::Desk), but
//! time stands still until [`Tape::turn`] moves it on.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use droid_devices::{RobotError, SOUND_FRAME, Speaker};

use crate::desk::Voices;
use crate::mixer::{Kind, Mix, Voice, length};

pub struct Tape {
    start: Instant,
    state: Mutex<(Mix, Vec<i16>)>,
}

impl Default for Tape {
    fn default() -> Tape {
        Tape { start: Instant::now(), state: Mutex::default() }
    }
}

impl Tape {
    fn state(&self) -> MutexGuard<'_, (Mix, Vec<i16>)> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lets 20 ms pass and writes down what sounds in them, silence too.
    pub fn turn(&self) {
        let mut state = self.state();
        let at = self.start + length(&state.1);
        let frame = state.0.frame(at).unwrap_or([0; SOUND_FRAME]);
        state.1.extend(frame);
    }

    /// The time that has passed.
    #[must_use]
    pub fn now(&self) -> Duration {
        length(&self.state().1)
    }

    /// All that sounded since the start, 48 kHz mono.
    #[must_use]
    pub fn heard(&self) -> Vec<i16> {
        self.state().1.clone()
    }

    fn whole(&self, kind: Kind, pcm: &[i16]) -> Result<Duration, RobotError> {
        let mut state = self.state();
        let now = self.start + length(&state.1);
        state.0.whole(kind, pcm, now).ok_or(RobotError::SoundBusy)
    }
}

impl Speaker for Tape {
    fn play(&self, pcm: &[i16]) -> Result<(), RobotError> {
        self.whole(Kind::Sound, pcm).map(drop)
    }
}

impl Voices for Tape {
    fn mixes(&self) -> bool {
        true
    }

    fn connected(&self) -> bool {
        true
    }

    fn say(&self, pcm: &[i16]) -> Result<Duration, RobotError> {
        self.whole(Kind::Speech, pcm)
    }

    fn press(&self, sound: Vec<i16>, key: Option<usize>) -> Result<(), RobotError> {
        let mut state = self.state();
        let now = self.start + length(&state.1);
        let mut voice = Voice::new(Kind::Music, sound, now);
        voice.key = key;
        state.0.add(voice);
        Ok(())
    }

    fn release(&self, key: usize) {
        self.state().0.release(key);
    }

    fn hush(&self) {
        self.state().0.hush();
    }

    fn broke_off(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sound_is_on_the_tape_where_it_was_played() {
        let tape = Tape::default();
        tape.turn();
        tape.press(vec![1000; 480], None).unwrap();
        tape.play(&vec![1000; 9600]).unwrap();
        assert_eq!(tape.play(&[1; 9]), Err(RobotError::SoundBusy));
        for _ in 0..20 {
            tape.turn();
        }
        assert_eq!(tape.now(), Duration::from_millis(420));
        let heard = tape.heard();
        assert_eq!([959, 960, 1439, 1440, 10_559, 10_560].map(|i| heard[i]), [0, 2000, 2000, 1000, 1000, 0]);
        tape.press(vec![1000; 9600], Some(1)).unwrap();
        tape.hush();
        tape.turn();
        assert!(tape.heard()[960 * 21..].iter().all(|s| *s == 0));
    }
}
