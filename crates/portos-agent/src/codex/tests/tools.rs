use super::*;
use crate::codex::tools::{brain_event, camera_answer, end_call_answer, gesture_tool, surface_answer};

/// An open `/v1/events` stream, as the page holds it: the server's gesture
/// events read from it.
struct Page {
    stream: tokio::net::TcpStream,
    buf: Vec<u8>,
}

impl Page {
    async fn open(server: &crate::avatar::AvatarServer) -> Page {
        use tokio::io::AsyncWriteExt;
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", server.port())).await.unwrap();
        let raw = format!("GET /v1/events?t={} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n", server.token(), server.port());
        stream.write_all(raw.as_bytes()).await.unwrap();
        let mut page = Page { stream, buf: Vec::new() };
        // The head and the first frame: the stream is subscribed.
        page.until("\r\n\r\n").await;
        page.until("\n\n").await;
        page
    }

    async fn until(&mut self, end: &str) -> String {
        use tokio::io::AsyncReadExt;
        let read = async {
            loop {
                if let Some(at) = self.buf.windows(end.len()).position(|w| w == end.as_bytes()) {
                    return String::from_utf8(self.buf.drain(..at + end.len()).collect()).unwrap();
                }
                let mut chunk = [0u8; 4096];
                let n = self.stream.read(&mut chunk).await.unwrap();
                assert!(n > 0, "the stream ended");
                self.buf.extend_from_slice(&chunk[..n]);
            }
        };
        tokio::time::timeout(Duration::from_secs(10), read).await.unwrap()
    }

    /// The next gesture event's name.
    async fn gesture(&mut self) -> String {
        loop {
            if let Some(json) = self.until("\n\n").await.strip_prefix("event: gesture\ndata: ") {
                let v: Value = serde_json::from_str(json.trim_end()).unwrap();
                return v["name"].as_str().unwrap().to_owned();
            }
        }
    }
}

#[tokio::test]
async fn the_gesture_tool_plays_on_the_page_from_a_text_turn() {
    let home = tempfile::tempdir().unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let server = avatar().await;
    let brain = CodexBrain::start(&fake(), home.path(), tx, Some(server.camera()), Some(server.gestures()), None, false).await.unwrap();
    // No page open: the error is typed, and Codex goes on.
    assert_eq!(brain.turn("gesture nod").await.unwrap(), "gesture: NO_AVATAR_PAGE");
    let mut page = Page::open(&server).await;
    assert_eq!(brain.turn("gesture wave").await.unwrap(), "gesture: wave");
    assert_eq!(page.gesture().await, "wave");
    assert_eq!(brain.turn("gesture moonwalk").await.unwrap(), "gesture: UNKNOWN_GESTURE");
    assert_eq!(brain.turn("gesture nod").await.unwrap(), "gesture: nod");
    // The unknown one never reached the page.
    assert_eq!(page.gesture().await, "nod");
    brain.stop().await;
    assert_eq!(lines(home.path(), "threads.log", 1).await, ["thread-1 tools: camera,gesture"]);
    let answers: Vec<Value> = lines(home.path(), "gesture.jsonl", 4).await.iter().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(
        answers,
        [
            json!({"name": "nod", "success": false, "reason": "NO_AVATAR_PAGE"}),
            json!({"name": "wave", "success": true, "reason": null}),
            json!({"name": "moonwalk", "success": false, "reason": "UNKNOWN_GESTURE"}),
            json!({"name": "nod", "success": true, "reason": null}),
        ]
    );
}

/// `end_call` comes with a voice; a text turn has no call to hang up, so
/// it says so and nothing hangs up.
#[tokio::test]
async fn the_end_call_tool_in_a_text_turn_hangs_nothing_up() {
    let home = tempfile::tempdir().unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, true).await.unwrap();
    assert_eq!(
        brain.turn("end_call").await.unwrap(),
        "end_call: There is no voice call to hang up: this is a text request. Just answer it."
    );
    brain.stop().await;
    assert_eq!(lines(home.path(), "threads.log", 1).await, ["thread-1 tools: end_call"]);
    let answer: Value = serde_json::from_str(&lines(home.path(), "end_call.jsonl", 1).await[0]).unwrap();
    assert_eq!(answer["success"], false);
    while let Ok(event) = rx.try_recv() {
        assert_ne!(event, BrainEvent::HangUp);
    }
    assert_eq!(end_call_answer(true)["success"], true);
}

#[tokio::test]
async fn the_gesture_tool_lists_the_gestures() {
    let root = tempfile::tempdir().unwrap();
    let emotes = root.path().join("emotes");
    std::fs::create_dir(&emotes).unwrap();
    let bow = r#"{"format":1,"name":"bow","description":"A bow.","duration_ms":800,"keyframes":[{"t_ms":0},{"t_ms":800}]}"#;
    std::fs::write(emotes.join("bow.json"), bow).unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let server = crate::avatar::AvatarServer::start(0, None, Some(emotes), None, tx).await.unwrap();
    let tool = gesture_tool(&server.gestures());
    assert_eq!(tool["name"], GESTURE_TOOL);
    let names: Vec<&str> =
        tool.pointer("/inputSchema/properties/name/enum").unwrap().as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert_eq!(names, ["wave", "nod", "shake_head", "thumbs_up", "happy", "sad", "surprised", "thinking", "bow"]);
    let description = tool["description"].as_str().unwrap();
    assert!(description.contains("wave (A friendly wave") && description.contains("bow (A bow)"), "{description}");
    assert_eq!(tool.pointer("/inputSchema/required/0"), Some(&json!("name")));
}

#[test]
fn the_camera_answer_carries_the_picture_or_the_typed_error() {
    let ok = camera_answer(Ok(vec![0xFF, 0xD8, 0xFF]));
    assert_eq!(ok["success"], true);
    // The picture alone: from the brain's JavaScript, the answer's one
    // string is then exactly the `data:` URL that `image()` takes.
    assert_eq!(ok["contentItems"], json!([{"type": "inputImage", "imageUrl": "data:image/jpeg;base64,/9j/"}]));
    let failed = camera_answer(Err(crate::avatar::no_camera("none")));
    assert_eq!(failed["success"], false);
    let error: Value = serde_json::from_str(failed["contentItems"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(error["data"], json!({"type": "UNAVAILABLE", "reason": "NO_CAMERA"}));
}

#[test]
fn a_live_call_starts_with_its_rules_and_quiet_commentary_with_the_camera() {
    let developer = |text: &str| json!({"role": "developer", "text": text});
    let start = RealtimeStart::new("t", "v=0 offer");
    let live = call_params(&start, Voice::Live, Some("juniper"), (true, true, true));
    assert_eq!(live["initialItems"], json!([developer(LIVE_GESTURE_RULE), developer(LIVE_CAMERA_RULE), developer(LIVE_HANG_UP_RULE)]));
    assert_eq!(live["codexResponseHandoffMode"], "commentary");
    assert_eq!(live["voice"], "juniper", "the voice_name setting still names the voice");
    assert_eq!(live["threadId"], "t");

    // No camera: the gesture rule only, and GPT-Live voices the brain as before.
    let blind = call_params(&start, Voice::Live, None, (false, true, false));
    assert_eq!(blind["initialItems"], json!([developer(LIVE_GESTURE_RULE)]));
    assert!(blind.get("codexResponseHandoffMode").is_none() && blind.get("voice").is_none());
    let bare = call_params(&start, Voice::Live, None, (false, false, false));
    assert!(bare.get("initialItems").is_none());

    let realtime = RealtimeStart::realtime("t", "v=0 offer", "gpt-realtime-2.1", "marin", "low");
    let realtime = call_params(&realtime, Voice::Realtime, Some("juniper"), (true, true, true));
    assert!(realtime.get("initialItems").is_none() && realtime.get("codexResponseHandoffMode").is_none(), "{realtime}");
    assert_eq!(realtime["voice"], "marin");
}

fn note(raw: Value) -> Option<BrainEvent> {
    brain_event(&codex_jsonrpc::decode_value::<codex_jsonrpc::Codex>(raw).unwrap())
}

#[test]
fn transcript_and_login_notes_become_events() {
    assert_eq!(
        note(json!({"method": "thread/realtime/transcript/done", "params": {"threadId": "t", "role": "user", "text": "hi"}})),
        Some(BrainEvent::Transcript { role: "user".into(), text: "hi".into() })
    );
    assert_eq!(
        note(json!({"method": "thread/realtime/transcript/delta", "params": {"threadId": "t", "role": "assistant", "delta": "Waving"}})),
        Some(BrainEvent::TranscriptDelta { role: "assistant".into(), text: "Waving".into() })
    );
    assert_eq!(note(json!({"method": "thread/realtime/transcript/delta", "params": {"threadId": "t", "role": "assistant"}})), None);
    assert_eq!(
        note(json!({"method": "account/login/completed", "params": {"success": false}})),
        Some(BrainEvent::LoginCompleted { success: false })
    );
    assert_eq!(
        note(json!({"method": "thread/realtime/closed", "params": {"threadId": "t", "reason": "transport_closed"}})),
        Some(BrainEvent::CallClosed { thread: "t".into(), reason: Some("transport_closed".into()) })
    );
    assert_eq!(note(json!({"method": "item/started", "params": {}})), None);
}

#[tokio::test]
async fn the_surface_tools_draw_in_any_turn() {
    let home = tempfile::tempdir().unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let surfaces = Surfaces::new();
    let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, Some(surfaces.clone()), false).await.unwrap();
    // A text turn holds the IO, and the tool still answers at once.
    assert_eq!(brain.turn("show me the kitchen").await.unwrap(), "surface: Shown, sequence 1.");
    let shown = surfaces.get(&Value::Null).unwrap();
    assert_eq!(shown["surfaceId"], "kitchen");
    assert_eq!(shown["dataModel"], json!({"light": {"status": "On"}}));
    brain.stop().await;
    assert_eq!(lines(home.path(), "threads.log", 1).await, ["thread-1 tools: show_surface,update_surface,close_surface"]);
    assert_eq!(lines(home.path(), "surfaces.jsonl", 1).await, [r#"{"success":true,"text":"Shown, sequence 1."}"#]);
}

#[test]
fn a_surface_tool_answers_the_typed_error() {
    let surfaces = Surfaces::new();
    let failed = surface_answer(
        &surfaces,
        "update_surface",
        &json!({"surfaceId": "kitchen", "a2ui": [{"version": "1.0", "updateDataModel": {"surfaceId": "kitchen", "value": {}}}]}),
    );
    assert_eq!(failed["success"], false);
    let error: Value = serde_json::from_str(failed["contentItems"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(error["data"]["reason"], "SURFACE_NOT_HELD");
    let closed = surface_answer(&surfaces, "close_surface", &json!({"surfaceId": "kitchen"}));
    assert_eq!(closed["success"], false);
}
