//! Overlapping sounds on one speaker that takes a stream of 20 ms frames. No sound from the
//! microphone enters it.
//!
//! Every frame has its time: the first plays at once, and each one 20 ms after the one before it.
//! The mixer hands frames over [`LEAD`] ahead of that, so a computer that is busy for a moment loses
//! nothing: the next turn sends what is missing. A longer stall empties the lead. Then the rest of
//! the sound plays later than planned, from a new start, and the [`Delivery`] counts it. No turn ever
//! sends more than the lead (4 frames), whatever it missed.

use std::ops::Add;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub use droid_devices::{Line, SOUND_FRAME as FRAME};

use crate::sounds::SAMPLE_RATE;

/// The most sounds at the same time. One more takes the place of the oldest key or tune: whole sounds and
/// speech play to their end.
pub const MAX_VOICES: usize = 24;
const PERIOD: Duration = Duration::from_millis(20);
/// How far ahead of its time a frame is handed over: 4 frames.
pub const LEAD: Duration = Duration::from_millis(80);
/// A sound that begins this far ahead, or further, begins exactly when it is due: every frame up to there may
/// have been handed over by now.
pub const SOON: Duration = Duration::from_millis(100);
/// How long speech that is made while it plays is kept back at its start: a piece may come that much later than the
/// one before it, less [`LEAD`] and a turn of the sender, and none is missed. A service that falls behind while it speaks
/// uses this up bit by bit, so it is filled again at each pause between words, which gets longer by what is missing.
pub const KEPT_BACK: Duration = Duration::from_millis(200);
/// Fade when a key is let go or a sound makes room for another, in samples (10 ms).
const RELEASE: usize = 480;
/// Speech below this is at a pause in it, or at its end (-36 dB).
const QUIET: u16 = 500;
/// The shortest a key sounds, in samples (120 ms).
const SHORTEST: usize = 5760;
/// How long everything else takes to go down to half its loudness when speech begins, and to come
/// back after it, in samples (50 ms).
const DUCK: i64 = 2400;
/// The whole of a sound, in the parts that the volume counts in: 50 ms of samples.
const FULL: i32 = 2400;

/// How a mixer's frames went out. Nothing of what they sound like.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Delivery {
    /// Frames of 20 ms that were handed over.
    pub frames: u64,
    /// Periods of 20 ms that passed without their frame because the lead was used up: how long it was silent.
    /// The frames themselves are not lost, they play that much later.
    pub late_frames: u64,
    /// How often speech that is made while it plays stopped while it was still loud, because the rest of it came too
    /// late. Where it ends by itself it is quiet, and does not count.
    pub cut_off: u64,
    /// The longest time between two turns of the sender while something sounded; about 20 ms when all is well.
    pub longest_stall: Duration,
}

impl Add for Delivery {
    type Output = Delivery;
    fn add(self, other: Delivery) -> Delivery {
        Delivery {
            frames: self.frames + other.frames,
            late_frames: self.late_frames + other.late_frames,
            cut_off: self.cut_off + other.cut_off,
            longest_stall: self.longest_stall.max(other.longest_stall),
        }
    }
}

/// What a voice is to the others.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Music: keys, tunes and drums, any number at once, ended by [`Mixer::hush`].
    Music,
    /// A whole sound: one at a time, to its end.
    Sound,
    /// Speech: as a whole sound, and what else plays is at half its loudness meanwhile.
    Speech,
    /// A sung word: as music, and what else plays is quieter as beside speech.
    Sung,
}

impl Kind {
    fn is_voice(self) -> bool {
        matches!(self, Kind::Speech | Kind::Sung)
    }
}

/// Whether a sound that was taken for later has begun. One that is ended or forgotten before that never does.
#[derive(Clone, Debug, Default)]
pub struct Begun(Arc<AtomicBool>);

impl Begun {
    /// Of a sound that begins at once.
    #[must_use]
    pub fn now() -> Begun {
        let begun = Begun::default();
        begun.begin();
        begun
    }

    fn begin(&self) {
        self.0.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn get(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

pub(crate) struct Voice {
    kind: Kind,
    pub(crate) key: Option<usize>,
    samples: Vec<i16>,
    cursor: usize,
    start: Instant,
    begun: Begun,
    /// It fades out to make room, and no longer counts.
    leaving: bool,
    /// More of it may come, or not in time: its last samples fade out, and what comes after them fades in.
    streams: bool,
    /// When the last piece of it came, if it comes in pieces.
    came: Option<Instant>,
    /// It waits at a pause for more to come.
    waiting: bool,
    /// The last sample that was played.
    last: i16,
}

impl Voice {
    pub(crate) fn new(kind: Kind, samples: Vec<i16>, start: Instant) -> Voice {
        Voice {
            kind,
            key: None,
            samples,
            cursor: 0,
            start,
            begun: Begun::default(),
            leaving: false,
            streams: false,
            came: None,
            waiting: false,
            last: 0,
        }
    }

    /// Ends when `key` is let go.
    pub(crate) fn held_by(self, key: Option<usize>) -> Voice {
        Voice { key, ..self }
    }

    pub(crate) fn begun(&self) -> Begun {
        self.begun.clone()
    }

    fn left(&self) -> usize {
        self.samples.len() - self.cursor
    }

    /// Whether speech that comes in pieces is at a pause that can be made longer, for the frame at `at`: too little is
    /// kept back, and more is still coming.
    fn waits(&self, at: Instant) -> bool {
        self.streams
            && !self.leaving
            && self.begun.get()
            && length(&self.samples[self.cursor..]) < KEPT_BACK
            && self.came.is_some_and(|came| at < came + KEPT_BACK)
            && self.samples[self.cursor..].iter().take(FRAME).all(|x| x.unsigned_abs() <= QUIET)
    }

    /// Ends it at sample `end` with a fade.
    fn fade_out(&mut self, end: usize) {
        self.samples.truncate(end);
        fade(self.samples.iter_mut().rev());
    }

    fn leave(&mut self) {
        self.key = None;
        self.leaving = true;
        // One that is as good as over ends as it would have.
        if self.left() > RELEASE {
            self.fade_out(self.cursor + RELEASE);
        }
    }
}

/// Lets sound begin at nothing, over [`RELEASE`] samples. In reverse it ends so.
fn fade<'a>(samples: impl Iterator<Item = &'a mut i16>) {
    for (i, x) in samples.take(RELEASE).enumerate() {
        *x = i16::try_from(i32::from(*x) * i32::try_from(i).unwrap_or(0) / 480).unwrap_or_default();
    }
}

#[derive(Default)]
pub(crate) struct Mix {
    voices: Vec<Voice>,
    /// When the next frame plays, or would have.
    next: Option<Instant>,
    /// The sender's last turn, while a stream goes on.
    turn: Option<Instant>,
    expected: u64,
    flush: u8,
    level: i32,
    /// How far everything but speech is turned down: none at 0, half at [`DUCK`].
    duck: i64,
    /// How much of the sound is taken away, of [`FULL`]: what is asked for, and where it is on the way there.
    quieter: i32,
    taken: i32,
    tail: Option<Instant>,
    failed: bool,
    closed: bool,
    delivery: Delivery,
}

impl Mix {
    /// How loud everything is, in percent. A change takes [`FULL`] samples at most, so it makes no click.
    pub(crate) fn set_volume(&mut self, percent: u32) {
        self.quieter = FULL - i32::try_from(percent.min(100)).unwrap_or(100) * FULL / 100;
        if self.idle() {
            self.taken = self.quieter;
        }
    }

    /// The frame that plays at `at`; `None` when nothing does.
    pub(crate) fn frame(&mut self, at: Instant) -> Option<[i16; FRAME]> {
        let mut sum = [0_i32; FRAME];
        let mut speech = [0_i32; FRAME];
        let (mut ready, mut speaking) = (false, false);
        self.voices.retain_mut(|v| {
            let wait = v.start.saturating_duration_since(at);
            // One that begins soon is waited for with silence: the frames before it keep the time.
            ready |= wait <= SOON;
            let from = usize::try_from((wait.as_nanos() * u128::from(SAMPLE_RATE) + 500_000_000) / 1_000_000_000).unwrap_or(FRAME);
            if from >= FRAME {
                return true;
            }
            speaking |= v.kind.is_voice();
            if v.waits(at) {
                if !std::mem::replace(&mut v.waiting, true) {
                    // From where it was to nothing, so that it makes no click.
                    let mut down = [v.last; RELEASE];
                    fade(down.iter_mut().rev());
                    speech.iter_mut().zip(down).for_each(|(total, x)| *total += i32::from(x));
                }
                return true;
            }
            if std::mem::take(&mut v.waiting) {
                let cursor = v.cursor;
                fade(v.samples[cursor..].iter_mut());
            }
            v.begun.begin();
            let n = (FRAME - from).min(v.left());
            if v.streams && v.left() < n + RELEASE {
                // Nothing more has come. A voice that stops in the middle of a wave clicks, so it fades out here; what
                // would be left for the next frame is too short for that.
                v.samples.truncate(v.cursor + n);
                let last = &mut v.samples[v.cursor..];
                self.delivery.cut_off += u64::from(last.iter().any(|x| x.unsigned_abs() > QUIET));
                fade(last.iter_mut().rev());
            }
            let into = if v.kind.is_voice() { &mut speech } else { &mut sum };
            for (total, &x) in into[from..].iter_mut().zip(&v.samples[v.cursor..v.cursor + n]) {
                *total += i32::from(x);
            }
            v.cursor += n;
            v.last = v.samples[..v.cursor].last().copied().unwrap_or_default();
            v.left() > 0
        });
        if ready {
            // Flush the Opus lookahead and bridge brief gaps between notes. Without
            // this the receiver can conceal a missing packet by repeating the tail.
            self.flush = 6;
        } else if self.flush > 0 {
            self.flush -= 1;
        } else {
            self.level = 0;
            self.duck = 0;
            self.taken = self.quieter;
            return None;
        }
        for (total, &said) in sum.iter_mut().zip(&speech) {
            self.duck = if speaking { (self.duck + 1).min(DUCK) } else { (self.duck - 1).max(0) };
            let others = i64::from(*total) * (2 * DUCK - self.duck) / (2 * DUCK);
            *total = i32::try_from(others).unwrap_or_default() + said;
        }
        let mut frame = limit(&sum, &mut self.level);
        for x in &mut frame {
            self.taken += (self.quieter - self.taken).signum();
            *x = i16::try_from(i32::from(*x) * (FULL - self.taken) / FULL).unwrap_or_default();
        }
        Some(frame)
    }

    /// Hands over the frames up to [`LEAD`] from `now`; `false` when one was not taken.
    fn send(&mut self, line: &dyn Line, now: Instant) -> bool {
        if let Some(turn) = self.turn {
            self.delivery.longest_stall = self.delivery.longest_stall.max(now.saturating_duration_since(turn));
        }
        let mut next = self.next.unwrap_or(now);
        if next < now {
            if self.turn.is_some() {
                let behind = (now - next).as_nanos().div_ceil(PERIOD.as_nanos());
                self.delivery.late_frames += u64::try_from(behind).unwrap_or_default();
            }
            next = now;
        }
        while next < now + LEAD {
            let Some(frame) = self.frame(next) else { break };
            if !line.send(&frame) {
                return false;
            }
            self.expected += 1;
            self.delivery.frames += 1;
            self.tail = Some(now + Duration::from_millis(100));
            next += PERIOD;
        }
        self.next = Some(next);
        self.turn = (self.flush > 0).then_some(now);
        true
    }

    fn pump(&mut self, line: &dyn Line, now: Instant) {
        let cut = !self.voices.is_empty() && !line.connected();
        let mut broke = cut || !self.send(line, now);
        if let Some(t) = self.tail
            && now >= t
        {
            if line.sent() >= self.expected {
                self.tail = None;
            } else if now >= t + Duration::from_millis(350) {
                broke = true;
            }
        }
        if broke {
            self.failed = true;
            // A dropped frame must not poison every later cue's drain target.
            self.expected = line.sent();
            self.voices.clear();
            self.flush = 0;
            self.duck = 0;
            self.tail = None;
            (self.next, self.turn) = (None, None);
        }
    }

    fn idle(&self) -> bool {
        self.voices.is_empty() && self.flush == 0 && self.tail.is_none()
    }

    /// Before a sound is added.
    fn wake(&mut self, line: &dyn Line) {
        if self.idle() {
            // The line may have been opened again since the last sound.
            self.expected = line.sent();
        }
    }

    /// Adds a voice, in the place of the oldest key or tune when there are [`MAX_VOICES`]. A sung word stays, as speech does.
    pub(crate) fn add(&mut self, voice: Voice) {
        if self.voices.iter().filter(|v| !v.leaving).count() >= MAX_VOICES
            && let Some(oldest) = self.voices.iter().position(|v| !v.leaving && v.kind == Kind::Music)
        {
            if self.voices[oldest].cursor == 0 {
                self.voices.remove(oldest);
            } else {
                self.voices[oldest].leave();
            }
        }
        self.voices.push(voice);
    }

    /// Plays a whole sound; how long from `now` until it is through. `None` while another of its kind
    /// plays. One that is through within a lead and a period is followed without a gap: a sound can come that
    /// much later than it was asked for, and the next one, asked for a sound's length after it, must not
    /// be refused for that.
    pub(crate) fn whole(&mut self, kind: Kind, samples: &[i16], now: Instant) -> Option<Duration> {
        let ahead = self.next.map_or(Duration::ZERO, |next| next.saturating_duration_since(now));
        let mut voice = Voice::new(kind, Vec::new(), now);
        if let Some(i) = self.voices.iter().position(|v| v.kind == kind && !v.leaving) {
            if ahead + length(&self.voices[i].samples[self.voices[i].cursor..]) > LEAD + PERIOD {
                return None;
            }
            voice = self.voices.remove(i);
            voice.samples.drain(..voice.cursor);
            voice.cursor = 0;
        }
        voice.samples.extend_from_slice(samples);
        // The sender may take one more period to notice.
        let through = ahead + PERIOD + length(&voice.samples);
        self.add(voice);
        Some(through)
    }

    /// Goes on with speech that is made while it plays. The first of it waits [`KEPT_BACK`], for the rest to be there in
    /// time also when it comes unevenly; so does what comes after a gap. Returns how long it is until all of it
    /// has been played.
    pub(crate) fn talk(&mut self, samples: &[i16], now: Instant) -> Duration {
        if let Some(voice) = self.voices.iter_mut().find(|v| v.kind == Kind::Speech && !v.leaving) {
            voice.samples.drain(..voice.cursor);
            voice.cursor = 0;
            voice.samples.extend_from_slice(samples);
            voice.came = Some(now);
            voice.start.saturating_duration_since(now) + length(&voice.samples)
        } else {
            let mut samples = samples.to_vec();
            fade(samples.iter_mut());
            let through = KEPT_BACK + length(&samples);
            self.add(Voice { streams: true, came: Some(now), ..Voice::new(Kind::Speech, samples, now + KEPT_BACK) });
            through
        }
    }

    /// Ends every sound but whole ones and speech.
    pub(crate) fn hush(&mut self) {
        self.voices.retain(|v| !matches!(v.kind, Kind::Music | Kind::Sung));
    }

    pub(crate) fn release(&mut self, key: usize, now: Instant) {
        self.voices.retain(|v| v.key != Some(key) || v.cursor > 0 || v.start <= now);
        for v in self.voices.iter_mut().filter(|v| v.key == Some(key)) {
            v.key = None;
            v.fade_out((v.cursor + RELEASE).max(SHORTEST));
        }
    }
}

/// How long `pcm` (48 kHz mono) plays.
#[must_use]
pub fn length(pcm: &[i16]) -> Duration {
    Duration::from_millis(u64::try_from(pcm.len()).unwrap_or(u64::MAX).saturating_mul(1000) / u64::from(SAMPLE_RATE))
}

// Sum in a wide accumulator before applying gain. Look one frame ahead
// for peaks, then release gently instead of hard-clipping overlapping keys.
fn limit(sum: &[i32; FRAME], level: &mut i32) -> [i16; FRAME] {
    const CEILING: i32 = 26_000;
    let peak = sum.iter().map(|v| v.abs()).max().unwrap_or_default().max(CEILING);
    let previous = (*level).max(peak);
    *level = peak.max(previous - (previous - CEILING) / 6 - 1);
    let mut out = [0; FRAME];
    for (i, (&sample, dest)) in sum.iter().zip(&mut out).enumerate() {
        let t = i32::try_from(i + 1).unwrap_or(960);
        let gain = previous + (*level - previous) * t / 960;
        *dest = i16::try_from(i64::from(sample) * i64::from(CEILING) / i64::from(gain)).unwrap_or_default();
    }
    out
}

/// Plays sounds over each other on a [`Line`]. Its thread starts with the first sound and ends
/// when the mixer is dropped.
#[derive(Default)]
pub struct Mixer {
    inner: Arc<Mutex<Mix>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Mixer {
    fn state(&self) -> MutexGuard<'_, Mix> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How loud everything is from now on, in percent.
    pub fn set_volume(&self, percent: u32) {
        self.state().set_volume(percent);
    }

    /// Whether a sound plays, waits, or has not reached the speaker yet.
    #[must_use]
    pub fn busy(&self) -> bool {
        !self.state().idle()
    }

    /// Ends every sound. What has been handed over already, no more than [`LEAD`] and a period, still
    /// plays.
    pub fn stop(&self) {
        self.state().voices.clear();
    }

    /// Discard buffered streaming speech. Whole sentences, music and sound
    /// effects keep playing. Frames already handed to the line cannot be recalled.
    pub fn interrupt_speech(&self) {
        self.state().voices.retain(|voice| !voice.streams);
    }

    /// Ends every sound but whole ones and speech, as [`Mixer::stop`] does.
    pub(crate) fn hush(&self) {
        self.state().hush();
    }

    /// Whether the line broke off since the last call.
    #[must_use]
    pub fn failed(&self) -> bool {
        std::mem::take(&mut self.state().failed)
    }

    /// How the frames went out so far.
    #[must_use]
    pub fn delivery(&self) -> Delivery {
        self.state().delivery
    }

    /// Fades out the sounds of `key`, and forgets those that are to begin later.
    pub fn release(&self, key: usize) {
        self.state().release(key, Instant::now());
    }

    /// Plays `samples` (48 kHz mono) on `line` after `delay`, for `key` when a held key may end
    /// it. Every sound of a mixer goes to the line of the first one. When [`MAX_VOICES`] play, the
    /// oldest key or tune fades out.
    ///
    /// # Errors
    /// The line broke off and nobody asked [`Mixer::failed`] about it yet.
    pub fn play<L: Line + 'static>(
        &self,
        line: &Arc<L>,
        samples: Vec<i16>,
        delay: Duration,
        key: Option<usize>,
    ) -> Result<(), &'static str> {
        self.play_at(line, samples, Instant::now() + delay, key)
    }

    /// [`Mixer::play`], beginning at the sample that is due `at`.
    ///
    /// # Errors
    /// As [`Mixer::play`].
    pub fn play_at<L: Line + 'static>(
        &self,
        line: &Arc<L>,
        samples: Vec<i16>,
        at: Instant,
        key: Option<usize>,
    ) -> Result<(), &'static str> {
        self.add(line, Voice::new(Kind::Music, samples, at).held_by(key))
    }

    /// Plays a voice when it is due.
    pub(crate) fn add<L: Line + 'static>(&self, line: &Arc<L>, voice: Voice) -> Result<(), &'static str> {
        self.work(line);
        let mut state = self.state();
        if state.failed {
            return Err("Camera speaker interrupted");
        }
        state.wake(line.as_ref());
        state.add(voice);
        Ok(())
    }

    /// Plays a whole sound of `kind` at once; how long until it is through, or `None` while another of
    /// that kind plays.
    pub(crate) fn whole<L: Line + 'static>(&self, line: &Arc<L>, kind: Kind, samples: &[i16]) -> Option<Duration> {
        self.work(line);
        let mut state = self.state();
        state.wake(line.as_ref());
        state.whole(kind, samples, Instant::now())
    }

    /// Goes on with speech that is made while it plays. Returns how long it is until all of it has been played.
    pub(crate) fn talk<L: Line + 'static>(&self, line: &Arc<L>, samples: &[i16]) -> Duration {
        self.work(line);
        let mut state = self.state();
        state.wake(line.as_ref());
        state.talk(samples, Instant::now())
    }

    /// Starts the thread, once.
    fn work<L: Line + 'static>(&self, line: &Arc<L>) {
        self.worker.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(|| {
            let (shared, line) = (Arc::clone(&self.inner), Arc::clone(line));
            std::thread::spawn(move || run(&shared, line.as_ref()))
        });
    }
}

fn run(shared: &Mutex<Mix>, line: &dyn Line) {
    loop {
        let now = Instant::now();
        {
            let mut state = shared.lock().unwrap_or_else(PoisonError::into_inner);
            if state.closed {
                break;
            }
            state.pump(line, now);
        }
        // Not the frames' clock: a turn sends whatever is due by then.
        std::thread::sleep(PERIOD.saturating_sub(now.elapsed()));
    }
}

impl Drop for Mixer {
    fn drop(&mut self) {
        self.state().closed = true;
        if let Some(t) = self.worker.get_mut().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    #[test]
    fn mixes_only_due_voices_and_clears_the_last_block() {
        let mut mix = Mix::default();
        let now = Instant::now();
        for start in [now, now, now + Duration::from_millis(20)] {
            mix.voices.push(Voice::new(Kind::Music, vec![500; 480], start));
        }
        let frame = mix.frame(now).unwrap();
        assert_eq!((frame[0], frame[480]), (1000, 0));
        assert_eq!(mix.frame(now + Duration::from_millis(20)).unwrap()[0], 500);
        assert!(mix.voices.is_empty());
    }

    #[test]
    fn overlapping_voices_keep_headroom_and_drain_before_idle() {
        let mut mix = Mix::default();
        let start = Instant::now();
        for value in [25_000, 25_000, -25_000, 24_000] {
            mix.voices.push(Voice::new(Kind::Music, vec![value; 960], start));
        }
        let block = mix.frame(start).unwrap();
        assert!(block.iter().all(|&v| (25_999..=26_000).contains(&v)));
        for _ in 0..6 {
            assert_eq!(mix.frame(start).unwrap(), [0; 960]);
        }
        assert!(mix.frame(start).is_none());
    }

    #[test]
    fn interruption_discards_waiting_and_partly_played_speech_only() {
        let mixer = Mixer::default();
        let start = Instant::now();
        let first = start + KEPT_BACK;
        mixer.state().talk(&[4000; FRAME], start);
        mixer.interrupt_speech();
        assert!(mixer.state().frame(first).is_none(), "nothing from the initial buffer was sent");

        let next = first + KEPT_BACK;
        mixer.state().talk(&[5000; 3 * FRAME], first);
        assert_eq!(mixer.state().frame(next).unwrap()[FRAME - 1], 5000);
        for kind in [Kind::Music, Kind::Sound, Kind::Speech, Kind::Sung] {
            mixer.state().add(Voice::new(kind, vec![100; FRAME], next + PERIOD));
        }
        mixer.interrupt_speech();
        let frame = mixer.state().frame(next + PERIOD).unwrap();
        // Two voices at full level and two accompanying sounds at 60–80%.
        assert!(frame.iter().all(|&sample| (320..=360).contains(&sample)));
        assert!(mixer.state().voices.is_empty());
        assert_eq!(mixer.state().delivery.cut_off, 0);
    }

    #[test]
    fn speech_that_comes_in_pieces_plays_as_one_and_survives_a_late_piece() {
        let mut mix = Mix::default();
        let start = Instant::now();
        let at = |n: u32| start + PERIOD * n;
        assert_eq!(mix.talk(&[1000; FRAME], at(0)), KEPT_BACK + PERIOD);
        let mut played = Vec::new();
        for n in 0..17 {
            // The fourth piece comes 60 ms late, with those after it.
            match n {
                4..=6 => {}
                7 => (0..4).for_each(|_| {
                    mix.talk(&[1000; FRAME], at(n));
                }),
                _ => {
                    mix.talk(&[1000; FRAME], at(n));
                }
            }
            played.push(mix.frame(at(n)).map_or(0, |frame| frame[FRAME - 1]));
        }
        assert_eq!(played[..10], [0; 10], "it waits for more");
        assert_eq!(played[10..], [1000; 7]);
        // Eighteen pieces have come and seven were played: the next one ends well after it comes.
        assert_eq!(mix.talk(&[1000; FRAME], at(17)), PERIOD * 12);
    }

    /// Plays one second of a voice whose pieces of 20 ms come `late(n)` ms after they are due; what went out, and how.
    fn streamed(late: impl Fn(u64) -> u64) -> (Vec<i16>, Delivery) {
        let (mut mix, line, start) = (Mix::default(), Tape::default(), Instant::now());
        let ms = |n: u64| start + Duration::from_millis(n);
        let mut coming: Vec<u64> = (0..50).map(|n| n * 20 + late(n)).collect();
        // They are played in order: one that is late holds up those after it.
        for n in 1..coming.len() {
            coming[n] = coming[n].max(coming[n - 1]);
        }
        let mut coming = coming.into_iter().peekable();
        for now in 0..2000 {
            while coming.next_if(|due| *due <= now).is_some() {
                mix.talk(&[1000; FRAME], ms(now));
            }
            // The sender's turns fall anywhere between the pieces.
            if now % 20 == 13 {
                mix.pump(&line, ms(now));
            }
        }
        (line.0.into_inner().unwrap(), mix.delivery)
    }

    #[test]
    fn a_voice_that_comes_unevenly_over_the_network_has_no_holes() {
        let (out, delivery) = streamed(|n| [0, 45, 10, 90, 0, 30, 70][usize::try_from(n).unwrap() % 7]);
        let first = out.iter().position(|x| *x != 0).unwrap();
        let last = out.iter().rposition(|x| *x != 0).unwrap();
        assert_eq!(out[first..=last].iter().filter(|x| **x == 0).count(), 0, "samples of silence in the voice");
        assert_eq!(delivery.cut_off, 1, "only at its end, which is loud here");
    }

    #[test]
    fn a_voice_that_ends_quietly_is_not_cut_off() {
        let (mut mix, start) = (Mix::default(), Instant::now());
        mix.talk(&[1000; FRAME], start);
        mix.talk(&[100; FRAME], start);
        for n in 0..20 {
            mix.frame(start + PERIOD * n);
        }
        assert_eq!(mix.delivery.cut_off, 0);
    }

    #[test]
    fn a_voice_that_comes_too_late_pauses_without_a_click() {
        let (out, delivery) = streamed(|n| if n == 25 { 300 } else { 0 });
        assert_eq!(delivery.cut_off, 2, "where it was late, and at its end, which is loud here");
        let whole = out.iter().filter(|x| **x == 1000).count();
        assert!((50 * FRAME - 6 * RELEASE..=50 * FRAME - 4 * RELEASE).contains(&whole), "all but its ends is there: {whole}");
        let steepest = out.windows(2).map(|w| w[0].abs_diff(w[1])).max();
        assert!(steepest <= Some(3), "it goes from silence to the voice and back in small steps: {steepest:?}");
    }

    #[test]
    fn a_service_that_falls_behind_bit_by_bit_is_heard_between_the_words_and_not_in_them() {
        // Words of 400 ms with 80 ms between them. After every 300 ms, all that follows comes 40 ms later: over
        // half a second in the end, and more than is kept back.
        let (mut mix, line, start) = (Mix::default(), Tape::default(), Instant::now());
        let word = |n: u64| n % 24 < 20;
        let mut coming = (0..240).map(|n: u64| (n, n * 20 + n / 15 * 40)).peekable();
        for now in 0..6500 {
            let at = start + Duration::from_millis(now);
            while let Some((n, _)) = coming.next_if(|(_, due)| *due <= now) {
                mix.talk(&[if word(n) { 2000 } else { 100 }; FRAME], at);
            }
            if now % 20 == 13 {
                mix.pump(&line, at);
            }
        }
        let out = line.0.into_inner().unwrap();
        // The first one fades in.
        let words: Vec<usize> = out.split(|x| *x <= 100).map(<[i16]>::len).filter(|len| *len > 0).skip(1).collect();
        assert_eq!(words, vec![20 * FRAME; 9], "each word is whole");
        assert_eq!((mix.delivery.cut_off, mix.delivery.late_frames), (0, 0));
        assert!(mix.idle(), "it does not wait for ever");
    }

    #[derive(Default)]
    struct Wire {
        cut: AtomicBool,
        frames: AtomicU64,
        loudest: AtomicU64,
    }
    impl Line for Wire {
        fn connected(&self) -> bool {
            !self.cut.load(Ordering::Acquire)
        }
        fn send(&self, frame: &[i16; FRAME]) -> bool {
            self.frames.fetch_add(1, Ordering::AcqRel);
            let peak = frame.iter().map(|x| x.unsigned_abs()).max().unwrap_or_default();
            self.loudest.fetch_max(u64::from(peak), Ordering::AcqRel);
            true
        }
        fn sent(&self) -> u64 {
            self.frames.load(Ordering::Acquire)
        }
    }

    fn until(what: &str, ready: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !ready() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn keys_sound_together_until_released_and_a_cut_line_is_told_once() {
        let (wire, mixer) = (Arc::new(Wire::default()), Mixer::default());
        for key in 0..2 {
            mixer.play(&wire, vec![1000; 48_000 * 60], Duration::ZERO, Some(key)).unwrap();
        }
        until("both keys sound", || wire.loudest.load(Ordering::Acquire) == 2000);
        mixer.release(0);
        mixer.release(1);
        until("released keys end", || !mixer.busy());
        assert!(!mixer.failed());

        wire.cut.store(true, Ordering::Release);
        mixer.play(&wire, vec![1000; 48_000], Duration::ZERO, None).unwrap();
        until("a cut line ends the sound", || !mixer.busy());
        assert!(mixer.play(&wire, vec![1; 9], Duration::ZERO, None).is_err());
        assert!(mixer.failed() && !mixer.failed());
        for _ in 0..=MAX_VOICES {
            mixer.play(&wire, vec![1; 9], Duration::from_secs(60), None).unwrap();
        }
        assert_eq!(mixer.state().voices.len(), MAX_VOICES, "the oldest made room");
        mixer.stop();
        until("stopped", || !mixer.busy());
    }

    /// A line that keeps what it is given, and a mix whose clock the test moves.
    #[derive(Default)]
    struct Tape(Mutex<Vec<i16>>);
    impl Line for Tape {
        fn connected(&self) -> bool {
            true
        }
        fn send(&self, frame: &[i16; FRAME]) -> bool {
            self.0.lock().unwrap().extend(frame);
            true
        }
        fn sent(&self) -> u64 {
            (self.0.lock().unwrap().len() / FRAME) as u64
        }
    }

    struct Bench {
        mix: Mix,
        tape: Tape,
        start: Instant,
        /// Milliseconds since the start.
        at: u64,
    }

    impl Bench {
        fn new() -> Bench {
            Bench { mix: Mix::default(), tape: Tape::default(), start: Instant::now(), at: 0 }
        }
        fn now(&self) -> Instant {
            self.start + Duration::from_millis(self.at)
        }
        fn music(&mut self, value: i16, len: usize) {
            let voice = Voice::new(Kind::Music, vec![value; len], self.now());
            self.mix.add(voice);
        }
        pub(crate) fn whole(&mut self, kind: Kind, value: i16, len: usize) -> Option<Duration> {
            let now = self.now();
            self.mix.whole(kind, &vec![value; len], now)
        }
        /// A turn of the sender, `after` milliseconds from the one before.
        fn turn(&mut self, after: u64) {
            self.at += after;
            let now = self.now();
            self.mix.pump(&self.tape, now);
        }
        fn turns(&mut self, n: usize) {
            for _ in 0..n {
                self.turn(20);
            }
        }
        fn frames(&self) -> u64 {
            self.tape.sent()
        }
        fn heard(&self) -> Vec<i16> {
            self.tape.0.lock().unwrap().clone()
        }
    }

    const SECOND: usize = SAMPLE_RATE as usize;

    #[test]
    fn a_stall_no_longer_than_the_lead_loses_no_time_and_no_frame_is_late() {
        let mut b = Bench::new();
        b.music(100, 10 * SECOND);
        b.turn(0);
        assert_eq!(b.frames(), 4, "the lead");
        for stall in [20, 21, 40, 39, 60, 80, 20, 80, 80, 20] {
            let before = b.frames();
            b.turn(stall);
            assert_eq!(b.frames(), b.at.div_ceil(20) + 4, "after a stall of {stall} ms");
            assert!(b.frames() - before <= 4);
        }
        let Delivery { frames, late_frames, longest_stall, .. } = b.mix.delivery;
        assert_eq!((frames, late_frames, longest_stall), (b.frames(), 0, Duration::from_millis(80)));
    }

    #[test]
    fn a_longer_stall_is_counted_and_the_stream_goes_on_from_there() {
        let mut b = Bench::new();
        b.music(100, 10 * SECOND);
        b.turn(0);
        b.turn(170);
        assert_eq!(b.frames(), 8, "no more than the lead at once");
        assert_eq!((b.mix.delivery.late_frames, b.mix.delivery.longest_stall), (5, Duration::from_millis(170)));
        b.turns(10);
        assert_eq!((b.frames(), b.mix.delivery.late_frames), (18, 5), "in time from the new start");
        assert!(b.heard().iter().all(|&x| x == 100), "nothing is left out");
    }

    #[test]
    fn a_pause_is_no_stall_and_the_next_sound_comes_at_once() {
        let mut b = Bench::new();
        b.music(100, FRAME);
        b.turn(0);
        b.turns(20);
        assert_eq!(b.frames(), 7, "the sound, and six frames to flush the codec");
        assert!(b.mix.idle());
        b.turn(5000);
        b.music(100, FRAME);
        b.turn(0);
        assert_eq!(b.frames(), 11);
        assert_eq!(b.mix.delivery.late_frames, 0);
        assert!(b.mix.delivery.longest_stall <= PERIOD);

        // One that comes before the last frame has played follows it: the lead does not grow.
        let mut b = Bench::new();
        b.music(100, FRAME);
        b.turn(0);
        while b.mix.flush > 0 {
            b.turn(20);
        }
        let frames = b.frames();
        b.music(100, SECOND);
        b.turn(1);
        assert!(b.frames() <= frames + 1, "{} frames after {frames}", b.frames());
        assert_eq!(b.mix.delivery.late_frames, 0);
    }

    #[test]
    fn one_voice_too_many_fades_the_oldest_key_out() {
        let mut b = Bench::new();
        assert!(b.whole(Kind::Speech, 0, 10 * SECOND).is_some());
        assert!(b.whole(Kind::Sound, 0, 10 * SECOND).is_some());
        b.music(1000, 10 * SECOND);
        for _ in 3..MAX_VOICES {
            b.music(0, 10 * SECOND);
        }
        b.turn(0);
        b.turns(5);
        let before = b.heard().len();
        b.music(0, 10 * SECOND);
        b.turns(2);
        let heard = b.heard();
        assert_eq!(heard[before - 1], 500, "beside speech");
        assert!(heard[before..].windows(2).all(|w| w[1] <= w[0] && w[0] - w[1] <= 2), "it fades");
        assert_eq!(heard[before + RELEASE..].iter().max(), Some(&0));
        assert_eq!(b.mix.voices.len(), MAX_VOICES);
        assert_eq!(b.mix.voices[..2].iter().map(|v| v.kind).collect::<Vec<_>>(), [Kind::Speech, Kind::Sound], "these play to their end");
    }

    #[test]
    fn everything_else_goes_down_to_half_while_something_is_said() {
        let mut b = Bench::new();
        b.music(10_000, 10 * SECOND);
        b.turn(0);
        b.turns(4);
        let before = b.heard().len();
        assert_eq!(b.heard()[before - 1], 10_000);
        assert!(b.whole(Kind::Speech, 0, SECOND / 2).is_some());
        b.turns(50);
        let heard = b.heard();
        assert_eq!(heard[before + 2400], 5000);
        assert_eq!(heard[before + SECOND / 2 - 1], 5000);
        assert_eq!(heard[before + SECOND / 2 + 2400], 10_000);
        let word = Voice::new(Kind::Sung, vec![1000; SECOND / 2], b.now());
        b.mix.add(word);
        b.turns(20);
        assert_eq!(b.heard().last(), Some(&6000), "and while something is sung");
        assert!(heard.windows(2).all(|w| w[0].abs_diff(w[1]) <= 3), "no step");
    }

    #[test]
    fn a_whole_sound_waits_for_its_own_kind_only_and_follows_without_a_gap() {
        let mut b = Bench::new();
        let long = SECOND / 2;
        assert_eq!(b.whole(Kind::Speech, 1000, long), Some(Duration::from_millis(520)));
        assert!(b.whole(Kind::Sound, 10, long).is_some());
        assert!(b.whole(Kind::Speech, 1, long).is_none() && b.whole(Kind::Sound, 1, long).is_none());
        b.turn(0);
        while b.at < 400 {
            assert!(b.whole(Kind::Speech, 1, long).is_none(), "after {} ms", b.at);
            b.turn(20);
        }
        let through = b.whole(Kind::Speech, 2000, long).unwrap();
        assert!((Duration::from_millis(1000)..=Duration::from_millis(1040)).contains(&(through + Duration::from_millis(b.at))));
        b.turns(60);
        let heard = b.heard();
        let second = heard.iter().position(|&x| x >= 2000).unwrap();
        assert_eq!(second, long, "one after the other, and nothing between");
        assert!(heard[..second].iter().all(|&x| x < 1100), "not over each other");
    }

    #[test]
    fn hush_ends_the_piano_and_nothing_else() {
        let mixer = Mixer::default();
        let now = Instant::now();
        for kind in [Kind::Music, Kind::Sound, Kind::Speech, Kind::Sung] {
            mixer.state().add(Voice::new(kind, vec![1; 9], now));
        }
        mixer.hush();
        assert_eq!(mixer.state().voices.iter().map(|v| v.kind).collect::<Vec<_>>(), [Kind::Sound, Kind::Speech]);
        mixer.stop();
        assert!(mixer.state().voices.is_empty());
    }
}
