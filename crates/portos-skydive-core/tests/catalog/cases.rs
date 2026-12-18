//! The three integration crates read the very same JSON. Fail closed on stray files.
#![allow(dead_code, reason = "each test binary uses a different part of the fixture")]
use serde_json::{Value, json};
use std::path::Path;

pub fn cases(layer: &str) -> Vec<Value> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-skydive-core/tests/tools");
    let mut all = Vec::new();
    for dir in std::fs::read_dir(root).unwrap() {
        let dir = dir.unwrap().path();
        assert!(dir.is_dir());
        let mut entries = std::fs::read_dir(&dir).unwrap().peekable();
        assert!(entries.peek().is_some());
        for file in entries {
            let path = file.unwrap().path();
            assert_eq!(path.extension().unwrap(), "json");
            let case: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(case["tool"].as_str(), dir.file_name().unwrap().to_str());
            assert_eq!(case["variant"].as_str(), path.file_stem().unwrap().to_str());
            if layer.is_empty() || case["layers"].as_array().unwrap().iter().any(|l| l == layer) {
                all.push(case);
            }
        }
    }
    assert!(!all.is_empty(), "no fixtures at {layer}");
    all.sort_by_key(label);
    all
}

pub fn label(c: &Value) -> String {
    format!("{}/{}", c["tool"].as_str().unwrap(), c["variant"].as_str().unwrap())
}

pub fn steps(c: &Value) -> &[Value] {
    c["steps"].as_array().unwrap()
}

pub fn target(c: &Value) -> &Value {
    steps(c).iter().find(|s| s["command_id"] == "case").unwrap()
}

pub fn status(c: &Value) -> String {
    if !c["steps"].is_array() {
        return c["outcome"].as_str().unwrap().to_owned();
    }
    assert!(c.get("outcome").is_none(), "command status must come from its answer");
    if stopped_sleep(c) {
        return "cancelled_by_stop".into();
    }
    let answer = &target(c)["answer"];
    let mut s = answer["status"].as_str().unwrap().to_owned();
    if let Some(code) = answer["code"].as_str() {
        s.push('/');
        s.push_str(code);
    }
    s
}

pub fn stopped_sleep(c: &Value) -> bool {
    c["tool"] == "computer.sleep" && c["variant"] == "cancelled"
}

pub fn answer_count(c: &Value) -> usize {
    steps(c).len() - usize::from(stopped_sleep(c))
}

/// Resolve immediately before sending, on the runner's monotonic clock. Whole
/// milliseconds round-trip through the six-decimal wire timestamp.
pub fn resolve_wait(c: &mut Value, now_ns: u64) {
    if c["tool"] == "computer.wait" && c["variant"] == "future" {
        let delay = c["desktop"]["wait_after_ms"].as_u64().unwrap();
        assert!(delay > 0);
        let deadline = std::time::Duration::from_millis(now_ns.div_ceil(1_000_000) + delay);
        assert_eq!(c["steps"][0]["command"]["timestamp"], "$deadline");
        c["steps"][0]["command"]["timestamp"] = deadline.as_secs_f64().into();
    }
}

pub fn check_deadline(c: &Value, seconds: f64) {
    if c["tool"] == "computer.wait" && c["variant"] == "future" {
        assert!(seconds >= target(c)["command"]["timestamp"].as_f64().unwrap(), "wait finished early");
    }
}

pub fn batch(c: &Value, stamp: Option<u64>) -> Value {
    let updates: Vec<_> = steps(c)
        .iter()
        .map(|s| {
            let mut u = json!({"op":"ready","command_id":s["command_id"],"command":s["command"]});
            if let Some(t) = stamp
                && !(s["command_id"] == "case" && c["desktop"]["stale"] == true)
            {
                u["input_video_capture_ntp_ms"] = t.into();
            }
            u
        })
        .collect();
    json!({"type":"computer.commands","event_id":"batch","batch_seq":1,"updates":updates})
}

pub fn check_answers(c: &Value, wire: &[Value]) {
    let mut expected = std::collections::BTreeMap::new();
    for s in steps(c) {
        let id = s["command_id"].as_str().unwrap();
        if stopped_sleep(c) && id == "case" {
            assert!(s["unanswered"] == true && s.get("answer").is_none());
            continue;
        }
        assert!(!id.is_empty() && s["answer"]["command_id"] == id, "wrong fixture answer id in {}", label(c));
        assert!(expected.insert(id, &s["answer"]).is_none());
    }
    for m in wire.iter().filter(|m| m["type"] == "computer.command.results") {
        let [result] = m["results"].as_array().unwrap().as_slice() else { panic!("one result per message") };
        let id = result["command_id"].as_str().unwrap();
        let want = expected.remove(id).expect("duplicate or unrelated command answer");
        let mut actual = result.clone();
        if let Some(t) = actual.get_mut("timestamp") {
            assert!(t.as_f64().is_some_and(|t| t.is_finite() && t >= 0.0));
            check_deadline(c, t.as_f64().unwrap());
            *t = json!("$seconds");
        }
        assert_eq!(&actual, want, "{}", label(c));
        let held = &steps(c).iter().find(|s| s["command_id"] == id).unwrap()["held_modifiers"];
        assert_eq!(&m["held_modifiers"], held, "{}", label(c));
    }
    assert!(expected.is_empty(), "missing answer in {}", label(c));
    if c["tool"] == "computer.hangup" || stopped_sleep(c) {
        let answer = wire.iter().rposition(|m| m["type"] == "computer.command.results").unwrap();
        let closes: Vec<_> = wire.iter().enumerate().filter(|(_, m)| m["type"] == "session.close").collect();
        assert!(closes.len() == 1 && closes[0].0 > answer, "missing or misordered client close");
    }
}

/// Event cases can also elicit a command result. Check its complete envelope with the
/// same assertions as command cases, including a missing, unrelated or duplicate id.
pub fn event_command(c: &Value) -> Option<Value> {
    let commands: Vec<_> = c["send"].as_array().unwrap().iter().filter(|m| m["type"] == "computer.commands").collect();
    if commands.is_empty() {
        assert!(c.get("answer").is_none());
        return None;
    }
    let [batch] = commands.as_slice() else { panic!("expected one command batch") };
    let [update] = batch["updates"].as_array().unwrap().as_slice() else { panic!("expected one event trigger") };
    let id = update["command_id"].as_str().unwrap();
    assert!(!id.is_empty() && c["answer"]["command_id"] == id, "wrong answer id in {}", label(c));
    if c["tool"] == "client.error" {
        assert_eq!(c["expect"]["command_id"], id);
    }
    let mut command = c.clone();
    command["steps"] = json!([{"command_id":id,"answer":c["answer"],"held_modifiers":c["held_modifiers"]}]);
    Some(command)
}

/// Held input spans multiple frames. Only the release changes latest,
/// and no subsequent quiet frame may emit another NACK.
fn check_nacks(c: &Value, wire: &[Value]) {
    let prefix = format!("NACK user-input scope={} since=", c["physical"].as_str().unwrap());
    let times: Vec<_> = wire
        .iter()
        .filter(|m| m["type"] == "computer.input.nack")
        .map(|m| {
            assert_eq!(m["held_modifiers"], json!([]));
            let text = m["nack"].as_str().unwrap().strip_prefix(&prefix).unwrap();
            let (since, latest) = text.split_once(" latest=").unwrap();
            (since, latest)
        })
        .collect();
    assert!(times.len() >= 3, "missing held-input frames");
    let (release, held) = times.split_last().unwrap();
    assert!(held.iter().all(|&(since, latest)| since == release.0 && latest == since));
    assert!(release.1.parse::<f64>().unwrap() > release.0.parse::<f64>().unwrap(), "no release frame");
}

pub fn check_event(c: &Value, wire: &[Value]) {
    if let Some(command) = event_command(c) {
        check_answers(&command, wire);
    }
    let want = &c["expect"];
    let m = wire
        .iter()
        .find(|m| {
            m["type"] == want["type"]
                && (m["type"] != "memory.updated" || m["update_id"] == want["update_id"])
                && (m["type"] != "telemetry.report" || m["records"][0]["type"] == c["variant"])
        })
        .unwrap_or_else(|| panic!("missing event in {}", label(c)));
    for (key, value) in want.as_object().unwrap() {
        assert!(&m[key] == value, "wrong {key} in {}", label(c));
    }
    if let Some(acks) = c["acks"].as_array() {
        let got: Vec<_> = wire
            .iter()
            .filter(|v| v["type"] == "memory.updated")
            .map(|v| {
                assert_eq!(v["outcome"], "committed");
                json!([v["update_id"], v["revision"]])
            })
            .collect();
        assert!(&got == acks, "wrong acknowledgment sequence in {}", label(c));
    }
    if c["outcome"] == "no_ack" {
        assert!(!wire.iter().any(|v| v["type"] == "memory.updated" && v["update_id"] == c["send"][0]["update"]["update_id"]));
    }
    match c["tool"].as_str().unwrap() {
        "tool.result.submit" => {
            assert_eq!(wire.iter().filter(|m| m["type"] == "tool.result.submit").count(), 1);
            assert_eq!(m["call_id"], c["send"].as_array().unwrap().last().unwrap()["call_id"]);
        }
        "input.text.append" => {
            assert_eq!(m["submission_id"], m["event_id"]);
            assert_eq!(wire.iter().filter(|m| m["type"] == "input.text.append").count(), 1);
            assert_eq!(&m["text"], c.get("barrier").unwrap_or(&c["say"]));
        }
        "telemetry.report" if c["variant"] == "guardian" => assert_eq!(m["records"][0]["data"]["check_id"], c["send"][0]["check_id"]),
        "telemetry.report" if c["variant"] == "command" => {
            assert_eq!(m["records"][0]["data"]["command_id"], c["send"][0]["updates"][0]["command_id"]);
        }
        "computer.input.nack" => {
            check_nacks(c, wire);
        }
        _ => {}
    }
}
