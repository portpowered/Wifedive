//! The one holder of a device's speaker.
//!
//! On a speaker with a [`Line`] everything is mixed into one stream: speech, whole sounds and
//! music sound together, and the rest is at half its loudness while something is said. A
//! speaker without one, or whose line is down, gets whole sounds one at a time and refuses the
//! next while one plays.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use droid_devices::{Line, RobotError, SOUND_FRAME, Speaker};

#[cfg(doc)]
use crate::mixer::SOON;
use crate::mixer::{Begun, Delivery, Kind, Mixer, Voice, length};

/// A speaker that several things can sound on. [`Speaker::play`] plays a whole sound, one at a time.
pub trait Voices: Speaker {
    /// Whether sounds are mixed: held keys need that.
    fn mixes(&self) -> bool;

    /// Whether a sound of music ends when its key is let go. A speaker that does not mix may still do that.
    fn holds(&self) -> bool {
        self.mixes()
    }

    /// Whether a sound goes into the mix now, at once. Otherwise [`Speaker::play`] may hand it over another
    /// way, which can take many seconds.
    fn connected(&self) -> bool;

    /// Says `pcm`, one sentence at a time; how long until it is through.
    ///
    /// # Errors
    /// As [`Speaker::play`]: [`RobotError::SoundBusy`] while another sentence is said, or, where sounds
    /// are not mixed, while anything plays.
    fn say(&self, pcm: &[i16]) -> Result<Duration, RobotError>;

    /// The time on the clock that [`Voices::press`] plays by.
    fn now(&self) -> Instant {
        Instant::now()
    }

    /// Plays a sound of music over whatever plays, for `key` when letting go of that ends it. It begins at
    /// the sample that is due `at`, or with the next frame when that is [`SOON`] or less away: the frames
    /// before are on their way to the speaker already. The answer tells when it has begun.
    ///
    /// # Errors
    /// [`RobotError::SoundBusy`]: the speaker does not mix, or its line is down.
    fn press(&self, sound: Vec<i16>, key: Option<usize>, at: Instant) -> Result<Begun, RobotError>;

    /// [`Voices::press`] for a sung word: the music is quieter beside it, as beside speech.
    ///
    /// # Errors
    /// As [`Voices::press`].
    fn sing(&self, word: Vec<i16>, key: usize, at: Instant) -> Result<Begun, RobotError>;

    /// Lets go of `key`, and forgets what was to begin for it later.
    fn release(&self, key: usize);

    /// Ends all music and singing, also what was to begin later. Whole sounds and speech play to their end.
    fn hush(&self);

    /// How loud everything is from now on, in percent; 100 at first. A whole sound that a speaker which does not mix
    /// has taken stays as it is.
    fn set_volume(&self, percent: u32);

    /// Whether the line broke off since the last call.
    fn broke_off(&self) -> bool;
}

/// Mixes everything that sounds on one open device onto its speaker.
pub struct Desk {
    mixer: Arc<Mixer>,
    line: Arc<Through>,
    /// The line broke off, and nobody has asked since.
    broke: AtomicBool,
    /// For sounds that do not go through the mixer, in percent.
    volume: AtomicU32,
}

impl Desk {
    #[must_use]
    pub fn new(speaker: Arc<dyn Speaker>) -> Desk {
        Desk::with_mixer(Arc::default(), speaker)
    }

    /// The same over a mixer that somebody else plays on too: a speaker takes the frames of one mixer only.
    #[must_use]
    pub fn with_mixer(mixer: Arc<Mixer>, speaker: Arc<dyn Speaker>) -> Desk {
        Desk { mixer, line: Arc::new(Through(speaker)), broke: AtomicBool::default(), volume: AtomicU32::new(100) }
    }

    /// How the mixed frames went out so far.
    #[must_use]
    pub fn delivery(&self) -> Delivery {
        self.mixer.delivery()
    }

    fn whole(&self, kind: Kind, pcm: &[i16]) -> Result<Duration, RobotError> {
        if self.line.connected() {
            return self.mixer.whole(&self.line, kind, pcm).ok_or(RobotError::SoundBusy);
        }
        // A robot may take it another way.
        let volume = i32::try_from(self.volume.load(Ordering::Relaxed)).unwrap_or(100);
        let played = if volume == 100 {
            self.line.0.play(pcm)
        } else {
            let quieter: Vec<i16> = pcm.iter().map(|x| i16::try_from(i32::from(*x) * volume / 100).unwrap_or_default()).collect();
            self.line.0.play(&quieter)
        };
        played.map(|()| length(pcm))
    }

    /// Goes on with speech that is made while it plays, a piece at a time.
    ///
    /// # Errors
    /// [`RobotError::SoundBusy`]: the speaker takes whole sounds only, or its line is down. The piece is lost.
    pub fn talk(&self, pcm: &[i16]) -> Result<(), RobotError> {
        if !self.line.connected() {
            return Err(RobotError::SoundBusy);
        }
        self.mixer.talk(&self.line, pcm);
        Ok(())
    }

    fn add(&self, voice: Voice) -> Result<Begun, RobotError> {
        if !self.line.connected() {
            return Err(RobotError::SoundBusy);
        }
        // The mixer takes nothing until it is asked. This sound may play, and whoever asks next is told all the same.
        self.broke.fetch_or(self.mixer.failed(), Ordering::AcqRel);
        let begun = voice.begun();
        self.mixer.add(&self.line, voice).map(|()| begun).map_err(|_| RobotError::SoundBusy)
    }
}

impl Speaker for Desk {
    fn play(&self, pcm: &[i16]) -> Result<(), RobotError> {
        self.whole(Kind::Sound, pcm).map(drop)
    }
}

impl Voices for Desk {
    fn mixes(&self) -> bool {
        self.line.0.line().is_some()
    }

    fn connected(&self) -> bool {
        self.line.connected()
    }

    fn say(&self, pcm: &[i16]) -> Result<Duration, RobotError> {
        self.whole(Kind::Speech, pcm)
    }

    fn press(&self, sound: Vec<i16>, key: Option<usize>, at: Instant) -> Result<Begun, RobotError> {
        self.add(Voice::new(Kind::Music, sound, at).held_by(key))
    }

    fn sing(&self, word: Vec<i16>, key: usize, at: Instant) -> Result<Begun, RobotError> {
        self.add(Voice::new(Kind::Sung, word, at).held_by(Some(key)))
    }

    fn release(&self, key: usize) {
        self.mixer.release(key);
    }

    fn hush(&self) {
        self.mixer.hush();
    }

    fn set_volume(&self, percent: u32) {
        let percent = percent.min(100);
        self.volume.store(percent, Ordering::Relaxed);
        self.mixer.set_volume(percent);
    }

    fn broke_off(&self) -> bool {
        self.broke.swap(false, Ordering::AcqRel) | self.mixer.failed()
    }
}

/// The speaker's line, for as long as it has one.
struct Through(Arc<dyn Speaker>);

impl Line for Through {
    fn connected(&self) -> bool {
        self.0.line().is_some_and(Line::connected)
    }
    fn send(&self, frame: &[i16; SOUND_FRAME]) -> bool {
        self.0.line().is_some_and(|l| l.send(frame))
    }
    fn sent(&self) -> u64 {
        self.0.line().map_or(0, Line::sent)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    /// A speaker that streams while its line is up, and takes whole sounds until it is busy.
    #[derive(Default)]
    struct Fake {
        streams: bool,
        down: AtomicBool,
        busy: AtomicBool,
        streamed: Mutex<Vec<i16>>,
        played: Mutex<Vec<Vec<i16>>>,
    }

    impl Line for Fake {
        fn connected(&self) -> bool {
            !self.down.load(Ordering::Acquire)
        }
        fn send(&self, frame: &[i16; SOUND_FRAME]) -> bool {
            self.streamed.lock().unwrap().extend(frame);
            true
        }
        fn sent(&self) -> u64 {
            (self.streamed.lock().unwrap().len() / SOUND_FRAME) as u64
        }
    }

    impl Speaker for Fake {
        fn line(&self) -> Option<&dyn Line> {
            self.streams.then_some(self)
        }
        fn play(&self, pcm: &[i16]) -> Result<(), RobotError> {
            if self.busy.load(Ordering::Acquire) {
                return Err(RobotError::SoundBusy);
            }
            self.played.lock().unwrap().push(pcm.to_vec());
            Ok(())
        }
    }

    fn until(what: &str, ready: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !ready() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(2)); // a poll interval inside a deadline loop
        }
    }

    #[test]
    fn a_speaker_for_whole_sounds_gets_them_as_they_are_and_says_when_it_is_busy() {
        let speaker = Arc::new(Fake::default());
        let desk = Desk::new(Arc::clone(&speaker) as Arc<dyn Speaker>);
        assert!(!desk.mixes());
        assert_eq!(desk.say(&[1; 4800]), Ok(Duration::from_millis(100)));
        assert_eq!(desk.play(&[2; 9]), Ok(()));
        assert_eq!(*speaker.played.lock().unwrap(), [vec![1; 4800], vec![2; 9]]);
        desk.set_volume(30);
        assert_eq!(desk.play(&[-1000; 9]), Ok(()));
        assert_eq!(speaker.played.lock().unwrap().pop(), Some(vec![-300; 9]));
        speaker.busy.store(true, Ordering::Release);
        assert_eq!(desk.say(&[1; 9]), Err(RobotError::SoundBusy));
        assert_eq!(desk.play(&[1; 9]), Err(RobotError::SoundBusy));
        assert_eq!(desk.press(vec![1; 9], None, Instant::now()).unwrap_err(), RobotError::SoundBusy);
        assert_eq!(desk.delivery(), Delivery::default());
    }

    #[test]
    fn a_mixer_that_two_play_on_sounds_and_ends_as_one() {
        let speaker = Arc::new(Fake { streams: true, ..Fake::default() });
        let mixer = Arc::new(Mixer::default());
        let [one, two] = [(); 2].map(|()| Desk::with_mixer(Arc::clone(&mixer), Arc::clone(&speaker) as Arc<dyn Speaker>));
        assert!(one.mixes() && one.holds());
        for desk in [&one, &two] {
            desk.press(vec![100; 48_000 * 60], Some(1), Instant::now()).unwrap();
        }
        until("both at once", || speaker.streamed.lock().unwrap().last() == Some(&200));
        one.hush();
        until("both to end", || !mixer.busy());
    }

    #[test]
    fn a_line_mixes_all_and_one_that_breaks_is_told_of_once() {
        let speaker = Arc::new(Fake { streams: true, ..Fake::default() });
        let desk = Desk::new(Arc::clone(&speaker) as Arc<dyn Speaker>);
        let long = vec![100; 48_000 * 60];
        desk.press(long.clone(), Some(3), Instant::now()).unwrap();
        desk.play(&long).unwrap();
        desk.say(&long).unwrap();
        assert_eq!((desk.say(&[1; 9]), desk.play(&[1; 9])), (Err(RobotError::SoundBusy), Err(RobotError::SoundBusy)));
        until("all three at once, two at half their loudness", || speaker.streamed.lock().unwrap().last() == Some(&200));
        desk.release(3);
        until("the key to end", || speaker.streamed.lock().unwrap().last() == Some(&150));
        assert!(speaker.played.lock().unwrap().is_empty() && !desk.broke_off());

        speaker.down.store(true, Ordering::Release);
        until("the cut to be noticed", || !desk.mixer.busy());
        assert!(desk.broke_off() && !desk.broke_off());
        // The line is down, but the speaker may take a sound another way.
        assert_eq!(desk.say(&[7; 9]), Ok(Duration::ZERO));
        assert_eq!(*speaker.played.lock().unwrap(), [[7; 9]]);
        assert_eq!(desk.press(vec![1; 9], None, Instant::now()).unwrap_err(), RobotError::SoundBusy);

        speaker.down.store(false, Ordering::Release);
        let before = speaker.sent();
        desk.say(&[9; 9]).unwrap();
        until("speech again", || speaker.sent() > before);
        assert!(!desk.broke_off() && desk.delivery().frames == speaker.sent());

        desk.press(vec![100; 48_000 * 60], None, Instant::now()).unwrap();
        speaker.down.store(true, Ordering::Release);
        until("the cut to be noticed", || !desk.mixer.busy());
        speaker.down.store(false, Ordering::Release);
        desk.press(vec![1; 9], None, Instant::now()).unwrap();
        assert!(desk.broke_off() && !desk.broke_off(), "a sound after it does not hide it");
    }
}
