//! The input line's commands on the worker (`/v1/say`, `/v1/mic`,
//! `/v1/stop`): with wifedive they go to the call link; with another voice
//! there is no line, and they change nothing.

use super::*;

/// What the wifedive call link has been asked to send so far, reading the
/// status left out (the link reads it as it starts watching).
fn calls(droid: &Droid) -> Vec<&'static str> {
    let asked = droid.hooks.link_asked.as_ref().map_or_else(Vec::new, |a| a.lock().unwrap().clone());
    asked.into_iter().filter(|m| *m != "get-status").collect()
}

/// Enter in the line is one `say` through the call link, with the typed
/// text, and Stop one `end-call`; the microphone flips what the line shows,
/// and Stop puts it back to the microphone.
#[tokio::test]
async fn wifedive_enter_is_one_say_and_stop_one_end_call() {
    let (dir, droid) = call::signed_in_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    assert_eq!(events.first["line"], json!({"mic": false, "level": 0.0}), "ready, the meter still: {}", events.first);

    let reply = page_post(&droid, "/v1/mic", b"on").await;
    assert!(reply.starts_with("HTTP/1.1 204"), "{reply}");
    let frame = events.next_where(|v| v["line"]["mic"] == true).await;
    assert_eq!(frame["line"]["level"], json!(0.0), "no level until the call's audio sends one");
    assert!(!calls(&droid).contains(&"say"), "the microphone sends nothing");

    let reply = page_post(&droid, "/v1/say", b"play C E G").await;
    assert!(reply.starts_with("HTTP/1.1 204"), "sent: {reply}");
    assert_eq!(calls(&droid), ["say"]);
    assert_eq!(
        super::call::sent(&dir).last(),
        Some(&("say".to_owned(), json!({"text": "play C E G", "own_windows": [], "own_processes": [], "trigger": "click"})))
    );
    // On the command's standard input: never on its command line.
    assert!(!super::call::command_lines(&dir).contains("C E G"), "{}", super::call::command_lines(&dir));

    let reply = page_post(&droid, "/v1/stop", b"").await;
    assert!(reply.starts_with("HTTP/1.1 204"), "{reply}");
    events.next_where(|v| v["line"]["mic"] == false).await;
    eventually("one end-call", || (calls(&droid) == ["say", "end-call"]).then_some(())).await;
    assert_eq!(droid.status().session, None, "the droid opened no session of its own");
}

/// A `say` wifedive refused: the page keeps the text (503), and the error
/// card says why.
#[tokio::test]
async fn a_refused_say_keeps_the_text_and_shows_why() {
    let (dir, droid) = call::signed_in_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    std::fs::write(dir.path().join("home").join("fake-portos-fail"), "1 the computer is locked").unwrap();
    let reply = page_post(&droid, "/v1/say", b"play C E G").await;
    assert!(reply.starts_with("HTTP/1.1 503"), "not sent: the page keeps the text: {reply}");
    let frame = events.next_where(|v| v["state"] == "error").await;
    assert_eq!(frame["reason"], json!(crate::wifedive::CALL_FAILED), "{frame}");
    assert!(!frame.to_string().contains("play C E G"), "the text is not shown back: {frame}");
}

/// Another voice has no line: no frame carries one, and the line's
/// commands, should a page send them, change nothing and reach no link.
#[tokio::test]
async fn other_voices_have_no_line_and_ignore_its_commands() {
    for voice in ["off", "live", "realtime"] {
        let (_dir, droid) = droid_on(voice, &[], Deadlines::default()).await;
        let mut events = Events::open(droid.url().unwrap()).await;
        assert!(events.first.get("line").is_none(), "{voice}: {}", events.first);
        assert!(droid.hooks.link_asked.is_none(), "{voice}: no call link");
        // Accepted and ignored; the text, never sent, is refused.
        for (path, body, status) in [("/v1/mic", &b"on"[..], 204), ("/v1/say", b"play C E G", 503), ("/v1/stop", b"", 204)] {
            let reply = page_post(&droid, path, body).await;
            assert!(reply.starts_with(&format!("HTTP/1.1 {status}")), "{voice} {path}: {reply}");
        }
        // The next frame (a show signal) is the one before, unchanged.
        droid.handle().show_avatar().await.unwrap();
        let frame = events.next_where(|v| v["show"].is_number()).await;
        assert!(frame.get("line").is_none(), "{voice}: {frame}");
        assert_eq!(frame["state"], "idle", "{voice}: {frame}");
        let s = droid.status();
        assert_eq!((s.state.as_str(), s.session), ("idle", None), "{voice}");
    }
}

/// A submit shows the call connecting and Stop at once, then active with what the route says; the
/// microphone button is not needed for it.
#[tokio::test]
async fn a_submit_shows_the_call_starting_then_active_with_stop() {
    let (dir, droid) = call::signed_in_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    std::fs::write(dir.path().join("home").join("fake-portos-say.json"), r#"{"callState": "open"}"#).unwrap();
    let reply = page_post(&droid, "/v1/say", b"play C E G").await;
    assert!(reply.starts_with("HTTP/1.1 204"), "{reply}");
    let starting = events.next_where(|v| v["call"] == "connecting").await;
    assert_eq!(starting["line"]["mic"], json!(true), "Stop at once: {starting}");
    let active = events.next_where(|v| v["call"] == "listening").await;
    assert_eq!((&active["line"]["mic"], &active["session"]), (&json!(true), &starting["session"]), "{active}");
}

/// A submit that fails: the card shows, no call is up, and the button is the microphone again.
#[tokio::test]
async fn a_failed_submit_shows_starting_then_failed_and_the_microphone() {
    let (dir, droid) = call::signed_in_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    std::fs::write(dir.path().join("home").join("fake-portos-fail"), "1 the computer is locked").unwrap();
    let reply = page_post(&droid, "/v1/say", b"play C E G").await;
    assert!(reply.starts_with("HTTP/1.1 503"), "{reply}");
    let starting = events.next_where(|v| v["call"] == "connecting").await;
    assert_eq!(starting["line"]["mic"], json!(true), "{starting}");
    let failed = events.next_where(|v| v["state"] == "error").await;
    assert_eq!((&failed["line"]["mic"], failed.get("call")), (&json!(false), None), "{failed}");
}

/// The server ends a call the microphone button turned on (`SKYDIVE_CALL_ENDED`, reason "server"):
/// the card shows as before, and the line is the microphone again, not a stuck Stop.
#[tokio::test]
async fn a_call_the_server_ends_gives_the_microphone_back() {
    let (dir, droid) = call::signed_in_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    call::watcher(&dir).await;
    assert!(page_post(&droid, "/v1/mic", b"on").await.starts_with("HTTP/1.1 204"));
    events.next_where(|v| v["line"]["mic"] == true).await;
    call::attributes(&dir, json!({"callState": "open"}));
    events.next_where(|v| v["call"] == "listening").await;
    call::attributes(&dir, json!({"callState": "idle", "reason": "server"}));
    let frame = events.next_where(|v| v["state"] == "error").await;
    assert_eq!(frame["reason"], json!(crate::wifedive::cards::CALL_ENDED), "{frame}");
    assert_eq!((&frame["line"]["mic"], frame.get("call")), (&json!(false), None), "the microphone is back: {frame}");
}

/// A call that ends while a `say` is in flight, and a `say` that fails after the microphone was on:
/// neither leaves Stop showing.
#[tokio::test]
async fn a_failed_say_after_the_microphone_gives_the_microphone_back() {
    let (dir, droid) = call::signed_in_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    assert!(page_post(&droid, "/v1/mic", b"on").await.starts_with("HTTP/1.1 204"));
    events.next_where(|v| v["line"]["mic"] == true).await;
    std::fs::write(dir.path().join("home").join("fake-portos-fail"), "1 the computer is locked").unwrap();
    let reply = page_post(&droid, "/v1/say", b"play C E G").await;
    assert!(reply.starts_with("HTTP/1.1 503"), "{reply}");
    let failed = events.next_where(|v| v["state"] == "error").await;
    assert_eq!((&failed["line"]["mic"], failed.get("call")), (&json!(false), None), "{failed}");
}
