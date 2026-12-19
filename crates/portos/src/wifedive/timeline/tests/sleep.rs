//! A server-requested sleep (`waits.sleep_ns`) is the server's time: out of our stages, our whole and
//! Us, into Server (agent), and its own row and JSON part. The other waits stay ours.

use serde_json::{Value, json};

use super::super::breakdown::{self, Breakdowns};
use super::super::model::Model;
use super::super::stats::page;
use super::super::{render, report, stats, summary};
use super::{MS, three_clicks, v1_click, values};

/// [`three_clicks`] where each click waited out `sleep_ms` of server-requested sleep and 5 ms behind an
/// earlier command of ours, and queued (2 ms) behind a command of kind `behind`.
fn sleepy_clicks(behind: &str, sleep_ms: u64) -> Vec<Value> {
    let mut rows = three_clicks();
    for row in rows.iter_mut().filter(|r| r["data"]["kind"] == "click") {
        row["data"]["waited_for"]["kind"] = json!(behind);
        row["data"]["waits"] = json!({"outbox_ns": MS, "in_flight_ns": 5 * MS, "quiet_ns": MS, "sleep_ns": sleep_ms * MS});
    }
    rows
}

fn of(rows: Vec<Value>) -> Breakdowns {
    breakdown::breakdowns(&Model::read(rows))
}

#[test]
fn a_sleep_the_action_queued_behind_leaves_the_queue_then_dispatch_and_our_whole() {
    let b = of(sleepy_clicks("sleep", 3));
    let click = &b.client[0];
    let stages = values(click, |s| s.max);
    // Queued 2 → 0, dispatch 4 → 3: the 3 ms are the server's.
    assert_eq!(stages, [1.0, 0.0, 3.0, 2.0, 11.0, 10.0, 3.0, 7.0, 4.0, 2.0].map(Some));
    let sleep = click.sleep.as_ref().unwrap();
    assert_eq!((sleep.name, sleep.n, sleep.spread.map(|s| (s.avg, s.max))), (breakdown::SLEEP, 3, Some((3.0, 3.0))));
    assert_eq!(click.whole.spread.map(|s| s.max), Some(43.0), "received → sent less the sleep");
    assert_eq!(stages.iter().flatten().sum::<f64>(), 43.0, "the stages still tile our whole");
    // Our outbox, our earlier command and the quiet guard are ours: nothing else moved.
    let owner = &b.owner[0];
    assert_eq!(owner.parts.iter().map(|p| p.name).collect::<Vec<_>>(), breakdown::OWNERS);
    assert_eq!(values(owner, |s| s.avg), [Some(33.0), Some(10.0), Some(31.0), Some(326.0)], "3 ms from Us to Server (agent)");
    assert_eq!(owner.whole.spread.map(|s| s.avg), Some(400.0), "the cycle is the same length");
    assert_eq!(owner.sleep.as_ref().and_then(|p| p.spread).map(|s| s.avg), Some(3.0));
    let mv = &b.client[1];
    assert_eq!(mv.sleep.as_ref().map(|p| p.n), Some(0), "the moves' rows say nothing of sleeps");
}

#[test]
fn a_sleep_behind_another_command_or_longer_than_the_waits_comes_out_of_what_holds_it() {
    let click = &of(sleepy_clicks("move", 3)).client[0];
    assert_eq!(values(click, |s| s.max)[..3], [Some(1.0), Some(2.0), Some(1.0)], "queued behind a move: dispatch 4 → 1");
    let click = &of(sleepy_clicks("sleep", 10)).client[0];
    assert_eq!(values(click, |s| s.max)[..3], [Some(1.0), Some(0.0), Some(0.0)], "never below 0");
    assert_eq!(click.sleep.as_ref().and_then(|p| p.spread).map(|s| s.max), Some(6.0), "only what the queue and dispatch held");
    assert_eq!(click.whole.spread.map(|s| s.max), Some(40.0));
}

#[test]
fn a_wait_command_counts_as_a_sleep() {
    // `computer.wait` (until a timestamp) is the same scheduler state as `computer.sleep`.
    let wait = of(sleepy_clicks("wait", 3));
    let sleep = of(sleepy_clicks("sleep", 3));
    assert_eq!(values(&wait.client[0], |s| s.max), values(&sleep.client[0], |s| s.max), "out of the queue first");
    assert_eq!(values(&wait.client[0], |s| s.max)[..3], [Some(1.0), Some(0.0), Some(3.0)]);
    assert_eq!(values(&wait.owner[0], |s| s.avg), values(&sleep.owner[0], |s| s.avg));
}

#[test]
fn an_older_row_takes_its_sleep_from_decoded_to_selected() {
    let mut rows = vec![super::origin()];
    for s in [1000, 2000, 3000] {
        let mut click = v1_click(s, 40);
        click["data"]["waits"] = json!({"sleep_ns": MS});
        rows.push(click);
    }
    let click = &of(rows).client[0];
    assert_eq!(values(click, |s| s.max)[..3], [Some(1.0), Some(0.0), Some(3.0)], "the queue held it, not dispatch");
    assert_eq!(click.whole.spread.map(|s| s.max), Some(39.0));
}

#[test]
fn the_json_has_every_part_under_a_stable_key_with_the_sleep_and_the_build() {
    let mut rows = sleepy_clicks("sleep", 3);
    let client =
        json!({"version": "0.8.2", "sha": "3b84efb", "dirty": false, "built_unix": 1_797_693_826, "built_utc": "2026-12-19 15:23 UTC"});
    rows.insert(
        1,
        json!({"signal": "client_log", "type": "signalling", "dt_ns": 0, "data": {"offer_ns": 1, "attempts": [], "client": client}}),
    );
    let build = summary::build(&rows);
    let model = Model::read(rows);
    let j = summary::json(&model, build, &breakdown::breakdowns(&model));
    assert_eq!((&j["build"], &j["actions"]), (&client, &json!(6)));
    assert!((j["duration_ms"].as_f64().unwrap() - model.end).abs() < 0.001, "{j}");
    let owner = &j["breakdowns"]["owner"][0];
    assert_eq!((&owner["kind"], &owner["actions"]), (&json!("click"), &json!(3)));
    let keys: Vec<&str> = owner["parts"].as_array().unwrap().iter().map(|p| p["key"].as_str().unwrap()).collect();
    assert_eq!(keys, summary::OWNER_KEYS);
    assert_eq!(
        owner["parts"][3],
        json!({"key": "server", "name": "Server (agent)", "n": 3, "avg": 326.0, "p50": 326.0, "p90": 426.0, "p99": 426.0, "max": 426.0})
    );
    assert_eq!((&owner["server_sleep"]["avg"], &owner["whole"]["n"]), (&json!(3.0), &json!(3)));
    assert_eq!(owner["basis"]["app_specific"], 3);
    let client_chart = &j["breakdowns"]["client"][0];
    assert_eq!(client_chart["parts"].as_array().unwrap().len(), 10, "no combined stage in a version 3 recording");
    assert_eq!((&client_chart["parts"][1]["key"], &client_chart["parts"][1]["max"]), (&json!("queued"), &json!(0.0)));
    assert_eq!((&client_chart["server_sleep"]["n"], &client_chart["whole"]["max"]), (&json!(3), &json!(43.0)));
    // Moves show no change, so no cycle: counted, with no statistics.
    let mv = &j["breakdowns"]["owner"][1];
    assert_eq!((&mv["kind"], &mv["parts"][0]["n"], &mv["parts"][0]["avg"]), (&json!("move"), &json!(0), &Value::Null));
    assert_eq!(mv["excluded"], json!([]));
    assert_eq!(summary::build(&[]), Value::Null, "an older recording has no build");
}

#[test]
fn the_page_lists_the_sleep_as_the_servers_and_not_in_our_bars() {
    let model = Model::read(sleepy_clicks("sleep", 3));
    let html = render(&page(&model, "call"), &report::html(&stats::tables(&model)));
    let owner = html.split_once(r#"id="owner-chart""#).unwrap().1.split_once(r#"id="client-chart""#).unwrap().0;
    assert!(owner.contains(r#"<tr class="sleep"><td>server-requested sleep (of Server (agent))</td><td>3</td><td>3.0</td>"#), "{owner}");
    assert!(owner.contains("<b>Server (agent)</b>: next command − frame sent − network, plus any server-requested sleep"));
    let client = html.split_once(r#"id="client-chart""#).unwrap().1;
    assert!(client.contains("<td>server-requested sleep (the server's time: not stacked, not in the whole)</td><td>3</td>"), "{client}");
    assert!(!client.contains(r#"data-tip="Average · server-requested sleep"#), "not a segment");
    assert!(client.contains("43.0 ms · whole 43.0 ms"));
    // Without `waits` there is no sleep row.
    let plain = report::html(&stats::tables(&Model::read(three_clicks())));
    assert!(!plain.contains(r#"<tr class="sleep">"#));
}
