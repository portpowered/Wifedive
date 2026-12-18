use crate::{NS_PER_S, RATE};
/// First converted sample of a packet. Device position remains in device frames.
#[derive(Clone, Copy, Debug, Default)]
pub struct SampleAnchor {
    pub qpc_ns: Option<u64>,
    pub position: u64,
    pub rate: u32,
    pub restart: bool,
    pub gap: bool,
    pub synthetic: u64,
    pub dropped: u64,
}

impl SampleAnchor {
    pub(crate) fn advance(&mut self, n: usize) {
        let ns = n as u64 * NS_PER_S / u64::from(RATE);
        self.qpc_ns = self.qpc_ns.map(|t| t.saturating_add(ns));
        self.position += n as u64 * u64::from(self.rate) / u64::from(RATE);
        self.synthetic = self.synthetic.saturating_sub(n as u64);
    }
}

/// What [`Continuity::packet`] makes of one capture packet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CapturePacket {
    /// The first packet of a stream.
    pub restart: bool,
    /// The packet does not follow on from the last one.
    pub gap: bool,
    /// Device frames the position skipped before this packet (filled only after a glitch flag).
    pub missing: u64,
    /// The same skip in stream frames: the zeros to put before the packet.
    pub fill: u64,
}

/// Device frames per stream frames, as the pair (device, stream).
type Scale = (u64, u64);

/// Follows the device position from packet to packet of one capture stream.
///
/// The position counts frames at the *device's* rate, which is not always the stream's: a
/// 16 kHz headset the audio engine converts to a 48 kHz stream reports 160 position frames for
/// each 480-frame packet. So the scale is learnt from the stream itself: 1:1 from the first
/// step that matches it, otherwise once two steps in a row agree, and again if two steps in a row
/// agree on another one. A step off the learnt scale (a jump, or the position going back) or a
/// glitch flag is a gap; before the scale is known only the flag (or a step back) is.
#[derive(Clone, Debug)]
pub struct Continuity {
    rate: u32,
    /// The last packet's position and stream frames.
    last: Option<(u64, u64)>,
    scale: Option<Scale>,
    /// The last step that did not match `scale`.
    candidate: Option<Scale>,
}

/// A position step may be off by this share (1/50 = 2 %) of the expected step: the engine's
/// converter rounds each packet.
const ROUNDING_SHARE: u64 = 50;

/// Whether a position step of `delta` device frames is `frames` stream frames at `scale`, to a
/// device frame or 2 % (rounding in the engine's converter).
fn fits(scale: Scale, frames: u64, delta: u64) -> bool {
    let (device, stream) = scale;
    let expected = frames.saturating_mul(device) / stream.max(1);
    delta.abs_diff(expected) <= 1 + expected / ROUNDING_SHARE
}

impl Continuity {
    /// A new stream at `rate` stream frames a second.
    #[must_use]
    pub fn new(rate: u32) -> Self {
        Self { rate, last: None, scale: None, candidate: None }
    }

    /// A packet of `frames` stream frames at device position `position`; `glitch` is the device's
    /// `DATA_DISCONTINUITY` flag (on the first packet of a stream it is not a glitch).
    pub fn packet(&mut self, position: u64, frames: u32, glitch: bool) -> CapturePacket {
        let frames = u64::from(frames);
        let Some((before, step)) = self.last.replace((position, frames)) else {
            return CapturePacket { restart: true, ..CapturePacket::default() };
        };
        let Some(delta) = position.checked_sub(before) else {
            return CapturePacket { gap: true, ..CapturePacket::default() };
        };
        let seen = (delta, step);
        let on_scale = match self.scale {
            Some(scale) if fits(scale, step, delta) => {
                self.candidate = None;
                true
            }
            Some(_) => {
                // Two steps in a row on another scale: the learnt one was wrong.
                if self.candidate.is_some_and(|c| fits(c, step, delta)) {
                    self.scale = Some(seen);
                }
                self.candidate = Some(seen);
                false
            }
            None => {
                if fits((1, 1), step, delta) || self.candidate.is_some_and(|c| fits(c, step, delta)) {
                    self.scale = Some(seen);
                    self.candidate = None;
                } else {
                    self.candidate = Some(seen);
                }
                // Nothing to judge the step by yet.
                true
            }
        };
        let (device, stream) = self.scale.unwrap_or((1, 1));
        let expected = step.saturating_mul(device) / stream.max(1);
        // At most a second of zeros.
        let missing = if glitch { delta.saturating_sub(expected).min(u64::from(self.rate) * device / stream.max(1)) } else { 0 };
        CapturePacket { restart: false, gap: glitch || !on_scale, missing, fill: missing * stream / device.max(1) }
    }
}

#[cfg(test)]
mod tests {
    use super::{CapturePacket, Continuity};

    /// A 16 kHz microphone the engine converts to a 48 kHz stream: 480 stream frames every
    /// 10 ms, while the device position goes up by 160 (as in a real call's anchors).
    #[test]
    fn a_16_khz_device_resampled_to_48_khz_is_one_steady_stream() {
        let mut c = Continuity::new(48_000);
        assert_eq!(c.packet(1440, 480, false), CapturePacket { restart: true, ..CapturePacket::default() });
        for k in 1..500 {
            assert_eq!(c.packet(1440 + 160 * k, 480, false), CapturePacket::default(), "packet {k}");
        }
    }

    /// Positions in device frames of a 16 kHz device, for 10 ms packets of 480 stream frames.
    fn steady(c: &mut Continuity, from: u64, packets: u64) -> u64 {
        for k in 0..packets {
            assert!(!c.packet(from + 160 * k, 480, false).gap, "packet {k} of a steady run");
        }
        from + 160 * packets
    }

    #[test]
    fn a_real_gap_on_a_resampled_device_is_still_a_gap() {
        let mut c = Continuity::new(48_000);
        assert!(c.packet(0, 480, false).restart);
        let at = steady(&mut c, 160, 10);
        // 50 ms skipped, flagged: a gap, filled with 50 ms of zeros at the stream rate.
        assert_eq!(c.packet(at + 800, 480, true), CapturePacket { restart: false, gap: true, missing: 800, fill: 2400 });
        let at = steady(&mut c, at + 960, 10);
        // Skipped without the flag: still a gap, nothing filled.
        assert_eq!(c.packet(at + 320, 480, false), CapturePacket { restart: false, gap: true, missing: 0, fill: 0 });
        let at = steady(&mut c, at + 480, 10);
        // The position going back.
        assert!(c.packet(at - 1000, 480, false).gap);
        // A new stream starts again.
        assert!(Continuity::new(48_000).packet(77, 480, false).restart);
    }

    #[test]
    fn a_device_at_the_stream_rate_keeps_its_one_to_one_scale() {
        let mut c = Continuity::new(48_000);
        assert!(c.packet(4800, 480, false).restart);
        assert!(!c.packet(5280, 480, false).gap, "contiguous");
        assert_eq!(c.packet(5760 + 480, 480, true), CapturePacket { restart: false, gap: true, missing: 480, fill: 480 }, "10 ms skipped");
        assert!(!c.packet(6720, 441, false).gap, "a short packet");
        assert!(!c.packet(7161, 480, false).gap);
        assert_eq!(c.packet(7641 + 10_000_000, 480, true).fill, 48_000, "at most a second");
    }

    #[test]
    fn a_44_1_khz_device_in_a_48_khz_stream_rounds_without_gaps() {
        let mut c = Continuity::new(48_000);
        // 441 stream frames are 405.1875 device frames: the device steps by 405 or 406.
        for k in 0..1000u64 {
            let position = k * 441 * 44_100 / 48_000;
            assert!(!c.packet(position, 441, false).gap, "packet {k}");
        }
    }

    #[test]
    fn a_wrong_first_guess_is_corrected_by_the_stream() {
        let mut c = Continuity::new(48_000);
        c.packet(0, 480, false);
        // The first step happens to be 1:1 (a skip the device did not flag).
        assert!(!c.packet(480, 480, false).gap);
        // Then the device's real 1:3: two gaps, then learnt.
        assert!(c.packet(640, 480, false).gap);
        assert!(c.packet(800, 480, false).gap);
        steady(&mut c, 960, 100);
    }
}
