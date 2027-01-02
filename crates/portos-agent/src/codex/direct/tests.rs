use super::*;

/// Exercise restart itself, without `DirectFailed`, hang-up or a subsequent
/// call (all three independently clear the same state).
#[tokio::test]
async fn restart_retires_all_in_flight_direct_call_state() {
    use crate::codex::{ClientInfo, Deadlines, Launch, Tools, launch::kill_tree, mpsc, watch};

    let home = tempfile::tempdir().unwrap();
    let launch = Launch {
        program: portos_testkit::workspace_bin("portos-fake-codex"),
        codex_home: home.path().to_owned(),
        client: ClientInfo::new("portos_agent", "Port OS agent", env!("CARGO_PKG_VERSION")),
        deadlines: Deadlines::default(),
    };
    let (child, io) = launch.start(launch.deadlines.initialize).await.unwrap();
    let (forward, _events) = mpsc::unbounded_channel();
    let (answers, _replies) = mpsc::unbounded_channel();
    let tools = Tools {
        calls: portos_inference::CallLedger::default(),
        usage: None,
        camera: None,
        gestures: None,
        surfaces: None,
        hang_up: true,
        answers,
        generation: 0,
    };
    let mut owner = Owner::new(launch, child, io, forward, tools, watch::channel(0).0);
    owner.direct = true;
    owner.direct_screen = true;
    owner.thread = Some("old".into());
    owner.direct_call.clone_from(&owner.thread);
    owner.turn_running = true;
    owner.turn = Some("turn".into());
    owner.turn_fresh = true;
    owner.replaced.clone_from(&owner.turn);
    owner.pending_line = Some(Spoken::new("waiting".into()));
    owner.screen_session = Some("old".into());
    owner.lines.first_time("waiting", Source::HandOff);
    owner.writing.wrote("item", "First. Unfinished");

    owner.restart("account/read").await.unwrap();
    let replacement = owner.child.lock().await.child.take().unwrap();
    kill_tree(replacement).await;
    assert_eq!(owner.tools.generation, 1);
    assert!(owner.direct && owner.direct_screen, "settings survive restart");
    assert!(owner.thread.is_none() && owner.direct_call.is_none());
    assert!(!owner.turn_running && owner.turn.is_none() && !owner.turn_fresh);
    assert!(owner.replaced.is_none() && owner.pending_line.is_none());
    assert!(owner.screen_session.is_none() && owner.lines.0.is_empty());
    assert!(owner.writing.item.is_empty() && owner.writing.text.is_empty() && owner.writing.said == 0);
}

#[test]
fn a_line_handed_over_and_transcribed_is_heard_once_whichever_comes_first() {
    let mut lines = Lines::default();
    assert!(lines.first_time("What's on my screen right now", Source::HandOff));
    assert!(!lines.first_time(" what's on my screen, right now?", Source::Transcript));
    // Said again: a new line.
    assert!(lines.first_time("What's on my screen right now", Source::Transcript));
    assert!(!lines.first_time("what's on my screen right now", Source::HandOff));
    // Two transcripts of the same words are two lines.
    assert!(lines.first_time("stop", Source::Transcript));
    assert!(lines.first_time("stop", Source::Transcript));
}

#[test]
fn the_users_line_is_read_from_a_hand_off() {
    let text = "<realtime_delegation>\n  <input>Draw a cat &amp; a dog</input>\n  <transcript_delta>user: Draw a cat</transcript_delta>\n</realtime_delegation>";
    assert_eq!(delegated_line(text).as_deref(), Some("Draw a cat & a dog"));
    assert_eq!(delegated_line("Draw a cat"), None);
    assert_eq!(delegated_line("<realtime_delegation><input> </input></realtime_delegation>"), None);
}

#[test]
fn a_control_result_gives_its_body_and_image() {
    let ok = json!({"content": [
        {"type": "text", "text": "{\"response\":{\"body\":{\"sessionId\":\"s1\",\"observationId\":\"o2\"}}}"},
        {"type": "image", "mimeType": "image/png", "data": "AAAA"}]});
    let answer = ToolAnswer::from_mcp(&ok);
    assert_eq!(find_str(&answer.body, "observationId"), Some("o2"));
    assert_eq!(answer.image.as_deref(), Some("data:image/png;base64,AAAA"));
    let failed = ToolAnswer::from_mcp(&json!({"isError": true, "content": [{"type": "text", "text": "SESSION_EXPIRED"}]}));
    assert!(failed.error.contains("SESSION_EXPIRED") && failed.image.is_none());
}

/// The brain's message is said a sentence at a time as it is written: the
/// first sentence goes as soon as it ends, the rest once the message is done.
#[test]
fn a_message_is_said_a_sentence_at_a_time() {
    let mut w = Writing::default();
    assert_eq!(w.wrote("m1", "It's mostly"), None);
    assert_eq!(w.wrote("m1", " white, version 3.5"), None, "3.5 is not a sentence end");
    assert_eq!(w.wrote("m1", "."), None, "a stop with nothing after it yet");
    assert_eq!(w.wrote("m1", " I drew a"), Some("It's mostly white, version 3.5.".to_owned()));
    assert_eq!(w.wrote("m1", " house! And"), Some("I drew a house!".to_owned()));
    assert_eq!(w.done("m1", "It's mostly white, version 3.5. I drew a house! And a tree."), Some("And a tree.".to_owned()));
    // A message whose deltas were missed is said whole when it is done.
    assert_eq!(w.done("m2", "Done."), Some("Done.".to_owned()));
    // Another message's deltas start afresh.
    assert_eq!(w.wrote("m3", "Yes. "), Some("Yes.".to_owned()));
    assert_eq!(w.done("m3", "Yes. "), None, "nothing left to say");
}
