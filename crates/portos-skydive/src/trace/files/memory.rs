use portos_skydive_core::systems::memory::{CHUNK_BYTES_MAX, CHUNKS_MAX};
use portos_skydive_core::wire::{base64_decoded_len, decode_base64};
use serde_json::{Value, json};

use super::Redactor;
use crate::trace::redact::base64;

const CHUNK_LIMIT: usize = CHUNK_BYTES_MAX as usize;
const UPDATE_LIMIT: usize = CHUNKS_MAX as usize * CHUNK_LIMIT;

#[derive(Default)]
pub(super) struct Memory(Option<Update>);

struct Update {
    start: u64,
    id: String,
    count: usize,
    next: usize,
    bytes: Vec<u8>,
}

impl Memory {
    pub(super) fn record(&mut self, seq: u64, chunk: &Value, encoded: Value, redact: &mut Redactor) -> Option<(u64, Vec<String>)> {
        let mut update = self.take(seq, chunk)?;
        let encoded = encoded.as_str()?;
        let len = base64_decoded_len(encoded.as_bytes()).filter(|n| (1..=CHUNK_LIMIT).contains(n))?;
        let offset = update.bytes.len();
        update.bytes.resize(offset + len, 0);
        decode_base64(encoded, &mut update.bytes[offset..])?;
        update.next += 1;
        let start = update.start;
        if update.next < update.count {
            self.0 = Some(update);
            return Some((start, Vec::new()));
        }
        let mut value = serde_json::from_slice::<Value>(&update.bytes).ok().filter(Value::is_object)?;
        if !redact.scrub(&mut value) {
            return None;
        }
        let mut bytes = serde_json::to_vec(&value).ok().filter(|b| b.len() <= UPDATE_LIMIT)?;
        let count = update.count.max(bytes.len().div_ceil(CHUNK_LIMIT));
        // Preserve the original count where possible, including when redaction shrinks the body.
        bytes.resize(count.max(bytes.len()), b' ');
        let chunks = (0..count).map(|i| base64(&bytes[i * bytes.len() / count..(i + 1) * bytes.len() / count])).collect();
        Some((start, chunks))
    }

    fn take(&mut self, seq: u64, chunk: &Value) -> Option<Update> {
        let previous = self.0.take();
        let id = chunk["update_id"].as_str()?;
        let count = chunk["count"].as_u64().and_then(|n| usize::try_from(n).ok()).filter(|n| (1..=CHUNKS_MAX as usize).contains(n))?;
        let index = chunk["index"].as_u64()?;
        if index == 0 {
            return Some(Update { start: seq, id: id.to_owned(), count, next: 0, bytes: Vec::new() });
        }
        previous.filter(|u| u.id == id && u.count == count && u.next as u64 == index)
    }
}

pub(super) fn strip_payload(kind: &Value, data: &mut Value) -> Option<Value> {
    match kind.as_str() {
        Some("memory.update") => {
            let chunk = data.get_mut("chunk")?.as_object_mut()?;
            let encoded = chunk.remove("data")?;
            chunk.insert("encoded_bytes".into(), json!(encoded.as_str().map_or(0, str::len)));
            chunk
                .get("encoding")
                .is_none_or(|encoding| encoding.as_str().is_some_and(|s| s.eq_ignore_ascii_case("base64")))
                .then_some(encoded)
        }
        Some("memory.attachment.chunk" | "memory.history.page") => {
            if let Some(encoded) = data.as_object_mut().and_then(|obj| obj.remove("data")) {
                data["encoded_bytes"] = json!(encoded.as_str().map_or(0, str::len));
            }
            None
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use crate::trace::redact::Secrets;

    use super::*;

    #[test]
    fn malformed_and_incomplete_updates_have_no_replay_payload() {
        let mut redact = Redactor::new(Secrets::default());
        let mut memory = Memory::default();
        let chunk = |index, count| json!({"update_id":"upd:1","index":index,"count":count});
        assert!(memory.record(0, &chunk(0, 1), json!("%%%="), &mut redact).is_none());
        assert!(memory.record(1, &chunk(0, 1), json!(base64(b"not JSON")), &mut redact).is_none());
        assert!(memory.record(2, &chunk(0, 3), json!(base64(b"{")), &mut redact).is_some_and(|(_, chunks)| chunks.is_empty()));
        assert!(memory.record(3, &chunk(2, 3), json!(base64(b"}")), &mut redact).is_none());
    }
}
