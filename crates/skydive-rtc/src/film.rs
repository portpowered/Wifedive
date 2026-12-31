//! A film from pictures, for a file: coded as a stream's are, but not sent anywhere.

use crate::RtcError;
use crate::codec::{I420, VideoEncoder};

/// A coded picture of a film.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coded {
    /// Which picture it is, from 0.
    pub place: usize,
    /// The H.264 access unit (Annex B).
    pub unit: Vec<u8>,
    /// It needs none before it.
    pub key: bool,
}

/// Codes `pictures` of `width` by `height` RGBA pixels, `rate` of them a second, in about `bitrate` bits a second.
/// The first is a keyframe. A picture that the encoder leaves out to hold the rate is not in the answer: the one
/// before it stays longer.
///
/// # Errors
/// The encoder failed, or a picture is smaller than its size says.
pub fn code_film(pictures: &[Vec<u8>], (width, height): (u32, u32), rate: f32, bitrate: u32) -> Result<Vec<Coded>, RtcError> {
    let mut encoder = VideoEncoder::planned(bitrate, rate)?;
    let mut coded = Vec::new();
    for (place, rgba) in pictures.iter().enumerate() {
        let picture = I420::from_rgba(rgba, width, height).ok_or_else(|| RtcError::Codec("a picture is not of its size".into()))?;
        let unit = encoder.encode(&picture, place == 0)?;
        coded.extend(unit.map(|unit| Coded { place, unit: unit.data, key: unit.keyframe }));
    }
    Ok(coded)
}

/// Codes a live picture anew, no larger than a size: for a player that takes less than the camera sends.
pub struct Shrinker {
    encoder: VideoEncoder,
    most: (u32, u32),
}

impl Shrinker {
    /// For pictures of at most `most` (width, height), in about `bitrate` bits a second.
    ///
    /// # Errors
    /// The encoder failed.
    pub fn new(most: (u32, u32), bitrate: u32) -> Result<Shrinker, RtcError> {
        Ok(Shrinker { encoder: VideoEncoder::planned(bitrate, 30.0)?, most })
    }

    /// The access unit (Annex B) of a picture of `width` by `height` RGBA pixels, scaled down if it is too large.
    /// `None` when the encoder left it out to hold the rate.
    ///
    /// # Errors
    /// The encoder failed, or the picture is smaller than its size says.
    pub fn code(&mut self, rgba: &[u8], width: u32, height: u32, key: bool) -> Result<Option<Vec<u8>>, RtcError> {
        let wrong = || RtcError::Codec("a picture is not of its size".into());
        let to = within((width, height), self.most);
        let picture = if to == (width, height) {
            I420::from_rgba(rgba, width, height)
        } else {
            I420::from_rgba(&scaled(rgba, (width, height), to).ok_or_else(wrong)?, to.0, to.1)
        };
        Ok(self.encoder.encode(&picture.ok_or_else(wrong)?, key)?.map(|unit| unit.data))
    }
}

/// `size`, or the largest of its shape within `most`, with even sides.
fn within((width, height): (u32, u32), most: (u32, u32)) -> (u32, u32) {
    if width <= most.0 && height <= most.1 {
        return (width, height);
    }
    let (w, h) = (u64::from(width), u64::from(height));
    let across = u64::from(most.0).min(u64::from(most.1) * w / h.max(1));
    let side = |v: u64| u32::try_from(v).unwrap_or(u32::MAX).max(2) & !1;
    (side(across), side(across * h / w.max(1)))
}

/// The picture at another size, each pixel mixed from the four nearest.
fn scaled(rgba: &[u8], (width, height): (u32, u32), to: (u32, u32)) -> Option<Vec<u8>> {
    let size = |v: u32| usize::try_from(v).ok().filter(|v| *v > 0);
    let (w, h, to_w, to_h) = (size(width)?, size(height)?, size(to.0)?, size(to.1)?);
    let rows = rgba.get(..w.checked_mul(h)?.checked_mul(4)?)?;
    // Where a pixel's middle lies: the two nearest, and the second one's share out of 256.
    let places = |from: usize, to: usize| -> Vec<(usize, usize, u32)> {
        (0..to)
            .map(|i| {
                let at = ((2 * i + 1) * from * 128 / to).saturating_sub(128);
                (at / 256, (at / 256 + 1).min(from - 1), u32::try_from(at % 256).unwrap_or(0))
            })
            .collect()
    };
    let columns = places(w, to_w);
    let mut out = Vec::with_capacity(to_w * to_h * 4);
    for (above, below, down) in places(h, to_h) {
        let (above, below) = (&rows[above * w * 4..][..w * 4], &rows[below * w * 4..][..w * 4]);
        for &(left, right, along) in &columns {
            for channel in 0..4 {
                let mix = |row: &[u8]| u32::from(row[left * 4 + channel]) * (256 - along) + u32::from(row[right * 4 + channel]) * along;
                let value = (mix(above) * (256 - down) + mix(below) * down + (1 << 15)) >> 16;
                out.push(u8::try_from(value).unwrap_or(u8::MAX));
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::VideoDecoder;

    #[test]
    fn a_picture_keeps_its_shape_within_the_size() {
        let most = (1280, 720);
        for (size, to) in [
            ((1920, 1080), (1280, 720)),
            ((640, 360), (640, 360)),
            ((1080, 1920), (404, 720)),
            ((1440, 1440), (720, 720)),
            ((9000, 10), (1280, 2)),
        ] {
            assert_eq!(within(size, most), to);
        }
    }

    #[test]
    fn a_large_picture_is_coded_small_and_looks_the_same() {
        let (w, h) = (192, 108);
        // Dark on the left, bright on the right.
        let rgba: Vec<u8> = (0..w * h).flat_map(|i| if i % w < w / 2 { [40, 40, 40, 255] } else { [200, 200, 200, 255] }).collect();
        let mut shrinker = Shrinker::new((128, 72), 1_000_000).unwrap();
        let unit = shrinker.code(&rgba, w, h, true).unwrap().unwrap();
        let (seen, to_w, to_h) = VideoDecoder::new().unwrap().decode(&unit).unwrap().unwrap();
        assert_eq!((to_w, to_h), (128, 72));
        let at = |x: usize| seen[(36 * 128 + x) * 4];
        assert!(at(20).abs_diff(40) < 12 && at(108).abs_diff(200) < 12, "{} {}", at(20), at(108));
        assert!(shrinker.code(&rgba[..100], w, h, false).is_err());
    }
}
