//! The golden check evaluator (`support/checks.rs`) on small synthetic traces: every op passes and
//! fails with the detail text the recordings' published verdicts use. The recordings only exercise
//! the passing side (all 282 checks pass on them), so the failing side is pinned here.
#![allow(clippy::disallowed_methods, clippy::unwrap_used)]

#[path = "support/checks.rs"]
mod checks;

use checks::{Outcome, Py, Traces, eval_raw, line_matches, py_repr};
use serde_json::{Value, json};

fn pass(d: &str) -> Outcome {
    Outcome::Pass(d.to_owned())
}

fn fail(d: &str) -> Outcome {
    Outcome::Fail(d.to_owned())
}

fn ev(check: &Value, client: &[Value]) -> Outcome {
    eval_raw(check, Traces { client, server: &[] }, &json!({}))
}

fn line(signal: &str, ty: &str, data: Value) -> Value {
    json!({"dt_ms": 0.0, "signal": signal, "type": ty, "data": data})
}

fn at(dt: f64, mut l: Value) -> Value {
    l["dt_ms"] = json!(dt);
    l
}

// count

#[test]
fn count_bounds_fail_with_the_count() {
    let tr = [line("client_out", "a", json!({})), line("client_out", "a", json!({})), line("client_in", "a", json!({}))];
    let sel = |extra: Value| {
        let mut c = json!({"op": "count", "signal": "client_out", "type": "a"});
        c.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        c
    };
    assert_eq!(ev(&sel(json!({"min": 2})), &tr), pass("n=2"));
    assert_eq!(ev(&sel(json!({"min": 3})), &tr), fail("n=2"));
    assert_eq!(ev(&sel(json!({"max": 1})), &tr), fail("n=2"));
    assert_eq!(ev(&sel(json!({"equals": 1})), &tr), fail("n=2"));
    assert_eq!(ev(&sel(json!({"equals": 2.0})), &tr), pass("n=2"));
    // `True` is 1 in Python.
    assert_eq!(ev(&sel(json!({"min": true})), &tr), pass("n=2"));
}

#[test]
fn count_reads_the_trace_the_selector_names() {
    let server = [line("server_meta", "x", json!({}))];
    let check = json!({"op": "count", "selector": {"trace": "server", "signal": "server_meta"}, "min": 1});
    assert_eq!(eval_raw(&check, Traces { client: &[], server: &server }, &json!({})), pass("n=1"));
    assert_eq!(eval_raw(&check, Traces { client: &server, server: &[] }, &json!({})), fail("n=0"));
}

// fields

#[test]
fn fields_fails_on_a_missing_or_null_field_and_lists_it_as_python_does() {
    let tr = [line("client_out", "a", json!({"x": 1, "y": null})), line("client_out", "a", json!({"x": 2}))];
    let check = |fields: Value| json!({"op": "fields", "signal": "client_out", "type": "a", "fields": fields});
    assert_eq!(ev(&check(json!(["data.x"])), &tr), pass("matched=2 missing=[]"));
    assert_eq!(ev(&check(json!(["data.x", "data.y"])), &tr), fail("matched=2 missing=['data.y']"));
    assert_eq!(ev(&check(json!(["data.z", "data.y", "data.x.q"])), &tr), fail("matched=2 missing=['data.x.q', 'data.y', 'data.z']"));
    assert_eq!(ev(&check(json!(["e", "d", "c", "b", "a"])), &tr), fail("matched=2 missing=['a', 'b', 'c', 'd']"));
}

#[test]
fn fields_fails_below_min_match() {
    let tr = [line("client_out", "a", json!({"x": 1}))];
    let check = json!({"op": "fields", "signal": "client_out", "type": "a", "fields": ["data.x"], "min_match": 2});
    assert_eq!(ev(&check, &tr), fail("matched=1 missing=[]"));
    let none = json!({"op": "fields", "signal": "client_out", "type": "b", "fields": ["data.x"]});
    assert_eq!(ev(&none, &tr), fail("matched=0 missing=[]"));
}

// ordered

#[test]
fn ordered_needs_each_step_after_the_last() {
    let tr = [line("client_out", "a", json!({})), line("client_out", "b", json!({}))];
    let check = |steps: Value| json!({"op": "ordered", "steps": steps});
    let a = json!({"signal": "client_out", "type": "a"});
    let b = json!({"signal": "client_out", "type": "b"});
    assert_eq!(ev(&check(json!([a, b])), &tr), pass("ordered 2 steps"));
    assert_eq!(ev(&check(json!([b, a])), &tr), fail("missing ordered step {'signal': 'client_out', 'type': 'a'}"));
    // One line cannot be two steps.
    assert_eq!(ev(&check(json!([a, a])), &tr), fail("missing ordered step {'signal': 'client_out', 'type': 'a'}"));
}

#[test]
fn ordered_prints_a_manifest_step_in_its_key_order() {
    let text = r#"{"op": "ordered", "steps": [{"signal": "client_log", "kind": "k", "where": {"data.n": 1.5, "data.s": "it's"}}]}"#;
    let py: Py = serde_json::from_str(text).unwrap();
    let mut check: Value = serde_json::from_str(text).unwrap();
    check[checks::STEPS_REPR] = checks::steps_repr(&py).unwrap();
    assert_eq!(
        ev(&check, &[]),
        fail(r#"missing ordered step {'signal': 'client_log', 'kind': 'k', 'where': {'data.n': 1.5, 'data.s': "it's"}}"#)
    );
}

// metric

fn metric(check: &Value, metrics: &Value) -> Outcome {
    eval_raw(check, Traces { client: &[], server: &[] }, metrics)
}

#[test]
fn metric_bounds_and_missing_paths() {
    let m = json!({"lat": {"max_ms": 60.5, "n": 3}, "s": "x"});
    assert_eq!(metric(&json!({"op": "metric", "path": "lat.max_ms", "max": 50}), &m), fail("lat.max_ms=60.5"));
    assert_eq!(metric(&json!({"op": "metric", "path": "lat.max_ms", "min": 60}), &m), pass("lat.max_ms=60.5"));
    assert_eq!(metric(&json!({"op": "metric", "path": "lat.n", "equals": 3.0}), &m), pass("lat.n=3"));
    assert_eq!(metric(&json!({"op": "metric", "path": "lat.n", "equals": 4}), &m), fail("lat.n=3"));
    assert_eq!(metric(&json!({"op": "metric", "path": "lat.p99", "max": 1}), &m), fail("metric missing lat.p99"));
    assert_eq!(metric(&json!({"op": "metric", "path": "s", "min": 0}), &m), fail("s=x"));
    assert_eq!(metric(&json!({"op": "metric", "path": "lat", "min": 0}), &m), fail("lat={'max_ms': 60.5, 'n': 3}"));
}

#[test]
fn metric_takes_a_bool_as_a_number_like_python() {
    let m = json!({"ok": true, "off": false, "none": null});
    assert_eq!(metric(&json!({"op": "metric", "path": "ok", "min": 1}), &m), pass("ok=True"));
    assert_eq!(metric(&json!({"op": "metric", "path": "off", "min": 1}), &m), fail("off=False"));
    assert_eq!(metric(&json!({"op": "metric", "path": "ok", "equals": 1}), &m), pass("ok=True"));
    assert_eq!(metric(&json!({"op": "metric", "path": "none", "max": 1}), &m), fail("none=None"));
}

#[test]
fn metric_fraction_equal() {
    let m = json!({"a": "3/3", "b": "2/3", "c": "0/0", "d": 1, "e": " 4 / 4"});
    let f = |p: &str| metric(&json!({"op": "metric", "path": p, "fraction_equal": true}), &m);
    assert_eq!(f("a"), pass("a=3/3"));
    assert_eq!(f("b"), fail("b=2/3"));
    assert_eq!(f("c"), fail("c=0/0"));
    assert_eq!(f("d"), fail("d=1"));
    assert_eq!(f("e"), pass("e= 4 / 4"));
}

// ack_links

fn update(uid: &str, base: u64) -> Value {
    line("client_in", "memory.update", json!({"update": {"update_id": uid, "base_revision": base}}))
}

fn ack(uid: &str, revision: u64) -> Value {
    line("client_out", "memory.updated", json!({"update_id": uid, "outcome": "committed", "revision": revision}))
}

fn chunk(uid: &str, index: u64, count: u64) -> Value {
    line("client_in", "memory.update", json!({"chunk": {"update_id": uid, "index": index, "count": count}}))
}

#[test]
fn ack_links_pass_and_fail_with_the_reference_detail() {
    let check = json!({"op": "ack_links"});
    assert_eq!(ev(&check, &[update("u1", 5), ack("u1", 6)]), pass("updates=1 matched=1 acks=1 bad=[] extra=[] dup=[]"));
    assert_eq!(ev(&check, &[update("u1", 5), ack("u1", 7)]), fail("updates=1 matched=0 acks=1 bad=['u1'] extra=[] dup=[]"));
    assert_eq!(ev(&check, &[update("u1", 5)]), fail("updates=1 matched=0 acks=0 bad=['u1'] extra=[] dup=[]"));
    assert_eq!(ev(&check, &[update("u1", 5), ack("u1", 6), ack("u9", 1)]), fail("updates=1 matched=1 acks=2 bad=[] extra=['u9'] dup=[]"));
    assert_eq!(
        ev(&check, &[update("u1", 5), ack("u1", 6), ack("u1", 6)]),
        fail("updates=1 matched=1 acks=2 bad=['u1'] extra=[] dup=['u1']")
    );
    let mut rejected = ack("u1", 6);
    rejected["data"]["outcome"] = json!("rejected");
    assert_eq!(ev(&check, &[update("u1", 5), rejected]), fail("updates=1 matched=0 acks=1 bad=['u1'] extra=[] dup=[]"));
}

#[test]
fn ack_links_counts_a_chunked_update_at_its_last_chunk_and_stops_at_the_close() {
    let check = json!({"op": "ack_links"});
    let chunked = [chunk("c1", 0, 2), chunk("c1", 1, 2), ack("c1", 99)];
    assert_eq!(ev(&check, &chunked), pass("updates=1 matched=1 acks=1 bad=[] extra=[] dup=[]"));
    assert_eq!(ev(&check, &chunked[..1]), fail("updates=0 matched=0 acks=0 bad=[] extra=[] dup=[]"));
    let close = at(10.0, line("client_out", "session.close", json!({})));
    let after = [update("u1", 5), ack("u1", 6), close.clone(), at(11.0, update("u2", 6)), at(12.0, ack("u3", 1))];
    assert_eq!(ev(&check, &after), pass("updates=1 matched=1 acks=1 bad=[] extra=[] dup=[]"));
}

#[test]
fn ack_links_min_updates_and_all() {
    let tr = [update("u1", 5), ack("u1", 6), update("u2", 6)];
    assert_eq!(ev(&json!({"op": "ack_links", "all": false}), &tr), pass("updates=2 matched=1 acks=1 bad=['u2'] extra=[] dup=[]"));
    assert_eq!(ev(&json!({"op": "ack_links"}), &tr), fail("updates=2 matched=1 acks=1 bad=['u2'] extra=[] dup=[]"));
    assert_eq!(
        ev(&json!({"op": "ack_links", "all": false, "min_updates": 2}), &tr),
        fail("updates=2 matched=1 acks=1 bad=['u2'] extra=[] dup=[]")
    );
}

// command_status_by_type

fn commands(cmds: &[(&str, &str)]) -> Value {
    let ups: Vec<Value> = cmds.iter().map(|(id, ty)| json!({"op": "ready", "command_id": id, "command": {"type": ty}})).collect();
    line("client_in", "computer.commands", json!({"updates": ups}))
}

fn results(rs: &[(&str, &str)]) -> Value {
    let rs: Vec<Value> = rs.iter().map(|(id, st)| json!({"command_id": id, "status": st})).collect();
    line("client_out", "computer.command.results", json!({"results": rs}))
}

#[test]
fn command_status_by_type_needs_the_exact_counts_and_no_others() {
    let tr = [commands(&[("c1", "computer.move"), ("c2", "computer.click")]), results(&[("c2", "failed"), ("c1", "succeeded")])];
    let detail = "counts={'computer.click:failed': 1, 'computer.move:succeeded': 1}";
    let both = json!({"op": "command_status_by_type", "expect": {"computer.move:succeeded": 1, "computer.click:failed": 1}});
    assert_eq!(ev(&both, &tr), pass(detail));
    let extra = json!({"op": "command_status_by_type", "expect": {"computer.move:succeeded": 1}});
    assert_eq!(ev(&extra, &tr), fail(detail));
    let wrong = json!({"op": "command_status_by_type", "expect": {"computer.move:succeeded": 2, "computer.click:failed": 1}});
    assert_eq!(ev(&wrong, &tr), fail(detail));
    let unknown = [results(&[("c9", "succeeded")])];
    let check = json!({"op": "command_status_by_type", "expect": {}});
    assert_eq!(ev(&check, &unknown), fail("counts={'<unknown>:succeeded': 1}"));
    assert_eq!(ev(&check, &[]), pass("counts={}"));
}

// no_errors

fn client_error(code: &str, id: Option<&str>) -> Value {
    line("client_out", "client.error", json!({"code": code, "command_id": id}))
}

#[test]
fn no_errors_counts_inbound_unpaired_and_logged_errors() {
    let check = json!({"op": "no_errors"});
    let inbound = [line("client_in", "error", json!({}))];
    assert_eq!(ev(&check, &inbound), fail("errors=1 inbound=1 client_error=0 logs=0 paired_command_errors=0"));
    let log = [json!({"dt_ms": 0.0, "signal": "client_log", "kind": "handler_error"})];
    assert_eq!(ev(&check, &log), fail("errors=1 inbound=0 client_error=0 logs=1 paired_command_errors=0"));
    let unpaired = [client_error("command_failed", Some("c1"))];
    assert_eq!(ev(&check, &unpaired), fail("errors=1 inbound=0 client_error=1 logs=0 paired_command_errors=0"));
    assert_eq!(
        ev(&json!({"op": "no_errors", "max": 1}), &unpaired),
        pass("errors=1 inbound=0 client_error=1 logs=0 paired_command_errors=0")
    );
}

#[test]
fn no_errors_pairs_a_command_failed_with_its_invalid_command_and_skips_allowed_codes() {
    let check = json!({"op": "no_errors"});
    let mut failed = results(&[("c1", "failed")]);
    failed["data"]["results"][0]["code"] = json!("invalid_command");
    let paired = [failed.clone(), client_error("command_failed", Some("c1"))];
    assert_eq!(ev(&check, &paired), pass("errors=0 inbound=0 client_error=0 logs=0 paired_command_errors=1"));
    let other = [failed, client_error("command_failed", Some("c2"))];
    assert_eq!(ev(&check, &other), fail("errors=1 inbound=0 client_error=1 logs=0 paired_command_errors=0"));
    let allowed = json!({"op": "no_errors", "allow_client_error_codes": ["busy"]});
    assert_eq!(ev(&allowed, &[client_error("busy", None)]), pass("errors=0 inbound=0 client_error=0 logs=0 paired_command_errors=0"));
}

// line_matches and where

#[test]
fn line_matches_signal_type_and_kind() {
    let l = json!({"signal": "client_log", "kind": "k", "type": "t"});
    assert!(line_matches(&l, &json!({"signal": ["client_in", "client_log"]})));
    assert!(!line_matches(&l, &json!({"signal": ["client_in"]})));
    assert!(!line_matches(&l, &json!({"signal": "client_in"})));
    assert!(line_matches(&l, &json!({"signal": "", "kind": "k"})));
    assert!(!line_matches(&l, &json!({"kind": "j"})));
    assert!(!line_matches(&l, &json!({"type": "u"})));
    assert!(!line_matches(&json!({"signal": "client_log"}), &json!({"type": null, "kind": "k"})));
}

#[test]
fn where_predicates_through_an_array_bind_to_one_element() {
    let l = json!({"data": {"results": [{"id": "a", "status": "failed"}, {"id": "b", "status": "succeeded"}]}});
    let w = |id: &str, st: &str| json!({"where": {"data.results[].id": id, "data.results[].status": st}});
    assert!(line_matches(&l, &w("b", "succeeded")));
    assert!(line_matches(&l, &w("a", "failed")));
    assert!(!line_matches(&l, &w("a", "succeeded")), "id from one element, status from another");
}

#[test]
fn where_nested_arrays_bind_per_level() {
    let l = json!({"data": {"u": [{"cmds": [{"t": "move", "x": 1}]}, {"cmds": [{"t": "click", "x": 2}]}]}});
    let w = |t: &str, x: u64| json!({"where": {"data.u[].cmds[].t": t, "data.u[].cmds[].x": x}});
    assert!(line_matches(&l, &w("click", 2)));
    assert!(!line_matches(&l, &w("click", 1)));
}

#[test]
fn where_lists_nulls_and_numbers_compare_as_python_does() {
    let l = json!({"data": {"ids": ["a", "b"], "x": null, "n": 1, "flag": true}});
    assert!(line_matches(&l, &json!({"where": {"data.ids[]": ["b", "a"]}})), "every expected value somewhere in the list");
    assert!(!line_matches(&l, &json!({"where": {"data.ids[]": ["a", "c"]}})));
    assert!(line_matches(&l, &json!({"where": {"data.ids": ["a", "b"]}})), "a plain key keeps the list whole");
    assert!(!line_matches(&l, &json!({"where": {"data.ids": "a"}})));
    assert!(line_matches(&l, &json!({"where": {"data.x": null}})), "null is a value");
    assert!(!line_matches(&l, &json!({"where": {"data.missing": null}})), "a missing key is not");
    assert!(line_matches(&l, &json!({"where": {"data.n": 1.0}})));
    assert!(line_matches(&l, &json!({"where": {"data.flag": 1}})), "True == 1");
}

// Python repr

#[test]
fn repr_follows_python() {
    assert_eq!(py_repr(&json!(["upd:43", 1, 2.0, true, null])), "['upd:43', 1, 2.0, True, None]");
    assert_eq!(py_repr(&json!("it's")), r#""it's""#);
    assert_eq!(py_repr(&json!("a'b\"c\\")), r#"'a\'b"c\\'"#);
    assert_eq!(py_repr(&json!("l\n")), r"'l\n'");
    for (f, want) in [(1e16, "1e+16"), (1e15, "1000000000000000.0"), (1e-5, "1e-05"), (1e-4, "0.0001"), (-0.0, "-0.0"), (1.5e20, "1.5e+20")]
    {
        assert_eq!(py_repr(&json!(f)), want);
    }
}
