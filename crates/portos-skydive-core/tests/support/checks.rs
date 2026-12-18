//! The manifest check evaluator: it gives the verdicts and detail texts of the private recordings'
//! published `status.json` (282 checks, `reference-status.json` in the private goldens) for the ops
//! `count`, `fields`, `ordered`, `metric` (with `fraction_equal`), `ack_links`,
//! `command_status_by_type` and `no_errors`, plus which checks need a real server, desktop or media
//! path (`skipped (G3)`).
//!
//! Its stricter rules over the older (165-check) version: `where` predicates on the same array
//! must hold for the same element; a plain key keeps a list whole and a JSON null is a value;
//! `ack_links` counts a chunked update once, at its last chunk, ignores acks after the close, and
//! fails on an extra or duplicate ack; `no_errors` also counts unpaired outbound `client.error` and
//! handler-error log lines.
//!
//! Details are written as the reference writes them: Python's `str` and `repr` ([`Py`]). Our
//! `serde_json` keeps object keys sorted (no `preserve_order`; enabling it would add a
//! dependency), so a dict repr from a [`Value`] lists its keys sorted; where the reference prints a
//! manifest dict (an `ordered` step) the loader records its repr in manifest order
//! ([`STEPS_REPR`], [`steps_repr`]).
#![allow(dead_code, unreachable_pub, clippy::cast_precision_loss)]

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Value, json};

/// A JSON value as Python holds it after `json.load`: dicts keep their order.
#[derive(Debug, Clone, PartialEq)]
pub enum Py {
    None,
    Bool(bool),
    Int(i128),
    Float(f64),
    Str(String),
    List(Vec<Py>),
    Dict(Vec<(String, Py)>),
}

impl Py {
    /// Python's `repr`.
    pub fn repr(&self) -> String {
        match self {
            Self::None => "None".to_owned(),
            Self::Bool(b) => (if *b { "True" } else { "False" }).to_owned(),
            Self::Int(n) => n.to_string(),
            Self::Float(f) => py_float(*f),
            Self::Str(s) => py_str_repr(s),
            Self::List(l) => format!("[{}]", l.iter().map(Self::repr).collect::<Vec<_>>().join(", ")),
            Self::Dict(d) => {
                format!("{{{}}}", d.iter().map(|(k, v)| format!("{}: {}", py_str_repr(k), v.repr())).collect::<Vec<_>>().join(", "))
            }
        }
    }

    /// Python's `str`: a string as it is, anything else as its `repr`.
    pub fn str(&self) -> String {
        match self {
            Self::Str(s) => s.clone(),
            v => v.repr(),
        }
    }

    /// The value under `key` of a dict.
    pub fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Dict(d) => d.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

impl From<&Value> for Py {
    fn from(v: &Value) -> Self {
        match v {
            Value::Null => Self::None,
            Value::Bool(b) => Self::Bool(*b),
            Value::Number(n) => n
                .as_i64()
                .map(i128::from)
                .or_else(|| n.as_u64().map(i128::from))
                .map_or_else(|| Self::Float(n.as_f64().unwrap_or(f64::NAN)), Self::Int),
            Value::String(s) => Self::Str(s.clone()),
            Value::Array(a) => Self::List(a.iter().map(Self::from).collect()),
            Value::Object(o) => Self::Dict(o.iter().map(|(k, v)| (k.clone(), Self::from(v))).collect()),
        }
    }
}

impl<'de> Deserialize<'de> for Py {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Py;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("JSON")
            }
            fn visit_unit<E>(self) -> Result<Py, E> {
                Ok(Py::None)
            }
            fn visit_bool<E>(self, b: bool) -> Result<Py, E> {
                Ok(Py::Bool(b))
            }
            fn visit_i64<E>(self, n: i64) -> Result<Py, E> {
                Ok(Py::Int(n.into()))
            }
            fn visit_u64<E>(self, n: u64) -> Result<Py, E> {
                Ok(Py::Int(n.into()))
            }
            fn visit_f64<E>(self, f: f64) -> Result<Py, E> {
                Ok(Py::Float(f))
            }
            fn visit_str<E>(self, s: &str) -> Result<Py, E> {
                Ok(Py::Str(s.to_owned()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Py, A::Error> {
                let mut l = Vec::new();
                while let Some(v) = a.next_element()? {
                    l.push(v);
                }
                Ok(Py::List(l))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Py, A::Error> {
                let mut d: Vec<(String, Py)> = Vec::new();
                while let Some((k, v)) = a.next_entry::<String, Py>()? {
                    // A repeated key keeps its first place and takes the last value, as in Python.
                    match d.iter_mut().find(|(x, _)| *x == k) {
                        Some((_, old)) => *old = v,
                        None => d.push((k, v)),
                    }
                }
                Ok(Py::Dict(d))
            }
        }
        d.deserialize_any(V)
    }
}

/// Python's `repr` of a float: the shortest round-trip digits, `.0` on a whole number, and an
/// exponent (`1e+16`, `1e-05`) outside `1e-4 <= |f| < 1e16`.
fn py_float(f: f64) -> String {
    if f.is_nan() {
        return "nan".to_owned();
    }
    if f.is_infinite() {
        return (if f > 0.0 { "inf" } else { "-inf" }).to_owned();
    }
    let a = f.abs();
    if a != 0.0 && !(1e-4..1e16).contains(&a) {
        let s = format!("{f:e}");
        let (mant, exp) = s.split_once('e').unwrap_or((&s, "0"));
        let exp: i32 = exp.parse().unwrap_or(0);
        return format!("{mant}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.unsigned_abs());
    }
    let s = format!("{f}");
    if s.contains('.') { s } else { format!("{s}.0") }
}

/// Python's `repr` of a string: single quotes unless the text has one and no double quote.
fn py_str_repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::from(q);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

/// Python's `repr` of a JSON value (dict keys sorted, see the module doc).
pub fn py_repr(v: &Value) -> String {
    Py::from(v).repr()
}

/// The key under which the loader stores an `ordered` check's step reprs in manifest order.
pub const STEPS_REPR: &str = "_steps_repr";

/// The reprs of an `ordered` check's steps, in manifest order, from the check as `json.load` reads
/// it; `None` for any other check.
pub fn steps_repr(check: &Py) -> Option<Value> {
    if check.get("op") != Some(&Py::Str("ordered".to_owned())) {
        return None;
    }
    let Some(Py::List(steps)) = check.get("steps") else { return None };
    Some(Value::Array(steps.iter().map(|s| Value::String(s.repr())).collect()))
}

/// The traces a check reads: the client's, and the server's (empty when there is none).
#[derive(Clone, Copy)]
pub struct Traces<'a> {
    pub client: &'a [Value],
    pub server: &'a [Value],
}

impl<'a> Traces<'a> {
    fn get(&self, name: &str) -> &'a [Value] {
        if name == "server" { self.server } else { self.client }
    }
}

/// Python `==` on JSON values: numbers compare by value (`1 == 1.0`, `True == 1`).
fn py_eq(a: &Value, b: &Value) -> bool {
    let num = |v: &Value| match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    };
    match (a, b) {
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q)),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| py_eq(v, w))),
        (Value::Number(_) | Value::Bool(_), Value::Number(_) | Value::Bool(_)) => num(a) == num(b),
        _ => a == b,
    }
}

/// `_get_values`: `key[]` flattens a list; a plain key keeps the value as it is (a list stays
/// whole, a null is kept); a missing key gives nothing.
fn get_values(obj: &Value, path: &str) -> Vec<Value> {
    let mut cur = vec![obj.clone()];
    for part in path.split('.').filter(|p| !p.is_empty()) {
        let (key, flat) = part.strip_suffix("[]").map_or((part, false), |k| (k, true));
        let mut next = Vec::new();
        for c in &cur {
            match c.get(key) {
                Some(Value::Array(a)) if flat => next.extend(a.iter().cloned()),
                Some(v) if c.is_object() => next.push(v.clone()),
                _ => {}
            }
        }
        cur = next;
    }
    cur
}

/// `_resolve_array_candidates`: the elements of `array_key` under `base` (no `[]` in `base`).
fn array_candidates(node: &Value, base: &[&str], array_key: &str) -> Vec<Value> {
    let mut bases = vec![node.clone()];
    for tok in base {
        let key = tok.strip_suffix("[]").unwrap_or(tok);
        let mut next = Vec::new();
        let mut take = |v: &Value| match v {
            Value::Array(a) => next.extend(a.iter().cloned()),
            v => next.push(v.clone()),
        };
        for b in &bases {
            match b {
                Value::Object(o) => o.get(key).into_iter().for_each(&mut take),
                Value::Array(a) => a.iter().filter_map(|el| el.as_object().and_then(|o| o.get(key))).for_each(&mut take),
                _ => {}
            }
        }
        bases = next;
    }
    let mut cands = Vec::new();
    for b in &bases {
        match b.get(array_key) {
            Some(Value::Array(a)) if b.is_object() => cands.extend(a.iter().cloned()),
            Some(Value::Null) | None => {}
            Some(v) if b.is_object() => cands.push(v.clone()),
            Some(_) => {}
        }
    }
    cands
}

/// `_match_where_predicates`: predicates through an array bind to the same element (grouped by
/// their first array prefix, recursing for nested arrays); a path ending in `[]` with a list
/// expectation needs every expected value somewhere in the array.
fn match_where(node: &Value, preds: &[(Vec<&str>, &Value)]) -> bool {
    let mut groups: BTreeMap<Vec<&str>, Vec<(Vec<&str>, &Value)>> = BTreeMap::new();
    for (tokens, expected) in preds {
        let last_flat = tokens.last().is_some_and(|t| t.ends_with("[]"));
        if last_flat && let Value::Array(e) = expected {
            let vals = get_values(node, &tokens.join("."));
            if !e.iter().all(|e| vals.iter().any(|v| py_eq(v, e))) {
                return false;
            }
            continue;
        }
        match tokens.iter().position(|t| t.ends_with("[]")) {
            None => {
                if !get_values(node, &tokens.join(".")).iter().any(|v| py_eq(v, expected)) {
                    return false;
                }
            }
            Some(i) => groups.entry(tokens[..=i].to_vec()).or_default().push((tokens.clone(), *expected)),
        }
    }
    groups.iter().all(|(prefix, group)| {
        let i = prefix.len() - 1;
        let key = prefix[i].strip_suffix("[]").unwrap_or(prefix[i]);
        let rel: Vec<(Vec<&str>, &Value)> = group.iter().map(|(t, e)| (t[i + 1..].to_vec(), *e)).collect();
        array_candidates(node, &prefix[..i], key).iter().any(|c| match_where(c, &rel))
    })
}

/// `line_matches`.
pub fn line_matches(line: &Value, sub: &Value) -> bool {
    let signal_ok = match sub.get("signal") {
        Some(Value::Array(a)) if !a.is_empty() => a.contains(line.get("signal").unwrap_or(&Value::Null)),
        Some(s @ Value::String(x)) if !x.is_empty() => line.get("signal") == Some(s),
        _ => true,
    };
    if !signal_ok {
        return false;
    }
    for key in ["type", "kind"] {
        if let Some(want) = sub.get(key)
            && line.get(key).unwrap_or(&Value::Null) != want
        {
            return false;
        }
    }
    let Some(w) = sub.get("where").and_then(Value::as_object).filter(|w| !w.is_empty()) else { return true };
    let preds: Vec<(Vec<&str>, &Value)> = w.iter().map(|(p, e)| (p.split('.').collect(), e)).collect();
    match_where(line, &preds)
}

fn select<'a>(trace: &'a [Value], sub: &Value) -> Vec<&'a Value> {
    trace.iter().filter(|l| line_matches(l, sub)).collect()
}

/// `has_path`: every part present and the value not null.
fn has_path(obj: &Value, path: &str) -> bool {
    let mut cur = obj;
    for part in path.split('.') {
        match cur.get(part) {
            Some(v) if cur.is_object() => cur = v,
            _ => return false,
        }
    }
    !cur.is_null()
}

/// The outcome of one check.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Pass(String),
    Fail(String),
    Skip(String),
}

impl Outcome {
    pub const fn passed(&self) -> bool {
        matches!(self, Self::Pass(_))
    }

    pub fn detail(&self) -> &str {
        match self {
            Self::Pass(d) | Self::Fail(d) | Self::Skip(d) => d,
        }
    }
}

/// Why a check cannot be evaluated from a replay of the core (G3: it needs the real server, a real
/// desktop or the media path), if it cannot.
pub fn g3_reason(check: &Value) -> Option<&'static str> {
    let sel = check.get("selector").unwrap_or(check);
    if sel.get("trace").and_then(Value::as_str) == Some("server") && sel["signal"] == "server_meta" {
        if sel["kind"] == "dc_in_binary_summary" {
            return Some(
                "counts the history bytes the server received, built from the reference store's content, which no recording carries",
            );
        }
        return Some("a server-side transport or media event (HTTP answer, data channel, first or last audio frame)");
    }
    if check["op"] == "metric" {
        let path = check["path"].as_str().unwrap_or_default();
        let head = path.split('.').next().unwrap_or_default();
        return match head {
            "app_log" => Some("reads the target app's own log on a real desktop"),
            "audio_rtp" | "audio_decoded" | "video_rtp" => Some("measures the media path (RTP, decoded audio), not the core"),
            "summary_ok" => Some("the recorder's own verdict on its run"),
            _ => None,
        };
    }
    let w = sel.get("where").and_then(Value::as_object);
    if sel["kind"] == "inspect_frame" && w.is_some_and(|w| w.contains_key("data.w") || w.contains_key("data.h")) {
        return Some("checks the real capture's frame size; the fake capture has none");
    }
    None
}

/// `eval_check` over our traces and metrics, with G3 checks skipped.
pub fn eval(check: &Value, traces: Traces<'_>, metrics: &Value) -> Outcome {
    match g3_reason(check) {
        Some(why) => Outcome::Skip(format!("G3: {why}")),
        None => eval_raw(check, traces, metrics),
    }
}

/// `eval_check` exactly as the reference runs it.
pub fn eval_raw(check: &Value, traces: Traces<'_>, metrics: &Value) -> Outcome {
    let sel = check.get("selector").unwrap_or(check);
    let client = traces.client;
    let (ok, detail) = match check["op"].as_str().unwrap_or_default() {
        "count" => count(check, traces.get(sel["trace"].as_str().unwrap_or("client")), sel),
        "fields" => fields(check, traces.get(sel["trace"].as_str().unwrap_or("client")), sel),
        "ordered" => ordered(check, traces.get(check["trace"].as_str().unwrap_or("client"))),
        "metric" => metric(check, metrics),
        "ack_links" => ack_links(check, client),
        "command_status_by_type" => status_by_type(check, client),
        "no_errors" => no_errors(check, client),
        op => (false, format!("unknown check kind {op}")),
    };
    if ok { Outcome::Pass(detail) } else { Outcome::Fail(detail) }
}

/// Python's truth value of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// A number as Python compares it: `bool` is an `int`.
fn py_num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}

fn bound(check: &Value, key: &str, n: f64, cmp: fn(f64, f64) -> bool) -> bool {
    check.get(key).is_none_or(|m| py_num(m).is_some_and(|m| cmp(n, m)))
}

fn count(check: &Value, trace: &[Value], sel: &Value) -> (bool, String) {
    let n = select(trace, sel).len();
    let x = n as f64;
    let ok = bound(check, "min", x, |n, m| n >= m)
        && bound(check, "max", x, |n, m| n <= m)
        && check.get("equals").is_none_or(|e| py_eq(&json!(n), e));
    (ok, format!("n={n}"))
}

fn fields(check: &Value, trace: &[Value], sel: &Value) -> (bool, String) {
    let matched = select(trace, sel);
    let mut missing: Vec<String> = Vec::new();
    for l in &matched {
        for f in check["fields"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if !has_path(l, f) {
                missing.push(f.to_owned());
            }
        }
    }
    missing.sort();
    missing.dedup();
    let ok = matched.len() as u64 >= check["min_match"].as_u64().unwrap_or(1) && missing.is_empty();
    let shown: Vec<String> = missing.iter().take(4).map(|m| py_str_repr(m)).collect();
    (ok, format!("matched={} missing=[{}]", matched.len(), shown.join(", ")))
}

fn ordered(check: &Value, trace: &[Value]) -> (bool, String) {
    let steps = check["steps"].as_array().cloned().unwrap_or_default();
    let mut pos = 0;
    for (k, step) in steps.iter().enumerate() {
        let Some(i) = trace.iter().skip(pos).position(|l| line_matches(l, step)) else {
            let shown = check[STEPS_REPR][k].as_str().map_or_else(|| py_repr(step), str::to_owned);
            return (false, format!("missing ordered step {shown}"));
        };
        pos += i + 1;
    }
    (true, format!("ordered {} steps", steps.len()))
}

fn metric(check: &Value, metrics: &Value) -> (bool, String) {
    let path = check["path"].as_str().unwrap_or_default();
    let mut cur = metrics;
    for part in path.split('.') {
        match cur.get(part) {
            Some(v) if cur.is_object() => cur = v,
            _ => return (false, format!("metric missing {path}")),
        }
    }
    // `isinstance(cur, (int, float))` holds for a bool too.
    let n = py_num(cur);
    let mut ok = check.get("min").is_none_or(|m| n.zip(py_num(m)).is_some_and(|(c, m)| c >= m))
        && check.get("max").is_none_or(|m| n.zip(py_num(m)).is_some_and(|(c, m)| c <= m))
        && check.get("equals").is_none_or(|e| py_eq(cur, e));
    if truthy(&check["fraction_equal"]) {
        let text = py_str(cur);
        let frac = text.split_once('/').and_then(|(a, b)| Some((a.trim().parse::<i64>().ok()?, b.trim().parse::<i64>().ok()?)));
        ok &= frac.is_some_and(|(a, b)| a == b && b > 0);
    }
    (ok, format!("{path}={}", py_str(cur)))
}

/// Python's `str` of a JSON value, as the reference writes it into a detail.
fn py_str(v: &Value) -> String {
    Py::from(v).str()
}

fn ack_links(check: &Value, trace: &[Value]) -> (bool, String) {
    let sel = |ty: &str, sig: &str| select(trace, &json!({"signal": sig, "type": ty}));
    let (mut updates, mut acks) = (sel("memory.update", "client_in"), sel("memory.updated", "client_out"));
    if let Some(close) = sel("session.close", "client_out").iter().map(|c| c["dt_ms"].as_f64().unwrap_or(1e18)).reduce(f64::min) {
        updates.retain(|u| u["dt_ms"].as_f64().unwrap_or(0.0) <= close);
        acks.retain(|a| a["dt_ms"].as_f64().unwrap_or(0.0) <= close);
    }
    // An inline update carries its id and base; a chunked one counts once, at its last chunk.
    let mut expected: Vec<(Value, Option<u64>)> = Vec::new();
    for u in &updates {
        let d = &u["data"];
        if d["update"].is_object() {
            expected.push((d["update"]["update_id"].clone(), d["update"]["base_revision"].as_u64()));
        } else if let (Some(i), Some(n)) = (d["chunk"]["index"].as_i64(), d["chunk"]["count"].as_i64())
            && i == n - 1
        {
            expected.push((d["chunk"]["update_id"].clone(), None));
        }
    }
    let mut by_uid: Vec<(Value, Vec<&Value>)> = Vec::new();
    for a in &acks {
        let uid = a["data"]["update_id"].clone();
        match by_uid.iter_mut().find(|(u, _)| *u == uid) {
            Some((_, v)) => v.push(&a["data"]),
            None => by_uid.push((uid, vec![&a["data"]])),
        }
    }
    let (mut matched, mut bad, mut dup) = (0u64, Vec::new(), Vec::new());
    for (uid, base) in &expected {
        let Some(i) = by_uid.iter().position(|(u, _)| u == uid) else {
            bad.push(uid.clone());
            continue;
        };
        let (_, cand) = by_uid.remove(i);
        let good = cand.iter().any(|a| a["outcome"] == "committed" && base.is_none_or(|b| a["revision"].as_u64() == Some(b + 1)));
        matched += u64::from(good);
        if cand.len() != 1 {
            dup.push(uid.clone());
            bad.push(uid.clone());
        } else if !good {
            bad.push(uid.clone());
        }
    }
    let extra: Vec<Value> = by_uid.into_iter().map(|(u, _)| u).collect();
    let all = check.get("all").is_none_or(truthy);
    let ok = matched >= check["min_updates"].as_u64().unwrap_or(1) && (!all || (bad.is_empty() && extra.is_empty()));
    // Python's `str` of the first four of a list: `['upd:43']`.
    let four = |v: &[Value]| py_repr(&Value::Array(v.iter().take(4).cloned().collect()));
    let detail = format!(
        "updates={} matched={matched} acks={} bad={} extra={} dup={}",
        expected.len(),
        acks.len(),
        four(&bad),
        four(&extra),
        four(&dup)
    );
    (ok, detail)
}

/// `command_status_by_type`'s `type:status` counts, in first-seen order (a Python dict).
pub fn status_counts(trace: &[Value]) -> Vec<(String, u64)> {
    let mut ty: BTreeMap<String, String> = BTreeMap::new();
    for l in select(trace, &json!({"signal": "client_in", "type": "computer.commands"})) {
        for u in l["data"]["updates"].as_array().into_iter().flatten().filter(|u| u["op"] == "ready") {
            let t = u["command"]["type"].as_str().unwrap_or("<unknown>").to_owned();
            ty.insert(u["command_id"].to_string(), t);
        }
    }
    let mut counts: Vec<(String, u64)> = Vec::new();
    for l in select(trace, &json!({"signal": "client_out", "type": "computer.command.results"})) {
        for r in l["data"]["results"].as_array().into_iter().flatten() {
            let t = ty.get(&r["command_id"].to_string()).map_or("<unknown>", String::as_str);
            let key = format!("{t}:{}", r["status"].as_str().unwrap_or("None"));
            match counts.iter_mut().find(|(k, _)| *k == key) {
                Some((_, n)) => *n += 1,
                None => counts.push((key, 1)),
            }
        }
    }
    counts
}

fn status_by_type(check: &Value, trace: &[Value]) -> (bool, String) {
    let counts = status_counts(trace);
    let get = |k: &str| counts.iter().find(|(c, _)| c == k).map_or(0, |(_, n)| *n);
    let expect = check["expect"].as_object().cloned().unwrap_or_default();
    let ok = expect.iter().all(|(k, v)| v.as_u64() == Some(get(k))) && counts.iter().all(|(k, _)| expect.contains_key(k));
    let dict: Vec<String> = counts.iter().map(|(k, n)| format!("{}: {n}", py_str_repr(k))).collect();
    (ok, format!("counts={{{}}}", dict.join(", ")))
}

fn no_errors(check: &Value, trace: &[Value]) -> (bool, String) {
    let inbound = select(trace, &json!({"signal": "client_in", "type": "error"})).len();
    let out = select(trace, &json!({"signal": "client_out", "type": "client.error"}));
    let logs = trace
        .iter()
        .filter(|l| l["signal"] == "client_log" && matches!(l["kind"].as_str(), Some("handler_error" | "bridge_write_error")))
        .count();
    // The reference pairs a `command_failed` client.error with a failed invalid-command result.
    let mut failed_invalid: Vec<&Value> = Vec::new();
    for l in select(trace, &json!({"signal": "client_out", "type": "computer.command.results"})) {
        for r in l["data"]["results"].as_array().into_iter().flatten() {
            if r["status"] == "failed" && matches!(r["code"].as_str(), Some("invalid_command" | "unsupported_command")) {
                failed_invalid.push(&r["command_id"]);
            }
        }
    }
    let allowed: Vec<&Value> = check["allow_client_error_codes"].as_array().map_or_else(Vec::new, |a| a.iter().collect());
    let (mut paired, mut unpaired) = (0, 0);
    for l in out {
        let d = &l["data"];
        if allowed.contains(&&d["code"]) {
            continue;
        }
        if d["code"] == "command_failed" && !d["command_id"].is_null() && failed_invalid.contains(&&d["command_id"]) {
            paired += 1;
        } else {
            unpaired += 1;
        }
    }
    let n = inbound + unpaired + logs;
    let ok = n as u64 <= check["max"].as_u64().unwrap_or(0);
    (ok, format!("errors={n} inbound={inbound} client_error={unpaired} logs={logs} paired_command_errors={paired}"))
}
