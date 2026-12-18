//! WAV files for the replay source: read 16-bit, 24-bit or 32-bit integer PCM
//! or 32-bit float, any rate, any channel count (`WAVE_FORMAT_EXTENSIBLE`
//! too); write 16-bit mono (test fixtures and debug dumps).

use crate::AudioError;
use crate::resample::ToMono48k;

/// Decoded samples, interleaved, in -1..1.
#[derive(Clone, PartialEq)]
pub struct Pcm {
    pub rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

/// Lengths only: never the audio.
impl std::fmt::Debug for Pcm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pcm").field("rate", &self.rate).field("channels", &self.channels).field("samples", &self.samples.len()).finish()
    }
}

impl Pcm {
    /// The lanes' format: 48 kHz mono.
    #[must_use]
    pub fn to_mono_48k(&self) -> Vec<f32> {
        let mut out = Vec::new();
        ToMono48k::new(self.rate, self.channels).push(&self.samples, &mut out);
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Int(u16),
    Float32,
}

const PCM: u16 = 1;
const FLOAT: u16 = 3;
const EXTENSIBLE: u16 = 0xFFFE;

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// The `fmt ` chunk: rate, channels and how samples are stored.
fn format(fmt: &[u8]) -> Result<(u32, u16, Encoding), AudioError> {
    let bad = AudioError::Wav("short fmt chunk");
    let tag = u16_at(fmt, 0).ok_or(bad.clone())?;
    let channels = u16_at(fmt, 2).ok_or(bad.clone())?;
    let rate = u32_at(fmt, 4).ok_or(bad.clone())?;
    let bits = u16_at(fmt, 14).ok_or(bad.clone())?;
    // The first two bytes of the extensible sub-format GUID are the plain tag.
    let tag = if tag == EXTENSIBLE { u16_at(fmt, 24).ok_or(bad)? } else { tag };
    if channels == 0 || rate == 0 {
        return Err(AudioError::Wav("no channels or no rate"));
    }
    let encoding = match (tag, bits) {
        (PCM, 16 | 24 | 32) => Encoding::Int(bits),
        (FLOAT, 32) => Encoding::Float32,
        _ => return Err(AudioError::Wav("only 16/24/32-bit PCM and 32-bit float are read")),
    };
    Ok((rate, channels, encoding))
}

fn samples(data: &[u8], encoding: Encoding) -> Vec<f32> {
    match encoding {
        Encoding::Int(16) => data.as_chunks::<2>().0.iter().map(|s| f32::from(i16::from_le_bytes(*s)) / 32768.0).collect(),
        Encoding::Int(24) => data
            .as_chunks::<3>()
            .0
            .iter()
            .map(|&[a, b, c]| {
                #[allow(clippy::cast_precision_loss)] // 24 bits fit an f32's mantissa
                let v = (i32::from_le_bytes([0, a, b, c]) >> 8) as f32;
                v / 8_388_608.0
            })
            .collect(),
        Encoding::Int(_) => data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|s| {
                #[allow(clippy::cast_precision_loss)] // audio precision
                let v = i32::from_le_bytes(*s) as f32;
                v / 2_147_483_648.0
            })
            .collect(),
        Encoding::Float32 => data.as_chunks::<4>().0.iter().map(|s| f32::from_le_bytes(*s)).collect(),
    }
}

/// Reads a RIFF/WAVE file.
pub fn read(bytes: &[u8]) -> Result<Pcm, AudioError> {
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err(AudioError::Wav("not a RIFF/WAVE file"));
    }
    let mut at = 12;
    let mut fmt = None;
    while let (Some(id), Some(len)) = (bytes.get(at..at + 4), u32_at(bytes, at + 4)) {
        let body = at + 8;
        let end = body.saturating_add(len as usize).min(bytes.len());
        match id {
            b"fmt " => fmt = Some(format(&bytes[body..end])?),
            b"data" => {
                let (rate, channels, encoding) = fmt.ok_or(AudioError::Wav("data before fmt"))?;
                return Ok(Pcm { rate, channels, samples: samples(&bytes[body..end], encoding) });
            }
            _ => {}
        }
        // Chunks are padded to an even length.
        at = end + (len as usize & 1);
    }
    Err(AudioError::Wav("no data chunk"))
}

/// A 16-bit mono WAV file of `samples` (clipped to -1..1) at `rate`.
#[must_use]
pub fn write_mono16(rate: u32, samples: &[f32]) -> Vec<u8> {
    let data = u32::try_from(samples.len() * 2).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&data.saturating_add(36).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&PCM.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&rate.saturating_mul(2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    for &s in samples {
        #[allow(clippy::cast_possible_truncation)] // clamped to the i16 range first
        let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_written_file_reads_back() {
        let samples = [0.0, 0.5, -0.5, 1.0, -1.0];
        let pcm = read(&write_mono16(16_000, &samples)).unwrap();
        assert_eq!((pcm.rate, pcm.channels, pcm.samples.len()), (16_000, 1, 5));
        for (a, b) in pcm.samples.iter().zip(samples) {
            assert!((a - b).abs() < 1e-3, "{a} vs {b}");
        }
    }

    /// A float stereo file with an odd-length chunk before `fmt `.
    fn float_stereo() -> Vec<u8> {
        let mut f = Vec::new();
        f.extend_from_slice(b"RIFF\0\0\0\0WAVE");
        f.extend_from_slice(b"LIST");
        f.extend_from_slice(&3u32.to_le_bytes());
        f.extend_from_slice(b"abc\0");
        f.extend_from_slice(b"fmt ");
        f.extend_from_slice(&16u32.to_le_bytes());
        for v in [FLOAT, 2] {
            f.extend_from_slice(&v.to_le_bytes());
        }
        f.extend_from_slice(&24_000u32.to_le_bytes());
        f.extend_from_slice(&(24_000u32 * 8).to_le_bytes());
        for v in [8u16, 32] {
            f.extend_from_slice(&v.to_le_bytes());
        }
        f.extend_from_slice(b"data");
        f.extend_from_slice(&16u32.to_le_bytes());
        for v in [1.0f32, 0.0, 0.25, 0.75] {
            f.extend_from_slice(&v.to_le_bytes());
        }
        f
    }

    #[test]
    fn reads_float_stereo_past_an_odd_chunk_and_converts_to_48k_mono() {
        let pcm = read(&float_stereo()).unwrap();
        assert_eq!((pcm.rate, pcm.channels), (24_000, 2));
        assert_eq!(pcm.samples, vec![1.0, 0.0, 0.25, 0.75]);
        // Two stereo frames at 24 kHz: four mono samples at 48 kHz.
        assert_eq!(pcm.to_mono_48k(), vec![0.0, 0.25, 0.5, 0.5]);
        assert_eq!(format!("{pcm:?}"), "Pcm { rate: 24000, channels: 2, samples: 4 }", "lengths, not audio");
    }

    #[test]
    fn rejects_what_it_cannot_read() {
        assert_eq!(read(b"RIFF\0\0\0\0AVI "), Err(AudioError::Wav("not a RIFF/WAVE file")));
        let mut eight_bit = write_mono16(8000, &[0.0]);
        eight_bit[34] = 8;
        assert!(matches!(read(&eight_bit), Err(AudioError::Wav(_))));
        let mut no_data = write_mono16(8000, &[0.0]);
        no_data[36..40].copy_from_slice(b"junk");
        assert_eq!(read(&no_data), Err(AudioError::Wav("no data chunk")));
    }
}
