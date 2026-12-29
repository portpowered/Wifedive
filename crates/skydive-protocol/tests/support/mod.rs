//! The three protocol documents, read with their key order kept.

use std::path::PathBuf;

use serde::Deserialize;
use serde::de::{MapAccess, SeqAccess, Visitor};

/// JSON that keeps the order of an object's keys: the order of a schema's properties is the order
/// the generated structs write them in, and `serde_json::Value` sorts.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number(serde_json::Number),
    Text(String),
    List(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Json;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_unit<E>(self) -> Result<Json, E> {
                Ok(Json::Null)
            }
            fn visit_bool<E>(self, v: bool) -> Result<Json, E> {
                Ok(Json::Bool(v))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Json, E> {
                Ok(Json::Number(v.into()))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Json, E> {
                Ok(Json::Number(v.into()))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Json, E> {
                Ok(Json::Number(serde_json::Number::from_f64(v).unwrap()))
            }
            fn visit_str<E>(self, v: &str) -> Result<Json, E> {
                Ok(Json::Text(v.to_owned()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Json, A::Error> {
                let mut list = Vec::new();
                while let Some(v) = a.next_element()? {
                    list.push(v);
                }
                Ok(Json::List(list))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Json, A::Error> {
                let mut object = Vec::new();
                while let Some(kv) = a.next_entry()? {
                    object.push(kv);
                }
                Ok(Json::Object(object))
            }
        }
        d.deserialize_any(V)
    }
}

impl Json {
    pub fn get(&self, key: &str) -> Option<&Json> {
        self.entries().iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// The value at `path`, whose keys are separated by spaces.
    pub fn at(&self, path: &str) -> &Json {
        path.split(' ').fold(self, |j, key| j.get(key).unwrap_or_else(|| panic!("no {key} of {path}")))
    }

    /// An object's entries, in order; none for anything else.
    pub fn entries(&self) -> &[(String, Json)] {
        if let Json::Object(o) = self { o } else { &[] }
    }

    pub fn items(&self) -> &[Json] {
        if let Json::List(l) = self { l } else { &[] }
    }

    pub fn text(&self, key: &str) -> Option<&str> {
        if let Some(Json::Text(t)) = self.get(key) { Some(t) } else { None }
    }

    pub fn as_text(&self) -> &str {
        if let Json::Text(t) = self { t } else { panic!("not a text: {self:?}") }
    }

    /// The schema's name when this is a reference to one.
    pub fn reference(&self) -> Option<&str> {
        self.text("$ref").and_then(|r| r.strip_prefix("#/components/schemas/"))
    }

    /// As JSON text, indented by `depth` levels.
    pub fn pretty(&self, depth: usize) -> String {
        let pad = "  ".repeat(depth + 1);
        let end = "  ".repeat(depth);
        let list = |parts: Vec<String>, open: &str, close: &str| {
            let short = parts.join(", ");
            if parts.is_empty() {
                format!("{open}{close}")
            } else if short.len() < 80 && !short.contains('\n') {
                format!("{open} {short} {close}").replace("[ ", "[").replace(" ]", "]")
            } else {
                format!("{open}\n{pad}{}\n{end}{close}", parts.join(&format!(",\n{pad}")))
            }
        };
        match self {
            Json::Null => "null".into(),
            Json::Bool(b) => b.to_string(),
            Json::Number(n) => n.to_string(),
            Json::Text(t) => serde_json::to_string(t).unwrap(),
            Json::List(l) => list(l.iter().map(|v| v.pretty(depth + 1)).collect(), "[", "]"),
            Json::Object(o) => {
                list(o.iter().map(|(k, v)| format!("{}: {}", serde_json::to_string(k).unwrap(), v.pretty(depth + 1))).collect(), "{", "}")
            }
        }
    }
}

pub fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

pub fn read(name: &str) -> String {
    let path = root().join("api/skydive").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

pub fn load(name: &str) -> Json {
    serde_json::from_str(&read(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}
