//! Skydive's sound devices: the system's microphone and speaker, as the devices of the audio
//! lanes in `portos-skydive-audio` (platform plan P1 step 5: sound devices in their own package).
//! A host that wants a microphone or a speaker adds this; one that pushes its own samples
//! (`portos_skydive_audio::pushed`) does not need it.
//!
//! On Windows the devices are WASAPI communications streams ([`MicConfig`], [`SpeakerConfig`]): the
//! microphone runs with the OS echo cancellation pointed at the speaker, and both follow the
//! default communications devices as Windows switches them. Each is kept open by the lanes'
//! device supervisor (`portos_skydive_audio::backend`): a missing, failing or slow device is not
//! an error, the lane starts `Absent`, `Lost` or `Reopening` and opens one as soon as it can.
//!
//! Elsewhere nothing is built yet: macOS and Linux devices come with their desktops (plan P4).
//!
//! `unsafe` is allowed only in `wasapi`, where each block makes one call or pointer access and says
//! why it is sound.

#[cfg(windows)]
#[allow(unsafe_code)]
mod wasapi;

#[cfg(windows)]
pub use wasapi::{MicConfig, SpeakerConfig, microphone_named};

#[cfg(windows)]
mod lanes {
    use std::sync::Arc;

    use portos_skydive_audio::backend::CaptureQueue;
    use portos_skydive_audio::{AudioCounters, AudioDown, AudioError, AudioUp, StartWait};

    use crate::wasapi::{MicConfig, SpeakerConfig};

    /// An up lane on the microphone `config` names, captured in the communications category
    /// with the OS echo cancellation. Waits up to 5 s in all (device notifications, then the
    /// first open).
    ///
    /// # Errors
    /// The codec could not start; a device problem is a lane state, not an error.
    pub fn microphone(config: MicConfig, counters: Arc<AudioCounters>) -> Result<AudioUp, AudioError> {
        microphone_within(config, counters, &StartWait::new())
    }

    /// [`microphone`], waiting only as `wait` allows (shared with the speaker, it bounds the two
    /// together).
    ///
    /// # Errors
    /// The codec could not start.
    pub fn microphone_within(config: MicConfig, counters: Arc<AudioCounters>, wait: &StartWait) -> Result<AudioUp, AudioError> {
        let queue = CaptureQueue::new(counters.clone());
        let device = crate::wasapi::microphone(config, queue.clone(), wait.deadline);
        AudioUp::with_microphone(device, queue, counters, wait)
    }

    /// A down lane playing on the speaker `config` names. Waits up to 5 s in all (device
    /// notifications, then the first open).
    ///
    /// # Errors
    /// The codec could not start; a device problem is a lane state, not an error.
    pub fn speaker(config: SpeakerConfig, counters: Arc<AudioCounters>) -> Result<AudioDown, AudioError> {
        speaker_within(config, counters, &StartWait::new())
    }

    /// [`speaker`], waiting only as `wait` allows (shared with the microphone, it bounds the two
    /// together).
    ///
    /// # Errors
    /// The codec could not start.
    pub fn speaker_within(config: SpeakerConfig, counters: Arc<AudioCounters>, wait: &StartWait) -> Result<AudioDown, AudioError> {
        AudioDown::with_speaker(counters, wait, |queue| crate::wasapi::speaker(config, queue, wait.deadline))
    }
}

#[cfg(windows)]
pub use lanes::{microphone, microphone_within, speaker, speaker_within};
