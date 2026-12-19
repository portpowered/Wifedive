//! The Call timings window's page with a stand-in for the window's native IPC: it lists the
//! recordings, lays out the numbers `portos wifedive timeline --json` gives (the tray adds none), and
//! asks the tray by recording name.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use portos_testkit::browser::{self, Browser, Cdp};
use portos_tray::agents::Agents;
use portos_tray::page;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Files(Agents);

impl common::Respond for Files {
    fn respond(&self, stream: std::net::TcpStream) {
        common::answer(stream, &self.0, |_| Value::Null);
    }
}

const IPC: &str = "window.actions = []; window.ipc = {postMessage: cmd => actions.push(cmd)};";
const OLD: &str = "001797568942.346940300Z";
const NOW: &str = "001797693826.000000000Z";

#[test]
fn it_opens_with_the_shared_port_os_styles_and_no_colours_of_its_own() {
    let agents = Agents::new(None);
    let html = String::from_utf8(page::serve("/timings.html", &agents).body.into_owned()).unwrap();
    let sheets: Vec<&str> = html.split("rel=\"stylesheet\" href=\"").skip(1).map(|s| s.split('"').next().unwrap()).collect();
    assert_eq!(sheets, ["fonts.css", "tokens.css", "type.css", "error-card.css"]);
    assert_eq!(page::serve("/timings.js", &agents).status, 200);
    assert!(html.contains("<title>Call timings</title>") && html.contains("var(--color-chart-1)"));
    assert!(!html.contains(": #"), "no hard-coded colours: dark and light come from the tokens");
}

fn part(key: &str, name: &str, n: u64, stats: Option<[f64; 5]>) -> Value {
    let s = |i: usize| stats.map(|v| v[i]);
    json!({"key": key, "name": name, "n": n, "avg": s(0), "p50": s(1), "p90": s(2), "p99": s(3), "max": s(4)})
}

/// The shape `portos wifedive timeline --json` prints, less its path.
fn timeline() -> Value {
    let basis = json!({"app_specific": 3, "any_composite": 0, "no_record": 0, "none_found": 0, "after_next": 0});
    let owner = |kind: &str, actions: u64, recorded: bool| {
        let n = if recorded { 3 } else { 0 };
        let st = |v: [f64; 5]| recorded.then_some(v);
        json!({"kind": kind, "actions": actions, "basis": basis, "invalid": 0,
            "excluded": if recorded { json!([{"reason": "no later command", "n": 1}]) } else { json!([]) },
            "parts": [part("us", "Us (client)", n, st([33.0, 33.0, 33.0, 33.0, 33.0])), part("app_os", "App / OS", n, st([10.0; 5])),
                      part("network", "Network (ICE round trip)", n, st([31.0; 5])),
                      part("server", "Server (agent)", n, st([326.0, 326.0, 426.0, 426.0, 426.0]))],
            "server_sleep": part("server_sleep", "server-requested sleep", n, st([3.0; 5])),
            "whole": part("whole", "measured whole", n, st([400.0, 400.0, 500.0, 500.0, 500.0]))})
    };
    let client = |kind: &str, actions: u64| {
        json!({"kind": kind, "actions": actions, "basis": basis, "invalid": 0, "excluded": [],
            "parts": [part("decode", "decode", 3, Some([1.0; 5])), part("queued", "queued behind earlier command", 3, Some([0.0; 5])),
                      part("dispatch", "dispatch → button down", 2, None)],
            "server_sleep": part("server_sleep", "server-requested sleep", 3, Some([3.0; 5])),
            "whole": part("whole", "measured whole", 3, Some([43.0; 5]))})
    };
    json!({"actions": 6, "acks": 0, "legacy": false, "duration_ms": 125_000.0,
        "build": {"version": "0.8.2", "sha": "3b84efb", "dirty": true, "built_unix": 1_797_693_826, "built_utc": "2026-12-19 15:23 UTC"},
        "breakdowns": {"owner": [owner("click", 3, true), owner("move", 3, false)], "client": [client("click", 3), client("move", 3)]}})
}

fn text(page: &mut Cdp, selector: &str) -> Value {
    page.eval(&format!("[...document.querySelectorAll({selector:?})].filter(e => e.getClientRects().length).map(e => e.textContent)"))
        .unwrap()
}

#[test]
fn it_lists_the_calls_and_lays_out_one_calls_numbers_by_owner_and_stage() {
    let Some(exe) = browser::find_or_skip("it_lists_the_calls_and_lays_out_one_calls_numbers_by_owner_and_stage") else { return };
    let temp = tempfile::tempdir().unwrap();
    let server = common::Server::start(Arc::new(Files(Agents::new(None))));
    let browser = Browser::launch(&exe, &temp.path().join("profile"), &temp.path().join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with(IPC, &format!("http://127.0.0.1:{}/timings.html", server.port)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while page.eval("typeof portosTimings === 'function'").ok() != Some(Value::Bool(true)) {
        assert!(Instant::now() < deadline, "the timings page did not load");
    }
    assert_eq!(page.eval("actions").unwrap(), json!(["load"]));
    let list = json!({"recordings": [{"name": NOW, "start_unix": 1_797_693_826.0, "in_progress": true},
                                     {"name": OLD, "start_unix": 1_797_568_942.3, "in_progress": false}]});
    page.eval(&format!("portosTimings({list}); true")).unwrap();
    let rows = text(&mut page, "#calls tbody tr td:nth-child(2)");
    assert_eq!(rows, json!(["recording now", "…"]), "the newest is still being recorded; the other is being worked out");
    assert_eq!(text(&mut page, "#call-state"), json!(["Working out timings…"]), "the newest finished call is shown first");
    assert_eq!(page.eval("actions").unwrap(), json!(["load"]), "the tray works the newest out first without being asked");

    let call = json!({"call": {"name": OLD, "status": "ready", "timeline": timeline()}});
    page.eval(&format!("portosTimings({call}); true")).unwrap();
    assert_eq!(
        text(&mut page, "#calls tbody tr[aria-selected=true] td").as_array().unwrap()[1..],
        [json!("2:05"), json!("6"), json!("0.8.2 · 3b84efb+dirty")]
    );
    assert_eq!(
        page.eval("[...document.querySelectorAll('#kind option')].map(o => o.textContent)").unwrap(),
        json!(["click (3 actions)", "move (3 actions)"])
    );
    let owner = text(&mut page, "#owner-table tbody tr");
    assert_eq!(owner.as_array().unwrap().len(), 6, "four owners, the sleep and the whole: {owner}");
    assert_eq!(owner[3], "Server (agent)3326.0326.0426.0426.0426.0");
    assert_eq!(owner[4], "of which server-requested sleep33.03.03.03.03.0");
    assert_eq!(page.eval("document.querySelectorAll('#owner-bar span').length").unwrap(), 4);
    assert_eq!(page.eval("document.querySelector('#owner-bar span:last-child').style.flexGrow").unwrap(), "326");
    assert_eq!(text(&mut page, "#owner-excluded"), json!(["Excluded: 1 no later command."]));
    let stages = text(&mut page, "#stages-table tbody tr");
    assert_eq!(stages[2], "dispatch → button down2under 3 samples", "counted, never zero-filled");
    assert_eq!(stages[3], "server-requested sleep (the server's time)33.03.03.03.03.0");
    assert_eq!(page.eval("document.querySelectorAll('#stages-bar span').length").unwrap(), 2, "the sleep is not stacked");
    assert!(text(&mut page, "#stages-legend span").to_string().contains("dispatch → button down: not recorded"));
    assert_eq!(browser::type_scale_problems(&mut page, ""), Vec::<String>::new());

    page.eval("const k = document.querySelector('#kind'); k.value = 'move'; k.dispatchEvent(new Event('change')); true").unwrap();
    assert_eq!(text(&mut page, "#owner-table tbody tr")[0], "Us (client)0not recorded");
    assert_eq!(page.eval("document.querySelector('#owner-bar').hidden").unwrap(), true);

    let asked = page.eval("actions.length = 0; document.querySelector('#open').click(); actions").unwrap();
    assert_eq!(asked, json!([json!({"cmd": "open", "name": OLD}).to_string()]), "by name, never a path");
    page.eval(&format!("document.querySelector('#calls tbody tr[data-name=\"{NOW}\"]').click(); true")).unwrap();
    assert_eq!(text(&mut page, "#call-state"), json!(["This call is still being recorded. Its timings come once it ends."]));
    assert_eq!(page.eval("[document.querySelector('#open').hidden, actions.length]").unwrap(), json!([true, 1]), "nothing asked of it");

    // The tray's pass said it was still being recorded; after a reload it has ended.
    let still = json!({"call": {"name": NOW, "status": "in_progress"}});
    let ended = json!({"recordings": [{"name": NOW, "start_unix": 1_797_693_826.0, "in_progress": false},
                                      {"name": OLD, "start_unix": 1_797_568_942.3, "in_progress": false}]});
    page.eval(&format!("portosTimings({still}); portosTimings({ended}); actions.length = 0; true")).unwrap();
    assert_eq!(text(&mut page, "#call-state"), json!(["Working out timings…"]), "not read yet, so not blank");
    page.eval(&format!("document.querySelector('#calls tbody tr[data-name=\"{NOW}\"]').click(); true")).unwrap();
    assert_eq!(page.eval("actions").unwrap(), json!([json!({"cmd": "select", "name": NOW}).to_string()]), "asked for, now that it ended");
}

#[test]
fn a_call_whose_timings_failed_says_why_and_tries_again() {
    let Some(exe) = browser::find_or_skip("a_call_whose_timings_failed_says_why_and_tries_again") else { return };
    let temp = tempfile::tempdir().unwrap();
    let server = common::Server::start(Arc::new(Files(Agents::new(None))));
    let browser = Browser::launch(&exe, &temp.path().join("profile"), &temp.path().join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with(IPC, &format!("http://127.0.0.1:{}/timings.html", server.port)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while page.eval("typeof portosTimings === 'function'").ok() != Some(Value::Bool(true)) {
        assert!(Instant::now() < deadline, "the timings page did not load");
    }
    page.eval("portosTimings({recordings: []}); true").unwrap();
    assert_eq!(
        page.eval("[document.querySelector('#none').hidden, document.querySelector('#call').hidden]").unwrap(),
        json!([false, true])
    );
    let list = json!({"recordings": [{"name": OLD, "start_unix": 1_797_568_942.3, "in_progress": false}]});
    let error =
        json!({"reason": "WIFEDIVE_RECORDING_UNREADABLE", "message": "This recording can’t be read: its rows are missing or damaged."});
    let failed = json!({"call": {"name": OLD, "status": "failed", "error": error}});
    page.eval(&format!("portosTimings({list}); portosTimings({failed}); true")).unwrap();
    assert_eq!(
        text(&mut page, "#error-text"),
        json!(["This recording can’t be read: its rows are missing or damaged. (WIFEDIVE_RECORDING_UNREADABLE)"])
    );
    assert_eq!(text(&mut page, "#calls tbody tr td:nth-child(2)"), json!(["couldn't read"]));
    let asked = page.eval("actions.length = 0; document.querySelector('#retry').click(); actions").unwrap();
    assert_eq!(asked, json!([json!({"cmd": "select", "name": OLD}).to_string()]));
    assert_eq!(text(&mut page, "#call-state"), json!(["Working out timings…"]));
}
