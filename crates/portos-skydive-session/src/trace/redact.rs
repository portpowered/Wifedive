//! Redact structured wire values before serializing them. Unparseable payloads stay opaque.

mod payload;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use portos_skydive_transport::credentials::Secret;
use serde_json::{Map, Value, json};

pub(super) use portos_skydive_core::wire::encode_base64 as base64;

const MAX_IDS: usize = 16_384;
const MAX_SECRET_VALUES: usize = 256;

#[derive(Clone, Default)]
pub(super) struct Secrets(Arc<Mutex<Vec<(Secret, &'static str)>>>);

impl Secrets {
    pub(super) fn add(&self, secret: Secret, placeholder: &'static str) {
        if secret.expose().is_empty() {
            return;
        }
        let mut values = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        // An extra slot signals overflow. At that point string redaction fails closed.
        if values.len() <= MAX_SECRET_VALUES && !values.iter().any(|(s, _)| s == &secret) {
            values.push((secret, placeholder));
        }
    }

    pub(super) fn learn(&self, value: &Value, parent: &str) {
        match value {
            Value::Object(obj) => {
                for (key, value) in obj {
                    if let Some(mark) = placeholder(key, parent) {
                        self.remember(value, mark);
                    } else {
                        self.learn(value, key);
                    }
                }
            }
            Value::Array(values) => values.iter().for_each(|v| self.learn(v, parent)),
            _ => {}
        }
    }

    fn remember(&self, value: &Value, mark: &'static str) {
        match value {
            Value::String(value) => self.add(Secret::new(value), mark),
            Value::Array(values) => values.iter().for_each(|v| self.remember(v, mark)),
            Value::Object(obj) => obj.values().for_each(|v| self.remember(v, mark)),
            _ => {}
        }
    }
}

pub(super) struct Redactor {
    secrets: Secrets,
    ids: BTreeMap<(&'static str, String), usize>,
}

impl Redactor {
    pub(super) fn new(secrets: Secrets) -> Self {
        Self { secrets, ids: BTreeMap::new() }
    }

    pub(super) fn scrub(&mut self, value: &mut Value) -> bool {
        self.secrets.learn(value, "");
        self.visit(value, "", 0);
        self.secrets.0.lock().unwrap_or_else(PoisonError::into_inner).len() <= MAX_SECRET_VALUES
    }

    fn visit(&mut self, value: &mut Value, parent: &str, encoded_depth: u8) {
        match value {
            Value::Object(obj) => self.object(obj, parent, encoded_depth),
            Value::Array(values) => values.iter_mut().for_each(|v| self.visit(v, parent, encoded_depth)),
            Value::String(text) => self.plain(text, encoded_depth),
            _ => {}
        }
    }

    fn object(&mut self, obj: &mut Map<String, Value>, parent: &str, encoded_depth: u8) {
        let encoding = obj.get("encoding").and_then(Value::as_str);
        let data_encoding = encoding.map(|s| s.eq_ignore_ascii_case("base64"));
        let kind = obj.get("type").and_then(Value::as_str);
        let attachment = kind == Some("memory.attachment.chunk");
        for (mut key, mut value) in std::mem::take(obj) {
            if let Some(mark) = placeholder(&key, parent) {
                value = json!(mark);
            } else if canonical(&key) == "ciphertext"
                || (key == "data" && (attachment || parent == "chunk" || data_encoding == Some(false)))
                || (key == "chunk" && !value.is_object())
            {
                value = payload::metadata(&value);
            } else if encoded_field(&key) || (key == "data" && data_encoding == Some(true)) {
                value = self.encoded(&value, encoded_depth);
            } else if let Some(redacted) = value.as_str().and_then(|id| self.id(&key, id)) {
                value = redacted;
            } else {
                self.visit(&mut value, &key, encoded_depth);
            }
            self.plain(&mut key, encoded_depth);
            obj.insert(key, value);
        }
    }

    /// The call-local stand-in (`cmd:3`) for a protocol id under `key`, the same one every row of
    /// the call gets for it; `None` when `key` holds no protocol id.
    pub(super) fn id(&mut self, key: &str, id: &str) -> Option<Value> {
        let prefix = id_prefix(key)?;
        let next = self.ids.len() + 1;
        Some(if next <= MAX_IDS || self.ids.contains_key(&(prefix, id.to_owned())) {
            let n = self.ids.entry((prefix, id.to_owned())).or_insert(next);
            json!(format!("{prefix}:{n}"))
        } else {
            json!("<id>")
        })
    }

    fn text(&self, text: &mut String) {
        const DATA_URL: &str = "data:";
        if text.split_once(',').is_some_and(|(header, _)| {
            header.get(..DATA_URL.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(DATA_URL))
                && header.split(';').skip(1).any(|part| part.eq_ignore_ascii_case("base64"))
        }) {
            *text = "<redacted>".into();
            return;
        }
        let values = self.secrets.0.lock().unwrap_or_else(PoisonError::into_inner);
        if values.len() > MAX_SECRET_VALUES {
            *text = "<redacted>".into();
            return;
        }
        for (secret, placeholder) in &*values {
            if text.contains(secret.expose()) {
                *text = text.replace(secret.expose(), placeholder);
            }
        }
        // The reference scrubber also covers unlabelled rtc_ session values.
        let mut end = 0;
        while let Some(start) = text[end..].find("rtc_").map(|at| end + at) {
            end = text[start..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).map_or(text.len(), |n| start + n);
            text.replace_range(start..end, "<session>");
            end = start + "<session>".len();
        }
    }
}

fn id_prefix(key: &str) -> Option<&'static str> {
    match key {
        "event_id" | "submission_id" | "client_event_id" => Some("evt"),
        "command_id" => Some("cmd"),
        "update_id" => Some("upd"),
        _ => None,
    }
}

fn placeholder(key: &str, parent: &str) -> Option<&'static str> {
    let canonical = canonical(key);
    match canonical.as_str() {
        "id" if parent.eq_ignore_ascii_case("session") => Some("<session>"),
        "id" if parent.eq_ignore_ascii_case("account") => Some("<account>"),
        "id" if parent.eq_ignore_ascii_case("history") => Some("hist:1"),
        "dotid" => Some("<device>"),
        "sessionid" | "sessionids" => Some("<session>"),
        "accountid" | "accountids" | "chatgptaccountid" => Some("<account>"),
        "historyid" | "historyids" => Some("hist:1"),
        "headers" | "authorization" | "proxyauthorization" | "cookie" | "cookies" | "setcookie" | "sdp" | "icesdp" | "iceufrag"
        | "icepwd" | "icepassword" | "apikey" | "openaikey" => Some("<redacted>"),
        k if k.ends_with("token") || k.ends_with("tokens") => Some("<redacted>"),
        _ => None,
    }
}

fn canonical(key: &str) -> String {
    key.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect()
}

fn encoded_field(key: &str) -> bool {
    let key = canonical(key);
    key.contains("base64") || key.ends_with("b64")
}
