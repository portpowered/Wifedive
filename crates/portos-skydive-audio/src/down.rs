//! W8, the down lane: the model's Opus packets decoded and queued for the
//! speaker. The transport's thread calls [`AudioDown::push`]; the speaker
//! plays from the queue on its own thread. On Windows the speaker is a
//! WASAPI render stream on the default communications endpoint, the one
//! the microphone's echo canceller takes as its reference, kept open by a
//! supervisor that reopens it as devices come and go. While it is gone the
//! lane decodes and drops.

use std::sync::Arc;
use std::time::Instant;

use crate::counters::{AudioCounters, FrameTally, Stage};
use crate::device::StartWait;
use crate::lane::Supervisor;
use crate::level::{LevelMeter, LevelReader};
use crate::play::{PlayQueue, PlayTap};
use crate::{AudioError, DeviceStatus, RATE, SAMPLES_PER_MS};

/// The longest packet Opus decodes: 120 ms.
const MAX_DECODED: usize = 5760;

/// What became of a packet handed to [`AudioDown::push`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pushed {
    /// Decoded and queued for the speaker.
    Queued,
    /// It did not decode: skipped (`dropped_down`).
    Undecodable,
    /// Decoded, but the speaker is gone: dropped (`dropped_no_device`).
    NoDevice,
}

/// The speaker, kept open by its supervisor.
struct Speaker {
    device: Supervisor<()>,
    live: bool,
}

/// Decodes the model's voice and plays it.
pub struct AudioDown {
    decoder: opus::Decoder,
    queue: Arc<PlayQueue>,
    counters: Arc<AudioCounters>,
    pcm: Vec<f32>,
    speaker: Option<Speaker>,
    /// Samples dropped for want of a speaker, in frames for the counter.
    no_device: FrameTally,
    /// The level of what the model sends, decoded.
    meter: LevelMeter,
}

impl AudioDown {
    fn with_queue(counters: Arc<AudioCounters>) -> Result<Self, AudioError> {
        let decoder = opus::Decoder::new(RATE, opus::Channels::Mono).map_err(|e| AudioError::Codec(e.to_string()))?;
        Ok(Self {
            decoder,
            queue: PlayQueue::new(counters.clone()),
            counters,
            pcm: vec![0.0; MAX_DECODED],
            speaker: None,
            no_device: FrameTally::default(),
            meter: LevelMeter::default(),
        })
    }

    /// A down lane with no device: the returned tap plays the queue when a
    /// test asks (a fake speaker).
    pub fn with_tap(counters: Arc<AudioCounters>) -> Result<(Self, PlayTap), AudioError> {
        let down = Self::with_queue(counters)?;
        let tap = PlayTap { queue: down.queue.clone() };
        Ok((down, tap))
    }

    /// A down lane playing on the speaker `config` names. Waits up to 5 s in
    /// all (device notifications, then the first open); a missing, failing
    /// or slow speaker is not an error: the lane starts `Absent`, `Lost` or
    /// `Reopening` and opens one as soon as it can.
    #[cfg(windows)]
    pub fn speaker(config: crate::wasapi::SpeakerConfig, counters: Arc<AudioCounters>) -> Result<Self, AudioError> {
        Self::speaker_within(config, counters, &StartWait::new())
    }

    /// [`speaker`](Self::speaker), waiting only as `wait` allows (shared
    /// with the microphone, it bounds the two together).
    #[cfg(windows)]
    pub fn speaker_within(
        config: crate::wasapi::SpeakerConfig,
        counters: Arc<AudioCounters>,
        wait: &StartWait,
    ) -> Result<Self, AudioError> {
        Self::with_speaker(counters, wait, |queue| crate::wasapi::speaker(config, queue, wait.deadline))
    }

    /// A down lane on a supervised render device (WASAPI, or the tests'
    /// fake) that plays from the queue it is given, waiting as `wait`
    /// allows at most for its first open.
    pub(crate) fn with_speaker(
        counters: Arc<AudioCounters>,
        wait: &StartWait,
        device: impl FnOnce(Arc<PlayQueue>) -> Supervisor<()>,
    ) -> Result<Self, AudioError> {
        let mut down = Self::with_queue(counters)?;
        let mut device = device(down.queue.clone());
        device.settle(wait);
        down.speaker = Some(Speaker { device, live: false });
        down.poll();
        Ok(down)
    }

    /// Moves the speaker on: notices it gone, reopens it when due. Call it
    /// from the worker's loop (pushes do it too). Never waits.
    pub fn poll(&mut self) {
        let Some(speaker) = self.speaker.as_mut() else { return };
        let live = speaker.device.tick(Instant::now());
        if speaker.live && !live {
            // What was queued for the lost speaker will not play.
            let dropped = self.queue.drop_all();
            self.counters.add(Stage::DroppedNoDevice, self.no_device.add(dropped));
        }
        speaker.live = live;
    }

    /// The speaker's state and name; `None` with a tap.
    #[must_use]
    pub fn device_status(&self) -> Option<DeviceStatus> {
        self.speaker.as_ref().map(|s| s.device.status())
    }

    /// The speaker's state changes since the last call, oldest first, each
    /// different from the one before.
    pub fn device_changes(&mut self) -> Vec<DeviceStatus> {
        self.speaker.as_mut().map_or_else(Vec::new, |s| s.device.take_changes())
    }

    /// Why the speaker last failed, for the log; `None` if it has not.
    #[must_use]
    pub fn last_device_error(&self) -> Option<&AudioError> {
        self.speaker.as_ref().and_then(|s| s.device.last_error())
    }

    /// The live speaker's endpoint id; `None` with a tap or while it is gone.
    #[must_use]
    pub fn endpoint_id(&self) -> Option<&str> {
        self.speaker.as_ref().and_then(|s| s.device.opened()).map(|o| o.id.as_str())
    }

    /// Decodes one packet from the server and queues it for the speaker.
    pub fn push(&mut self, opus: &[u8]) -> Pushed {
        self.poll();
        self.counters.bump(Stage::Received);
        let Ok(n) = self.decoder.decode_float(opus, &mut self.pcm, false) else {
            self.counters.bump(Stage::DroppedDown);
            return Pushed::Undecodable;
        };
        self.counters.bump(Stage::Decoded);
        let n = n.min(self.pcm.len());
        self.meter.push(&self.pcm[..n]);
        if self.speaker.as_ref().is_some_and(|s| !s.live) {
            self.counters.add(Stage::DroppedNoDevice, self.no_device.add(n));
            return Pushed::NoDevice;
        }
        self.queue.push(&self.pcm[..n]);
        Pushed::Queued
    }

    /// Stops what is playing (barge-in): everything queued is thrown away,
    /// and what the speaker took but has not written yet. What the device
    /// already holds still plays (see the crate docs). Returns how much was
    /// queued, in milliseconds.
    pub fn clear(&mut self) -> u32 {
        samples_to_ms(self.queue.clear())
    }

    /// The level of the model's voice as it arrives (decoded, before the
    /// queue and the speaker; whether or not a speaker plays it): RMS, 0..1,
    /// an update every 4 packets.
    #[must_use]
    pub fn level(&self) -> LevelReader {
        self.meter.reader()
    }

    /// How much is waiting to play, in milliseconds.
    #[must_use]
    pub fn queued_ms(&self) -> u32 {
        samples_to_ms(self.queue.queued())
    }
}

fn samples_to_ms(samples: usize) -> u32 {
    u32::try_from(samples / SAMPLES_PER_MS as usize).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packet_that_does_not_decode_is_dropped() {
        let counters = Arc::new(AudioCounters::default());
        let (mut down, tap) = AudioDown::with_tap(counters.clone()).unwrap();
        // A TOC byte announcing a code-3 packet with no frame count.
        assert_eq!(down.push(&[0x03]), Pushed::Undecodable);
        assert_eq!(tap.queued(), 0);
        let c = counters.snapshot();
        assert_eq!((c.received, c.decoded, c.dropped_down), (1, 0, 1));
    }

    #[test]
    fn clear_reports_what_it_threw_away() {
        let counters = Arc::new(AudioCounters::default());
        let (mut down, _tap) = AudioDown::with_tap(counters.clone()).unwrap();
        // Opus silence (a 20 ms CELT frame), as the transport's synthetic source sends.
        for _ in 0..5 {
            assert_eq!(down.push(&[0xf8, 0xff, 0xfe]), Pushed::Queued);
        }
        assert_eq!(down.queued_ms(), 100);
        assert_eq!(down.clear(), 100);
        assert_eq!(down.queued_ms(), 0);
        assert_eq!(counters.snapshot().cleared, 5);
    }

    #[test]
    fn the_level_follows_what_arrives() {
        let (mut down, _tap) = AudioDown::with_tap(Arc::default()).unwrap();
        let level = down.level();
        for _ in 0..4 {
            down.push(&[0xf8, 0xff, 0xfe]);
        }
        assert_eq!(level.updates(), 1);
        assert!(level.get() < 1e-3, "silence: {}", level.get());
    }
}
