//! The system's microphone and speaker as the session's audio edge (`AudioStart`): the devices
//! are `skydive-sound`'s, the lanes and the audio thread the engine's.

use std::sync::Arc;

use portos_skydive_audio::{AudioCounters, AudioError, StartWait};
use portos_skydive_session::edge::audio::{AudioLanes, AudioStart};
pub use skydive_sound::{MicConfig, SpeakerConfig, microphone_named};

/// The system's microphone and speaker: by default the default communications devices, followed
/// as Windows switches them, the microphone with the OS echo cancellation pointed at the speaker.
#[derive(Debug, Clone, Default)]
pub struct SystemAudio {
    pub microphone: MicConfig,
    pub speaker: SpeakerConfig,
}

impl AudioStart for SystemAudio {
    fn open(self: Box<Self>, counters: Arc<AudioCounters>, wait: &StartWait) -> Result<AudioLanes, AudioError> {
        // The speaker first: it is the microphone's echo reference. One wait for the two.
        let down = skydive_sound::speaker_within(self.speaker, counters.clone(), wait)?;
        let up = skydive_sound::microphone_within(self.microphone, counters, wait)?;
        Ok(AudioLanes { up, down: Some(down) })
    }
}
