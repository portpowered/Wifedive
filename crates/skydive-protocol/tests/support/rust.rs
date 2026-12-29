//! `src/generated/`: Rust from the schemas.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use crate::support::Json;

const HEADER: &str = "// Generated from api/skydive/ by tests/generate.rs. Do not edit: change the JSON and run\n// `PORTOS_UPDATE_PROTOCOL=1 cargo test -p skydive-protocol --test generate`.\n\n";

/// `stale_context` and `gzip-binary-v1` as `StaleContext` and `GzipBinaryV1`.
pub fn pascal(name: &str) -> String {
    let words = name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty());
    words.map(|w| w[..1].to_ascii_uppercase() + &w[1..]).collect()
}

fn doc(out: &mut String, pad: &str, schema: &Json, more: &str) {
    if let Some(d) = schema.text("description") {
        for line in format!("{d}{more}").lines() {
            let _ = writeln!(out, "{pad}/// {}", line.replace('\u{2028}', " "));
        }
    }
}

/// The schemas of both documents, by name.
pub struct Schemas<'a>(pub Vec<(&'a str, &'a Json)>);

impl<'a> Schemas<'a> {
    /// Both lists as one. A schema both documents have must be the same in both.
    pub fn merge(documents: &[&'a Json]) -> Self {
        let mut all: Vec<(&str, &Json)> = Vec::new();
        for (name, schema) in documents.iter().flat_map(|d| d.at("components schemas").entries()) {
            match all.iter().find(|(n, _)| n == name) {
                Some((_, other)) => assert_eq!(*other, schema, "{name} differs between openapi.json and asyncapi.json"),
                None => all.push((name, schema)),
            }
        }
        Self(all)
    }

    fn get(&self, name: &str) -> &'a Json {
        self.0.iter().find(|(n, _)| *n == name).unwrap_or_else(|| panic!("no schema {name}")).1
    }

    /// Whether the Rust type of the schema named `name` borrows. No schema refers to itself.
    fn borrows(&self, name: &str) -> bool {
        let schema = self.get(name);
        schema.get("enum").is_none()
            && (schema.items_of("oneOf").iter().any(|v| self.type_borrows(v))
                || schema
                    .get("properties")
                    .is_some_and(|p| p.entries().iter().any(|(_, v)| v.get("const").is_none() && self.type_borrows(v))))
    }

    fn type_borrows(&self, schema: &Json) -> bool {
        if let Some(rust) = schema.text("x-rust-type") {
            return rust == "Value";
        }
        schema.reference().map_or_else(|| matches!(schema.text("type"), Some("string" | "array" | "object")), |r| self.borrows(r))
    }

    fn named(&self, name: &str) -> String {
        format!("{name}{}", if self.borrows(name) { "<'a>" } else { "" })
    }

    fn rust_type(&self, schema: &Json) -> String {
        match schema.text("x-rust-type") {
            Some("Value") => return "Cow<'a, Value>".into(),
            Some(other) => return format!("crate::{other}"),
            None => {}
        }
        if let Some(name) = schema.reference() {
            return self.named(name);
        }
        match (schema.text("type"), schema.text("format")) {
            (Some("string"), _) => "Cow<'a, str>".into(),
            (Some("boolean"), _) => "bool".into(),
            (Some("number"), _) => "f64".into(),
            (Some("integer"), Some("uint16")) => "u16".into(),
            (Some("integer"), Some("uint32")) => "u32".into(),
            (Some("integer"), _) => if schema.get("minimum").is_some() { "u64" } else { "i64" }.into(),
            (Some("array"), _) => {
                let item = self.rust_type(schema.at("items"));
                // A list of raw JSON is one borrowed slice of it.
                format!("Cow<'a, [{}]>", if item == "Cow<'a, Value>" { "Value" } else { &item })
            }
            other => panic!("no Rust type for {other:?}"),
        }
    }

    fn structure(&self, out: &mut String, name: &str, schema: &Json) {
        let required: Vec<&str> = schema.items_of("required").iter().map(Json::as_text).collect();
        doc(out, "", schema, "");
        out.push_str("#[derive(Clone, PartialEq, Serialize, Deserialize)]\n");
        if schema.get("additionalProperties") == Some(&Json::Bool(false)) {
            out.push_str("#[serde(deny_unknown_fields)]\n");
        }
        let _ = writeln!(out, "pub struct {} {{", self.named(name));
        let fields = schema.get("properties").map_or(&[][..], Json::entries);
        for (field, s) in fields.iter().filter(|(_, s)| s.get("const").is_none()) {
            // A field that only refers to a schema has that schema's words.
            let described = if s.text("description").is_some() { s } else { self.get(s.reference().unwrap()) };
            doc(out, "    ", described, "");
            let mut rust = self.rust_type(s);
            if !required.contains(&field.as_str()) {
                out.push_str("    #[serde(default, skip_serializing_if = \"Option::is_none\")]\n");
                rust = format!("Option<{rust}>");
            }
            if field == "type" {
                let _ = writeln!(out, "    #[serde(rename = \"type\")]\n    pub kind: {rust},");
            } else {
                let _ = writeln!(out, "    pub {field}: {rust},");
            }
        }
        if schema.get("additionalProperties") == Some(&Json::Bool(true)) {
            out.push_str("    /// Fields this description does not name, kept as they came.\n    #[serde(flatten)]\n    pub extra: Map<String, Value>,\n");
        }
        out.push_str("}\n\n");
    }

    /// A schema that is one of several: told apart by its discriminator, or by its shape.
    fn union(&self, out: &mut String, name: &str, schema: &Json) {
        let last = name.rfind(|c: char| c.is_ascii_uppercase()).map_or(name, |i| &name[i..]);
        let tag = schema.text("discriminator");
        doc(out, "", schema, "");
        out.push_str("#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]\n");
        let _ = writeln!(out, "#[serde({})]", tag.map_or("untagged".into(), |t| format!("tag = \"{t}\"")));
        let _ = writeln!(out, "pub enum {} {{", self.named(name));
        let mut types = Vec::new();
        for member in schema.items_of("oneOf") {
            let refers = member.reference();
            let variant = member.text("title").or(refers.map(|r| r.strip_suffix(last).unwrap_or(r))).unwrap();
            doc(out, "    ", if member.text("description").is_some() { member } else { self.get(refers.unwrap()) }, "");
            if let Some(tag) = tag {
                let value = self.get(refers.unwrap()).at("properties").at(tag).text("const").unwrap();
                let _ = writeln!(out, "    #[serde(rename = \"{value}\")]");
                types.push((value.to_owned(), variant.to_owned(), String::new()));
            }
            let _ = writeln!(out, "    {variant}({}),", self.rust_type(member));
        }
        out.push_str("}\n\n");
        if let Some(tag) = tag {
            let _ = writeln!(out, "/// The `{tag}` of every [`{name}`].");
            constants(out, &format!("{name}Type"), &types);
        }
    }

    pub fn types(&self) -> String {
        let mut out = format!(
            "{HEADER}use std::borrow::Cow;\n\nuse serde::{{Deserialize, Serialize}};\nuse serde_json::{{Map, Value}};\n\nuse crate::opaque_debug;\n\n"
        );
        let mut structs = BTreeSet::new();
        for (name, schema) in &self.0 {
            if schema.get("enum").is_some() {
                doc(&mut out, "", schema, "");
                let words = schema.at("x-enum-descriptions");
                let values: Vec<_> = schema.items_of("enum").iter().map(Json::as_text).collect();
                assert_eq!(values.len(), words.entries().len(), "{name}: every value has a description");
                let values: Vec<_> = values.iter().map(|v| ((*v).to_owned(), pascal(v), words.at(v).as_text().to_owned())).collect();
                constants(&mut out, name, &values);
            } else if schema.get("properties").is_some() {
                self.structure(&mut out, name, schema);
                structs.insert(self.named(name));
            } else if schema.get("oneOf").is_some() {
                self.union(&mut out, name, schema);
            }
        }
        let _ = writeln!(out, "opaque_debug!({});", structs.into_iter().collect::<Vec<_>>().join(", ").replace("'a", "'_"));
        out
    }
}

/// An enum of `(value, variant, description)` with the names the wire uses.
fn constants(out: &mut String, name: &str, values: &[(String, String, String)]) {
    out.push_str("#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]\n");
    let _ = writeln!(out, "pub enum {name} {{");
    for (value, variant, words) in values {
        if !words.is_empty() {
            let _ = writeln!(out, "    /// {words}");
        }
        let _ = writeln!(out, "    #[serde(rename = \"{value}\")]\n    {variant},");
    }
    let n = values.len();
    let all = values.iter().map(|(_, v, _)| format!("Self::{v}")).collect::<Vec<_>>().join(", ");
    let names = values.iter().map(|(v, _, _)| format!("\"{v}\"")).collect::<Vec<_>>().join(", ");
    let (mut arms, mut back) = (String::new(), String::new());
    for (value, variant, _) in values {
        let _ = writeln!(arms, "            Self::{variant} => \"{value}\",");
        let _ = writeln!(back, "            \"{value}\" => Some(Self::{variant}),");
    }
    let _ = write!(
        out,
        "}}\n\nimpl {name} {{\n    /// Every value, in the schema's order.\n    pub const ALL: [Self; {n}] = [{all}];\n    /// [`Self::ALL`] as the wire writes them.\n    pub const NAMES: [&'static str; {n}] = [{names}];\n\n    /// The value as the wire writes it.\n    #[must_use]\n    pub const fn as_str(self) -> &'static str {{\n        match self {{\n{arms}        }}\n    }}\n\n    /// The value the wire writes as `name`.\n    #[must_use]\n    pub fn named(name: &str) -> Option<Self> {{\n        match name {{\n{back}            _ => None,\n        }}\n    }}\n}}\n\n"
    );
}

/// `webrtc.json` as constants.
pub fn webrtc(doc_: &Json) -> String {
    let mut out = format!("{HEADER}use crate::RtpHeaderExtension;\n\n");
    for (section, body) in doc_.at("sections").entries() {
        for (name, setting) in body.at("settings").entries() {
            let value = setting.at("value");
            let (rust, value) = match setting.text("type").unwrap() {
                "str" => ("&str".to_owned(), value.pretty(0)),
                "strs" => (format!("[&str; {}]", value.items().len()), value.pretty(0).replace('\n', "").replace("  ", "")),
                "hex" => {
                    let hex = value.as_text();
                    let bytes: Vec<_> = (0..hex.len()).step_by(2).map(|i| format!("0x{}", &hex[i..i + 2])).collect();
                    (format!("[u8; {}]", bytes.len()), format!("[{}]", bytes.join(", ")))
                }
                number => (number.to_owned(), value.pretty(0)),
            };
            let unit = setting.text("unit").map_or(String::new(), |u| format!(" In {u}."));
            doc(&mut out, "", setting, &unit);
            let _ = writeln!(out, "pub const {}_{}: {rust} = {value};", section.to_uppercase(), name.to_uppercase());
        }
    }
    let list = doc_.at("rtp_header_extensions").items();
    let _ = writeln!(
        out,
        "/// {}\npub const RTP_HEADER_EXTENSIONS: [RtpHeaderExtension; {}] = [",
        doc_.text("rtp_header_extensions_note").unwrap(),
        list.len()
    );
    for e in list {
        let media = e.text("media").unwrap();
        let (audio, video) = (media != "video", media != "audio");
        let (id, uri) = (e.at("id").pretty(0), e.at("uri").pretty(0));
        let _ = writeln!(
            out,
            "    // {}\n    RtpHeaderExtension {{ id: {id}, uri: {uri}, audio: {audio}, video: {video} }},",
            e.text("description").unwrap()
        );
    }
    out.push_str("];\n");
    out
}

impl Json {
    pub fn items_of(&self, key: &str) -> &[Json] {
        self.get(key).map_or(&[], Json::items)
    }
}
