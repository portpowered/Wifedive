//! The generated Rust and the reference page say what `api/skydive/` says. To write them again:
//! `PORTOS_UPDATE_PROTOCOL=1 cargo test -p skydive-protocol --test generate`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "support/markdown.rs"]
mod markdown;
#[path = "support/rust.rs"]
mod rust;
mod support;

use support::load;

#[test]
fn the_generated_files_match_the_schemas() {
    let (http, events, webrtc) = (load("openapi.json"), load("asyncapi.json"), load("webrtc.json"));
    let schemas = rust::Schemas::merge(&[&http, &events]);
    let files = [
        ("crates/skydive-protocol/src/generated/types.rs", schemas.types()),
        ("crates/skydive-protocol/src/generated/webrtc.rs", rust::webrtc(&webrtc)),
        ("docs/reference/skydive-protocol.md", markdown::reference(&http, &events, &webrtc, &schemas.0)),
    ];
    let update = std::env::var_os("PORTOS_UPDATE_PROTOCOL").is_some();
    let mut stale = Vec::new();
    for (path, text) in files {
        let file = support::root().join(path);
        if std::fs::read_to_string(&file).is_ok_and(|t| t.replace("\r\n", "\n") == text) {
            continue;
        }
        if update {
            std::fs::write(&file, text).unwrap();
        } else {
            stale.push(path);
        }
    }
    assert!(stale.is_empty(), "out of date: {stale:?}. Run PORTOS_UPDATE_PROTOCOL=1 cargo test -p skydive-protocol --test generate");
}

/// Every schema, field and value says what it is for.
#[test]
fn everything_is_described() {
    fn check(at: &str, s: &support::Json, missing: &mut Vec<String>) {
        let described = |j: &support::Json| j.text("description").is_some_and(|d| !d.trim().is_empty());
        if s.reference().is_none() && !described(s) {
            missing.push(at.to_owned());
        }
        for (name, p) in s.get("properties").map_or(&[][..], support::Json::entries) {
            check(&format!("{at}.{name}"), p, missing);
        }
        if let Some(items) = s.get("items") {
            check(&format!("{at}[]"), items, missing);
        }
        for (i, member) in s.items_of("oneOf").iter().enumerate().filter(|(_, m)| m.get("required").is_none()) {
            check(&format!("{at}|{i}"), member, missing);
        }
        for (value, words) in s.get("x-enum-descriptions").map_or(&[][..], support::Json::entries) {
            if words.as_text().trim().is_empty() {
                missing.push(format!("{at}={value}"));
            }
        }
    }
    let mut missing = Vec::new();
    for name in ["openapi.json", "asyncapi.json"] {
        for (schema, s) in load(name).at("components schemas").entries() {
            check(&format!("{name}: {schema}"), s, &mut missing);
        }
    }
    assert!(missing.is_empty(), "no description: {missing:#?}");
}
