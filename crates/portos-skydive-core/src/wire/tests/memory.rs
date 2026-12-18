//! Inbound memory events: updates (inline and chunked, under either naming), history and
//! attachment requests (plan 8.5, M8).

use super::*;

#[test]
fn decodes_the_small_memory_messages() {
    let mut a = arena();
    let cases: Vec<(&str, In)> = vec![
        (
            r#"{"type":"memory.history.request","event_id":"e","origin_revision":11144,"page_index":2,"stream":"gzip-binary-v1"}"#,
            In::HistoryRequest(HistoryRequest { origin: Revision(11144), page: 2, stream: HistoryStream::GzipBinaryV1 }),
        ),
        (
            r#"{"type":"memory.history.request","origin_revision":1,"page_index":0}"#,
            In::HistoryRequest(HistoryRequest { origin: Revision(1), page: 0, stream: HistoryStream::Legacy }),
        ),
        (
            r#"{"type":"memory.attachment.request","transfer_id":"t","attachment_id":"a","update_id":"u"}"#,
            In::AttachmentRequest { transfer: AttachmentRef { transfer_id: id("t"), attachment_id: id("a") }, update_id: Some(id("u")) },
        ),
        (
            r#"{"type":"memory.attachment.unavailable","transfer_id":"t","attachment_id":"a"}"#,
            In::AttachmentUnavailable(AttachmentRef { transfer_id: id("t"), attachment_id: id("a") }),
        ),
    ];
    for (t, want) in cases {
        assert_eq!(decode_text(t, &mut *a).unwrap(), want, "{t}");
    }
}

#[test]
fn memory_update_keeps_the_body_span_and_header() {
    let t = r#"{"event_id":"e","type":"memory.update", "update" : {"update_id":"4647a2b6","base_revision":11144,"next_task_id":209,"upsert_tasks":[],"delete_task_ids":[],"upsert_items":[{"id":"s","ciphertext":"A}\"{"}],"upsert_files":[],"delete_file_ids":[]} }"#;
    let mut a = arena();
    let In::MemoryUpdate(m) = decode_text(t, &mut a).unwrap() else { panic!() };
    let u = m.update.unwrap();
    assert!(m.chunk.is_none());
    assert_eq!((u.update_id, u.base_revision, u.next_task_id), (Some(id("4647a2b6")), Some(Revision(11144)), Some(209)));
    assert_eq!(
        u.body.slice(t, &a),
        Some(
            r#"{"update_id":"4647a2b6","base_revision":11144,"next_task_id":209,"upsert_tasks":[],"delete_task_ids":[],"upsert_items":[{"id":"s","ciphertext":"A}\"{"}],"upsert_files":[],"delete_file_ids":[]}"#
        )
    );
    // A wrong-typed `update_id` or `base_revision`, or no body, is the codec's refusal (plan 8.5).
    let t = r#"{"type":"memory.update","update":{"update_id":5,"base_revision":"x"}}"#;
    assert_eq!(reason(t), RejectReason::BadEvent("update.update_id"));
    assert_eq!(reason(r#"{"type":"memory.update"}"#), RejectReason::BadEvent("memory.update"));
    assert_eq!(reason(r#"{"type":"memory.update","update":[1]}"#), RejectReason::BadEvent("update"));
}

/// Keys are read unescaped, as `serde_json`'s map read them: an escaped `"update"` (and escaped
/// keys inside it) is the update, and the body span is the object's text as written.
#[test]
fn an_escaped_update_key_is_the_update() {
    let t = r#"{"type":"memory.update","upd\u0061te":{"upd\u0061te_id":"u\u0031","base_revision":7,"next_task_id":1,"tasks":[],"delete_task_ids":[],"files":[],"delete_file_ids":[]}}"#;
    let mut a = arena();
    let In::MemoryUpdate(m) = decode_text(t, &mut a).unwrap() else { panic!() };
    let u = m.update.unwrap();
    assert_eq!((u.update_id, u.base_revision), (Some(id("u1")), Some(Revision(7))));
    assert_eq!(
        u.body.slice(t, &a),
        Some(
            r#"{"upd\u0061te_id":"u\u0031","base_revision":7,"next_task_id":1,"tasks":[],"delete_task_ids":[],"files":[],"delete_file_ids":[]}"#
        )
    );
    // The last of duplicate keys wins, escaped or not.
    let body = r#""base_revision":1,"next_task_id":1,"tasks":[],"delete_task_ids":[],"files":[],"delete_file_ids":[]"#;
    let t = format!(r#"{{"type":"memory.update","update":{{"update_id":"a",{body}}},"\u0075pdate":{{"update_id":"b",{body}}}}}"#);
    let In::MemoryUpdate(m) = decode_text(&t, &mut *arena()).unwrap() else { panic!() };
    assert_eq!(m.update.unwrap().update_id, Some(id("b")));
}

#[test]
fn memory_chunk_spans_base64_and_counts_its_bytes() {
    let both = r#"{"type":"memory.update","chunk":{"update_id":"adv-chunk-ok","index":0,"count":2,"data":"eyJ1cGRhdGVfaWQiOiJh"},"update":{"update_id":"both"}}"#;
    assert_eq!(reason(both), RejectReason::BadEvent("memory.update"), "one body, as the reference's decoder");
    let t = r#"{"type":"memory.update","chunk":{"update_id":"adv-chunk-ok","index":0,"count":2,"data":"eyJ1cGRhdGVfaWQiOiJh"}}"#;
    let mut a = arena();
    let In::MemoryUpdate(m) = decode_text(t, &mut a).unwrap() else { panic!() };
    assert!(m.update.is_none());
    let c = m.chunk.unwrap();
    assert_eq!((c.update_id, c.index, c.count, c.len), (id("adv-chunk-ok"), 0, 2, 15));
    let b64 = c.data.slice(t, &a).unwrap();
    assert_eq!(b64, "eyJ1cGRhdGVfaWQiOiJh");
    let mut out = [0u8; 15];
    assert_eq!(decode_base64(b64, &mut out), Some(15));
    assert_eq!(&out, br#"{"update_id":"a"#);
    let bad =
        |data: &str| reason(&format!(r#"{{"type":"memory.update","chunk":{{"update_id":"u","index":0,"count":1,"data":"{data}"}}}}"#));
    assert_eq!(bad("abc"), RejectReason::BadEvent("chunk.data"));
    assert_eq!(bad("ab=c"), RejectReason::BadEvent("chunk.data"));
    assert_eq!(bad("ab\\/c"), RejectReason::BadEvent("chunk.data"));
    assert_eq!(
        reason(r#"{"type":"memory.update","chunk":{"update_id":"u","index":-1,"count":1,"data":""}}"#),
        RejectReason::BadEvent("chunk.index")
    );
    assert_eq!(reason(r#"{"type":"memory.update","chunk":{"index":0,"count":1,"data":""}}"#), RejectReason::BadEvent("chunk.update_id"));
    assert_eq!(reason(r#"{"type":"memory.update","chunk":{"update_id":"u","index":0,"count":1}}"#), RejectReason::BadEvent("chunk.data"));
    let t = r#"{"type":"memory.attachment.chunk","transfer_id":"t","attachment_id":"a","index":1,"count":3,"data":"AAEC"}"#;
    let In::AttachmentChunk(c) = decode_text(t, &mut a).unwrap() else { panic!() };
    assert_eq!((c.index, c.count, c.len, c.data.slice(t, &a)), (1, 3, 3, Some("AAEC")));
    a.reset();
    if cfg!(debug_assertions) {
        assert_eq!(c.data.slice(t, &a), None, "a span read after the arena's reset is stale");
        assert_eq!(a.stale(), 1);
    }
}

/// Plan 8.5, M8 (review 32 ruling): an update has the body the reference requires, under the real
/// server's names (`tasks`, `items`, `files`, as recorded) or the reference's (`upsert_*`); one it
/// cannot decode closes, inline or joined from chunks, before any store write.
#[test]
fn a_memory_update_body_has_the_required_shape_under_either_naming() {
    // The body as the real server sent it (`active-session-submit`, `real-server-active-submit-144`).
    let real = r#"{"update_id":"upd:1","base_revision":11144,"next_task_id":209,"tasks":[],"delete_task_ids":[],"items":[{"id":"session#/window0/item000002","kind":"reasoning","task_ids":[],"revision":1,"ciphertext_len":164}],"files":[],"delete_file_ids":[]}"#;
    let reference = r#"{"update_id":"upd:1","base_revision":11144,"next_task_id":209,"upsert_tasks":[{"id":3}],"delete_task_ids":[1,2],"upsert_items":[],"delete_item_ids":["i"],"upsert_files":[],"delete_file_ids":["f"]}"#;
    for body in [real, reference] {
        let In::MemoryUpdate(m) = decode_text(&format!(r#"{{"type":"memory.update","update":{body}}}"#), &mut *arena()).unwrap() else {
            panic!()
        };
        assert_eq!(m.update.unwrap().update_id, Some(id("upd:1")));
        let h = crate::wire::decode_update_header(body.as_bytes(), &TaskQuery::default()).unwrap();
        assert_eq!((h.update_id, h.base_revision), (Some(id("upd:1")), Some(Revision(11144))));
    }
    let base = r#""update_id":"u","base_revision":1"#;
    let bad = [
        (r#""tasks":[],"delete_task_ids":[],"files":[],"delete_file_ids":[]"#, "next_task_id"),
        (r#""next_task_id":-1,"tasks":[],"delete_task_ids":[],"files":[],"delete_file_ids":[]"#, "next_task_id"),
        (r#""next_task_id":1,"delete_task_ids":[],"files":[],"delete_file_ids":[]"#, "tasks"),
        (r#""next_task_id":1,"tasks":[1],"delete_task_ids":[],"files":[],"delete_file_ids":[]"#, "tasks"),
        (r#""next_task_id":1,"upsert_tasks":{},"delete_task_ids":[],"files":[],"delete_file_ids":[]"#, "tasks"),
        (r#""next_task_id":1,"tasks":[],"files":[],"delete_file_ids":[]"#, "delete_task_ids"),
        (r#""next_task_id":1,"tasks":[],"delete_task_ids":["1"],"files":[],"delete_file_ids":[]"#, "delete_task_ids"),
        (r#""next_task_id":1,"tasks":[],"delete_task_ids":[],"delete_file_ids":[]"#, "files"),
        (r#""next_task_id":1,"tasks":[],"delete_task_ids":[],"files":[],"delete_file_ids":[2]"#, "delete_file_ids"),
        (r#""next_task_id":1,"tasks":[],"delete_task_ids":[],"files":[]"#, "delete_file_ids"),
        (r#""next_task_id":1,"tasks":[],"delete_task_ids":[],"items":"x","files":[],"delete_file_ids":[]"#, "items"),
        (r#""next_task_id":1,"tasks":[],"delete_task_ids":[],"files":[],"delete_file_ids":[],"delete_item_ids":[1]"#, "delete_item_ids"),
    ];
    for (rest, field) in bad {
        let body = format!("{{{base},{rest}}}");
        assert_eq!(reason(&format!(r#"{{"type":"memory.update","update":{body}}}"#)), RejectReason::BadEvent(field), "{body}");
        let header = crate::wire::decode_update_header(body.as_bytes(), &TaskQuery::default()).unwrap_err().reason;
        assert_eq!(header, RejectReason::BadEvent(field), "joined: {body}");
    }
}

/// Review 32: joined chunk bytes the reference cannot decode at all (not UTF-8, not JSON, not one
/// object) are `BadEvent`, which closes the session, as a malformed body is.
#[test]
fn a_joined_body_that_is_not_one_json_object_is_a_bad_event() {
    let cases: [&[u8]; 6] = [&[0xff, 0xfe, b'{'], b"", br#"{"update_id":"u","#, b"[1,2]", b"null", b"7"];
    for bytes in cases {
        let header = crate::wire::decode_update_header(bytes, &TaskQuery::default()).unwrap_err().reason;
        assert_eq!(header, RejectReason::BadEvent("memory.update"), "{bytes:?}");
    }
}

#[test]
fn task_matching_uses_the_stores_list_when_both_names_are_present() {
    let body = r#"{"update_id":"u","base_revision":1,"next_task_id":4,"tasks":[{"id":3,"state":"done"}],"upsert_tasks":[],"delete_task_ids":[],"files":[],"delete_file_ids":[]}"#;
    let query = TaskQuery { task: Some(3), ..TaskQuery::default() };
    assert_eq!(crate::wire::decode_task_changes(body, &query).unwrap().completed, Some(3));
    assert_eq!(crate::wire::decode_update_header(body.as_bytes(), &query).unwrap().tasks.completed, Some(3));
}
