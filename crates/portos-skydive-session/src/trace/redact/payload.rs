//! Inspect encoded text using the same redactor as the surrounding wire object.

use portos_skydive_core::wire::{base64_decoded_len, decode_base64, encode_base64 as base64};
use serde_json::{Value, json};

use super::Redactor;

const MAX_ENCODED_DEPTH: u8 = 4;
const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];
const DIGITS_PER_BLOCK: usize = 4;

pub(super) fn metadata(value: &Value) -> Value {
    json!({"encoded_bytes": value.as_str().map_or(0, str::len)})
}

impl Redactor {
    pub(super) fn encoded(&mut self, value: &Value, depth: u8) -> Value {
        let Some((encoded, bytes)) = value.as_str().and_then(|text| decode(text).map(|bytes| (text, bytes))) else {
            return metadata(value);
        };
        let Ok(decoded) = std::str::from_utf8(&bytes) else { return metadata(value) };
        let clean = self.scrub_decoded(decoded, depth).map_or_else(|| encoded.to_owned(), |text| base64(text.as_bytes()));
        // Keep the field's encoding valid even if an unlabelled secret appeared in the encoded spelling itself.
        let mut spelling = clean.clone();
        self.text(&mut spelling);
        if clean == spelling { Value::String(clean) } else { metadata(value) }
    }

    pub(super) fn plain(&mut self, text: &mut String, depth: u8) {
        self.text(text);
        let Some(bytes) = decode(text) else { return };
        if let Ok(decoded) = std::str::from_utf8(&bytes) {
            if let Some(clean) = self.scrub_decoded(decoded, depth) {
                *text = base64(clean.as_bytes());
            }
        } else {
            let before = String::from_utf8_lossy(&bytes);
            let mut display = before.to_string();
            self.text(&mut display);
            if display != before || bytes.starts_with(&GZIP_MAGIC) {
                *text = "<redacted>".into();
            }
        }
    }

    fn scrub_decoded(&mut self, decoded: &str, depth: u8) -> Option<String> {
        if depth >= MAX_ENCODED_DEPTH {
            return Some("<redacted>".into());
        }
        if let Ok(mut value @ (Value::Object(_) | Value::Array(_) | Value::String(_))) = serde_json::from_str(decoded) {
            let before = value.clone();
            self.secrets.learn(&value, "");
            self.visit(&mut value, "", depth + 1);
            return (value != before).then(|| value.to_string());
        }
        let mut text = decoded.to_owned();
        self.plain(&mut text, depth + 1);
        (text != decoded).then_some(text)
    }
}

fn decode(encoded: &str) -> Option<Vec<u8>> {
    let encoded = encoded.trim();
    if encoded.is_empty() {
        return None;
    }
    // The wire uses padded standard base64. Also check URL-safe and unpadded echoes.
    let normalized;
    let alternate = ['-', '_', '\n', '\r', '\t'];
    let text = if encoded.contains(alternate) || (!encoded.contains('=') && !encoded.len().is_multiple_of(DIGITS_PER_BLOCK)) {
        let mut padded = encoded
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .map(|c| match c {
                '-' => '+',
                '_' => '/',
                other => other,
            })
            .collect::<String>();
        if padded.is_empty() {
            return None;
        }
        if !padded.contains('=') {
            let padding = (DIGITS_PER_BLOCK - padded.len() % DIGITS_PER_BLOCK) % DIGITS_PER_BLOCK;
            padded.extend(std::iter::repeat_n('=', padding));
        }
        normalized = padded;
        &normalized
    } else {
        encoded
    };
    let mut bytes = vec![0; base64_decoded_len(text.as_bytes())?];
    decode_base64(text, &mut bytes)?;
    Some(bytes)
}
