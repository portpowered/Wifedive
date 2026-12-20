//! W7, the up lane: samples from the microphone (a device the lane keeps
//! open, reopening it as devices come and go) or a [`PcmSource`] (a WAV
//! replay), cut into 20 ms frames and encoded as Opus. The worker calls
//! [`AudioUp::poll`] from its loop; it never waits on a device.

use std::collections::VecDeque;
use std::sync::Arc;

use crate::SampleAnchor;
use std::time::{Duration, Instant};

use crate::counters::{AudioCounters, Stage};
use crate::device::{CaptureQueue, StartWait};
use crate::lane::Supervisor;
use crate::level::{LevelMeter, LevelReader};
use crate::source::PcmSource;
use crate::{AudioError, AudioPacket, BITRATE, DeviceStatus, FRAME, MicReport, NS_PER_S, RATE};

/// The largest Opus packet the encoder may write (far above 20 ms at 32 kbps).
const MAX_PACKET: usize = 1500;
/// Frames of captured audio the encoder's input buffer holds before it grows.
const PENDING_FRAMES: usize = 8;
/// The loss the encoder plans its in-band FEC for, in percent. The offer
/// advertises `useinbandfec=1`; libopus adds no FEC at 0.
const EXPECTED_LOSS: i32 = 10;

/// Where the samples come from.
enum Input {
    Source(Box<dyn PcmSource>),
    Microphone(Box<Microphone>),
}

/// The microphone, kept open by its supervisor.
struct Microphone {
    device: Supervisor<MicReport>,
    queue: Arc<CaptureQueue>,
    /// When the lane found the device gone; `None` while it is live.
    gone_since: Option<Instant>,
}

/// 48 kHz samples in `d`.
fn samples_in(d: Duration) -> u64 {
    u64::try_from(d.as_nanos() * u128::from(RATE) / u128::from(NS_PER_S)).unwrap_or(u64::MAX)
}

impl Microphone {
    /// Moves the device on and takes what it captured into `pending`.
    /// Returns whether it is live. While it is not, nothing is kept: the
    /// lane sends nothing rather than silence (the server would take a gone
    /// microphone for a quiet user). When it is back, `rtp_time` moves on by
    /// the time it was gone (once a packet has been sent).
    fn read(&mut self, pending: &mut Vec<f32>, anchors: &mut VecDeque<(usize, SampleAnchor)>, rtp_time: &mut u64, started: bool) -> bool {
        let now = Instant::now();
        let live = self.device.tick(now);
        match (live, self.gone_since) {
            (true, None) => {
                self.queue.drain_at(pending, anchors);
            }
            (true, Some(since)) => {
                self.gone_since = None;
                // What the new device has captured already is part of the absence.
                let gone = samples_in(now.duration_since(since)).saturating_sub(self.queue.len() as u64);
                if started {
                    *rtp_time += gone;
                }
                self.queue.drain_at(pending, anchors);
            }
            (false, None) => {
                self.gone_since = Some(now);
                // Captured before the loss and never sent: time went on over
                // it, as `discard` counts it.
                let dropped = self.queue.clear() + pending.len();
                pending.clear();
                anchors.clear();
                if started {
                    *rtp_time += dropped as u64;
                }
            }
            (false, Some(_)) => {
                self.queue.clear();
            }
        }
        live
    }
}

/// The microphone (or a WAV file) as a stream of Opus packets.
pub struct AudioUp {
    input: Input,
    encoder: opus::Encoder,
    counters: Arc<AudioCounters>,
    meter: LevelMeter,
    /// Samples read and not yet a whole frame.
    pending: Vec<f32>,
    anchors: VecDeque<(usize, SampleAnchor)>,
    packet: Vec<u8>,
    /// The next packet's frame index.
    frame_index: u64,
    /// The next packet's RTP time.
    rtp_time: u64,
}

fn codec(e: opus::Error) -> AudioError {
    AudioError::Codec(e.to_string())
}

/// Mono, 48 kHz, voice, 32 kbps, in-band FEC.
fn encoder() -> Result<opus::Encoder, AudioError> {
    let mut encoder = opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Voip).map_err(codec)?;
    encoder.set_bitrate(opus::Bitrate::Bits(BITRATE)).map_err(codec)?;
    // Lets the server rebuild a lost packet from the next one.
    encoder.set_inband_fec(true).map_err(codec)?;
    encoder.set_packet_loss_perc(EXPECTED_LOSS).map_err(codec)?;
    Ok(encoder)
}

impl AudioUp {
    fn with_input(input: Input, counters: Arc<AudioCounters>) -> Result<Self, AudioError> {
        Ok(Self {
            input,
            encoder: encoder()?,
            counters,
            meter: LevelMeter::default(),
            anchors: VecDeque::new(),
            pending: Vec::with_capacity(FRAME * PENDING_FRAMES),
            packet: vec![0; MAX_PACKET],
            frame_index: 0,
            rtp_time: 0,
        })
    }

    /// An up lane reading `source`, counting into `counters`.
    pub fn new(source: Box<dyn PcmSource>, counters: Arc<AudioCounters>) -> Result<Self, AudioError> {
        Self::with_input(Input::Source(source), counters)
    }

    /// An up lane on the microphone `config` names, captured in the
    /// communications category with the OS echo cancellation. Waits up to
    /// 5 s in all (device notifications, then the first open); a missing,
    /// failing or slow microphone is not an error: the lane starts `Absent`,
    /// `Lost` or `Reopening` ([`device_status`](Self::device_status)) and
    /// opens one as soon as it can.
    #[cfg(windows)]
    pub fn microphone(config: crate::wasapi::MicConfig, counters: Arc<AudioCounters>) -> Result<Self, AudioError> {
        Self::microphone_within(config, counters, &StartWait::new())
    }

    /// [`microphone`](Self::microphone), waiting only as `wait` allows
    /// (shared with the speaker, it bounds the two together).
    #[cfg(windows)]
    pub fn microphone_within(config: crate::wasapi::MicConfig, counters: Arc<AudioCounters>, wait: &StartWait) -> Result<Self, AudioError> {
        let queue = CaptureQueue::new(counters.clone());
        let device = crate::wasapi::microphone(config, queue.clone(), wait.deadline);
        Self::with_microphone(device, queue, counters, wait)
    }

    /// An up lane on a supervised capture device (WASAPI, or the tests'
    /// fake), waiting as `wait` allows at most for its first open.
    pub(crate) fn with_microphone(
        mut device: Supervisor<MicReport>,
        queue: Arc<CaptureQueue>,
        counters: Arc<AudioCounters>,
        wait: &StartWait,
    ) -> Result<Self, AudioError> {
        device.settle(wait);
        Self::with_input(Input::Microphone(Box::new(Microphone { device, queue, gone_since: None })), counters)
    }

    fn microphone_lane(&self) -> Option<&Microphone> {
        match &self.input {
            Input::Microphone(mic) => Some(mic),
            Input::Source(_) => None,
        }
    }

    /// The microphone's state, name and echo cancellation; `None` for a WAV
    /// source. `echo_cancellation` other than `On` means the model may hear
    /// itself through speakers (see the crate docs).
    #[must_use]
    pub fn device_status(&self) -> Option<DeviceStatus> {
        self.microphone_lane().map(|mic| mic.device.status())
    }

    /// The microphone's state changes since the last call, oldest first,
    /// each different from the one before. Empty for a WAV source.
    pub fn device_changes(&mut self) -> Vec<DeviceStatus> {
        match &mut self.input {
            Input::Microphone(mic) => mic.device.take_changes(),
            Input::Source(_) => Vec::new(),
        }
    }

    /// Which microphone runs and what its echo cancellation is doing now
    /// (the reference can be pointed again while it runs); `None` for a WAV
    /// source or while the microphone is not live.
    #[must_use]
    pub fn microphone_report(&self) -> Option<MicReport> {
        let mic = self.microphone_lane()?;
        let mut report = mic.device.opened()?.report.clone();
        if let Some(set) = mic.queue.reference_set() {
            report.echo.reference_set = set;
        }
        Some(report)
    }

    /// Why the microphone last failed, for the log; `None` if it has not.
    #[must_use]
    pub fn last_device_error(&self) -> Option<&AudioError> {
        self.microphone_lane().and_then(|mic| mic.device.last_error())
    }

    /// The input level for the meter: RMS, 0..1, about 12 updates a second.
    #[must_use]
    pub fn level(&self) -> LevelReader {
        self.meter.reader()
    }

    /// The next packet's frame index (packets made so far).
    #[must_use]
    pub fn next_frame_index(&self) -> u64 {
        self.frame_index
    }

    /// The next packet's RTP time.
    #[must_use]
    pub fn next_rtp_time(&self) -> u64 {
        self.rtp_time
    }

    /// Drops what was captured and not encoded yet (before the session
    /// connects). Frame indices go on from where they were; once a packet
    /// has been made, the RTP time moves on by what was dropped, so it keeps
    /// following capture time.
    pub fn discard(&mut self) {
        let dropped = match &mut self.input {
            Input::Source(source) => source.discard(),
            Input::Microphone(mic) => mic.queue.clear(),
        } + self.pending.len();
        self.pending.clear();
        self.anchors.clear();
        if self.frame_index > 0 {
            self.rtp_time += dropped as u64;
        }
    }

    /// Takes what was captured into `pending`; whether there is anything to send.
    fn read(&mut self) -> Result<bool, AudioError> {
        let started = self.frame_index > 0;
        match &mut self.input {
            Input::Source(source) => {
                let before = self.pending.len();
                source.read(&mut self.pending)?;
                let gap = source.take_gap();
                if gap > 0 {
                    // Nothing came for a while: the partial frame from before the gap would be
                    // glued to what came after it. It goes, and the RTP time moves on over it and
                    // over the gap. Before the first packet too: the engine fixes the stream's
                    // place on the session clock when the transport connects, before the first
                    // read, and a host may start pushing well after that.
                    self.pending.drain(..before);
                    self.rtp_time += gap + before as u64;
                }
                Ok(true)
            }
            Input::Microphone(mic) => Ok(mic.read(&mut self.pending, &mut self.anchors, &mut self.rtp_time, started)),
        }
    }

    /// Encodes every whole 20 ms frame captured since the last call and
    /// hands each packet to `on_packet`, which returns whether the transport
    /// took it (else it is counted in `dropped_up`). Returns how many
    /// packets were made: none while the microphone is gone. Never blocks.
    /// An error means a WAV source or the encoder failed for good; a
    /// microphone's failures show in [`device_status`](Self::device_status) instead.
    pub fn poll(&mut self, on_packet: &mut dyn FnMut(AudioPacket<'_>) -> bool) -> Result<u32, AudioError> {
        self.poll_with_pcm(&mut |packet, _| on_packet(packet))
    }

    /// Like [`Self::poll`], giving the callback the encoder's mono 48 kHz input for each packet.
    pub fn poll_with_pcm(&mut self, on_packet: &mut dyn FnMut(AudioPacket<'_>, &[f32]) -> bool) -> Result<u32, AudioError> {
        self.poll_anchored(&mut |packet, frame, _| on_packet(packet, frame))
    }

    /// Reports anchors at their exact offsets within each encoder frame.
    pub fn poll_anchored(
        &mut self,
        on_packet: &mut impl FnMut(AudioPacket<'_>, &[f32], &[(usize, SampleAnchor)]) -> bool,
    ) -> Result<u32, AudioError> {
        if !self.read()? {
            return Ok(0);
        }
        let mut made = 0;
        let mut at = 0;
        while self.pending.len() - at >= FRAME {
            let frame = &self.pending[at..at + FRAME];
            at += FRAME;
            self.counters.bump(Stage::Captured);
            self.meter.push(frame);
            let n = self.encoder.encode_float(frame, &mut self.packet).map_err(codec)?;
            self.counters.bump(Stage::Encoded);
            // Time goes on whether or not the transport takes the packet.
            let packet = AudioPacket { frame_index: self.frame_index, rtp_time: self.rtp_time, opus: &self.packet[..n] };
            self.frame_index += 1;
            self.rtp_time += FRAME as u64;
            made += 1;
            let count = self.anchors.iter().take_while(|(offset, _)| *offset < FRAME).count();
            let accepted = on_packet(packet, frame, &self.anchors.make_contiguous()[..count]);
            self.anchors.drain(..count);
            for (offset, _) in &mut self.anchors {
                *offset -= FRAME;
            }
            let stage = if accepted { Stage::Sent } else { Stage::DroppedUp };
            self.counters.bump(stage);
        }
        self.pending.drain(..at);
        Ok(made)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{WavEnd, WavSource};

    fn lane(samples: usize) -> (AudioUp, Arc<AudioCounters>) {
        let counters = Arc::new(AudioCounters::default());
        let source = WavSource::new(vec![0.1; samples], WavEnd::Stop, false);
        (AudioUp::new(Box::new(source), counters.clone()).unwrap(), counters)
    }

    #[test]
    fn whole_frames_become_numbered_packets_960_apart() {
        let (mut up, counters) = lane(FRAME * 10 + 100);
        let mut seen = Vec::new();
        assert_eq!(
            up.poll(&mut |p| {
                seen.push((p.frame_index, p.rtp_time, p.opus.len()));
                true
            })
            .unwrap(),
            10
        );
        assert_eq!(seen.iter().map(|s| (s.0, s.1)).collect::<Vec<_>>(), (0..10).map(|i| (i, i * 960)).collect::<Vec<_>>());
        assert!(seen.iter().all(|s| s.2 > 0 && s.2 < MAX_PACKET));
        assert_eq!(up.pending.len(), 100, "the partial frame waits");
        let c = counters.snapshot();
        assert_eq!((c.captured, c.encoded, c.sent, c.dropped_up), (10, 10, 10, 0));
    }

    #[test]
    fn a_refused_packet_is_dropped_but_time_goes_on() {
        let (mut up, counters) = lane(FRAME * 3);
        let mut times = Vec::new();
        let mut first = true;
        up.poll(&mut |p| {
            times.push(p.rtp_time);
            !std::mem::take(&mut first)
        })
        .unwrap();
        assert_eq!(times, [0, 960, 1920]);
        let c = counters.snapshot();
        assert_eq!((c.encoded, c.sent, c.dropped_up), (3, 2, 1));
    }

    #[test]
    fn the_level_follows_the_frames() {
        let (mut up, _) = lane(FRAME * 4);
        let level = up.level();
        up.poll(&mut |_| true).unwrap();
        assert_eq!(level.updates(), 1);
        assert!((level.get() - 0.1).abs() < 1e-3);
    }

    /// A source that gives scripted reads, each with a gap before it.
    struct Script(std::collections::VecDeque<(usize, u64)>, u64);

    impl PcmSource for Script {
        fn read(&mut self, out: &mut Vec<f32>) -> Result<(), AudioError> {
            if let Some((n, gap)) = self.0.pop_front() {
                out.extend(std::iter::repeat_n(0.1, n));
                self.1 = gap;
            }
            Ok(())
        }

        fn take_gap(&mut self) -> u64 {
            std::mem::take(&mut self.1)
        }
    }

    #[test]
    fn a_gap_in_the_source_moves_time_on_and_drops_the_partial_frame() {
        let script = Script([(FRAME + 100, 0), (FRAME, 4_800), (FRAME, 0)].into(), 0);
        let mut up = AudioUp::new(Box::new(script), Arc::default()).unwrap();
        let mut times = Vec::new();
        for _ in 0..3 {
            up.poll(&mut |p| {
                times.push(p.rtp_time);
                true
            })
            .unwrap();
        }
        let after_gap = (FRAME + 100 + 4_800) as u64;
        assert_eq!(times, [0, after_gap, after_gap + FRAME as u64], "the 100 waiting samples went with the gap");
        assert_eq!(up.pending.len(), 0);
    }

    #[test]
    fn a_gap_before_the_first_packet_counts_too() {
        let script = Script([(0, 0), (FRAME, 9_600)].into(), 0);
        let mut up = AudioUp::new(Box::new(script), Arc::default()).unwrap();
        let mut times = Vec::new();
        for _ in 0..2 {
            up.poll(&mut |p| {
                times.push(p.rtp_time);
                true
            })
            .unwrap();
        }
        assert_eq!(times, [9_600], "the host started pushing 200 ms after the lane");
    }

    #[test]
    fn a_discard_after_the_first_packet_moves_time_on() {
        let (mut up, _) = lane(FRAME + 100);
        // Before the first packet: nothing to keep time with.
        up.discard();
        assert_eq!((up.next_frame_index(), up.next_rtp_time()), (0, 0));
        let source = crate::source::WavSource::new(vec![0.1; FRAME * 2 + 300], WavEnd::Stop, false);
        let mut up = AudioUp::new(Box::new(source), Arc::default()).unwrap();
        assert_eq!(up.poll(&mut |_| true).unwrap(), 2);
        // 300 samples waited; dropping them moves the clock by as much.
        up.discard();
        assert_eq!((up.next_frame_index(), up.next_rtp_time()), (2, 2 * FRAME as u64 + 300));
    }
}
