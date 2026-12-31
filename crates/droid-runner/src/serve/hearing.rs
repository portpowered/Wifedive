//! What the model hears: the device's microphone, for as long as the run lasts. Camera sessions and
//! calls come and go, each on its own; this joins the one that is open to the one that is open.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use droid_devices::{MicPump, MicSink, OpenDevice, SAMPLE_RATE};
use droid_model::{AudioIn, Samples, audio_in};

use super::recording::Heard;

/// The way from the device to the call.
pub struct Hearing {
    /// The last call's end.
    call: Arc<Mutex<Option<AudioIn>>>,
    /// Whether devices are heard ([`super::env::RunEnv::microphone`]).
    wanted: bool,
    /// Closed during a direct voice visit's initial disclosure and subsequent holds.
    muted: Arc<AtomicBool>,
    /// Is given what the calls are.
    copy: Option<Heard>,
    /// The open device's end.
    device: Option<MicPump>,
    /// How often somebody was heard to speak, see [`Talk`].
    spoken: Arc<AtomicU64>,
}

impl Hearing {
    /// Hears the devices it is given if `wanted`, else none, and gives `copy` the sound too.
    #[must_use]
    pub fn new(wanted: bool, copy: Option<Heard>) -> Hearing {
        Hearing { call: Arc::default(), wanted, muted: Arc::default(), copy, device: None, spoken: Arc::default() }
    }

    /// Do not queue microphone frames captured before the greeting or during a hold.
    pub(super) fn mute(&self, muted: bool) {
        self.muted.store(muted, Ordering::Release);
    }

    /// Listens to `device`, which has just been opened, if it is to be heard.
    pub fn listen(&mut self, device: &dyn OpenDevice) {
        self.device = None;
        if self.wanted {
            let (call, copy, spoken) = (Arc::clone(&self.call), self.copy.clone(), Arc::clone(&self.spoken));
            let mut talk = Talk::default();
            let muted = Arc::clone(&self.muted);
            let sink: MicSink = Box::new(move |pcm| {
                if muted.load(Ordering::Acquire) {
                    return;
                }
                if let Some(call) = call.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
                    call.push(pcm);
                }
                if let Some(copy) = &copy {
                    copy(pcm);
                }
                if talk.hears(pcm) {
                    spoken.fetch_add(1, Ordering::Relaxed);
                }
            });
            self.device = device.hear(sink);
        }
    }

    /// Hears nothing more of the device, and lets go of it: it is closed once this is dropped.
    pub fn stop(&mut self) -> Option<MicPump> {
        self.device.take().inspect(MicPump::shut)
    }

    /// Goes up while somebody near the device speaks.
    #[must_use]
    pub fn spoken(&self) -> u64 {
        self.spoken.load(Ordering::Relaxed)
    }

    /// Whether the device is heard.
    #[must_use]
    pub fn on(&self) -> bool {
        self.device.is_some()
    }

    /// The audio of a call that is about to be made: it takes the place of the last one's. `None` when
    /// there is nothing to hear.
    #[must_use]
    pub fn for_call(&self) -> Option<Samples> {
        self.on().then(|| {
            let (call, samples) = audio_in(SAMPLE_RATE);
            *self.call.lock().unwrap_or_else(PoisonError::into_inner) = Some(call);
            samples
        })
    }
}

/// The loudness (root mean square) below which nothing counts as speech, 0.6% of full scale.
const FAINT: f64 = 200.0;
/// How much louder than what goes on all the time speech is.
const ABOVE: f64 = 3.0;
/// How much the measure of what goes on all the time rises in 20 ms: it doubles in about 3 seconds.
const RISE: f64 = 1.005;
/// How many times 20 ms in a row must be loud: a click is no speech.
const LASTS: u32 = 5;
const FRAME: usize = SAMPLE_RATE as usize / 50;

/// Tells speech from wind, traffic and hum by how loud it is: speech stands out, and has gaps. A bark or a slammed
/// door may pass for it; all that hangs on it is how soon a quiet session ends.
#[derive(Default)]
struct Talk {
    /// What goes on all the time.
    floor: Option<f64>,
    loud: u32,
}

impl Talk {
    /// Whether somebody speaks in `pcm`, which follows what was given before.
    fn hears(&mut self, pcm: &[i16]) -> bool {
        let mut speech = false;
        for frame in pcm.chunks(FRAME) {
            let power: f64 = frame.iter().map(|x| f64::from(*x).powi(2)).sum();
            #[allow(clippy::cast_precision_loss, reason = "960 at most")]
            let level = (power / frame.len() as f64).sqrt();
            if level < 1.0 {
                // The microphone was cut off: that says nothing about where it is.
                self.loud = 0;
                continue;
            }
            let floor = self.floor.map_or(level, |floor| level.min(floor * RISE)).max(FAINT / ABOVE);
            self.floor = Some(floor);
            self.loud = if level > FAINT.max(floor * ABOVE) { self.loud + 1 } else { 0 };
            speech |= self.loud >= LASTS;
        }
        speech
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(level: i16, count: usize) -> Vec<i16> {
        (0..FRAME * count).map(|i| if i % 2 == 0 { level } else { -level }).collect()
    }

    #[test]
    fn speech_stands_out_of_a_steady_noise_and_a_click_is_none() {
        let mut talk = Talk::default();
        assert!(!talk.hears(&frames(600, 500)), "a fan");
        assert!(!talk.hears(&frames(9000, 3)) && !talk.hears(&frames(600, 50)), "a click");
        for _ in 0..20 {
            assert!(talk.hears(&frames(4000, 20)), "words over the fan");
            assert!(!talk.hears(&frames(600, 5)), "a gap between them");
        }
        assert!(!talk.hears(&frames(0, 5)) && !talk.hears(&frames(600, 50)), "a gap in the sound is no quiet room");
        assert!(!talk.hears(&frames(100, 5)) && !talk.hears(&frames(150, 50)), "a rustle");
    }

    #[test]
    fn a_noise_that_begins_and_stays_is_speech_for_some_seconds_only() {
        let mut talk = Talk::default();
        talk.hears(&frames(300, 100));
        assert!(talk.hears(&frames(3000, 50)));
        talk.hears(&frames(3000, 500));
        assert!(!talk.hears(&frames(3000, 50)));
    }
}
