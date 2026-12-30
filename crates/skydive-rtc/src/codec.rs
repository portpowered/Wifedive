//! H.264 (`OpenH264`) and Opus, wrapped for the peers.

use std::sync::mpsc::SyncSender;
use std::time::Instant;

use openh264::OpenH264API;
use openh264::decoder::Decoder;
use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, FrameType, Profile, RateControlMode, UsageType};
use openh264::formats::YUVSource;

use crate::driver::Outgoing;
use crate::{AudioChunk, RtcError};

/// The Opus clock and sample rate.
pub(crate) const AUDIO_RATE: u32 = 48_000;
/// Samples in one 20 ms Opus frame at 48 kHz.
pub(crate) const AUDIO_FRAME: usize = 960;
/// The video encoder's target bitrate.
const VIDEO_BITRATE: u32 = 1_500_000;
/// The rate the encoder plans for; pictures may come slower.
const VIDEO_MAX_FPS: f32 = 30.0;
/// The Opus bitrate: voice.
const AUDIO_BITRATE: i32 = 32_000;
/// The same for a camera's or robot's speaker: speech, effects and instruments, also at the same time.
const SPEAKER_BITRATE: i32 = 96_000;
/// The longest Opus packet (120 ms at 48 kHz).
const MAX_DECODED: usize = 5760;
/// A pause in the outgoing audio longer than this moves its RTP clock to the wall clock.
const AUDIO_GAP_SAMPLES: u64 = 9_600;
/// The most lost packets in a row whose sound is made up.
const MAX_MADE_UP: u32 = 5;

/// One I420 picture with even dimensions, made from RGBA.
pub(crate) struct I420 {
    width: usize,
    height: usize,
    data: Vec<u8>,
}

impl I420 {
    /// Converts `width * height` RGBA pixels (BT.601, limited range, the matrix `OpenH264`'s
    /// decoder turns back). An odd last column or row is left out. `None` when `rgba` is shorter
    /// than the size says or the picture is smaller than 2×2.
    pub(crate) fn from_rgba(rgba: &[u8], width: u32, height: u32) -> Option<I420> {
        let (src_w, src_h) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
        if rgba.len() < src_w.checked_mul(src_h)?.checked_mul(4)? {
            return None;
        }
        let (w, h) = (src_w & !1, src_h & !1);
        if w == 0 || h == 0 {
            return None;
        }
        let (cw, ch) = (w / 2, h / 2);
        let mut data = vec![0u8; w * h + 2 * cw * ch];
        let (y_plane, chroma) = data.split_at_mut(w * h);
        let (u_plane, v_plane) = chroma.split_at_mut(cw * ch);
        let px = |x: usize, y: usize| {
            let i = (y * src_w + x) * 4;
            (f32::from(rgba[i]), f32::from(rgba[i + 1]), f32::from(rgba[i + 2]))
        };
        for cy in 0..ch {
            for cx in 0..cw {
                let mut sum = (0.0f32, 0.0f32, 0.0f32);
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let (x, y) = (cx * 2 + dx, cy * 2 + dy);
                    let (r, g, b) = px(x, y);
                    y_plane[y * w + x] = to_u8(0.257_812_5 * r + 0.503_906_25 * g + 0.097_656_25 * b + 16.0);
                    sum = (sum.0 + r, sum.1 + g, sum.2 + b);
                }
                let (r, g, b) = (sum.0 / 4.0, sum.1 / 4.0, sum.2 / 4.0);
                u_plane[cy * cw + cx] = to_u8(-0.148_437_5 * r - 0.289_062_5 * g + 0.4375 * b + 128.0);
                v_plane[cy * cw + cx] = to_u8(0.4375 * r - 0.367_187_5 * g - 0.070_312_5 * b + 128.0);
            }
        }
        Some(I420 { width: w, height: h, data })
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn to_u8(v: f32) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}

impl YUVSource for I420 {
    fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    fn strides(&self) -> (usize, usize, usize) {
        (self.width, self.width / 2, self.width / 2)
    }

    fn y(&self) -> &[u8] {
        &self.data[..self.width * self.height]
    }

    fn u(&self) -> &[u8] {
        let y = self.width * self.height;
        &self.data[y..y + y / 4]
    }

    fn v(&self) -> &[u8] {
        let y = self.width * self.height;
        &self.data[y + y / 4..]
    }
}

/// An `OpenH264` encoder with low-latency camera settings: constrained baseline (no B-frames),
/// bitrate rate control (which may skip a frame to hold the rate), one thread.
pub(crate) struct VideoEncoder {
    inner: Encoder,
}

/// One encoded access unit (Annex B).
pub(crate) struct EncodedUnit {
    pub(crate) data: Vec<u8>,
    pub(crate) keyframe: bool,
}

impl VideoEncoder {
    pub(crate) fn new() -> Result<VideoEncoder, RtcError> {
        Self::planned(VIDEO_BITRATE, VIDEO_MAX_FPS)
    }

    /// An encoder that spreads `bitrate` (bits a second) over `max_fps` pictures a second.
    pub(crate) fn planned(bitrate: u32, max_fps: f32) -> Result<VideoEncoder, RtcError> {
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate))
            .rate_control_mode(RateControlMode::Bitrate)
            .profile(Profile::Baseline)
            .max_frame_rate(FrameRate::from_hz(max_fps))
            .usage_type(UsageType::CameraVideoRealTime)
            .skip_frames(true)
            .num_threads(1);
        let inner =
            Encoder::with_api_config(OpenH264API::from_source(), config).map_err(|e| RtcError::Codec(format!("H.264 encoder: {e}")))?;
        Ok(VideoEncoder { inner })
    }

    /// Encodes one picture; `keyframe` forces an IDR. `Ok(None)` when the encoder produced nothing.
    pub(crate) fn encode(&mut self, picture: &I420, keyframe: bool) -> Result<Option<EncodedUnit>, RtcError> {
        if keyframe {
            self.inner.force_intra_frame();
        }
        let stream = self.inner.encode(picture).map_err(|e| RtcError::Codec(format!("H.264 encode: {e}")))?;
        let keyframe = matches!(stream.frame_type(), FrameType::IDR | FrameType::I);
        let data = stream.to_vec();
        Ok((!data.is_empty()).then_some(EncodedUnit { data, keyframe }))
    }
}

/// An `OpenH264` decoder that turns access units into RGBA pictures.
pub(crate) struct VideoDecoder {
    inner: Decoder,
}

impl VideoDecoder {
    pub(crate) fn new() -> Result<VideoDecoder, RtcError> {
        let inner = Decoder::new().map_err(|e| RtcError::Codec(format!("H.264 decoder: {e}")))?;
        Ok(VideoDecoder { inner })
    }

    /// Decodes one Annex B access unit: `(rgba, width, height)`, or `None` while the decoder has
    /// no picture yet.
    pub(crate) fn decode(&mut self, annex_b: &[u8]) -> Result<Option<(Vec<u8>, u32, u32)>, RtcError> {
        let Some(yuv) = self.inner.decode(annex_b).map_err(|e| RtcError::Codec(format!("H.264 decode: {e}")))? else {
            return Ok(None);
        };
        let (w, h) = yuv.dimensions();
        let (Ok(width), Ok(height)) = (u32::try_from(w), u32::try_from(h)) else {
            return Err(RtcError::Codec(format!("H.264 picture of {w}x{h}")));
        };
        let mut rgba = vec![0u8; w * h * 4];
        yuv.write_rgba8(&mut rgba);
        Ok(Some((rgba, width, height)))
    }
}

/// Whether an Annex B access unit holds an IDR slice (NAL unit type 5).
pub(crate) fn contains_idr(annex_b: &[u8]) -> bool {
    let mut zeros = 0usize;
    let mut iter = annex_b.iter();
    while let Some(&byte) = iter.next() {
        if byte == 1 && zeros >= 2 {
            if iter.next().is_some_and(|&header| header & 0x1f == 5) {
                return true;
            }
            zeros = 0;
        } else if byte == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
    }
    false
}

pub(crate) fn opus_encoder() -> Result<opus::Encoder, RtcError> {
    let codec = |e: opus::Error| RtcError::Codec(format!("Opus encoder: {e}"));
    let mut encoder = opus::Encoder::new(AUDIO_RATE, opus::Channels::Mono, opus::Application::Voip).map_err(codec)?;
    encoder.set_bitrate(opus::Bitrate::Bits(AUDIO_BITRATE)).map_err(codec)?;
    // Lets the other side rebuild a lost packet from the next one.
    encoder.set_inband_fec(true).map_err(codec)?;
    Ok(encoder)
}

pub(crate) fn opus_decoder() -> Result<opus::Decoder, RtcError> {
    opus::Decoder::new(AUDIO_RATE, opus::Channels::Mono).map_err(|e| RtcError::Codec(format!("Opus decoder: {e}")))
}

/// Outgoing audio: buffers PCM into 20 ms frames, encodes them and hands the packets to the
/// network thread. Runs on the caller's thread (an Opus frame takes well under a millisecond).
pub(crate) struct AudioOut {
    encoder: opus::Encoder,
    pending: Vec<i16>,
    packet: Vec<u8>,
    next_rtp: u64,
    /// The wall clock and RTP time of the first frame sent, to notice pauses.
    anchor: Option<(Instant, u64)>,
    tx: SyncSender<Outgoing>,
}

impl AudioOut {
    pub(crate) fn new(tx: SyncSender<Outgoing>) -> Result<AudioOut, RtcError> {
        Ok(AudioOut { encoder: opus_encoder()?, pending: Vec::new(), packet: vec![0; 4000], next_rtp: 0, anchor: None, tx })
    }

    /// The viewer sends effects and instruments as well as speech to the camera.
    /// Keep the camera microphone encoder on its original voice profile.
    pub(crate) fn for_speaker(tx: SyncSender<Outgoing>) -> Result<Self, RtcError> {
        let mut out = Self::new(tx)?;
        let codec = |e: opus::Error| RtcError::Codec(format!("Opus speaker encoder: {e}"));
        out.encoder.set_application(opus::Application::Audio).map_err(codec)?;
        out.encoder.set_bitrate(opus::Bitrate::Bits(SPEAKER_BITRATE)).map_err(codec)?;
        Ok(out)
    }

    /// Takes 48 kHz mono PCM. Before the session is connected it is dropped.
    pub(crate) fn push(&mut self, pcm: &[i16], connected: bool) -> bool {
        let mut ok = true;
        if !connected {
            self.pending.clear();
            return false;
        }
        self.pending.extend_from_slice(pcm);
        let now = Instant::now();
        let mut used = 0;
        while self.pending.len() - used >= AUDIO_FRAME {
            let frame = &self.pending[used..used + AUDIO_FRAME];
            used += AUDIO_FRAME;
            match self.encoder.encode(frame, &mut self.packet) {
                Ok(n) => {
                    let rtp_time = self.rtp_time(now);
                    let item = Outgoing::Audio { data: self.packet[..n].to_vec(), at: now, rtp_time };
                    if self.tx.try_send(item).is_err() {
                        ok = false;
                        tracing::debug!("skydive-rtc: outgoing audio dropped: the network thread is behind");
                    }
                }
                Err(e) => {
                    ok = false;
                    tracing::debug!("skydive-rtc: Opus encode: {e}");
                }
            }
        }
        self.pending.drain(..used);
        ok
    }

    /// The RTP time of the next frame: counted in samples, moved up to the wall clock after a pause.
    fn rtp_time(&mut self, now: Instant) -> u64 {
        match self.anchor {
            None => self.anchor = Some((now, self.next_rtp)),
            Some((then, base)) => {
                let wall = base + samples(now.duration_since(then));
                if wall > self.next_rtp + AUDIO_GAP_SAMPLES {
                    self.next_rtp = wall - wall % AUDIO_FRAME as u64;
                }
            }
        }
        let time = self.next_rtp;
        self.next_rtp += AUDIO_FRAME as u64;
        time
    }
}

fn samples(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_micros() * u128::from(AUDIO_RATE) / 1_000_000).unwrap_or(u64::MAX / 2)
}

/// Incoming audio: decodes Opus packets on the network thread and hands the PCM over, dropping
/// it when the consumer is a second behind. What a few lost packets held is made up, so that the sound goes on.
pub(crate) struct AudioIn {
    decoder: opus::Decoder,
    pcm: Vec<i16>,
    /// The RTP time that follows the last packet, and that packet's length in samples.
    next: Option<(u32, u32)>,
    tx: SyncSender<AudioChunk>,
}

impl AudioIn {
    pub(crate) fn new(tx: SyncSender<AudioChunk>) -> Result<AudioIn, RtcError> {
        Ok(AudioIn { decoder: opus_decoder()?, pcm: vec![0; MAX_DECODED], next: None, tx })
    }

    pub(crate) fn decode(&mut self, packet: &[u8], rtp_time: u32, received: Instant) {
        if let Some((next, len)) = self.next {
            let lost = rtp_time.wrapping_sub(next) / len;
            // More is a pause, or a clock that jumped.
            if lost <= MAX_MADE_UP {
                for left in (0..lost).rev() {
                    // This packet may tell what the one just before it held.
                    let (from, len) = (if left == 0 { packet } else { &[] }, len as usize);
                    self.hand_over(from, len, left == 0, received);
                }
            }
        }
        if let Some(len) = self.hand_over(packet, MAX_DECODED, false, received) {
            self.next = Some((rtp_time.wrapping_add(len), len));
        }
    }

    /// Decodes up to `room` samples; how many came.
    fn hand_over(&mut self, packet: &[u8], room: usize, lost: bool, received: Instant) -> Option<u32> {
        match self.decoder.decode(packet, &mut self.pcm[..room], lost) {
            Ok(n) => {
                let _ = self.tx.try_send(AudioChunk { pcm: self.pcm[..n].to_vec(), received });
                u32::try_from(n).ok().filter(|n| *n > 0)
            }
            Err(e) => {
                tracing::debug!("skydive-rtc: Opus decode: {e}");
                None
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss, clippy::cast_sign_loss)]
mod tests {
    use super::*;

    /// A 320×240 test pattern: gradients with solid blocks on 16-pixel boundaries.
    pub(crate) fn pattern(width: u32, height: u32, shift: u32) -> Vec<u8> {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let block = ((x + shift) / 32 + y / 32) % 4;
                let (r, g, b) = match block {
                    0 => ((x * 255 / width) as u8, (y * 255 / height) as u8, 128),
                    1 => (200, 60, 40),
                    2 => (30, 160, 220),
                    _ => (((x + y) % 256) as u8 / 2 + 64, 200, 90),
                };
                rgba.extend_from_slice(&[r, g, b, 255]);
            }
        }
        rgba
    }

    #[test]
    fn h264_round_trip_keeps_size_and_picture() {
        let (w, h) = (320, 240);
        let input = pattern(w, h, 0);
        let mut encoder = VideoEncoder::new().unwrap();
        let mut decoder = VideoDecoder::new().unwrap();
        let picture = I420::from_rgba(&input, w, h).unwrap();
        let unit = encoder.encode(&picture, true).unwrap().expect("an access unit");
        assert!(unit.keyframe);
        assert!(contains_idr(&unit.data));
        let (rgba, dw, dh) = decoder.decode(&unit.data).unwrap().expect("a picture");
        assert_eq!((dw, dh), (w, h));
        assert_eq!(rgba.len(), input.len());
        for channel in 0..3 {
            let total: u64 =
                input.as_chunks::<4>().0.iter().zip(rgba.as_chunks::<4>().0).map(|(a, b)| u64::from(a[channel].abs_diff(b[channel]))).sum();
            let mean = total as f64 / f64::from(w * h);
            assert!(mean < 12.0, "channel {channel}: mean absolute error {mean}");
        }
        // A P-frame follows and decodes too.
        let picture = I420::from_rgba(&pattern(w, h, 4), w, h).unwrap();
        let unit = encoder.encode(&picture, false).unwrap().expect("an access unit");
        assert!(!unit.keyframe);
        assert!(!contains_idr(&unit.data));
        assert!(decoder.decode(&unit.data).unwrap().is_some());
    }

    #[test]
    fn odd_sizes_are_cropped_and_short_buffers_refused() {
        let rgba = pattern(33, 21, 0);
        let picture = I420::from_rgba(&rgba, 33, 21).unwrap();
        assert_eq!(picture.dimensions(), (32, 20));
        assert_eq!(picture.data.len(), 32 * 20 * 3 / 2);
        assert!(I420::from_rgba(&rgba[..100], 33, 21).is_none());
        assert!(I420::from_rgba(&[0; 4], 1, 1).is_none());
        assert!(I420::from_rgba(&[], u32::MAX, u32::MAX).is_none());
    }

    fn rms(pcm: &[i16]) -> f64 {
        (pcm.iter().map(|&s| f64::from(s) * f64::from(s)).sum::<f64>() / pcm.len() as f64).sqrt()
    }

    #[test]
    fn opus_round_trip_keeps_a_tone() {
        let tone: Vec<i16> =
            (0..AUDIO_FRAME * 25).map(|i| ((i as f64 * 440.0 * std::f64::consts::TAU / 48_000.0).sin() * 8000.0) as i16).collect();
        let mut encoder = opus_encoder().unwrap();
        let mut decoder = opus_decoder().unwrap();
        let mut decoded = Vec::new();
        let mut packet = vec![0u8; 4000];
        let mut pcm = vec![0i16; MAX_DECODED];
        for frame in tone.as_chunks::<AUDIO_FRAME>().0 {
            let n = encoder.encode(frame, &mut packet).unwrap();
            let m = decoder.decode(&packet[..n], &mut pcm, false).unwrap();
            assert_eq!(m, AUDIO_FRAME);
            decoded.extend_from_slice(&pcm[..m]);
        }
        // Skip the codec's start-up.
        let (a, b) = (rms(&tone[AUDIO_FRAME * 5..]), rms(&decoded[AUDIO_FRAME * 5..]));
        assert!((b - a).abs() < a * 0.5, "input RMS {a}, decoded RMS {b}");
    }

    #[test]
    fn a_lost_packet_is_made_up_and_a_pause_is_not() {
        let tone: Vec<i16> =
            (0..AUDIO_FRAME * 30).map(|i| ((i as f64 * 440.0 * std::f64::consts::TAU / 48_000.0).sin() * 8000.0) as i16).collect();
        let mut encoder = opus_encoder().unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel(64);
        let mut incoming = AudioIn::new(tx).unwrap();
        let mut packet = vec![0u8; 4000];
        // The clock wraps on the way.
        let start = u32::MAX - 12 * AUDIO_FRAME as u32;
        for (i, frame) in tone.as_chunks::<AUDIO_FRAME>().0.iter().enumerate() {
            let n = encoder.encode(frame, &mut packet).unwrap();
            // One alone and two in a row are lost, and after the 25th comes a pause.
            if ![10, 18, 19].contains(&i) {
                let pause = if i >= 25 { 48_000 } else { 0 };
                incoming.decode(&packet[..n], start.wrapping_add((i * AUDIO_FRAME) as u32 + pause), Instant::now());
            }
        }
        let decoded: Vec<Vec<i16>> = rx.try_iter().map(|chunk| chunk.pcm).collect();
        assert_eq!(decoded.len(), 30);
        for i in [10, 18, 19] {
            assert_eq!(decoded[i].len(), AUDIO_FRAME);
            // Opus fades what it makes up. The second in a row is down to a third of the tone, on Windows to a fifth.
            assert!(rms(&decoded[i]) > rms(&tone) * 0.1, "the tone goes on in frame {i}: {}", rms(&decoded[i]));
        }
    }

    #[test]
    fn speaker_profile_preserves_the_short_camera_cues() {
        fn snr(mut encoder: opus::Encoder, source: &[i16]) -> f64 {
            let mut decoder = opus_decoder().unwrap();
            let delay = encoder.get_lookahead().unwrap() as usize;
            let mut decoded = Vec::new();
            let mut packet = [0; 4000];
            let mut output = [0; AUDIO_FRAME];
            for frame in source.as_chunks::<AUDIO_FRAME>().0.iter().chain(std::iter::once(&[0; AUDIO_FRAME])) {
                let n = encoder.encode(frame, &mut packet).unwrap();
                assert_eq!(decoder.decode(&packet[..n], &mut output, false).unwrap(), AUDIO_FRAME);
                decoded.extend_from_slice(&output);
            }
            let noise = source.iter().zip(&decoded[delay..]).map(|(&x, &y)| (f64::from(x) - f64::from(y)).powi(2)).sum::<f64>();
            10. * (rms(source).powi(2) * source.len() as f64 / noise).log10()
        }
        for name in ["chirp", "pop"] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../skydive-cli/assets").join(format!("{name}.s16le"));
            let data = std::fs::read(path).unwrap();
            let pcm: Vec<_> = data.as_chunks::<2>().0.iter().copied().map(i16::from_le_bytes).collect();
            let (tx, _) = std::sync::mpsc::sync_channel(1);
            let before = snr(opus_encoder().unwrap(), &pcm);
            let mut speaker = AudioOut::for_speaker(tx).unwrap().encoder;
            assert_eq!(speaker.get_bitrate().unwrap(), opus::Bitrate::Bits(96_000));
            let after = snr(speaker, &pcm);
            eprintln!("{name} Opus round trip: voice {before:.1} dB, speaker {after:.1} dB");
            assert!(after > before, "speaker encoding regressed for {name}");
        }
    }

    #[test]
    fn idr_detection_reads_nal_types() {
        assert!(contains_idr(&[0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x65, 9]));
        assert!(!contains_idr(&[0, 0, 0, 1, 0x41, 1, 2, 0, 0, 1, 0x41, 9]));
        assert!(!contains_idr(&[0, 0, 1]));
    }

    #[test]
    fn audio_rtp_time_jumps_after_a_pause_only() {
        let (tx, _rx) = std::sync::mpsc::sync_channel(4);
        let mut out = AudioOut::new(tx).unwrap();
        let t0 = Instant::now();
        assert_eq!(out.rtp_time(t0), 0);
        assert_eq!(out.rtp_time(t0 + std::time::Duration::from_millis(25)), 960);
        let later = out.rtp_time(t0 + std::time::Duration::from_secs(1));
        assert_eq!(later, 48_000);
        assert_eq!(out.rtp_time(t0 + std::time::Duration::from_secs(1)), 48_960);
    }

    /// A mixer hands its frames over 80 ms ahead, several at once after a stall, and stops between sounds.
    #[test]
    fn audio_rtp_time_counts_on_through_frames_sent_ahead() {
        let (tx, _rx) = std::sync::mpsc::sync_channel(4);
        let mut out = AudioOut::new(tx).unwrap();
        let t0 = Instant::now();
        let mut at = |ms| out.rtp_time(t0 + std::time::Duration::from_millis(ms)) / AUDIO_FRAME as u64;
        assert_eq!([0, 0, 0, 0, 20, 100, 100, 100, 100].map(&mut at), [0, 1, 2, 3, 4, 5, 6, 7, 8]);
        // A new sound 100 ms after the last frame has played follows on; after a real pause its first frame
        // has the time it is sent at, and the rest is ahead again.
        assert_eq!([280, 280].map(&mut at), [9, 10]);
        assert_eq!([5000, 5000, 5000, 5000, 5020].map(&mut at), [250, 251, 252, 253, 254]);
    }
}
