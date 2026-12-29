//! `docs/reference/skydive-protocol.md`: the schemas as one page.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use crate::support::Json;

const INTRO: &str = "# Skydive protocol reference

<!-- Generated from api/skydive/ by crates/skydive-protocol/tests/generate.rs. Do not edit. -->

Every field, message and setting of the Skydive protocol. Read the [guide](../guides/skydive-protocol.md)
first: it says how a session goes, and how to set the effort and the instructions. This page is
written from the machine-readable files, which you can also generate a client from:

- [`openapi.json`](../../api/skydive/openapi.json): the HTTP call that creates or re-establishes a session
- [`asyncapi.json`](../../api/skydive/asyncapi.json): the messages on the data channel
- [`webrtc.json`](../../api/skydive/webrtc.json): the connection, the media, limits and deadlines

Contents: [HTTP](#http) · [Server events](#server-events) · [Commands](#commands) ·
[Client events](#client-events) · [History frames](#history-frames) · [Shared types](#shared-types) ·
[WebRTC](#webrtc)

";

struct Page<'a> {
    out: String,
    schemas: &'a [(&'a str, &'a Json)],
    /// Names already written.
    done: BTreeSet<&'a str>,
}

fn cell(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

/// To the type's own heading; the commands are all under one.
fn link(name: &str) -> String {
    let heading = if name == "Command" { "commands".to_owned() } else { name.to_lowercase() };
    format!("[{name}](#{heading})")
}

fn type_name(s: &Json) -> String {
    if let Some(name) = s.reference() {
        return link(name);
    }
    if let Some(c) = s.text("const") {
        return format!("`{c}`");
    }
    match s.text("type") {
        Some("array") => format!("list of {}", type_name(s.at("items"))),
        Some(t) => t.to_owned(),
        None => "one of several".to_owned(),
    }
}

impl<'a> Page<'a> {
    fn schema(&self, name: &str) -> &'a Json {
        self.schemas.iter().find(|(n, _)| *n == name).unwrap().1
    }

    fn description(&self, s: &Json) -> String {
        s.text("description").or_else(|| s.reference().and_then(|r| self.schema(r).text("description"))).unwrap_or_default().to_owned()
    }

    /// The section of one schema, under its name.
    fn section(&mut self, name: &'a str, level: &str, examples: &[Json]) {
        if !self.done.insert(name) {
            return;
        }
        let s = self.schema(name);
        let _ = writeln!(self.out, "{level} {name}\n");
        if let Some(kind) = s.get("properties").and_then(|p| p.get("type")).and_then(|t| t.text("const")) {
            let _ = writeln!(self.out, "`{kind}`\n");
        }
        if let Some(status) = s.text("x-status") {
            let _ = writeln!(self.out, "Status: {status}.\n");
        }
        let _ = writeln!(self.out, "{}\n", s.text("description").unwrap());
        if let Some(words) = s.get("x-enum-descriptions") {
            self.values(words, "Value");
        }
        let props = s.get("properties").map_or(&[][..], Json::entries);
        if !props.is_empty() {
            let required: Vec<_> = s.items_of("required").iter().map(Json::as_text).collect();
            self.out.push_str("| Field | Type | Required | Description |\n|---|---|---|---|\n");
            for (field, p) in props {
                let need = if required.contains(&field.as_str()) { "yes" } else { "no" };
                let _ = writeln!(self.out, "| `{field}` | {} | {need} | {} |", type_name(p), cell(&self.description(p)));
            }
            self.out.push('\n');
            for (field, p) in props {
                if let Some(known) = p.get("x-known-values") {
                    let _ = writeln!(self.out, "Known values of `{field}`:\n");
                    self.values(known, "Value");
                }
            }
        }
        let members = s.items_of("oneOf");
        if members.iter().any(|m| m.get("required").is_none()) {
            for m in members {
                let title = m.reference().map_or_else(|| m.text("title").unwrap().to_owned(), link);
                let _ = writeln!(self.out, "- {title}: {}", self.description(m).replace('\n', " "));
            }
            self.out.push('\n');
        }
        if s.get("additionalProperties") == Some(&Json::Bool(true)) {
            self.out.push_str("There may be more fields. Keep them.\n\n");
        }
        for e in examples {
            let _ = writeln!(self.out, "```json\n{}\n```\n", e.at("payload").pretty(0));
        }
    }

    fn values(&mut self, words: &Json, head: &str) {
        let _ = writeln!(self.out, "| {head} | Meaning |\n|---|---|");
        for (value, meaning) in words.entries() {
            let _ = writeln!(self.out, "| `{value}` | {} |", cell(meaning.as_text()));
        }
        self.out.push('\n');
    }

    /// The members of a union, one section each.
    fn union(&mut self, name: &'a str, heading: &str, messages: &[(String, Json)]) {
        let s = self.schema(name);
        self.done.insert(name);
        let _ = writeln!(self.out, "## {heading}\n\n{}\n", s.text("description").unwrap());
        for m in s.items_of("oneOf") {
            let member = m.reference().unwrap();
            let examples = messages.iter().find(|(_, x)| x.at("payload").reference() == Some(member));
            self.section(member, "###", examples.map_or(&[], |(_, x)| x.items_of("examples")));
        }
    }

    /// The bytes of a binary layout.
    fn layout(&mut self, fields: &Json) {
        self.out.push_str("| Offset | Field | Type | Description |\n|---|---|---|---|\n");
        for f in fields.items() {
            let (at, name, kind) = (f.at("offset").pretty(0), f.text("name").unwrap(), f.text("type").unwrap());
            let _ = writeln!(self.out, "| {at} | `{name}` | {kind} | {} |", cell(f.text("description").unwrap()));
        }
        self.out.push('\n');
    }
}

fn http(page: &mut Page<'_>, doc: &Json) {
    let call = doc.at("paths /realtime/sd post");
    let server = doc.at("servers").items()[0].text("url").unwrap();
    let _ = writeln!(page.out, "## HTTP\n\n`POST {server}/realtime/sd`\n\n{}\n", call.text("description").unwrap());
    page.out.push_str("| Header | Value | Description |\n|---|---|---|\n| `content-type` | `application/json` | The body is JSON. |\n");
    for p in call.items_of("parameters") {
        let _ = writeln!(
            page.out,
            "| `{}` | `{}` | {} |",
            p.text("name").unwrap(),
            p.text("example").unwrap(),
            cell(p.text("description").unwrap())
        );
    }
    let auth = doc.at("components securitySchemes");
    let _ = writeln!(page.out, "| `authorization` | `Bearer <token>` | {} |", auth.at("bearerToken").text("description").unwrap());
    let _ = writeln!(page.out, "| `chatgpt-account-id` | `<account id>` | {} |\n", auth.at("accountId").text("description").unwrap());
    page.out.push_str("| Status | Body | Meaning |\n|---|---|---|\n");
    for (status, r) in call.at("responses").entries() {
        let body = r.get("content").map_or("-".into(), |c| type_name(c.at("application/json schema")));
        let _ = writeln!(page.out, "| {status} | {body} | {} |", cell(r.text("description").unwrap()));
    }
    page.out.push('\n');
    let content = call.at("requestBody content application/json examples");
    for (_, e) in content.entries() {
        let _ = writeln!(page.out, "{}:\n\n```json\n{}\n```\n", e.text("summary").unwrap(), e.at("value").pretty(0));
    }
}

fn webrtc(page: &mut Page<'_>, doc: &Json) {
    let _ = writeln!(page.out, "## WebRTC\n\n{}\n", doc.text("description").unwrap());
    for (name, section) in doc.at("sections").entries() {
        let _ = writeln!(
            page.out,
            "### {name}\n\n{}\n\n| Setting | Value | Description |\n|---|---|---|",
            section.text("description").unwrap()
        );
        for (setting, s) in section.at("settings").entries() {
            let value = match s.at("value") {
                Json::Text(t) if t.is_empty() => "(empty)".to_owned(),
                Json::Text(t) => format!("`{t}`"),
                Json::List(l) => l.iter().map(|v| format!("`{}`", v.as_text())).collect::<Vec<_>>().join(", "),
                other => format!("{}{}", other.pretty(0), s.text("unit").map_or(String::new(), |u| format!(" {u}"))),
            };
            let status = s.text("x-status").map_or(String::new(), |s| format!(" Status: {s}."));
            let _ = writeln!(page.out, "| `{setting}` | {value} | {}{status} |", cell(s.text("description").unwrap()));
        }
        page.out.push('\n');
        if name == "stime_sei" {
            page.out.push_str("The message's bytes, before the usual emulation prevention:\n\n");
            page.layout(doc.at("stime_sei_layout"));
        }
    }
    let _ = writeln!(
        page.out,
        "### RTP header extensions\n\n{}\n\n| Id | Media | URI | Description |\n|---|---|---|---|",
        doc.text("rtp_header_extensions_note").unwrap()
    );
    for e in doc.at("rtp_header_extensions").items() {
        let (id, text) = (e.at("id").pretty(0), |k| e.text(k).unwrap());
        let _ = writeln!(page.out, "| {id} | {} | `{}` | {} |", text("media"), text("uri"), text("description"));
    }
    page.out.push_str("\n### SSRC attributes\n\nAll standard. None is made for Skydive.\n\n| Attribute | Description |\n|---|---|\n");
    for a in doc.at("ssrc_attributes").items() {
        let _ = writeln!(page.out, "| `{}` | {} |", a.text("attribute").unwrap(), a.text("description").unwrap());
    }
}

pub fn reference<'a>(open: &'a Json, events: &'a Json, rtc: &'a Json, schemas: &'a [(&'a str, &'a Json)]) -> String {
    let mut page = Page { out: INTRO.to_owned(), schemas, done: BTreeSet::new() };
    let messages = events.at("channels events messages").entries();
    // The types both documents have come later, with the other shared ones.
    let shared: Vec<&str> = events.at("components schemas").entries().iter().map(|(n, _)| n.as_str()).collect();
    http(&mut page, open);
    for (name, _) in open.at("components schemas").entries().iter().filter(|(n, _)| !shared.contains(&n.as_str())) {
        page.section(name, "###", &[]);
    }
    let _ = writeln!(page.out, "## Data channel\n\n{}\n", events.at("info").text("description").unwrap());
    page.union("ServerEvent", "Server events", messages);
    page.union("Command", "Commands", messages);
    page.union("ClientEvent", "Client events", messages);
    let frame = page.schema("HistoryFrame");
    page.done.insert("HistoryFrame");
    let _ = writeln!(page.out, "## History frames\n\n{}\n", frame.text("description").unwrap());
    page.layout(frame.at("x-binary-layout"));
    page.out.push_str("## Shared types\n\n");
    for (name, _) in schemas {
        page.section(name, "###", &[]);
    }
    webrtc(&mut page, rtc);
    page.out
}
