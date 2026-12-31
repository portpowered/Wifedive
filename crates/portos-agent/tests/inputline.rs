//! The input line under the droid with Wifedive or a local Grok delegate
//! (`assets/inputline.js`) in headless Chrome or Edge, so CI needs no Node:
//!
//! - `inputline_js`: its three states and their transitions (mic click,
//!   Stop, Enter with and without a call, Escape, leaving the field), the
//!   keyboard asked of and given back to the window, and the level meter
//!   driven by a fake level feed (`tests/inputline.test.js`);
//! - `the_droid_page_shows_the_line_with_wifedive_only`: the real page from
//!   the real page server: no line with a ChatGPT voice's frames; with
//!   wifedive's, the line on the call button's row, and its mic, Enter and
//!   Stop reaching the worker as `Mic`, `Say` and `Stop`.
//!
//! With `PORTOS_SCREENSHOTS` set, the second saves each state at the
//! window's default size and close up. With no browser, the tests fail in
//! CI (`CI` set) and are skipped elsewhere.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::{Duration, Instant};

use portos_agent::avatar::{AvatarRequest, AvatarServer, Frame, Line};
use portos_testkit::browser::{self, Browser, Cdp};
use serde_json::{Value, json};
use tokio::sync::mpsc;

const INPUT_LINE: &str = include_str!("../assets/inputline.js");
const TESTS: &str = include_str!("inputline.test.js");

#[test]
fn inputline_js() {
    let Some(exe) = browser::find_or_skip("inputline_js") else { return };
    let dir = tempfile::tempdir().unwrap();
    let browser = Browser::launch(&exe, &dir.path().join("profile"), &dir.path().join("browser.log"), &[]);
    let mut page = browser.page();
    // A headless page has no focus of its own: let the field take it.
    page.call("Emulation.setFocusEmulationEnabled", json!({"enabled": true})).unwrap();
    page.eval(INPUT_LINE).unwrap();
    let failures = page.eval(TESTS).unwrap();
    let failures: Vec<&str> = failures.as_array().expect("a list of failures").iter().filter_map(Value::as_str).collect();
    assert!(failures.is_empty(), "inputline.js:\n{}", failures.join("\n"));
}

/// The window's `ipc`, recording what the page asks of it.
const IPC: &str = "window.__ipc = []; window.ipc = { postMessage: (m) => window.__ipc.push(m) };";

/// Waits until `expression` is true in the page, or fails after 15 s.
fn until(page: &mut Cdp, what: &str, expression: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while page.eval(expression).unwrap() != json!(true) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The next request the page sent the worker, within 10 s.
fn next(rx: &mut mpsc::Receiver<AvatarRequest>) -> AvatarRequest {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match rx.try_recv() {
            Ok(request) => return request,
            Err(mpsc::error::TryRecvError::Empty) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => panic!("no request from the page: {e}"),
        }
    }
}

/// A wifedive frame: the droid asleep, its line as given.
fn wifedive(mic: bool, level: f32) -> Frame {
    Frame { state: "idle".into(), sounds: true, line: Some(Line { mic, level, ..Line::default() }), ..Frame::default() }
}

/// Where the line and the call button are, in the page's pixels.
fn layout(page: &mut Cdp) -> Value {
    page.eval(
        "(() => { const r = (e) => { const b = e.getBoundingClientRect(); return {l: b.left, t: b.top, r: b.right, b: b.bottom}; };
          return {line: r(document.getElementById('line')), call: r(document.getElementById('call')),
                  w: innerWidth, h: innerHeight}; })()",
    )
    .unwrap()
}

#[test]
fn the_droid_page_shows_the_line_with_wifedive_only() {
    let Some(exe) = browser::find_or_skip("the_droid_page_shows_the_line_with_wifedive_only") else { return };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (tx, mut rx) = mpsc::channel(16);
    let server = runtime.block_on(AvatarServer::start(0, None, None, None, tx)).unwrap();
    // Another voice's frame (`voice = "live"`, asleep).
    server.publish(Frame { state: "idle".into(), voice: true, sounds: true, ..Frame::default() });
    let dir = tempfile::tempdir().unwrap();
    let browser = Browser::launch(&exe, &dir.path().join("profile"), &dir.path().join("browser.log"), &[]);
    let mut page = browser.page();
    page.call("Emulation.setFocusEmulationEnabled", json!({"enabled": true})).unwrap();
    page.call("Emulation.setDeviceMetricsOverride", json!({"width": 360, "height": 480, "deviceScaleFactor": 1, "mobile": false})).unwrap();
    page.open_with(IPC, &server.url()).unwrap();
    // Page.navigate can complete before the new document has a body.
    until(&mut page, "the page's first frame", "document.body?.dataset.state === 'idle' && !!window.DroidInputLine");
    assert_eq!(page.eval("document.getElementById('line') === null").unwrap(), json!(true), "no line with another voice");
    assert_eq!(page.eval("document.body.classList.contains('has-line')").unwrap(), json!(false));

    // wifedive: the line, ready, the full width and the call's only control (no Talk button).
    server.publish(wifedive(false, 0.0));
    until(&mut page, "the line", "!!document.getElementById('line') && document.getElementById('line').dataset.state === 'ready'");
    let at = layout(&mut page);
    let (line, call) = (&at["line"], &at["call"]);
    let px = |v: &Value| v.as_f64().unwrap();
    assert!(px(&line["l"]) >= 0.0 && px(&line["b"]) <= px(&at["h"]), "inside the window: {at}");
    assert!((px(&line["l"]) - (px(&at["w"]) - px(&line["r"]))).abs() < 1.0, "the full width, with even margins: {at}");
    assert!(px(&call["r"]) - px(&call["l"]) == 0.0, "no separate call button: {at}");
    shots(&mut page, "ready");

    typing(&mut page, &mut rx);
    listening(&mut page, &server, &mut rx);

    // Stop ends the call the microphone started, as End call does.
    page.eval("document.querySelector('#line .line-stop').click()").unwrap();
    assert!(matches!(next(&mut rx), AvatarRequest::HangUp));
    server.publish(wifedive(false, 0.0));
    until(&mut page, "ready again", "document.getElementById('line').dataset.state === 'ready'");
    assert!(rx.try_recv().is_err(), "nothing else reached the worker");
    drop(page);
    drop(server);
    runtime.shutdown_timeout(Duration::from_secs(5));
}

#[test]
fn grok_line_posts_scoped_tasks_and_displays_the_answer_without_media() {
    use portos_agent::avatar::line::Command;
    let Some(exe) = browser::find_or_skip("grok_line_posts_scoped_tasks") else { return };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (tx, mut rx) = mpsc::channel(16);
    let server = runtime.block_on(AvatarServer::start(0, None, None, None, tx)).unwrap();
    let local = |scope| Some(Line { scope: Some(scope), ..Line::default() });
    server.publish(Frame { state: "idle".into(), voice: true, pcm: true, camera: true, line: local(0), ..Frame::default() });
    let dir = tempfile::tempdir().unwrap();
    let browser = Browser::launch(&exe, &dir.path().join("profile"), &dir.path().join("browser.log"), &[]);
    let mut page = browser.page();
    page.call("Emulation.setDeviceMetricsOverride", json!({"width":360,"height":480,"deviceScaleFactor":1,"mobile":false})).unwrap();
    page.open_with(
        "window.mediaCalls = 0; navigator.mediaDevices.getUserMedia = async () => { window.mediaCalls++; throw new Error('Unexpected media'); };",
        &server.url(),
    ).unwrap();
    until(&mut page, "the local line", "document.body?.classList.contains('local-line') === true");
    assert_eq!(page.eval("document.body.classList.contains('wifedive')").unwrap(), false);
    assert_eq!(page.eval("document.querySelector('.line-mic').hidden").unwrap(), false);
    page.eval(
        "(() => {
        const f = document.getElementById('line-text');
        f.value = 'run the task';
        f.dispatchEvent(new Event('input'));
        document.querySelector('.line-send').click();
        return true;
    })()",
    )
    .unwrap();
    let AvatarRequest::LocalLine { scope: 0, command: Command::Say(text), reply } = next(&mut rx) else { panic!("no typed task") };
    assert_eq!(text, "run the task");
    reply.send(true).unwrap();
    let mut active = Frame { state: "thinking".into(), session: Some("s-1".into()), line: local(1), ..Frame::default() };
    server.publish(active.clone());
    until(
        &mut page,
        "the task",
        "document.querySelector('#line-text').placeholder === 'Working…' && !document.querySelector('#line-text').value",
    );
    assert_eq!(page.eval("document.querySelector('.line-stop').hidden").unwrap(), false);
    assert_eq!(page.eval("document.querySelector('.line-mic').hidden && document.querySelector('.line-meter').hidden").unwrap(), true);
    active.state = "listening".into();
    active.caption = Some("A long reply.\n".repeat(30));
    server.publish(active);
    until(&mut page, "the entire reply", "document.querySelector('#bubble.shown')?.textContent === 'A long reply.\\n'.repeat(30)");
    let readable = page
        .eval(
            "(() => {
        const b = document.querySelector('#bubble');
        b.scrollTop = b.scrollHeight;
        return b.scrollTop > 0 && b.getBoundingClientRect().bottom <= document.querySelector('#line').getBoundingClientRect().top;
    })()",
        )
        .unwrap();
    assert_eq!(readable, true);
    assert_eq!(page.eval("window.mediaCalls").unwrap(), 0);
    page.eval("document.querySelector('.line-stop').click()").unwrap();
    let AvatarRequest::LocalLine { scope: 1, command: Command::Stop, reply } = next(&mut rx) else { panic!("no scoped stop") };
    reply.send(true).unwrap();
    server.publish(Frame { state: "idle".into(), line: local(2), ..Frame::default() });
    until(&mut page, "voice off", "document.querySelector('.line-stop').hidden && document.querySelector('.line-mic').hidden");
    page.eval("document.getElementById('stage').click()").unwrap();
    assert_eq!(page.eval("document.activeElement.id").unwrap(), "line-text");
    assert!(rx.try_recv().is_err(), "a silent task must not ask for a call");
    server.publish(Frame { state: "thinking".into(), session: Some("s-2".into()), line: local(3), ..Frame::default() });
    until(&mut page, "second task", "document.body.dataset.state === 'thinking'");
    server.publish(Frame {
        state: "error".into(),
        caption: Some("Task failed".into()),
        voice: true,
        pcm: true,
        line: local(4),
        ..Frame::default()
    });
    until(&mut page, "typed error", "document.body.classList.contains('problem')");
    assert_eq!(page.eval("document.getElementById('problem-retry').hidden").unwrap(), true);
    assert_eq!(page.eval("window.mediaCalls").unwrap(), 0);
    page.eval("document.querySelector('.line-mic').click()").unwrap();
    let AvatarRequest::Wake { reply, .. } = next(&mut rx) else { panic!("the microphone should explicitly wake the avatar") };
    reply.send(Ok(())).unwrap();
    drop(page);
    drop(server);
    runtime.shutdown_timeout(Duration::from_secs(5));
}

/// Typing, then Enter: not sent (the worker could not), the text stays;
/// Enter again, sent, the field is cleared. The keyboard goes back each time.
fn typing(page: &mut Cdp, rx: &mut mpsc::Receiver<AvatarRequest>) {
    const PRESS: &str = "(() => { const f = document.getElementById('line-text'); f.dispatchEvent(new PointerEvent('pointerdown', {bubbles: true})); f.focus(); return true; })()";
    const ENTER: &str =
        "document.getElementById('line-text').dispatchEvent(new KeyboardEvent('keydown', {key: 'Enter', bubbles: true, cancelable: true}))";
    page.eval(PRESS).unwrap();
    page.eval("(() => { const f = document.getElementById('line-text'); f.value = 'play C E G'; f.dispatchEvent(new Event('input', {bubbles: true})); return true; })()").unwrap();
    assert_eq!(page.eval("document.getElementById('line').dataset.state").unwrap(), json!("typing"));
    shots(page, "typing");
    for sent in [false, true] {
        if sent {
            page.eval(PRESS).unwrap();
        }
        page.eval(ENTER).unwrap();
        let AvatarRequest::Say { text, reply } = next(rx) else { panic!("Enter is not a say") };
        assert_eq!(text, "play C E G");
        reply.send(sent).unwrap();
        let after = if sent { "''" } else { "'play C E G'" };
        until(
            page,
            &format!("the field after a say (sent: {sent})"),
            &format!("!document.getElementById('line').dataset.sending && document.getElementById('line-text').value === {after}"),
        );
    }
    let ipc = page.eval("window.__ipc.filter((m) => m.startsWith('line:'))").unwrap();
    assert_eq!(ipc, json!(["line:type", "line:done", "line:type", "line:done"]));
}

/// The microphone: Listening, with the meter fed levels, then silence.
fn listening(page: &mut Cdp, server: &AvatarServer, rx: &mut mpsc::Receiver<AvatarRequest>) {
    // With no call, the microphone starts one, as Talk does, then turns on.
    page.eval("document.querySelector('#line .line-mic').click()").unwrap();
    match next(rx) {
        AvatarRequest::Wake { reply, .. } => reply.send(Ok(())).unwrap(),
        other => panic!("the microphone did not start the call: {other:?}"),
    }
    assert!(matches!(next(rx), AvatarRequest::Mic { on: true }));
    for level in [0.2, 0.5, 0.8, 0.6] {
        server.publish(wifedive(true, level));
    }
    until(page, "listening", "document.getElementById('line').dataset.state === 'listening'");
    until(page, "the meter moved", "parseFloat(document.querySelector('#line .line-meter span:nth-child(2)').style.height) > 8");
    shots(page, "listening");
    server.publish(wifedive(true, 0.0));
    until(page, "the meter at rest", "parseFloat(document.querySelector('#line .line-meter span:nth-child(2)').style.height) === 4");
    shots(page, "listening-silent");
}

/// With `PORTOS_SCREENSHOTS` set: the window at its default size, and the
/// line close up (three times its size, as the reference shots are).
fn shots(page: &mut Cdp, state: &str) {
    use base64::Engine as _;
    // The page's CSS arrives after its elements (the page adds it with its
    // token): transitions from the unstyled look are still running in a
    // headless page that is not painted. End them, as a shown window has.
    page.eval("document.getAnimations().filter((a) => a instanceof CSSTransition).forEach((a) => a.finish()); true").unwrap();
    browser::screenshot(page, &format!("inputline-{state}-360x480"), None);
    let Some(dir) = std::env::var_os("PORTOS_SCREENSHOTS") else { return };
    let r = page
        .eval("(() => { const b = document.getElementById('line').getBoundingClientRect(); return [b.left, b.top, b.width, b.height]; })()")
        .unwrap();
    let r: Vec<f64> = r.as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    let clip = json!({"x": r[0] - 8.0, "y": r[1] - 8.0, "width": r[2] + 16.0, "height": r[3] + 16.0, "scale": 3});
    let shot = page.call("Page.captureScreenshot", json!({"format": "png", "clip": clip})).unwrap();
    let png = base64::engine::general_purpose::STANDARD.decode(shot["data"].as_str().unwrap()).unwrap();
    std::fs::write(std::path::Path::new(&dir).join(format!("inputline-{state}-close.png")), png).unwrap();
}
