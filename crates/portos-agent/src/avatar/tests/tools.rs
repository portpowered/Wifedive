//! Camera, gesture and surface routes over the open avatar page.

use super::*;

impl Events {
    /// The next `look` event's request id.
    async fn look(&mut self) -> u64 {
        loop {
            let event = String::from_utf8(self.until(b"\n\n").await).unwrap();
            if let Some(json) = event.strip_prefix("event: look\ndata: ") {
                let v: serde_json::Value = serde_json::from_str(json.trim_end()).unwrap();
                return v["id"].as_u64().unwrap();
            }
        }
    }
}

const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 0xFF, 0xD9];

fn reason(e: &RpcError) -> Option<&str> {
    e.data.as_ref().and_then(|d| d.get("reason")).and_then(serde_json::Value::as_str)
}

#[tokio::test]
async fn camera_without_a_page_is_typed() {
    let (server, _rx) = plain_server().await;
    let e = server.camera().look(WAIT).await.unwrap_err();
    assert_eq!(e.code, error_codes::UNAVAILABLE);
    assert_eq!(e.kind(), Some("UNAVAILABLE"));
    assert_eq!(reason(&e), Some(NO_AVATAR_PAGE));
}

#[tokio::test]
async fn the_page_answers_a_look_with_its_picture() {
    let (server, _rx) = plain_server().await;
    let mut page = Events::open(&server).await;
    page.frame().await;
    let camera = server.camera();
    let look = tokio::spawn(async move { camera.look(WAIT).await });
    let id = page.look().await;
    // Only an id the worker issued, only with the token, only a JPEG, capped.
    assert_eq!(request(&server, "POST", &format!("/v1/look/{}", id + 1), JPEG).await.status, 404);
    assert_eq!(request(&server, "POST", "/v1/look/x", JPEG).await.status, 404);
    assert_eq!(request(&server, "GET", &format!("/v1/look/{id}"), b"").await.status, 405);
    assert_eq!(request(&server, "POST", &format!("/v1/look/{id}"), b"not a jpeg").await.status, 400);
    let raw = format!("POST /v1/look/{id} HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\n\r\n", host(&server), JPEG.len());
    let mut forbidden = raw.into_bytes();
    forbidden.extend_from_slice(JPEG);
    assert_eq!(exchange(&server, &forbidden).await.status, 403);
    let raw = format!(
        "POST /v1/look/{id}?t={} HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\n\r\n",
        server.token(),
        host(&server),
        MAX_PICTURE + 1
    );
    assert_eq!(exchange(&server, raw.as_bytes()).await.status, 413);
    assert_eq!(request(&server, "POST", &format!("/v1/look/{id}"), JPEG).await.status, 204);
    assert_eq!(look.await.unwrap().unwrap(), JPEG);
    // Answered: a second picture for it is refused.
    assert_eq!(request(&server, "POST", &format!("/v1/look/{id}"), JPEG).await.status, 404);
}

#[tokio::test]
async fn a_page_without_a_camera_says_so() {
    let (server, _rx) = plain_server().await;
    let mut first = Events::open(&server).await;
    let mut second = Events::open(&server).await;
    first.frame().await;
    second.frame().await;
    // One page has no camera, the other has: the picture wins.
    let camera = server.camera();
    let look = tokio::spawn(async move { camera.look(WAIT).await });
    let id = first.look().await;
    assert_eq!(second.look().await, id);
    assert_eq!(request(&server, "POST", &format!("/v1/look/{id}/none"), b"").await.status, 204);
    assert_eq!(request(&server, "POST", &format!("/v1/look/{id}"), JPEG).await.status, 204);
    assert_eq!(look.await.unwrap().unwrap(), JPEG);
    // Neither has one: no camera.
    let camera = server.camera();
    let look = tokio::spawn(async move { camera.look(WAIT).await });
    let id = first.look().await;
    for _ in 0..2 {
        assert_eq!(request(&server, "POST", &format!("/v1/look/{id}/none"), b"").await.status, 204);
    }
    let e = look.await.unwrap().unwrap_err();
    assert_eq!((e.code, reason(&e)), (error_codes::UNAVAILABLE, Some(NO_CAMERA)));
    drop(second);
}

#[tokio::test]
async fn a_page_that_does_not_answer_times_out() {
    let (server, _rx) = plain_server().await;
    let mut page = Events::open(&server).await;
    page.frame().await;
    let e = server.camera().look(Duration::from_millis(200)).await.unwrap_err();
    assert_eq!((e.code, reason(&e)), (error_codes::TIMEOUT, Some(CAMERA_TIMEOUT)));
    // The request is gone: a late picture is refused.
    let id = page.look().await;
    assert_eq!(request(&server, "POST", &format!("/v1/look/{id}"), JPEG).await.status, 404);
}

impl Events {
    /// The next `gesture` event.
    async fn gesture(&mut self) -> serde_json::Value {
        loop {
            let event = String::from_utf8(self.until(b"\n\n").await).unwrap();
            if let Some(json) = event.strip_prefix("event: gesture\ndata: ") {
                return serde_json::from_str(json.trim_end()).unwrap();
            }
        }
    }
}

#[tokio::test]
async fn a_gesture_goes_to_the_open_page() {
    let (server, _rx) = plain_server().await;
    let gestures = server.gestures();
    // No page: nothing can show it.
    let e = gestures.show("wave").unwrap_err();
    assert_eq!(e.code, error_codes::UNAVAILABLE);
    assert_eq!(reason(&e), Some(NO_AVATAR_PAGE));

    let mut page = Events::open(&server).await;
    page.frame().await;
    assert_eq!(gestures.show("wave").unwrap().duration_ms, 1900);
    assert_eq!(page.gesture().await, serde_json::json!({"id": 2, "name": "wave", "ms": 1900}));
    gestures.show("nod").unwrap();
    assert_eq!(page.gesture().await["name"], "nod");

    // An unknown name is the caller's mistake, and the page hears nothing.
    for name in ["moonwalk", "Wave", "../wave", ""] {
        let e = gestures.show(name).unwrap_err();
        assert_eq!(e.code, error_codes::INVALID_PARAMS, "{name}");
        assert_eq!(e.kind(), Some("INVALID_PARAMS"));
        assert_eq!(reason(&e), Some(UNKNOWN_GESTURE));
        assert!(e.message.contains("wave, nod"), "{}", e.message);
    }
    gestures.show("shake_head").unwrap();
    assert_eq!(page.gesture().await["name"], "shake_head");

    // The same gesture while it plays is not started again (the brain's
    // tool and the droid's words may both ask for it); another one is.
    assert_eq!(gestures.show("shake_head").unwrap().name, "shake_head");
    gestures.show("thumbs_up").unwrap();
    assert_eq!(page.gesture().await["name"], "thumbs_up", "the second shake_head reached the page");
}

#[tokio::test]
async fn the_page_gets_a_gestures_definition_by_its_bare_name() {
    let root = tempfile::tempdir().unwrap();
    let emotes = root.path().join("emotes");
    std::fs::create_dir(&emotes).unwrap();
    let bow = r#"{"format":1,"name":"bow","duration_ms":800,"keyframes":[{"t_ms":0},{"t_ms":800,"bones":{"spine":[20,0,0]}}]}"#;
    std::fs::write(emotes.join("bow.json"), bow).unwrap();
    let (server, _rx) = with_files(None, Some(emotes)).await;
    // What vrm.js asks for: `/v1/emotes/<name>`, no extension.
    let reply = get(&server, "/v1/emotes/wave").await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("content-type"), Some("application/json"));
    let wave: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!((wave["name"].as_str(), wave["duration_ms"].as_u64()), (Some("wave"), Some(1900)));
    assert_eq!(get(&server, "/v1/emotes/bow").await.body, bow.as_bytes());
    // The file itself is still there by its file name.
    assert_eq!(get(&server, "/v1/emotes/bow.json").await.body, bow.as_bytes());
    assert_eq!(get(&server, "/v1/emotes/moonwalk").await.status, 404);
    // The built-ins need no emotes folder.
    let (bare, _rx) = plain_server().await;
    assert_eq!(get(&bare, "/v1/emotes/nod").await.status, 200);
    assert_eq!(get(&bare, "/v1/emotes/bow").await.status, 404);
}

/// A surface with one button, as `generative-ui` `show-surface` carries it.
fn card() -> serde_json::Value {
    serde_json::json!({
        "surfaceId": "kitchen",
        "a2ui": [
            {"version": "1.0", "createSurface": {"surfaceId": "kitchen", "catalogId": crate::surface::catalog::BASIC_CATALOG}},
            {"version": "1.0", "updateComponents": {"surfaceId": "kitchen", "components": [
                {"id": "root", "component": "Card", "child": "off"},
                {"id": "off", "component": "Button", "child": "label", "action": {"event": {"name": "turn-off", "context": {"device": "kitchen"}}}},
                {"id": "label", "component": "Text", "text": "Turn off"},
            ]}},
        ],
    })
}

#[tokio::test]
async fn surface_streams_and_its_button_becomes_a_turn() {
    let (server, mut rx) = plain_server().await;
    let mut events = Events::at(&server, "/v1/surface/events").await;
    assert_eq!(events.frame().await, serde_json::Value::Null);

    server.surfaces().show(&card()).unwrap();
    let shown = events.frame().await;
    assert_eq!(shown["surfaceId"], "kitchen");
    assert_eq!(shown["visible"], true);
    assert_eq!(shown["components"].as_array().unwrap().len(), 3);

    let click = br#"{"surfaceId":"kitchen","componentId":"off"}"#;
    let (asked, answered) = tokio::join!(request(&server, "POST", "/v1/surface/action", click), async {
        let AvatarRequest::Action { text, external: false, reply } = next_request(&mut rx).await else { panic!("not an action") };
        assert!(text.starts_with("Screen action turn-off on surface kitchen."), "{text}");
        reply.send(Ok(())).unwrap();
    });
    let () = answered;
    assert_eq!(asked.status, 204);

    // Busy: 409. Not set up: 503.
    for (answer, status) in [(MachineError::Busy, 409), (MachineError::NotReady, 503)] {
        let (asked, ()) = tokio::join!(request(&server, "POST", "/v1/surface/action", click), async {
            let AvatarRequest::Action { reply, .. } = next_request(&mut rx).await else { panic!("not an action") };
            reply.send(Err(answer)).unwrap();
        });
        assert_eq!(asked.status, status);
    }

    // The page behind the droid: no turn.
    let stale = request(&server, "POST", "/v1/surface/action", br#"{"surfaceId":"kitchen","componentId":"label"}"#).await;
    assert_eq!(stale.status, 409);
    let stale = request(&server, "POST", "/v1/surface/action", br#"{"surfaceId":"other","componentId":"off"}"#).await;
    assert_eq!(stale.status, 409);
    assert_eq!(request(&server, "POST", "/v1/surface/action", b"not json").await.status, 400);
    assert_eq!(get(&server, "/v1/surface/action").await.status, 405);
    assert!(rx.try_recv().is_err());

    // Putting it away keeps the surface, hidden.
    assert_eq!(request(&server, "POST", "/v1/surface/hide", br#"{"surfaceId":"kitchen"}"#).await.status, 204);
    assert_eq!(events.frame().await["visible"], false);
    assert_eq!(request(&server, "POST", "/v1/surface/hide", br#"{"surfaceId":"other"}"#).await.status, 409);

    server.surfaces().close(&serde_json::json!({"surfaceId": "kitchen"})).unwrap();
    assert_eq!(events.frame().await, serde_json::Value::Null);

    // The worker gone: the page learns it.
    server.surfaces().show(&card()).unwrap();
    drop(rx);
    assert_eq!(request(&server, "POST", "/v1/surface/action", click).await.status, 503);
}

/// A subtitle line's readings: JSON segments, the line's text unchanged.
#[tokio::test]
async fn readings_are_segments_with_ruby() {
    let (server, mut rx) = plain_server().await;
    let reply = request(&server, "POST", "/v1/readings", "我爱Rust！".as_bytes()).await;
    assert_eq!((reply.status, reply.header("content-type")), (200, Some("application/json")));
    let line: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(
        line,
        serde_json::json!({"lang": "zh-Hans", "segments": [
            {"text": "我", "reading": "wǒ"}, {"text": "爱", "reading": "ài"}, {"text": "Rust！"}
        ]})
    );
    let reply = request(&server, "POST", "/v1/readings", b"Hello.").await;
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&reply.body).unwrap()["segments"], serde_json::json!([{"text": "Hello."}]));
    assert_eq!(request(&server, "POST", "/v1/readings", b"\xff\xfe").await.status, 400);
    assert_eq!(request(&server, "POST", "/v1/readings", &vec![b'a'; readings::MAX_TEXT + 1]).await.status, 413);
    assert_eq!(get(&server, "/v1/readings").await.status, 405);
    // Nothing reaches the worker.
    assert!(rx.try_recv().is_err());
}
