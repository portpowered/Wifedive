//! The droid window's grips and size shortcuts (`assets/resize.js`, which
//! `portos-avatar` adds to the avatar page with the frame, `window.js`) in
//! headless Chrome or Edge, so CI needs no Node: the corner grips scale the
//! window keeping its shape, the bottom handle changes only its height, a
//! press on a grip neither drags the window nor wakes the droid, Ctrl+= /
//! Ctrl+- / Ctrl+0 and Ctrl+scroll scale it, and a character's framing
//! becomes the window's shapes (`tests/window_resize.test.js`). Then a real
//! mouse drag of the bottom-right grip past the window's edge. With no
//! browser, the test fails in CI (`CI` set) and is skipped elsewhere.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::{Duration, Instant};

use portos_testkit::browser::{self, Browser, Cdp};
use serde_json::{Value, json};

const FRAME: &str = include_str!("../assets/window.js");
const RESIZE: &str = include_str!("../assets/resize.js");
const TESTS: &str = include_str!("window_resize.test.js");

/// The avatar page's stage under the grips, and the window's `ipc`, which
/// records what the page sends.
const PAGE: &str = r#"
(() => {
  const stage = document.createElement("div");
  stage.id = "stage";
  stage.style.cssText = "position:fixed;inset:0";
  document.body.appendChild(stage);
  window.__sent = [];
  window.ipc = { postMessage: (m) => window.__sent.push(m) };
  window.fetch = async () => new Response("{}", { status: 200 });
  return true;
})()
"#;

fn mouse(page: &mut Cdp, kind: &str, x: f64, y: f64, buttons: u32) {
    let button = if kind == "mouseMoved" && buttons == 0 { "none" } else { "left" };
    page.call("Input.dispatchMouseEvent", json!({"type": kind, "x": x, "y": y, "button": button, "buttons": buttons, "clickCount": 1}))
        .unwrap();
}

fn sent(page: &mut Cdp) -> Vec<String> {
    let v = page.eval("window.__sent.splice(0)").unwrap();
    v.as_array().unwrap().iter().filter_map(|m| m.as_str().map(str::to_owned)).collect()
}

#[test]
fn window_resize_js() {
    let Some(exe) = browser::find_or_skip("window_resize_js") else { return };
    let dir = tempfile::tempdir().unwrap();
    let browser = Browser::launch(&exe, &dir.path().join("profile"), &dir.path().join("browser.log"), &[]);
    let mut page = browser.page();
    page.call("Emulation.setDeviceMetricsOverride", json!({"width": 360, "height": 480, "deviceScaleFactor": 1, "mobile": false})).unwrap();
    page.eval(PAGE).unwrap();
    page.eval(FRAME).unwrap();
    page.eval(RESIZE).unwrap();
    let failures = page.eval(TESTS).unwrap();
    let failures: Vec<&str> = failures.as_array().expect("a list of failures").iter().filter_map(Value::as_str).collect();
    assert!(failures.is_empty(), "resize.js:\n{}", failures.join("\n"));

    // A real mouse: press the bottom-right grip and drag past the window's
    // corner (the grip holds the pointer), then let go.
    sent(&mut page);
    mouse(&mut page, "mouseMoved", 352.0, 472.0, 0);
    mouse(&mut page, "mousePressed", 352.0, 472.0, 1);
    mouse(&mut page, "mouseMoved", 388.0, 520.0, 1);
    let deadline = Instant::now() + Duration::from_secs(5);
    let during = loop {
        let m = sent(&mut page);
        if !m.is_empty() {
            break m;
        }
        assert!(Instant::now() < deadline, "the drag sent nothing");
        std::thread::sleep(Duration::from_millis(10));
    };
    mouse(&mut page, "mouseReleased", 388.0, 520.0, 0);
    let after = sent(&mut page);
    let parts: Vec<&str> = during[0].split(':').collect();
    assert_eq!(parts[..2], ["size", "se"], "{during:?}");
    let (w, h): (f64, f64) = (parts[2].parse().unwrap(), parts[3].parse().unwrap());
    assert!((w - 396.0).abs() < 1.0 && (h - 528.0).abs() < 1.0, "36 x 48 px along the diagonal is 10% larger: {w} x {h}");
    assert_eq!(after.last().map(String::as_str), Some("size:end"), "{after:?}");
    assert!(!during.iter().chain(&after).any(|m| m == "drag"), "no window drag: {during:?} {after:?}");
}

const CHARACTERS: &str = include_str!("../assets/characters.js");
const CLAUDIA_MANIFEST: &str = include_str!("../../../assets/agents/claudia/character.json");
const CLAUDIA: &str = include_str!("../../../assets/agents/claudia/character.js");

/// The page's stage, characters.js and the canvas probe; then Claudia's pack
/// (her real script, with a stand-in for her portrait, which is in Git LFS:
/// a figure in flat colours of her art's size) loaded on the stage.
const LOAD_CLAUDIA: &str = r##"
(async () => {
  const stage = document.createElement("div");
  stage.id = "stage";
  stage.style.cssText = "position:fixed;inset:0;overflow:hidden";
  document.body.style.margin = "0";
  document.body.appendChild(stage);
  const art = document.createElement("canvas");
  art.width = 1122;
  art.height = 1402;
  const c = art.getContext("2d");
  c.fillStyle = "#d9a07a";
  c.fillRect(380, 120, 360, 520);
  c.fillStyle = "#3b3150";
  c.fillRect(220, 640, 680, 762);
  const files = {
    "character.json": "data:application/json," + encodeURIComponent(MANIFEST),
    "character.js": "data:text/javascript," + encodeURIComponent(SCRIPT),
    "portrait.png": art.toDataURL("image/png"),
  };
  await new Promise((ready, failed) => {
    window.portosCharacters
      .load({ stage, file: (path) => files[path], ready, failed })
      .then((c) => (window.__claudia = c), failed);
  });
  return !!stage.querySelector("canvas");
})()
"##;

/// Claudia redraws as the window resizes, also while she sleeps (when she
/// draws about 14 frames a second, not every frame): a canvas whose size
/// changed is never shown blank.
#[test]
fn claudia_is_never_blank_while_the_window_resizes() {
    let Some(exe) = browser::find_or_skip("claudia_is_never_blank_while_the_window_resizes") else { return };
    let dir = tempfile::tempdir().unwrap();
    let browser = Browser::launch(&exe, &dir.path().join("profile"), &dir.path().join("browser.log"), &[]);
    let mut page = browser.page();
    let viewport = |page: &mut Cdp, w: u32, h: u32| {
        page.call("Emulation.setDeviceMetricsOverride", json!({"width": w, "height": h, "deviceScaleFactor": 1, "mobile": false})).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let js = format!(
            "innerWidth === {w} && innerHeight === {h} && new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))"
        );
        while page.eval(&js).unwrap() != json!(true) {
            assert!(Instant::now() < deadline, "the window at {w} x {h}");
        }
    };
    viewport(&mut page, 360, 480);
    // Motion on (CI's machines may ask for reduced motion, under which she
    // holds still): her dozing animation is what drew late.
    page.call("Emulation.setEmulatedMedia", json!({"features": [{"name": "prefers-reduced-motion", "value": "no-preference"}]})).unwrap();
    page.eval(CHARACTERS).unwrap();
    page.eval(browser::CANVAS_PROBE).unwrap();
    let load = LOAD_CLAUDIA.replace("MANIFEST", &json!(CLAUDIA_MANIFEST).to_string()).replace("SCRIPT", &json!(CLAUDIA).to_string());
    assert_eq!(page.eval(&load).unwrap(), json!(true), "Claudia's pack loads");

    // Asleep, and dozing: a second into her sleeping animation.
    page.eval("window.__claudia.state('sleeping')").unwrap();
    // Her clock is read once she is asleep: the switch lands on a later frame, and a time
    // read before it may belong to the animation she was leaving. A loaded machine without a GPU
    // draws only a few frames a second, and her clock moves a little with each.
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut t0 = None;
    loop {
        let i = page.eval("window.__claudia.inspect()").unwrap();
        if i["activity"] == "Sleeping" {
            let t = i["frames"]["t"].as_f64().unwrap();
            match t0 {
                None => t0 = Some(t),
                Some(start) if t > start + 1.5 => break,
                Some(_) => {}
            }
        }
        assert!(Instant::now() < deadline, "she does not sleep: {i}");
        std::thread::sleep(Duration::from_millis(50));
    }
    page.eval("__canvasProbe.watch(document.querySelector('#stage canvas'))").unwrap();
    // The bottom edge, a corner and a zoom.
    for (w, h) in [(360, 456), (360, 420), (360, 380), (360, 340), (360, 310), (396, 341), (432, 372), (360, 480), (396, 528)] {
        viewport(&mut page, w, h);
    }
    let samples = page.eval("__canvasProbe.samples").unwrap();
    let samples = samples.as_array().unwrap();
    assert!(samples.len() >= 8, "a sample a resize: {samples:?}");
    let blank: Vec<&Value> = samples.iter().filter(|s| s["drawn"] == 0).collect();
    assert!(blank.is_empty(), "{} of {} resizes left her blank: {blank:?}", blank.len(), samples.len());
}
