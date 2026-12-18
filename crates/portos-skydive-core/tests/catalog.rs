//! Windows plan §8. Run with --nocapture to see every status and required layer.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_methods,
    reason = "offline fixture assertions and file reads"
)]

#[path = "catalog/cases.rs"]
mod cases;
#[path = "../../portos-skydive-input/tests/catalog/rows.rs"]
mod keymap;
#[path = "catalog/replay.rs"]
mod replay;
mod support;

use portos_skydive_core::bounded::BumpArena;
use portos_skydive_core::latency::CommandKind;
use portos_skydive_core::wire::{
    decode_text,
    types::{In, KEY_NAMES},
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    tools: BTreeMap<String, Row>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    kind: String,
    variants: BTreeSet<String>,
    statuses: BTreeSet<String>,
    layers: BTreeSet<String>,
    #[serde(default)]
    specialized: BTreeMap<String, String>,
}

#[test]
fn catalog_is_covered() {
    let catalog: Catalog = toml::from_str(include_str!("../catalog/tools.toml")).unwrap();
    let all = cases::cases("");
    inventory(&catalog.tools, &all);
    specialized(&catalog.tools);
    let mut variants = BTreeSet::new();
    let mut covered = BTreeMap::new();
    for c in &all {
        let tool = c["tool"].as_str().unwrap();
        let variant = c["variant"].as_str().unwrap();
        let row = &catalog.tools[tool];
        let status = cases::status(c);
        assert!(row.variants.contains(variant) && row.statuses.contains(&status), "{}", cases::label(c));
        assert!(variants.insert((tool, variant)));
        validate(c, &row.kind);
        let layers: BTreeSet<_> = c["layers"].as_array().unwrap().iter().map(|l| l.as_str().unwrap()).collect();
        let required = row.layers.iter().map(String::as_str).collect::<BTreeSet<_>>();
        assert_eq!(layers, required, "{}", cases::label(c));
        for layer in layers {
            *covered.entry((tool, status.clone(), layer)).or_insert(0usize) += 1;
        }
    }
    println!("Tool | status | layer | cases");
    for (name, row) in catalog.tools {
        let count = row.variants.len();
        assert!(count > 0 && !row.statuses.is_empty() && !row.layers.is_empty());
        for status in &row.statuses {
            for layer in &row.layers {
                assert!(matches!(layer.as_str(), "G0" | "G1" | "G2"));
                let n = covered.get(&(name.as_str(), status.clone(), layer.as_str())).copied().unwrap_or(0);
                println!("{name} | {status} | {layer} | {n}");
                assert!(n > 0, "missing {name} {status} {layer}");
            }
        }
        for v in row.variants {
            assert!(variants.contains(&(name.as_str(), v.as_str())), "missing {name}/{v}");
        }
    }
}

/// Scenarios already exercised by focused suites must stay linked to a
/// runnable offline test. They never fill an otherwise empty fixture cell.
fn specialized(rows: &BTreeMap<String, Row>) {
    let required: &[(&str, &[&str])] = &[
        ("spotlight", &["idle-10s"]),
        ("computer.input.nack", &["cadence", "cadence-g2", "suppression", "quiet", "held-modifiers", "drag", "shortcut"]),
        ("memory.updated", &["chunked-core", "chunked-store", "chunk-bounds", "oversize", "missing-base"]),
        ("memory.history.page", &["chunked-history"]),
    ];
    for &(tool, scenarios) in required {
        for &scenario in scenarios {
            assert!(rows[tool].specialized.contains_key(scenario), "missing {tool}/{scenario}");
        }
    }
    for (tool, row) in rows {
        for (scenario, link) in &row.specialized {
            let (file, name) = link.split_once("::").unwrap();
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(file);
            let src = std::fs::read_to_string(path).unwrap();
            let lines: Vec<_> = src.lines().map(str::trim).collect();
            let signature = format!("fn {name}() {{");
            assert!(lines.windows(2).any(|w| w == ["#[test]", signature.as_str()]), "missing offline test {link}");
            println!("{tool} / {scenario} | {link}");
        }
    }
}

fn validate_event(c: &Value) {
    assert_eq!(c["tool"], c["expect"]["type"]);
    let want = &c["expect"];
    if want["type"] == "tool.result.submit" {
        assert!(want["call_id"].is_string() && want["call_id"] == c["send"].as_array().unwrap().last().unwrap()["call_id"]);
    }
    let _ = cases::event_command(c);
    if c["variant"] == "duplicate" && c["tool"] == "memory.updated" {
        assert!(c["send"][0]["update"].is_object() && c["send"][0]["update"] == c["send"][1]["update"]);
        assert_eq!(c["acks"].as_array().unwrap().len(), 2);
    }
    if c["variant"] == "during-close" {
        assert_eq!(c["send"][1]["type"], "memory.history.request");
        assert_eq!(c["send"][2]["type"], "memory.update");
        assert_eq!(c["pages"], serde_json::json!([]));
    }
}

fn validate(c: &Value, kind: &str) {
    if kind == "Keymap" {
        assert_eq!(c["tool"], "keymap");
        return;
    }
    if kind == "Event" {
        return validate_event(c);
    }
    let mut fixture = c.clone();
    cases::resolve_wait(&mut fixture, 0);
    let c = &fixture;
    let mut arena = Box::<BumpArena<65536>>::default();
    let In::Commands(batch) = decode_text(&cases::batch(c, None).to_string(), &mut arena).unwrap() else { unreachable!() };
    let mut ids = BTreeSet::new();
    for (i, step) in cases::steps(c).iter().enumerate() {
        let u = batch.updates.get(&arena, i).unwrap();
        assert!(ids.insert(u.command_id.as_str().to_owned()));
        if cases::stopped_sleep(c) && step["command_id"] == "case" {
            assert!(step["unanswered"] == true && step.get("answer").is_none());
            assert_eq!(c["desktop"]["stop_after"], "step0");
            assert_eq!(step["command"]["ms"], 60000);
        } else {
            assert!(step["answer"]["command_id"] == u.command_id.as_str(), "wrong answer id in {}", cases::label(c));
        }
        if step["command_id"] != "case" {
            continue;
        }
        let actual = CommandKind::from(u.command.unwrap());
        let expected = match (kind, c["variant"].as_str()) {
            ("Hotkey", Some("unknown")) => "Invalid",
            ("Spotlight", Some("pointer")) => "Click",
            ("Spotlight", Some("other-hotkey")) => "Hotkey",
            ("Spotlight", _) => "Press",
            _ => kind,
        };
        assert_eq!(format!("{actual:?}"), expected, "{}", cases::label(c));
        let cmd = &step["command"];
        let tool = c["tool"].as_str().unwrap();
        match tool {
            "spotlight" if matches!(c["variant"].as_str(), Some("focus" | "launch")) => assert_eq!(c["desktop"]["query"], c["variant"]),
            "computer.press.character" => assert!(cmd["character"].is_string()),
            "computer.press" if c["variant"] != "interrupt" => assert_eq!(cmd["key"], c["variant"]),
            "computer.hotkey" if c["variant"] != "unknown" => assert_eq!(cmd["name"], c["variant"]),
            "computer.draw" => assert_eq!(cmd["type"], format!("computer.{}", c["variant"].as_str().unwrap())),
            "computer.task" => assert_eq!(cmd["type"], format!("computer.task.{}", c["variant"].as_str().unwrap())),
            "computer.unknown" | "computer.invalid" | "spotlight" | "palette" => {}
            _ if tool.starts_with("computer.ink.") => assert_eq!(cmd["tool"], tool.trim_start_matches("computer.ink.")),
            _ => assert_eq!(tool, cmd["type"]),
        }
    }
}

fn quoted(s: &str) -> BTreeSet<&str> {
    s.split('"').skip(1).step_by(2).collect()
}

fn enum_names<'a>(src: &'a str, name: &str) -> BTreeSet<&'a str> {
    let body = src.split_once(&format!("pub enum {name} {{")).unwrap().1.split_once("\n}").unwrap().0;
    body.lines().map(str::trim).filter(|l| l.starts_with(char::is_uppercase)).map(|l| l.split([' ', '(', ',']).next().unwrap()).collect()
}

fn check_tool_ids(rows: &BTreeMap<String, Row>) {
    assert_eq!(rows["computer.press.character"].kind, "Press");
    assert_eq!(rows["spotlight"].kind, "Spotlight");
    for (id, row) in rows {
        if row.kind == "Event" || row.kind == "Ink" && id.starts_with("computer.ink.") {
            continue;
        }
        let expected = match row.kind.as_str() {
            "Press" if id == "computer.press.character" => continue,
            "Ink" => "palette".to_owned(),
            "Keymap" | "Spotlight" => row.kind.to_lowercase(),
            kind => {
                let mut name = String::from("computer");
                for ch in kind.chars() {
                    if ch.is_ascii_uppercase() {
                        name.push('.');
                    }
                    name.push(ch.to_ascii_lowercase());
                }
                name
            }
        };
        assert_eq!(id, &expected, "unknown catalogue tool");
    }
}

fn inventory(rows: &BTreeMap<String, Row>, cases: &[Value]) {
    let kinds = |k: &str| rows.iter().filter(|(_, r)| r.kind == k).map(|(n, _)| n.as_str()).collect::<BTreeSet<_>>();
    let variants = |n: &str| rows[n].variants.iter().map(String::as_str).collect::<BTreeSet<_>>();
    let cmds: BTreeSet<_> = rows.values().map(|r| r.kind.as_str()).filter(|k| !matches!(*k, "Event" | "Spotlight" | "Keymap")).collect();
    assert_eq!(cmds, enum_names(include_str!("../src/latency.rs"), "CommandKind"));
    check_tool_ids(rows);
    let mut names = KEY_NAMES.into_iter().collect::<BTreeSet<_>>();
    names.insert("interrupt");
    assert_eq!(variants("computer.press"), names);
    let mut hotkeys = quoted(include_str!("../src/wire/hotkey.rs").split_once("const WHOLE:").unwrap().1.split_once("];").unwrap().0);
    let input = include_str!("../../portos-skydive-input/src/keymap.rs");
    assert_eq!(hotkeys, quoted(input.split_once("fn whole_hotkey(").unwrap().1.split_once("_ =>").unwrap().0));
    hotkeys.insert("unknown");
    assert_eq!(variants("computer.hotkey"), hotkeys);
    let tools = quoted(include_str!("../src/wire/decode/ink.rs").split_once("const INK_TOOLS:").unwrap().1.split_once("];").unwrap().0);
    let ink: BTreeSet<_> = kinds("Ink").into_iter().filter_map(|n| n.strip_prefix("computer.ink.")).collect();
    assert_eq!(ink, tools);
    let overlay = include_str!("../../portos-skydive-overlay/src/ink.rs");
    let mut aliases = quoted(overlay.split_once("pub const PENS:").unwrap().1.split_once("];").unwrap().0);
    aliases.extend(quoted(
        overlay.split_once("impl Tool {").unwrap().1.split_once("Some(match name {").unwrap().1.split_once("_ =>").unwrap().0,
    ));
    assert_eq!(ink, aliases);
    assert_eq!(enum_names(overlay, "Tool"), BTreeSet::from(["Bg", "Eraser", "Pen", "Selection", "Text1"]));
    let mut palette = quoted(overlay.split_once("const NAMED:").unwrap().1.split_once("\n];").unwrap().0);
    palette.insert("hex");
    assert_eq!(variants("palette"), palette);
    let types = include_str!("../src/wire/types/outbound.rs");
    let mut events = quoted(types.split_once("pub const fn type_name").unwrap().1.split_once("\n}").unwrap().0);
    events.insert("memory.history.page");
    assert_eq!(kinds("Event"), events);
    let commands = include_str!("../src/wire/types/commands.rs");
    let tasks = enum_names(commands, "TaskAction");
    assert_eq!(rows["computer.task"].variants, tasks.iter().map(|f| f.to_lowercase()).collect());
    let forms = enum_names(commands, "DrawForm");
    assert_eq!(rows["computer.draw"].variants, forms.iter().map(|f| f.to_lowercase()).collect());
    keymap_inventory(&rows["keymap"], cases);
}

fn keymap_inventory(row: &Row, cases: &[Value]) {
    assert_eq!(row.variants.len(), keymap::ROWS.len());
    for &(label, chord, translation) in keymap::ROWS {
        let case = cases.iter().find(|c| c["tool"] == "keymap" && c["row"] == label).unwrap();
        let variant = match chord {
            "" => "empty",
            "cmd+" => "trailing-plus",
            "cmd+," => "cmd+comma",
            _ => chord,
        };
        assert!(case["variant"] == variant && case["chord"] == chord && case["translation"] == translation);
        assert_eq!(case["outcome"], if translation.starts_with("error:") { "error" } else { "translated" });
    }
}

#[test]
#[should_panic(expected = "wait finished early")]
fn an_early_success_does_not_pass_as_a_future_wait() {
    let mut c: Value = serde_json::from_str(include_str!("tools/computer.wait/future.json")).unwrap();
    cases::resolve_wait(&mut c, 50_000_000_000);
    let early = serde_json::json!({"type":"computer.command.results","held_modifiers":[],
        "results":[{"command_id":"case","status":"succeeded","timestamp":50.0}]});
    cases::check_answers(&c, &[early]);
}

#[test]
fn catalog_g0() {
    for c in cases::cases("G0") {
        replay::run(&c, None);
    }
}

#[test]
#[should_panic(expected = "wrong answer id")]
fn a_fixture_cannot_answer_another_command() {
    let mut c = cases::cases("G0").into_iter().find(|c| c["tool"] == "computer.move").unwrap();
    c["steps"][0]["answer"]["command_id"] = "unrelated".into();
    validate(&c, "Move");
}

#[test]
#[should_panic(expected = "wrong answer id")]
fn a_client_event_cannot_answer_another_command() {
    let mut c = cases::cases("G0").into_iter().find(|c| c["tool"] == "computer.command.results").unwrap();
    c["answer"]["command_id"] = "unrelated".into();
    validate(&c, "Event");
}
