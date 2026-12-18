//! The performance panel under the droid (`assets/perfpanel.js`) on the real page from the real
//! page server, in headless Chrome or Edge: no panel without a frame's `perf` (the setting off, or
//! no call open); with one, a dark card at the bottom of the window under the character, as wide as
//! the input line, which moves up above it, with the whole-call figures, dashes for what the call
//! has not given yet, and the footer's counts and split; hidden again when a frame has none.
//!
//! With `PORTOS_SCREENSHOTS` set, it saves the window with the panel (`perf-panel-360x480`). With no
//! browser, the test fails in CI (`CI` set) and is skipped elsewhere.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::{Duration, Instant};

use portos_agent::avatar::{AvatarServer, Frame, Line};
use portos_agent::wifedive::perf::Panel;
use portos_testkit::browser::{self, Browser, Cdp};
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// The window's `ipc`, which the page's input line talks to.
const IPC: &str = "window.ipc = { postMessage: () => {} };";

/// Waits until `expression` is true in the page, or fails after 15 s.
fn until(page: &mut Cdp, what: &str, expression: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while page.eval(expression).unwrap() != json!(true) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A wifedive frame in an open call, with `perf` when given.
fn call(perf: Option<Panel>) -> Frame {
    Frame {
        state: "listening".into(),
        sounds: true,
        session: Some("wifedive-1".into()),
        call: Some("listening"),
        line: Some(Line::default()),
        perf,
        ..Frame::default()
    }
}

/// Where the line, the panel and the window are, in CSS pixels.
fn layout(page: &mut Cdp) -> Value {
    page.eval(
        "(() => { const r = (id) => { const e = document.getElementById(id); if (!e || e.hidden) return null; const b = e.getBoundingClientRect(); \
         return {l: b.left, r: b.right, t: b.top, b: b.bottom}; }; \
         return {w: innerWidth, h: innerHeight, line: r('line'), perf: r('perf')}; })()",
    )
    .unwrap()
}

fn text(page: &mut Cdp, selector: &str) -> String {
    page.eval(&format!("document.querySelector('{selector}').textContent")).unwrap().as_str().unwrap().to_owned()
}

#[test]
fn the_panel_shows_under_the_droid_only_with_perf() {
    let Some(exe) = browser::find_or_skip("the_panel_shows_under_the_droid_only_with_perf") else { return };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (tx, _rx) = mpsc::channel(16);
    let server = runtime.block_on(AvatarServer::start(0, None, None, None, tx)).unwrap();
    server.publish(call(None));
    let dir = tempfile::tempdir().unwrap();
    let browser = Browser::launch(&exe, &dir.path().join("profile"), &dir.path().join("browser.log"), &[]);
    let mut page = browser.page();
    page.call("Emulation.setDeviceMetricsOverride", json!({"width": 360, "height": 480, "deviceScaleFactor": 1, "mobile": false})).unwrap();
    page.open_with(IPC, &server.url()).unwrap();
    until(&mut page, "the line", "!!document.getElementById('line') && !!window.DroidPerfPanel");
    let before = layout(&mut page);
    assert_eq!(before["perf"], Value::Null, "no panel with the setting off: {before}");
    assert_eq!(page.eval("document.body.classList.contains('has-perf')").unwrap(), json!(false));

    // On, early in the call: the card, with dashes for what has not come yet.
    server.publish(call(Some(Panel { elapsed_ms: Some(4_000), clicks: Some(0), actions: Some(0), ..Panel::default() })));
    until(&mut page, "the panel", "!!document.getElementById('perf') && !document.getElementById('perf').hidden");
    assert_eq!(text(&mut page, ".perf-clock"), "Live \u{b7} 0:04");
    assert_eq!(text(&mut page, ".perf-figures"), "Clicks/s\u{2014}Clicks/min\u{2014}Avg. reaction\u{2014}ms");
    assert_eq!(text(&mut page, ".perf-foot"), "0 clicks \u{b7} 0 actions \u{b7} agent \u{2014} \u{b7} us \u{2014}");

    // The numbers, as the owner's mockup has them.
    let panel = Panel {
        elapsed_ms: Some(65_000),
        clicks: Some(130),
        actions: Some(200),
        clicks_per_sec: Some(2.0),
        clicks_per_min: Some(120),
        reaction_ms: Some(484),
        agent_ms: Some(410),
        us_ms: Some(74),
    };
    server.publish(call(Some(panel)));
    until(&mut page, "the numbers", "document.querySelector('.perf-figures').textContent.includes('2.00')");
    assert_eq!(text(&mut page, ".perf-head"), "Live \u{b7} 1:05Performance");
    assert_eq!(text(&mut page, ".perf-figures"), "Clicks/s2.00Clicks/min120Avg. reaction484ms");
    assert_eq!(text(&mut page, ".perf-foot"), "130 clicks \u{b7} 200 actions \u{b7} agent 410 ms \u{b7} us 74 ms");

    // Below the character and the line, inside the window, as wide as the line.
    page.eval("document.getAnimations().forEach((a) => a.finish()); true").unwrap();
    let at = layout(&mut page);
    let px = |v: &Value| v.as_f64().unwrap();
    let (line, perf) = (&at["line"], &at["perf"]);
    assert!(px(&perf["t"]) >= px(&line["b"]), "the panel is under the line: {at}");
    assert!(px(&perf["b"]) <= px(&at["h"]), "inside the window: {at}");
    assert!((px(&perf["l"]) - px(&line["l"])).abs() < 1.0 && (px(&perf["r"]) - px(&line["r"])).abs() < 1.0, "as wide as the line: {at}");
    assert!((px(&perf["l"]) - (px(&at["w"]) - px(&perf["r"]))).abs() < 1.0, "centred: {at}");
    assert!(px(&line["b"]) < px(&before["line"]["b"]), "the line moved up above it: {at}");
    let style = page.eval("getComputedStyle(document.getElementById('perf')).backgroundColor").unwrap();
    assert_eq!(style, json!("rgba(9, 9, 11, 0.8)"), "the droid's dark surface, not the brand yellow");
    browser::screenshot(&mut page, "perf-panel-360x480", None);

    // Off again (or the call over): hidden, and the line back in its place.
    server.publish(call(None));
    until(&mut page, "the panel hidden", "document.getElementById('perf').hidden");
    let after = layout(&mut page);
    assert_eq!(after["perf"], Value::Null);
    assert_eq!(after["line"], before["line"], "the line is back: {after}");
    drop(page);
    drop(server);
    runtime.shutdown_timeout(Duration::from_secs(5));
}
