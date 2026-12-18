//! The droid window's frame (`assets/window.js`, which `portos-avatar` adds
//! to the avatar page) in headless Chrome or Edge, so CI needs no Node: the
//! strip drags, its labelled, keyboard-reachable buttons minimize and close
//! the window, its menu offers the tray's actions (against a stand-in for
//! the page's `/v1/tray`), and the click-to-talk area stays clear
//! (`tests/window_frame.test.js`). With no browser, the test fails in CI
//! (`CI` set) and is skipped elsewhere.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use portos_testkit::browser::{self, Browser};
use serde_json::{Value, json};

const FRAME: &str = include_str!("../assets/window.js");
const TESTS: &str = include_str!("window_frame.test.js");

/// The avatar page's stage under the frame, and the window's `ipc`, which
/// records what the frame sends.
const PAGE: &str = r#"
(() => {
  const stage = document.createElement("div");
  stage.id = "stage";
  stage.style.cssText = "position:fixed;inset:0";
  document.body.appendChild(stage);
  window.__sent = [];
  window.ipc = { postMessage: (m) => window.__sent.push(m) };
  // The page's server for `/v1/tray`: answers with `__tray`, or a 409 with
  // `__trayFail`; records each request as "METHOD url [body]".
  window.__tray = { available: true, running: true, startAtSignIn: false, reason: null };
  window.__trayFail = null;
  window.__trayCalls = [];
  window.fetch = async (url, opts) => {
    const method = (opts && opts.method) || "GET";
    window.__trayCalls.push([method, url, opts && opts.body].filter(Boolean).join(" "));
    if (method === "POST" && window.__trayFail) return new Response(window.__trayFail, { status: 409 });
    if (method === "POST" && String(opts.body).startsWith("start-at-sign-in")) {
      window.__tray = { ...window.__tray, startAtSignIn: opts.body.endsWith(" on") };
    }
    return new Response(JSON.stringify(window.__tray), { status: 200, headers: { "content-type": "application/json" } });
  };
  return true;
})()
"#;

#[test]
fn window_frame_functions_fit_in_sixty_lines() {
    // Named functions in the frame's IIFE close at the same indent as their
    // declaration. Count nested callbacks as part of the enclosing function.
    let mut lines = FRAME.lines();
    let mut checked_menu = false;
    while let Some(line) = lines.next() {
        let Some(declaration) = line.strip_prefix("  function ") else { continue };
        let name = declaration.split_once('(').unwrap().0;
        let length = lines.by_ref().position(|line| line == "  }").expect("function closing brace") + 2;
        assert!(length <= 60, "window.js: {name} is {length} lines (limit 60)");
        checked_menu |= name == "trayMenu";
    }
    assert!(checked_menu, "the size check must cover trayMenu");
}

#[test]
fn window_frame_js() {
    let Some(exe) = browser::find_or_skip("window_frame_js") else { return };
    let dir = tempfile::tempdir().unwrap();
    let browser = Browser::launch(&exe, &dir.path().join("profile"), &dir.path().join("browser.log"), &[]);
    let mut page = browser.page();
    // A headless page has no focus of its own: let `:focus-within` match.
    page.call("Emulation.setFocusEmulationEnabled", json!({"enabled": true})).unwrap();
    page.eval(PAGE).unwrap();
    page.eval(FRAME).unwrap();
    let failures = page.eval(TESTS).unwrap();
    let failures: Vec<&str> = failures.as_array().expect("a list of failures").iter().filter_map(Value::as_str).collect();
    assert!(failures.is_empty(), "window.js:\n{}", failures.join("\n"));
}
