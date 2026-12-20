//! The Wifedive CX §5 error cards (`assets/brand/errors.js`), in headless Chrome or Edge: each
//! card the droid gives its call (`portos_agent::wifedive::cards`) has its title and lines, a
//! call that dropped mid-action says so, and the two reused cards tell offline from a firewall.
//! With no browser, the test fails in CI (`CI` set) and is skipped elsewhere.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::{Duration, Instant};

use portos_agent::avatar::{AvatarRequest, AvatarServer, Frame, Line};
use portos_agent::wifedive::cards::{self, CallNotice};
use portos_testkit::browser::{self, Browser};
use serde_json::{Value, json};

const ERRORS: &str = include_str!("../../../assets/brand/errors.js");

/// What the card says for `code` and `message`: `{code, title, what, fix, known}`.
fn describe(page: &mut browser::Cdp, code: &str, message: &str) -> Value {
    let error = json!({"code": code, "message": message});
    page.eval(&format!("PortosErrors.describe({error})")).unwrap()
}

#[test]
fn each_call_card_has_the_cx_words() {
    let Some(exe) = browser::find_or_skip("each_call_card_has_the_cx_words") else { return };
    let dir = tempfile::tempdir().unwrap();
    let browser = Browser::launch(&exe, &dir.path().join("profile"), &dir.path().join("browser.log"), &[]);
    let mut page = browser.page();
    page.eval(ERRORS).unwrap();
    for code in cards::ALL {
        let card = describe(&mut page, code, "x");
        assert_eq!(card["known"], true, "{code} has a card");
        for part in ["title", "what", "fix"] {
            assert!(card[part].as_str().is_some_and(|s| !s.is_empty()), "{code}: {part}: {card}");
        }
    }
    // The CX titles (Wifedive CX §5).
    for (code, title) in [
        (cards::NO_ACCESS, "This account can't use Skydive"),
        (cards::BUSY, "OpenAI is busy"),
        (cards::BUSY_UNSURE, "OpenAI is busy"),
        (cards::CLIENT_OUTDATED, "wifedive needs an update"),
        (cards::DISPLAY_GRANT_REQUIRED, "Choose a screen"),
        (cards::SCREEN_CAPTURE_UNAVAILABLE, "Can't see this screen"),
        (cards::CONNECTION_LOST, "Call dropped"),
        (cards::PROTOCOL_ERROR, "Something went wrong"),
        (cards::CALL_ENDED, "Call ended"),
        (cards::SECURE_DESKTOP, "Windows asked for your permission"),
        (cards::STORE_UNREADABLE, "Your tasks couldn't be saved"),
        (cards::CALL_FAILED, "Couldn't connect"),
    ] {
        assert_eq!(describe(&mut page, code, "x")["title"], title, "{code}");
    }
    // A notice the call goes on with (`SKYDIVE_HISTORY_REFUSED`).
    let notice = json!({"code": cards::HISTORY_REFUSED, "message": "", "notice": true});
    let card = page.eval(&format!("PortosErrors.describe({notice})")).unwrap();
    assert_eq!(card["title"], "Starting without earlier history");
    assert_eq!(card["what"], "Skydive couldn't use this computer's earlier call history, so this call starts without it.");
    // The card is the code's, whatever the words say.
    assert_eq!(describe(&mut page, "AGENT_NOT_READY", "this account can't use Skydive")["code"], "AGENT_NOT_READY");
    assert!(describe(&mut page, cards::BUSY_UNSURE, "x")["what"].as_str().unwrap().contains("isn't sure the call started"));
    // CX C1: dropped while an action ran.
    let dropped = format!("the call dropped: the connection was lost; {}", cards::MID_ACTION);
    assert!(describe(&mut page, cards::CONNECTION_LOST, &dropped)["what"].as_str().unwrap().contains("may not have finished"));
    // CX B2 and B3: offline, or a firewall in the way.
    let offline = describe(&mut page, cards::CALL_FAILED, "cannot reach the Skydive server: dns");
    assert_eq!(offline["what"], "You're offline, or OpenAI can't be reached.");
    let firewall = describe(&mut page, cards::CALL_FAILED, "Skydive connect timed out at stage ICE (8000 ms)");
    assert_eq!(firewall["what"], "A firewall or VPN may be blocking OpenAI's media servers.");
}

#[test]
fn the_microphone_card_shows_text_only_and_clears_in_the_same_call() {
    let Some(exe) = browser::find_or_skip("the_microphone_card_shows_text_only_and_clears_in_the_same_call") else { return };
    let dir = tempfile::tempdir().unwrap();
    let flags = ["--disable-background-networking".into(), "--proxy-server=http://127.0.0.1:1".into()];
    let browser = Browser::launch(&exe, &dir.path().join("profile"), &dir.path().join("browser.log"), &flags);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let server = runtime.block_on(AvatarServer::start(0, None, None, None, tx)).unwrap();
    let mut frame = Frame {
        state: "listening".into(),
        session: Some("fake-call".into()),
        call: Some("listening"),
        line: Some(Line::default()),
        call_notice: Some(CallNotice::MicrophoneUnavailable),
        ..Frame::default()
    };
    server.publish(frame.clone());
    let mut page = browser.page();
    page.call("Emulation.setFocusEmulationEnabled", json!({"enabled": true})).unwrap();
    page.call("Emulation.setDeviceMetricsOverride", json!({"width": 240, "height": 200, "deviceScaleFactor": 1, "mobile": false})).unwrap();
    page.open_with("", &server.url()).unwrap();
    wait_for(&mut page, "document.body.classList.contains('problem') && !document.body.classList.contains('loading')");
    let card = page.eval("document.getElementById('problem').textContent").unwrap();
    let words = card.as_str().unwrap();
    assert!(words.contains("Couldn't use the microphone"));
    assert!(words.contains("The call is continuing with text. You can still type."));
    assert_eq!(page.eval("document.getElementById('problem-retry').hidden").unwrap(), true);
    submit_under_card(&mut page, &runtime, &mut rx);
    frame.call_notice = None;
    server.publish(frame.clone());
    wait_for(&mut page, "!document.body.classList.contains('problem')");
    wait_for(&mut page, "document.body.dataset.state === 'listening'");
    frame.call_notice = Some(CallNotice::MicrophoneUnavailable);
    server.publish(frame);
    wait_for(&mut page, "document.body.classList.contains('problem')");
}

/// Waits until `expr` is true in the page. A page that was just told to navigate answers from the
/// old document, or not at all while the new one commits (its execution context goes away), so an
/// evaluation that fails is looked at again, not unwrapped; the deadline reports the last failure.
fn wait_for(page: &mut browser::Cdp, expr: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let last = match page.eval(expr) {
            Ok(Value::Bool(true)) => return,
            Ok(value) => value.to_string(),
            Err(e) => e,
        };
        assert!(Instant::now() < deadline, "did not see {expr}; the page last answered {last}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Hit-test in the headless viewport. Focusing the field from script would bypass an overlapping card.
fn submit_under_card(page: &mut browser::Cdp, runtime: &tokio::runtime::Runtime, rx: &mut tokio::sync::mpsc::Receiver<AvatarRequest>) {
    const HIT: &str = "(() => {
        const field = document.querySelector('#line-text').getBoundingClientRect();
        const card = document.querySelector('#problem').getBoundingClientRect();
        return {x: field.x + field.width / 2, y: field.y + field.height / 2, clear: card.bottom < field.top};
    })()";
    // The layout settles after the card shows; wait for the field to clear it before aiming.
    wait_for(page, &format!("{HIT}.clear === true"));
    let point = page.eval(HIT).unwrap();
    for kind in ["mousePressed", "mouseReleased"] {
        let click = json!({"type": kind, "x": point["x"], "y": point["y"], "button": "left", "clickCount": 1});
        page.call("Input.dispatchMouseEvent", click).unwrap();
    }
    wait_for(page, "document.activeElement.id === 'line-text'");
    page.call("Input.insertText", json!({"text": "continue"})).unwrap();
    page.call("Input.dispatchKeyEvent", json!({"type": "keyDown", "key": "Enter", "code": "Enter"})).unwrap();
    let request = runtime.block_on(async { tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.unwrap() });
    let Some(AvatarRequest::Say { text, reply }) = request else { panic!("expected typed input") };
    assert_eq!(text, "continue");
    reply.send(true).unwrap();
    wait_for(page, "document.querySelector('#line-text').value === '' && !document.querySelector('#problem').hidden");
}

#[test]
fn two_coalesced_refusals_finish_before_an_ordinary_gesture() {
    let Some(exe) = browser::find_or_skip("two_coalesced_refusals_finish_before_an_ordinary_gesture") else { return };
    let dir = tempfile::tempdir().unwrap();
    let flags = ["--disable-background-networking".into(), "--proxy-server=http://127.0.0.1:1".into()];
    let browser = Browser::launch(&exe, &dir.path().join("profile"), &dir.path().join("browser.log"), &flags);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    let server = runtime.block_on(AvatarServer::start(0, None, None, None, tx)).unwrap();
    let mut page = browser.page();
    // Deliver the same payload as the actor's SSE test, with a wave during the first CSS pass.
    page.open_with(
        r"
        window.EventSource = class extends EventSource {
          addEventListener(type, ...args) {
            super.addEventListener(type, ...args);
            if (type === 'gesture') {
              window.emitGesture = data => this.dispatchEvent(new MessageEvent(type, {data: JSON.stringify(data)}));
            }
          }
        };
        window.moves = [];
        for (const type of ['animationstart', 'animationend', 'animationcancel']) {
          document.addEventListener(type, e => {
            if (!e.animationName.startsWith('gesture-')) return;
            moves.push(type + ':' + e.animationName);
            if (moves.length === 1) emitGesture({name: 'wave', ms: 500});
          });
        }
        ",
        &server.url(),
    )
    .unwrap();
    wait_for(
        &mut page,
        "!!window.emitGesture && !document.body.classList.contains('loading') && getComputedStyle(document.querySelector('.eyes')).display === 'flex'",
    );
    page.eval("emitGesture({name: 'shake_head', ms: 400, repeat: 2})").unwrap();
    wait_for(&mut page, "moves.includes('animationstart:gesture-wave')");
    assert_eq!(
        page.eval("moves.slice(0, 5)").unwrap(),
        json!([
            "animationstart:gesture-shake_head",
            "animationend:gesture-shake_head",
            "animationstart:gesture-shake_head",
            "animationend:gesture-shake_head",
            "animationstart:gesture-wave"
        ])
    );
    wait_for(&mut page, "!document.body.dataset.gesture");
    assert_eq!(page.eval("document.body.dataset.gestures").unwrap(), "3");
}
