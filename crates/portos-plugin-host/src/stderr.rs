//! Redact credentials known to the host before a worker's stderr reaches tracing.

use std::collections::HashSet;
use std::sync::{Mutex, PoisonError};

use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};

const MAX_LINE: usize = 8 * 1024;
const MASK: &str = "[redacted]";

#[derive(Default)]
pub(crate) struct Redactor(Mutex<HashSet<Vec<u8>>>);

impl Redactor {
    pub(crate) fn config(&self, config: &Value, declared: &[String]) {
        self.collect(config, declared, false);
    }

    fn collect(&self, value: &Value, declared: &[String], sensitive: bool) {
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    self.collect(value, declared, sensitive || sensitive_key(key) || declared.contains(key));
                }
            }
            Value::Array(values) => values.iter().for_each(|v| self.collect(v, declared, sensitive)),
            Value::String(secret) if sensitive => self.remember(secret),
            _ => {}
        }
    }

    pub(crate) fn remember(&self, secret: &str) {
        if secret.is_empty() {
            return;
        }
        let mut patterns = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        for plain in std::iter::once(secret).chain(secret.lines()).filter(|s| !s.is_empty()) {
            patterns.insert(plain.as_bytes().to_vec());
        }
        for alphabet in [
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/",
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_",
        ] {
            let mut encoded = base64(secret.as_bytes(), alphabet);
            patterns.insert(encoded.clone());
            while !encoded.len().is_multiple_of(4) {
                encoded.push(b'=');
            }
            patterns.insert(encoded);
        }
    }

    fn scrub(&self, line: &str) -> String {
        let patterns = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut hidden = vec![false; line.len()];
        let bytes = line.as_bytes();
        let mut raw: Vec<_> = (0..=bytes.len()).collect();
        mark_matches(&patterns, bytes, &raw, &mut hidden);
        let mut decoded = Vec::with_capacity(bytes.len());
        raw.clear();
        let mut pos = 0;
        while let Some(&byte) = bytes.get(pos) {
            raw.push(pos);
            let escaped = (byte == b'%').then(|| percent_byte(bytes.get(pos + 1..pos + 3)?)).flatten();
            decoded.push(escaped.unwrap_or(byte));
            pos += if escaped.is_some() { 3 } else { 1 };
        }
        raw.push(bytes.len());
        mark_matches(&patterns, &decoded, &raw, &mut hidden);
        // In HTML form encoding a plus represents a space. Leave percent-encoded
        // plus signs untouched, so standard base64 also matches.
        for (index, byte) in decoded.iter_mut().enumerate() {
            if bytes[raw[index]] == b'+' {
                *byte = b' ';
            }
        }
        mark_matches(&patterns, &decoded, &raw, &mut hidden);
        hide(bytes, &hidden)
    }
}

fn sensitive_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase().replace(['_', '-'], "");
    [
        "token",
        "secret",
        "password",
        "passwd",
        "credential",
        "authorization",
        "apikey",
        "accesskey",
        "applicationkey",
        "privatekey",
        "cookie",
        "sessionid",
        "accountid",
        "bearer",
    ]
    .iter()
    .any(|word| key.contains(word))
}

fn percent_byte(pair: &[u8]) -> Option<u8> {
    let high = char::from(*pair.first()?).to_digit(16)?;
    let low = char::from(*pair.get(1)?).to_digit(16)?;
    u8::try_from(high * 16 + low).ok()
}

fn mark_matches(patterns: &HashSet<Vec<u8>>, bytes: &[u8], offsets: &[usize], hidden: &mut [bool]) {
    for pattern in patterns.iter().filter(|p| p.len() <= bytes.len()) {
        for (index, window) in bytes.windows(pattern.len()).enumerate() {
            if window == pattern {
                hidden[offsets[index]..offsets[index + pattern.len()]].fill(true);
            }
        }
    }
}

fn hide(bytes: &[u8], hidden: &[bool]) -> String {
    let mut result = Vec::new();
    let mut masking = false;
    for (&byte, &hide) in bytes.iter().zip(hidden) {
        if hide {
            if !masking {
                result.extend_from_slice(MASK.as_bytes());
            }
        } else {
            result.push(byte);
        }
        masking = hide;
        if result.len() > MAX_LINE {
            return "(stderr line dropped: redacted line exceeds the size limit)".to_owned();
        }
    }
    String::from_utf8_lossy(&result).into_owned()
}

// RFC 4648, with the alphabet chosen by the caller. Padding is registered separately.
fn base64(bytes: &[u8], alphabet: &[u8; 64]) -> Vec<u8> {
    let mut result = Vec::new();
    for chunk in bytes.chunks(3) {
        let (a, b, c) = (chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0));
        result.push(alphabet[usize::from(a >> 2)]);
        result.push(alphabet[usize::from(((a & 3) << 4) | (b >> 4))]);
        if chunk.len() > 1 {
            result.push(alphabet[usize::from(((b & 15) << 2) | (c >> 6))]);
        }
        if chunk.len() == 3 {
            result.push(alphabet[usize::from(c & 63)]);
        }
    }
    result
}

pub(crate) async fn forward(instance: String, stderr: tokio::process::ChildStderr, redactor: std::sync::Arc<Redactor>) {
    let mut reader = BufReader::new(stderr);
    loop {
        match portos_jsonrpc::read_frame(&mut reader, MAX_LINE).await {
            Ok(Some(line)) => tracing::info!(target: "portos::worker", instance = %instance, "{}", redactor.scrub(&line)),
            Ok(None) | Err(portos_jsonrpc::FrameError::Io(_)) => break,
            Err(portos_jsonrpc::FrameError::TooLarge { .. }) => {
                if discard_line(&mut reader).await.is_err() {
                    break;
                }
                tracing::info!(target: "portos::worker", instance = %instance, "(stderr line dropped: size limit)");
            }
            Err(portos_jsonrpc::FrameError::InvalidUtf8) => {
                tracing::info!(target: "portos::worker", instance = %instance, "(stderr line dropped: invalid UTF-8)");
            }
        }
    }
}

async fn discard_line(reader: &mut (impl AsyncBufRead + Unpin)) -> std::io::Result<()> {
    loop {
        let bytes = reader.fill_buf().await?;
        if bytes.is_empty() {
            return Ok(());
        }
        let end = bytes.iter().position(|&byte| byte == b'\n');
        let count = end.map_or(bytes.len(), |pos| pos + 1);
        reader.consume(count);
        if end.is_some() {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_config_env_and_rpc_credentials_including_encoded_and_overlapping_values() {
        let r = Redactor::default();
        r.config(&serde_json::json!({"auth": {"accessToken": "abc def?"}, "extra": "suffix"}), &["extra".into()]);
        r.remember("abc");
        r.remember("fix-tail");
        let line = "event abc def? abc%20def%3f %61bc+def%3F YWJjIGRlZj8= YWJjIGRlZj8 suffix-tail";
        let completely_redacted = r.scrub(line) == "event [redacted] [redacted] [redacted] [redacted] [redacted] [redacted]";
        assert!(completely_redacted, "the diagnostic did not redact each credential");
    }
}
