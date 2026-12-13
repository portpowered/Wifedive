//! The droid page's memory, in headless Chrome or Edge (with no browser,
//! the tests fail in CI and are skipped elsewhere):
//!
//! - Claudia talking does not pile up canvas work. A 2D canvas records the
//!   calls made on it until it is drawn: shown on the page, drawn into
//!   another canvas or a texture, read back, or reset. One that is never
//!   drawn keeps every call; Claudia's transform scratch canvas was such a
//!   one, and the droid's window ran out of memory after about three and a
//!   half hours of her drawing. Here every 2D canvas's calls since it was
//!   last drawn are counted while she talks for 60 frames. Each frame she
//!   draws about 1,100 calls, so the leak shows as some 70,000 by then and
//!   the fix as one frame's worth; more frames only slowed the test (600
//!   took about 100 seconds in CI, where the browser draws in software).
//! - The page reports its memory to the window (`memory:` over
//!   `window.ipc`), and a trim from the window mounts its character again.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::time::{Duration, Instant};

use portos_agent::avatar::AvatarServer;
use portos_testkit::browser::{self, Browser, Cdp};
use serde_json::{Value, json};

const CHARACTERS: &str = include_str!("../assets/characters.js");
const CLAUDIA_MANIFEST: &str = include_str!("../../../assets/agents/claudia/character.json");
const CLAUDIA: &str = include_str!("../../../assets/agents/claudia/character.js");

/// Counts, for every 2D canvas, the calls made on it since it was last
/// drawn (Chrome flushes a canvas's recorded calls then); `__backlog()` is
/// the largest count and the canvas's size, `__frames` the frames shown.
const BACKLOG: &str = r#"
(() => {
  const P = CanvasRenderingContext2D.prototype;
  const contexts = [];
  const drawn = (c) => {
    if (c && c.__ctx2d) c.__ctx2d.__calls = 0;
  };
  const getContext = HTMLCanvasElement.prototype.getContext;
  HTMLCanvasElement.prototype.getContext = function (kind, ...rest) {
    const ctx = getContext.call(this, kind, ...rest);
    if (ctx && (kind === "2d") && !this.__ctx2d) {
      this.__ctx2d = ctx;
      ctx.__calls = 0;
      contexts.push(ctx);
    }
    return ctx;
  };
  for (const name of Object.getOwnPropertyNames(P)) {
    const d = Object.getOwnPropertyDescriptor(P, name);
    if (typeof d.value !== "function" || name === "constructor") continue;
    const f = d.value;
    P[name] = function (...args) {
      this.__calls = (this.__calls || 0) + 1;
      if (name === "drawImage" || name === "createPattern") drawn(args[0]);
      if (name === "getImageData") this.__calls = 0;
      return f.apply(this, args);
    };
  }
  const reset = P.reset;
  if (reset) P.reset = function () { this.__calls = 0; return reset.call(this); };
  for (const dim of ["width", "height"]) {
    const d = Object.getOwnPropertyDescriptor(HTMLCanvasElement.prototype, dim);
    Object.defineProperty(HTMLCanvasElement.prototype, dim, {
      get: d.get,
      set(v) { drawn(this); d.set.call(this, v); },
      configurable: true,
    });
  }
  for (const GL of [window.WebGLRenderingContext, window.WebGL2RenderingContext]) {
    if (!GL) continue;
    for (const name of ["texImage2D", "texSubImage2D"]) {
      const f = GL.prototype[name];
      GL.prototype[name] = function (...args) {
        for (const a of args) if (a instanceof HTMLCanvasElement) drawn(a);
        return f.apply(this, args);
      };
    }
  }
  window.__frames = 0;
  const shown = () => {
    window.__frames++;
    for (const c of contexts) if (c.canvas.isConnected) c.__calls = 0;
    requestAnimationFrame(shown);
  };
  requestAnimationFrame(shown);
  window.__backlog = () => {
    let worst = { calls: 0 };
    for (const c of contexts) if (c.__calls > worst.calls) worst = { calls: c.__calls, size: [c.canvas.width, c.canvas.height] };
    return worst;
  };
  return true;
})()
"#;

/// The page's stage and Claudia's pack (her real script, with a stand-in
/// for her portrait, which is in Git LFS) loaded on it, as
/// `tests/window_resize.rs` loads her.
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

fn wait_for<T>(within: Duration, what: &str, mut check: impl FnMut() -> Result<T, String>) -> T {
    let deadline = Instant::now() + within;
    loop {
        match check() {
            Ok(v) => return v,
            Err(last) => assert!(Instant::now() < deadline, "timed out waiting for {what}: {last}"),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Talking, Claudia's canvases never hold more than a few frames' calls.
/// Before the fix her scratch canvas held every call since she loaded
/// (about 1,100 a frame: some 70,000 after 60 frames); with it the most is
/// one frame's, about 1,100.
#[test]
fn claudia_talking_does_not_pile_up_canvas_work() {
    let Some(exe) = browser::find_or_skip("claudia_talking_does_not_pile_up_canvas_work") else { return };
    let dir = tempfile::tempdir().unwrap();
    let browser = Browser::launch(&exe, &dir.path().join("profile"), &dir.path().join("browser.log"), &[]);
    let mut page = browser.page();
    page.call("Emulation.setDeviceMetricsOverride", json!({"width": 360, "height": 480, "deviceScaleFactor": 1, "mobile": false})).unwrap();
    page.call("Emulation.setEmulatedMedia", json!({"features": [{"name": "prefers-reduced-motion", "value": "no-preference"}]})).unwrap();
    assert_eq!(page.eval(BACKLOG).unwrap(), json!(true));
    page.eval(CHARACTERS).unwrap();
    let load = LOAD_CLAUDIA.replace("MANIFEST", &json!(CLAUDIA_MANIFEST).to_string()).replace("SCRIPT", &json!(CLAUDIA).to_string());
    assert_eq!(page.eval(&load).unwrap(), json!(true), "Claudia's pack loads");
    // Talking: her mouth follows a voice's level, as the page drives it.
    page.eval("window.__claudia.state('speaking'); setInterval(() => window.__claudia.level(Math.random()), 50); window.__start = window.__frames")
        .unwrap();
    let mut worst = Value::Null;
    wait_for(Duration::from_secs(120), "60 frames of Claudia talking", || {
        let now = page.eval("({ frames: window.__frames - window.__start, backlog: window.__backlog() })")?;
        if now["backlog"]["calls"].as_u64().unwrap_or(0) > worst["backlog"]["calls"].as_u64().unwrap_or(0) {
            worst = now.clone();
        }
        if now["frames"].as_u64().unwrap_or(0) >= 60 { Ok(()) } else { Err(now.to_string()) }
    });
    let i = page.eval("window.__claudia.inspect()").unwrap();
    assert_eq!(i["activity"], "Speaking", "{i}");
    let calls = worst["backlog"]["calls"].as_u64().unwrap_or(0);
    assert!(calls < 10_000, "a canvas holds {calls} calls it never drew: {worst}");
}

/// The droid's page (served as the worker serves it, with the tests' fake
/// character pack) reports its heap and element count to the window, and a
/// trim from the window mounts its character again.
#[test]
fn the_page_reports_its_memory_and_trims_on_request() {
    let Some(exe) = browser::find_or_skip("the_page_reports_its_memory_and_trims_on_request") else { return };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let pack = portos_agent::character::check(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/character")).unwrap();
    let (requests, _keep) = tokio::sync::mpsc::channel(16);
    let server = runtime.block_on(AvatarServer::start(0, None, None, Some(pack), requests)).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let browser = Browser::launch(&exe, &dir.path().join("profile"), &dir.path().join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with("window.__sent = []; window.ipc = { postMessage: (m) => window.__sent.push(m) };", &server.url()).unwrap();
    let ready = |page: &mut Cdp| -> Result<(), String> {
        let v = page.eval("document.body && document.body.dataset.character === 'ready' && window.fakeCharacter.ready")?;
        if v == json!(true) { Ok(()) } else { Err(v.to_string()) }
    };
    wait_for(Duration::from_secs(30), "the character", || ready(&mut page));

    // The first report comes 5 seconds after the page loads.
    let report = wait_for(Duration::from_secs(30), "a memory report", || {
        let sent = page.eval("window.__sent.filter((m) => m.startsWith('memory:'))")?;
        let first = sent.as_array().and_then(|a| a.first()).and_then(Value::as_str).map(str::to_owned);
        first.ok_or_else(|| sent.to_string())
    });
    let parsed = portos_agent::memory::Report::parse(&report).unwrap_or_else(|| panic!("the window reads it: {report}"));
    assert!(parsed.nodes.is_some_and(|n| n > 10), "{report}");
    assert!(parsed.heap.is_some_and(|h| h > 0), "Chrome reports its heap: {report}");
    assert!(!parsed.call, "{report}");

    page.eval("window.__first = window.fakeCharacter; window.dispatchEvent(new Event('portos-trim'))").unwrap();
    wait_for(Duration::from_secs(30), "the character mounted again", || {
        let v = page.eval("document.body.dataset.trims === '1' && window.__first.destroyed && window.fakeCharacter !== window.__first")?;
        if v == json!(true) { ready(&mut page) } else { Err(v.to_string()) }
    });
}
