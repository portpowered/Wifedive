//! Legacy JSON chunks and `gzip-binary-v1` history frames (spec §5.8).
//!
//! The raw page JSON is gzipped once (level 1) and the stream is cut into slices of at most
//! [`FRAME_CHUNK_MAX`] bytes. Each frame is a 24-byte big-endian header followed by one slice:
//! `u64 origin_revision, u64 page_index, u32 chunk_index, u32 chunk_count`. An empty stream still
//! makes one frame. Encoding runs on the store thread (the driver's `skydive-store`) and allocates the frames.

use std::io::{Read as _, Write as _};

use flate2::Compression;
use flate2::write::GzEncoder;
use skydive_protocol::{ClientEvent, HistoryPage};

use super::types::{RejectReason, Rejected};
use crate::ids::{EventIds, Revision};

/// Header bytes before each slice.
pub const FRAME_HEADER_LEN: usize = skydive_protocol::webrtc::HISTORY_FRAME_HEADER_LEN;
/// Largest gzip slice in one frame.
pub const FRAME_CHUNK_MAX: usize = skydive_protocol::webrtc::HISTORY_FRAME_CHUNK_MAX_BYTES;

/// Inflates a joined history stream with a hard output limit. This keeps an untrusted
/// compressed message from expanding without bound in a diagnostic consumer.
pub fn inflate_page(stream: &[u8], limit: usize) -> std::io::Result<Vec<u8>> {
    let mut page = Vec::new();
    flate2::read::GzDecoder::new(stream).take((limit as u64).saturating_add(1)).read_to_end(&mut page)?;
    if page.len() > limit {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(page)
}

/// A decoded frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub origin: Revision,
    pub page: u64,
    pub chunk_index: u32,
    pub chunk_count: u32,
    /// Bytes of gzip data after the header.
    pub payload_len: u32,
}

/// Compression or framing failed (the stream would need more than `u32::MAX` frames, or the
/// in-memory writer failed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncodeFailed;

/// An off-tick history reply, ready to send on the data channel.
#[derive(Clone, PartialEq, Eq)]
pub enum HistoryPacket {
    Json(String),
    Binary(Vec<u8>),
}

impl HistoryPacket {
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::Json(text) => text.as_bytes(),
            Self::Binary(bytes) => bytes,
        }
    }
}

impl std::fmt::Debug for HistoryPacket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryPacket").field("bytes", &self.bytes().len()).finish()
    }
}

/// Builds the requested history response. Binary page 0 streams the full archive.
///
/// # Errors
/// The page index is out of range, or the response could not be encoded.
pub fn encode_history(
    origin: Revision,
    page: u64,
    legacy: bool,
    pages: &[Vec<u8>],
    ids: &mut EventIds,
) -> Result<Vec<HistoryPacket>, Rejected> {
    let bad_page = || Rejected::new(RejectReason::BadField("page_index"));
    let index = usize::try_from(page).map_err(|_| bad_page())?;
    let raw = pages.get(index).ok_or_else(bad_page)?;
    if legacy {
        return legacy_chunks(origin, page, raw, ids);
    }
    let wanted = if index == 0 { 0..pages.len() } else { index..index.saturating_add(1) };
    let mut packets = Vec::new();
    for (k, raw) in pages.iter().enumerate().filter(|(k, _)| wanted.contains(k)) {
        let frames = encode_frames(origin, k as u64, raw).map_err(|_| Rejected::new(RejectReason::InvalidJson))?;
        packets.extend(frames.into_iter().map(HistoryPacket::Binary));
    }
    Ok(packets)
}

/// Split raw bytes before base64 encoding. A UTF-8 code point may straddle two chunks.
fn legacy_chunks(origin: Revision, page: u64, raw: &[u8], ids: &mut EventIds) -> Result<Vec<HistoryPacket>, Rejected> {
    let chunks = raw.chunks(FRAME_CHUNK_MAX);
    let count = u32::try_from(chunks.len()).map_err(|_| Rejected::new(RejectReason::Oversized))?;
    let mut packets = Vec::with_capacity(chunks.len());
    for (index, chunk) in chunks.enumerate() {
        let event_id = ids.next_id();
        let event = ClientEvent::HistoryPage(HistoryPage {
            event_id: event_id.as_str().into(),
            origin_revision: origin.0,
            page_index: page,
            chunk_index: u32::try_from(index).map_err(|_| Rejected::new(RejectReason::Oversized))?,
            chunk_count: count,
            data: super::encode_base64(chunk).into(),
        });
        let text = serde_json::to_string(&event).map_err(|_| Rejected::new(RejectReason::InvalidJson))?;
        if text.len() > super::EVENT_MAX {
            return Err(Rejected::new(RejectReason::Oversized));
        }
        packets.push(HistoryPacket::Json(text));
    }
    Ok(packets)
}

/// Gzips `raw_json` at level 1 and frames it.
///
/// # Errors
/// [`EncodeFailed`] when compression fails or the frame count does not fit in `u32`.
pub fn encode_frames(origin: Revision, page: u64, raw_json: &[u8]) -> Result<Vec<Vec<u8>>, EncodeFailed> {
    let mut gz = GzEncoder::new(Vec::new(), Compression::new(1));
    gz.write_all(raw_json).map_err(|_| EncodeFailed)?;
    let stream = gz.finish().map_err(|_| EncodeFailed)?;
    let slices: Vec<&[u8]> = if stream.is_empty() { vec![&[][..]] } else { stream.chunks(FRAME_CHUNK_MAX).collect() };
    let count = u32::try_from(slices.len()).map_err(|_| EncodeFailed)?;
    let mut frames = Vec::with_capacity(slices.len());
    for (i, slice) in slices.into_iter().enumerate() {
        let index = u32::try_from(i).map_err(|_| EncodeFailed)?;
        let mut f = Vec::with_capacity(FRAME_HEADER_LEN.saturating_add(slice.len()));
        f.extend_from_slice(&origin.0.to_be_bytes());
        f.extend_from_slice(&page.to_be_bytes());
        f.extend_from_slice(&index.to_be_bytes());
        f.extend_from_slice(&count.to_be_bytes());
        f.extend_from_slice(slice);
        frames.push(f);
    }
    Ok(frames)
}

/// Reads and checks a frame header; the payload is `frame[FRAME_HEADER_LEN..]`.
///
/// # Errors
/// `MissingField("header")` when shorter than the header; `BadField` when the count is zero, the
/// index is out of range or the payload is longer than [`FRAME_CHUNK_MAX`].
pub fn decode_frame(frame: &[u8]) -> Result<FrameHeader, Rejected> {
    let short = || Rejected::new(RejectReason::MissingField("header"));
    let u64_at = |at: usize| -> Result<u64, Rejected> {
        let end = at.checked_add(8).ok_or_else(short)?;
        Ok(u64::from_be_bytes(frame.get(at..end).ok_or_else(short)?.try_into().map_err(|_| short())?))
    };
    let u32_at = |at: usize| -> Result<u32, Rejected> {
        let end = at.checked_add(4).ok_or_else(short)?;
        Ok(u32::from_be_bytes(frame.get(at..end).ok_or_else(short)?.try_into().map_err(|_| short())?))
    };
    let origin = Revision(u64_at(0)?);
    let page = u64_at(8)?;
    let chunk_index = u32_at(16)?;
    let chunk_count = u32_at(20)?;
    if chunk_count == 0 {
        return Err(Rejected::new(RejectReason::BadField("chunk_count")));
    }
    if chunk_index >= chunk_count {
        return Err(Rejected::new(RejectReason::BadField("chunk_index")));
    }
    let payload = frame.len().saturating_sub(FRAME_HEADER_LEN);
    if payload > FRAME_CHUNK_MAX {
        return Err(Rejected::new(RejectReason::BadField("payload")));
    }
    let payload_len = u32::try_from(payload).map_err(|_| Rejected::new(RejectReason::BadField("payload")))?;
    Ok(FrameHeader { origin, page, chunk_index, chunk_count, payload_len })
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn header_is_big_endian_and_checked() {
        let frames = encode_frames(Revision(0x0102_0304_0506_0708), 9, b"{}").unwrap();
        assert_eq!(frames.len(), 1);
        let f = &frames[0];
        assert_eq!(&f[..8], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(&f[8..16], &9u64.to_be_bytes());
        assert_eq!(&f[16..24], &[0, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(&f[24..26], &[0x1f, 0x8b], "a gzip stream");
        let h = decode_frame(f).unwrap();
        assert_eq!((h.origin, h.page, h.chunk_index, h.chunk_count), (Revision(0x0102_0304_0506_0708), 9, 0, 1));
        assert_eq!(usize::try_from(h.payload_len).unwrap(), f.len() - FRAME_HEADER_LEN);

        assert_eq!(decode_frame(&f[..23]).unwrap_err().reason, RejectReason::MissingField("header"));
        let mut bad = f.clone();
        bad[20..24].copy_from_slice(&0u32.to_be_bytes());
        assert_eq!(decode_frame(&bad).unwrap_err().reason, RejectReason::BadField("chunk_count"));
        bad[20..24].copy_from_slice(&1u32.to_be_bytes());
        bad[16..20].copy_from_slice(&1u32.to_be_bytes());
        assert_eq!(decode_frame(&bad).unwrap_err().reason, RejectReason::BadField("chunk_index"));
        let mut long = f[..FRAME_HEADER_LEN].to_vec();
        long.resize(FRAME_HEADER_LEN + FRAME_CHUNK_MAX + 1, 0);
        assert_eq!(decode_frame(&long).unwrap_err().reason, RejectReason::BadField("payload"));
    }
}
