//! The droid's page with `voice = "wifedive"` during a call, in headless
//! Chrome or Edge: the worker's frames carry the call's session and where
//! it is (`call`), and the call button says it (Connecting…, Listening,
//! Thinking, Working, Paused, Call ended), the character awake; with no call it is
//! asleep and the button says Talk.
//!
//! With `PORTOS_SCREENSHOTS` set, it saves each state at the window's
//! default size (`call-<state>-360x480.png`). With no browser, it fails in
//! CI (`CI` set) and is skipped elsewhere.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::{Duration, Instant};

use portos_agent::avatar::{AvatarServer, Frame, Line};
use portos_testkit::browser::{self, Browser, Cdp};
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// The window's `ipc`, recording what the page asks of it.
const IPC: &str = "window.__ipc = []; window.ipc = { postMessage: (m) => window.__ipc.push(m) };";

/// Waits until the call button shows `want` ([`STATUS`]), or fails after 15 s.
fn until(page: &mut Cdp, want: &Value) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let now = page.eval(STATUS).unwrap_or(Value::Null);
        if now == *want {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {want}: {now}");
        std::thread::yield_now();
    }
}

/// What the call button shows: its mode and status, and whether the droid
/// sleeps.
const STATUS: &str = "(() => { const b = document.getElementById('call');
    return [b.dataset.mode, b.dataset.status || null, document.body.classList.contains('asleep')]; })()";

/// A wifedive frame: in call `session` at `phase`, in the droid's `state`,
/// or no call.
fn frame(state: &str, call: Option<(&str, &'static str)>) -> Frame {
    Frame {
        state: state.into(),
        sounds: true,
        line: Some(Line::default()),
        session: call.map(|(s, _)| s.to_owned()),
        call: call.map(|(_, p)| p),
        ..Frame::default()
    }
}

/// Saves the window as it is (`PORTOS_SCREENSHOTS`), its transitions
/// ended, as a shown window has them.
fn shot(page: &mut Cdp, state: &str) {
    page.eval("document.getAnimations().filter((a) => a instanceof CSSTransition).forEach((a) => a.finish()); true").unwrap();
    browser::screenshot(page, &format!("call-{state}-360x480"), None);
}

#[test]
fn the_page_shows_where_the_wifedive_call_is() {
    let Some(exe) = browser::find_or_skip("the_page_shows_where_the_wifedive_call_is") else { return };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (tx, _rx) = mpsc::channel(16);
    let server = runtime.block_on(AvatarServer::start(0, None, None, None, tx)).unwrap();
    server.publish(frame("idle", None));
    let dir = tempfile::tempdir().unwrap();
    let browser = Browser::launch(&exe, &dir.path().join("profile"), &dir.path().join("browser.log"), &[]);
    let mut page = browser.page();
    page.call("Emulation.setDeviceMetricsOverride", json!({"width": 360, "height": 480, "deviceScaleFactor": 1, "mobile": false})).unwrap();
    page.open_with(IPC, &server.url()).unwrap();
    let asleep = json!(["talk", null, true]);
    until(&mut page, &asleep);

    let states = [
        ("listening", "connecting", "Connecting…"),
        ("listening", "listening", "Listening"),
        ("thinking", "thinking", "Thinking"),
        ("thinking", "working", "Working"),
        ("listening", "paused", "Paused"),
        ("listening", "ended", "Call ended"),
    ];
    for (state, phase, says) in states {
        server.publish(frame(state, Some(("wifedive-1", phase))));
        until(&mut page, &json!(["end", says, false]));
        assert_eq!(page.eval("document.getElementById('call').title").unwrap(), json!(format!("End call: {says}")));
        shot(&mut page, phase);
    }
    // The call is over: Talk, and Call ended for a moment, then nothing.
    server.publish(frame("idle", None));
    until(&mut page, &json!(["talk", "Call ended", true]));
    until(&mut page, &asleep);
    shot(&mut page, "over");
    drop(page);
    drop(server);
    runtime.shutdown_timeout(Duration::from_secs(5));
}

/// Exercise the production click handler and the authenticated requests it sends.
#[test]
#[cfg(windows)]
fn the_shortcut_sends_the_call_buttons_request_in_each_phase() {
    use portos_agent::avatar::AvatarRequest;
    let Some(exe) = browser::find_or_skip("the_shortcut_sends_the_call_buttons_request_in_each_phase") else { return };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (tx, mut rx) = mpsc::channel(16);
    let server = runtime.block_on(AvatarServer::start(0, None, None, None, tx)).unwrap();
    let dir = portos_testkit::TestHome::new();
    let browser = Browser::launch(&exe, &dir.path().join("profile"), &dir.path().join("browser.log"), &[]);
    let mut page = browser.page();
    for phase in [
        None,
        Some(("connecting", "Connecting…")),
        Some(("listening", "Listening")),
        Some(("working", "Working")),
        Some(("paused", "Paused")),
        Some(("ended", "Call ended")),
        None,
    ] {
        let (mut view, want) = phase.map_or_else(
            || (frame("idle", None), json!(["talk", null, true])),
            |(phase, label)| (frame("listening", Some(("wifedive-1", phase))), json!(["end", label, false])),
        );
        view.sounds = false;
        server.publish(view);
        page.open_with(IPC, &server.url()).unwrap();
        until(&mut page, &want);
        let press_id = [42, 17];
        page.eval(&portos_agent::hotkey::press_script(press_id)).unwrap();
        // The input line turns the microphone on once a call is asked for: not the button's request.
        let request = runtime.block_on(async {
            loop {
                match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap() {
                    AvatarRequest::Mic { .. } => {}
                    other => break other,
                }
            }
        });
        match (phase, request) {
            (None, AvatarRequest::Wake { press, reply }) => {
                assert_eq!(press, Some(press_id));
                reply.send(Ok(())).unwrap();
            }
            (Some(_), AvatarRequest::HangUp) => {}
            _ => panic!("unexpected call button request for the phase"),
        }
    }
}

#[test]
fn the_saved_tasks_notice_shows_once_per_call_and_leaves_end_call_available() {
    use portos_agent::wifedive::cards::CallNotice;

    let Some(exe) = browser::find_or_skip("the_saved_tasks_notice_shows_once_per_call_and_leaves_end_call_available") else { return };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (tx, _rx) = mpsc::channel(16);
    let server = runtime.block_on(AvatarServer::start(0, None, None, None, tx)).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let browser = Browser::launch(&exe, &dir.path().join("profile"), &dir.path().join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with(IPC, &server.url()).unwrap();

    let make = |session, phase| Frame { call_notice: Some(CallNotice::SavedTasksUnreadable), ..frame("listening", Some((session, phase))) };
    let assert_notice = |page: &mut Cdp| {
        let card = page
            .eval(
                "(() => { const p = document.getElementById('problem');
            return [p.hidden, p.dataset.code, p.querySelector('.error-card-title')?.textContent,
                document.getElementById('problem-retry').hidden]; })()",
            )
            .unwrap();
        assert_eq!(card, json!([false, "SKYDIVE_STORE_UNREADABLE", "Your saved tasks couldn't be read", true]));
    };
    server.publish(make("wifedive-1", "listening"));
    until(&mut page, &json!(["end", "Listening", false]));
    assert_notice(&mut page);
    page.eval("document.querySelector('#problem .error-card-close').click()").unwrap();
    server.publish(make("wifedive-1", "paused"));
    until(&mut page, &json!(["end", "Paused", false]));
    assert_eq!(page.eval("document.getElementById('problem').hidden").unwrap(), true);

    server.publish(frame("idle", None));
    until(&mut page, &json!(["talk", null, true]));
    server.publish(make("wifedive-2", "listening"));
    until(&mut page, &json!(["end", "Listening", false]));
    assert_notice(&mut page);
    drop(page);
    drop(server);
    runtime.shutdown_timeout(Duration::from_secs(5));
}
