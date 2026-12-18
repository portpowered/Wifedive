use portos_skydive_core::wire::history::{FRAME_HEADER_LEN, FrameHeader, decode_frame, inflate_page};
use serde_json::{Value, json};

use super::Redactor;

const PAGE_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Default)]
pub(super) struct History {
    pending: Option<(u64, FrameHeader, Vec<u8>)>,
}

impl History {
    pub(super) fn record(&mut self, seq: u64, bytes: &[u8], redact: &mut Redactor) -> Value {
        let Ok(header) = decode_frame(bytes) else {
            self.pending = None;
            return json!({"bytes": bytes.len()});
        };
        let mut data = Self::metadata(header, bytes.len());
        if let Some((start, page)) = self.page(seq, header, &bytes[FRAME_HEADER_LEN..]) {
            data["assembly_seq"] = json!(start);
            if let Some(mut page) = page
                && redact.scrub(&mut page)
            {
                data["page"] = page;
            }
        }
        data
    }

    pub(super) fn metadata(header: FrameHeader, bytes: usize) -> Value {
        json!({"bytes": bytes, "origin_revision": header.origin.0, "page_index": header.page,
            "chunk_index": header.chunk_index, "chunk_count": header.chunk_count})
    }

    fn page(&mut self, seq: u64, header: FrameHeader, payload: &[u8]) -> Option<(u64, Option<Value>)> {
        let (start, mut stream) = if header.chunk_index == 0 {
            self.pending = None;
            (seq, Vec::new())
        } else {
            let (start, prev, stream) = self.pending.take()?;
            if prev.origin != header.origin
                || prev.page != header.page
                || prev.chunk_count != header.chunk_count
                || prev.chunk_index + 1 != header.chunk_index
            {
                return None;
            }
            (start, stream)
        };
        if stream.len() + payload.len() > PAGE_LIMIT {
            return None;
        }
        stream.extend_from_slice(payload);
        if header.chunk_index + 1 == header.chunk_count {
            let raw = inflate_page(&stream, PAGE_LIMIT).ok()?;
            let page = serde_json::from_slice(&raw).ok().filter(|page: &Value| page.is_array() || page.is_object())?;
            return Some((start, Some(page)));
        }
        self.pending = Some((start, header, stream));
        Some((start, None))
    }
}
