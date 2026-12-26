//! Overlapping sounds on one 20 ms clock, for a speaker that takes one stream. No sound from the
//! microphone enters it.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use droid_devices::portos::PortOsCamera;

/// Samples in one frame: 20 ms at 48 kHz.
pub const FRAME: usize = 960;
/// The most sounds at the same time.
pub const MAX_VOICES: usize = 8;
const PERIOD: Duration = Duration::from_millis(20);
/// Fade when a key is let go, in samples (10 ms).
const RELEASE: usize = 480;
/// The shortest a key sounds, in samples (120 ms).
const SHORTEST: usize = 5760;

/// Where the mixed sound goes.
pub trait Line: Send + Sync {
    fn connected(&self) -> bool;
    /// Hands over one frame; `false` when it was not taken.
    fn send(&self, frame: &[i16; FRAME]) -> bool;
    /// Frames that have gone out since the line was opened, by anybody.
    fn sent(&self) -> u64;
}

impl Line for PortOsCamera {
    fn connected(&self) -> bool {
        self.rtc().connected()
    }
    fn send(&self, frame: &[i16; FRAME]) -> bool {
        self.rtc().send_mixed_frame(frame)
    }
    fn sent(&self) -> u64 {
        self.rtc().outgoing_audio()
    }
}

struct Voice {
    key: Option<usize>,
    samples: Vec<i16>,
    cursor: usize,
    start: Instant,
}

#[derive(Default)]
struct Mix {
    voices: Vec<Voice>,
    expected: u64,
    flush: u8,
    level: i32,
    tail: Option<Instant>,
    failed: bool,
    closed: bool,
}

impl Mix {
    fn frame(&mut self, now: Instant) -> Option<[i16; FRAME]> {
        let mut sum = [0_i32; FRAME];
        let mut ready = false;
        self.voices.retain_mut(|v| {
            if v.start > now {
                return true;
            }
            ready = true;
            let n = FRAME.min(v.samples.len() - v.cursor);
            for (total, &x) in sum.iter_mut().zip(&v.samples[v.cursor..v.cursor + n]) {
                *total += i32::from(x);
            }
            v.cursor += n;
            v.cursor < v.samples.len()
        });
        if ready {
            // Flush the Opus lookahead and bridge brief gaps between notes. Without
            // this the receiver can conceal a missing packet by repeating the tail.
            self.flush = 6;
        } else if self.flush > 0 {
            self.flush -= 1;
        } else {
            self.level = 0;
            return None;
        }
        Some(limit(&sum, &mut self.level))
    }

    fn pump(&mut self, line: &dyn Line, now: Instant) {
        if !self.voices.is_empty() && !line.connected() {
            self.failed = true;
        }
        if !self.failed
            && let Some(frame) = self.frame(now)
        {
            if line.send(&frame) {
                self.expected += 1;
                self.tail = Some(now + Duration::from_millis(100));
            } else {
                self.failed = true;
            }
        }
        if let Some(t) = self.tail
            && now >= t
        {
            if line.sent() >= self.expected {
                self.tail = None;
            } else if now >= t + Duration::from_millis(350) {
                self.failed = true;
            }
        }
        if self.failed {
            // A dropped frame must not poison every later cue's drain target.
            self.expected = line.sent();
            self.voices.clear();
            self.flush = 0;
            self.tail = None;
        }
    }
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
    worker: Option<JoinHandle<()>>,
}

impl Mixer {
    fn state(&self) -> MutexGuard<'_, Mix> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a sound plays, waits, or has not reached the speaker yet.
    #[must_use]
    pub fn busy(&self) -> bool {
        let state = self.state();
        !state.voices.is_empty() || state.flush > 0 || state.tail.is_some()
    }

    /// Ends every sound.
    pub fn stop(&self) {
        self.state().voices.clear();
    }

    /// Whether the line broke off since the last call.
    #[must_use]
    pub fn failed(&self) -> bool {
        std::mem::take(&mut self.state().failed)
    }

    /// Fades out the sounds of `key`.
    pub fn release(&self, key: usize) {
        for v in &mut self.state().voices {
            if v.key != Some(key) {
                continue;
            }
            v.key = None;
            v.samples.truncate((v.cursor + RELEASE).max(SHORTEST));
            for (i, x) in v.samples.iter_mut().rev().take(RELEASE).enumerate() {
                *x = i16::try_from(i32::from(*x) * i32::try_from(i).unwrap_or(0) / 480).unwrap_or_default();
            }
        }
    }

    /// Plays `samples` (48 kHz mono) on `line` after `delay`, for `key` when a held key may end
    /// it. Every sound of a mixer goes to the line of the first one.
    ///
    /// # Errors
    /// [`MAX_VOICES`] sounds already play, or the line broke off and nobody asked
    /// [`Mixer::failed`] about it yet.
    pub fn play<L: Line + 'static>(
        &mut self,
        line: &Arc<L>,
        samples: Vec<i16>,
        delay: Duration,
        key: Option<usize>,
    ) -> Result<(), &'static str> {
        if self.worker.is_none() {
            let (shared, line) = (Arc::clone(&self.inner), Arc::clone(line));
            self.state().expected = line.sent();
            self.worker = Some(std::thread::spawn(move || run(&shared, line.as_ref())));
        }
        let mut state = self.state();
        if state.failed || state.voices.len() >= MAX_VOICES {
            return Err("Camera speaker busy or interrupted");
        }
        state.voices.push(Voice { key, samples, cursor: 0, start: Instant::now() + delay });
        Ok(())
    }
}

fn run(shared: &Mutex<Mix>, line: &dyn Line) {
    let mut next = Instant::now();
    loop {
        let now = Instant::now();
        {
            let mut state = shared.lock().unwrap_or_else(PoisonError::into_inner);
            if state.closed {
                break;
            }
            state.pump(line, now);
        }
        next += PERIOD;
        if next <= Instant::now() {
            next = Instant::now() + PERIOD;
        }
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
    }
}

impl Drop for Mixer {
    fn drop(&mut self) {
        self.state().closed = true;
        if let Some(t) = self.worker.take() {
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
            mix.voices.push(Voice { key: None, start, cursor: 0, samples: vec![500; 480] });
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
            mix.voices.push(Voice { key: None, samples: vec![value; 960], cursor: 0, start });
        }
        let block = mix.frame(start).unwrap();
        assert!(block.iter().all(|&v| (25_999..=26_000).contains(&v)));
        for _ in 0..6 {
            assert_eq!(mix.frame(start).unwrap(), [0; 960]);
        }
        assert!(mix.frame(start).is_none());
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
        let (wire, mut mixer) = (Arc::new(Wire::default()), Mixer::default());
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
        for _ in 0..MAX_VOICES {
            mixer.play(&wire, vec![1; 9], Duration::from_secs(60), None).unwrap();
        }
        assert!(mixer.play(&wire, vec![1; 9], Duration::ZERO, None).is_err(), "one voice too many");
        mixer.stop();
        until("stopped", || !mixer.busy());
    }
}
