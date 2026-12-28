//! A speaker that writes to memory, for benches and tests: mixed as on a [`Desk`](crate::Desk), as far ahead
//! as there, but time stands still until [`Tape::turn`] moves it on.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use droid_devices::{RobotError, SOUND_FRAME, Speaker};

use crate::desk::Voices;
use crate::mixer::{Begun, FRAME, Kind, LEAD, Mix, Voice, length};

pub struct Tape {
    start: Instant,
    /// The samples are [`LEAD`] ahead of the time.
    state: Mutex<(Mix, Vec<i16>)>,
}

impl Default for Tape {
    fn default() -> Tape {
        Tape { start: Instant::now(), state: Mutex::new((Mix::default(), vec![0; 4 * FRAME])) }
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
    pub fn time(&self) -> Duration {
        length(&self.state().1).saturating_sub(LEAD)
    }

    /// All that was handed over since the start, 48 kHz mono: what sounds until now, and 80 ms more.
    #[must_use]
    pub fn heard(&self) -> Vec<i16> {
        self.state().1.clone()
    }

    fn add(&self, voice: Voice) -> Begun {
        let begun = voice.begun();
        self.state().0.add(voice);
        begun
    }

    fn whole(&self, kind: Kind, pcm: &[i16]) -> Result<Duration, RobotError> {
        let now = self.now();
        self.state().0.whole(kind, pcm, now).ok_or(RobotError::SoundBusy)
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

    fn now(&self) -> Instant {
        self.start + self.time()
    }

    fn press(&self, sound: Vec<i16>, key: Option<usize>, at: Instant) -> Result<Begun, RobotError> {
        Ok(self.add(Voice::new(Kind::Music, sound, at).held_by(key)))
    }

    fn sing(&self, word: Vec<i16>, key: usize, at: Instant) -> Result<Begun, RobotError> {
        Ok(self.add(Voice::new(Kind::Sung, word, at).held_by(Some(key))))
    }

    fn release(&self, key: usize) {
        let now = self.now();
        self.state().0.release(key, now);
    }

    fn hush(&self) {
        self.state().0.hush();
    }

    fn set_volume(&self, percent: u32) {
        self.state().0.set_volume(percent);
    }

    fn broke_off(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_volume_is_that_of_everything_and_changes_without_a_click() {
        let tape = Tape::default();
        tape.set_volume(50);
        tape.press(vec![1000; 48_000], None, tape.now()).unwrap();
        tape.say(&vec![4000; 48_000]).unwrap();
        let play = |turns| (0..turns).for_each(|_| tape.turn());
        play(20);
        let level = || *tape.heard().last().unwrap();
        assert_eq!(level(), 2250, "speech, and half the music under it, at half");
        tape.set_volume(0);
        play(5);
        assert_eq!(level(), 0);
        tape.set_volume(250);
        play(5);
        assert_eq!(level(), 4500, "no louder than it is");
        let heard = tape.heard();
        let steps = heard[5760..].windows(2).map(|w| (w[1] - w[0]).abs()).max();
        assert!(steps <= Some(4), "{steps:?}");
        assert_eq!(heard[3840], 2499, "set in silence, it is there from the first sample");
    }

    #[test]
    fn a_sound_is_on_the_tape_where_it_was_played() {
        let tape = Tape::default();
        tape.turn();
        let at = tape.now() + Duration::from_micros(100_250);
        tape.press(vec![1000; 480], None, tape.now()).unwrap();
        tape.press(vec![500; 480], None, at).unwrap();
        tape.play(&vec![1000; 9600]).unwrap();
        assert_eq!(tape.play(&[1; 9]), Err(RobotError::SoundBusy));
        for _ in 0..20 {
            tape.turn();
        }
        assert_eq!(tape.time(), Duration::from_millis(420));
        let heard = tape.heard();
        assert_eq!(
            [4799, 4800, 5279, 5280, 14_399, 14_400].map(|i| heard[i]),
            [0, 2000, 2000, 1000, 1000, 0],
            "80 ms after it was asked for"
        );
        assert_eq!([5771, 5772, 6251, 6252].map(|i| heard[i]), [1000, 1500, 1500, 1000], "to the sample");
        let later = tape.now() + Duration::from_millis(200);
        let first = tape.press(vec![1000; 9600], Some(1), tape.now()).unwrap();
        assert!(!first.get());
        tape.turn();
        assert!(first.get(), "it is on its way");
        let hushed = tape.press(vec![1000; 9600], Some(2), later).unwrap();
        tape.hush();
        let heard = tape.heard();
        let released = [tape.press(vec![1000; 9600], Some(2), later).unwrap(), tape.sing(vec![1000; 9600], 3, later).unwrap()];
        tape.release(2);
        tape.release(3);
        for _ in 0..20 {
            tape.turn();
        }
        assert!(tape.heard()[heard.len()..].iter().all(|s| *s == 0), "nor does what was to come later");
        assert!(!hushed.get() && !released.iter().any(Begun::get));
    }
}
