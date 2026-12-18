//! Only GET may forward a menu opening or consume a snapshot cursor.

use super::*;
use serde_json::{Value, json};

#[tokio::test]
async fn tasks_head_preserves_the_cursor_and_never_records_a_menu_opening() {
    let (server, mut rx) = plain_server().await;
    let (first, ()) = tokio::join!(get(&server, "/v1/tasks"), async {
        let AvatarRequest::Tasks { cursor: None, reply } = next_request(&mut rx).await else { panic!("expected the menu read") };
        reply.send(Ok(json!({"tasks": [], "cursor": "next"}))).unwrap();
    });
    assert_eq!(first.status, 200);
    let page: Value = serde_json::from_slice(&first.body).unwrap();
    let next = format!("/v1/tasks?cursor={}", page["cursor"].as_str().unwrap());

    // The worker can emit tasks_and_notes only if it receives a read. Catch any
    // forwarding immediately, even if the route is waiting for the reply.
    for path in ["/v1/tasks", &next] {
        let head = tokio::select! {
            response = request(&server, "HEAD", path, b"") => response,
            _ = rx.recv() => panic!("HEAD reached the worker"),
        };
        assert_eq!(head.status, 405);
        assert_eq!(head.body, b"");
        assert!(rx.is_empty());
    }

    let (last, ()) = tokio::join!(get(&server, &next), async {
        let AvatarRequest::Tasks { cursor, reply } = next_request(&mut rx).await else { panic!("expected a continuation") };
        assert_eq!(cursor.as_deref(), Some("next"));
        reply.send(Ok(json!({"tasks": [{"title": "Last"}]}))).unwrap();
    });
    assert_eq!(last.status, 200);
    assert_eq!(serde_json::from_slice::<Value>(&last.body).unwrap()["tasks"][0]["title"], "Last");
    assert!(rx.is_empty());
}
