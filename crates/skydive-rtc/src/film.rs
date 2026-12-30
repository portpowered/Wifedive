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
