//! Command previews and the codec's number rules (plan 8.5, M8).

use super::*;

fn ready_ink(points: &str) -> String {
    format!(
        r#"{{"type":"computer.commands","batch_seq":1,"updates":[{{"op":"ready","command_id":"k","command":{{"type":"computer.ink","tool":"bg","points":[{points}]}}}}]}}"#
    )
}

fn ink_preview(points: &str) -> String {
    format!(
        r#"{{"type":"computer.commands","batch_seq":1,"updates":[{{"op":"begin","command_id":"k","command_type":"computer.ink","preview":{{"tool":"bg","points":[{points}]}}}}]}}"#
    )
}

fn arena_with_room(room: usize) -> Box<Arena> {
    let mut a = arena();
    a.alloc_zeroed(65_536 - room).unwrap();
    a
}

#[test]
fn ready_ink_validates_every_point_before_allocating_payload() {
    // Exactly enough for the update, with and without room for the two-byte tool.
    for room in [UpdateList::RECORD_LEN, UpdateList::RECORD_LEN + 2] {
        for points in [r#""x,y""#, r#""x\u002cy""#, r#""1\u002c""#, r#""1,2","3\u002cx""#] {
            let mut a = arena_with_room(room);
            let at = a.used();
            let In::Commands(b) = decode_text(&ready_ink(points), &mut *a).unwrap() else { panic!() };
            assert_eq!(b.updates.get(&a, 0).unwrap().command, Some(Command::Invalid { type_name: id("computer.ink") }));
            assert_eq!(a.used(), at + UpdateList::RECORD_LEN);
        }
        let mut a = arena_with_room(room);
        let at = a.used();
        assert_eq!(decode_text(&ready_ink(r#""1\u002c2""#), &mut *a).unwrap_err().reason, RejectReason::ArenaFull);
        assert_eq!(a.used(), at);
    }
    let reason = decode_text(&ink_preview(r#""x\u002cy""#), &mut *arena_with_room(UpdateList::RECORD_LEN)).unwrap_err().reason;
    assert_eq!(reason, RejectReason::BadBatch("updates[].preview"));
}

#[test]
fn long_plain_and_escaped_points_share_the_ink_and_preview_grammar() {
    let at_cap = super::super::EVENT_MAX - ink_preview(r#""1\u002c2""#).len();
    for pad in [" ".repeat(256), " ".repeat(at_cap)] {
        for comma in [",", r"\u002c"] {
            let point = format!(r#""1{pad}{comma}2""#);
            let mut a = arena_with_room(UpdateList::RECORD_LEN + 2 + Points::POINT_BYTES);
            let In::Commands(b) = decode_text(&ready_ink(&point), &mut *a).unwrap() else { panic!() };
            let Some(Command::Ink(i)) = b.updates.get(&a, 0).unwrap().command else { panic!() };
            assert_eq!(i.points.iter(&a).collect::<Vec<_>>(), [Point { x: 1.0, y: 2.0 }]);

            let mut a = arena_with_room(UpdateList::RECORD_LEN);
            assert!(matches!(decode_text(&ink_preview(&point), &mut *a), Ok(In::Commands(_))));
        }
    }
    // The reference reads the first two comma-separated numbers and ignores the rest.
    let mut a = arena_with_room(UpdateList::RECORD_LEN + 2 + Points::POINT_BYTES);
    let In::Commands(b) = decode_text(&ready_ink(r#"" 1\u002c \u0032,junk""#), &mut *a).unwrap() else { panic!() };
    let Some(Command::Ink(i)) = b.updates.get(&a, 0).unwrap().command else { panic!() };
    assert_eq!(i.points.iter(&a).collect::<Vec<_>>(), [Point { x: 1.0, y: 2.0 }]);
}

/// Plan 8.5, M8: a preview the reference cannot decode fails the whole batch, which closes.
#[test]
fn previews_are_validated_and_a_bad_one_fails_the_batch() {
    let up = |u: &str| format!(r#"{{"type":"computer.commands","batch_seq":1,"updates":[{{"op":"begin","command_id":"p",{u}}}]}}"#);
    let good = [
        r#""preview":{}"#,
        r#""command_type":"computer.ink","preview":{"type":"computer.ink","tool":"pen2","points":["1,2"],"speed":2.5}"#,
        r#""command_type":"computer.text","preview":{"at":[1,2]}"#,
        r#""field":"points","append":["1,2","3,4"]"#,
        r#""field":"text","append":"My ke""#,
        r#""field":"text""#,
        r#""field":"color","append":7"#,
    ];
    for u in good {
        decode_text(&up(u), &mut *arena()).unwrap_or_else(|e| panic!("{u}: {e:?}"));
    }
    let bad = [
        (r#""field":7"#, "updates[].field"),
        (r#""field":"points""#, "updates[].append"),
        (r#""field":"points","append":"1,2""#, "updates[].append"),
        (r#""field":"points","append":[1]"#, "updates[].append"),
        (r#""field":"text","append":["a"]"#, "updates[].append"),
        (r#""command_type":5"#, "updates[].command_type"),
        (r#""preview":"x""#, "updates[].preview"),
        (r#""command_type":"computer.ink","preview":{"points":[]}"#, "updates[].preview"),
        (r#""command_type":"computer.ink","preview":{"tool":"crayon","points":[]}"#, "updates[].preview"),
        (r#""command_type":"computer.ink","preview":{"tool":"pen","points":[],"gesture":"wave"}"#, "updates[].preview"),
        (r#""command_type":"computer.ink","preview":{"tool":"pen","points":[],"speed":0}"#, "updates[].preview"),
    ];
    for (u, field) in bad {
        assert_eq!(reason(&up(u)), RejectReason::BadBatch(field), "{u}");
    }
}

/// Plan 8.5, M8 codec rows: NaN, Infinity and an overflowing exponent are not JSON; a bool or a
/// float where an integer is required is refused, never rounded.
#[test]
fn the_codec_refuses_nan_infinity_overflow_and_non_integers() {
    let sleep = |ms: &str| {
        format!(
            r#"{{"type":"computer.commands","batch_seq":1,"updates":[{{"op":"ready","command_id":"s","command":{{"type":"computer.sleep","ms":{ms}}}}}]}}"#
        )
    };
    for ms in ["NaN", "Infinity", "-Infinity", "1e400", "-1e400"] {
        assert_eq!(reason(&sleep(ms)), RejectReason::InvalidJson, "{ms}");
    }
    for seq in ["true", "1.0", "1e0", "\"1\""] {
        let t = format!(r#"{{"type":"computer.commands","batch_seq":{seq},"updates":[]}}"#);
        assert_eq!(reason(&t), RejectReason::BadBatch("batch_seq"), "{seq}");
    }
    for page in ["true", "0.0"] {
        let t = format!(r#"{{"type":"memory.history.request","origin_revision":1,"page_index":{page}}}"#);
        assert_eq!(reason(&t), RejectReason::BadField("page_index"), "{page}");
    }
    let task = |id: &str| {
        format!(
            r#"{{"type":"computer.commands","batch_seq":1,"updates":[{{"op":"ready","command_id":"t","command":{{"type":"computer.task.finish","task_id":{id}}}}}]}}"#
        )
    };
    for id in ["true", "1.0", "1e0"] {
        let mut a = arena();
        let In::Commands(b) = decode_text(&task(id), &mut *a).unwrap() else { panic!() };
        assert!(matches!(b.updates.get(&a, 0).unwrap().command, Some(Command::Invalid { .. })), "{id}");
    }
}

/// Review 32: a `delta`'s `field`, where given, is a string; preview points are `"x,y"` points as a ready ink's are;
/// an ink update carries its `Ink` preview; and a `begin` of `computer.text` raises the typing signal.
#[test]
fn previews_are_checked_by_operation_and_a_text_begin_is_the_typing_signal() {
    let up = |op: &str, u: &str| format!(r#"{{"type":"computer.commands","batch_seq":1,"updates":[{{"op":"{op}","command_id":"p"{u}}}]}}"#);
    let bad = [
        ("delta", r#","field":7"#, "updates[].field"),
        ("delta", r#","field":null"#, "updates[].field"),
        ("begin", r#","field":null,"append":"a""#, "updates[].field"),
        ("delta", r#","field":["text"],"append":"a""#, "updates[].field"),
        ("delta", r#","field":"points","append":["1"]"#, "updates[].append"),
        ("delta", r#","field":"points","append":["x,2"]"#, "updates[].append"),
        ("begin", r#","command_type":"computer.ink","preview":{"tool":"pen","points":["1;2"]}"#, "updates[].preview"),
        ("begin", r#","command_type":"computer.ink","preview":{"tool":"pen","points":[[1,2]]}"#, "updates[].preview"),
        ("begin", r#","command_type":"computer.ink""#, "updates[].preview"),
    ];
    for (op, u, field) in bad {
        assert_eq!(reason(&up(op, u)), RejectReason::BadBatch(field), "{op} {u}");
    }
    let typing = |op: &str, u: &str| {
        let mut a = arena();
        let In::Commands(b) = decode_text(&up(op, u), &mut *a).unwrap_or_else(|e| panic!("{op} {u}: {e:?}")) else { panic!() };
        b.updates.get(&a, 0).unwrap().begins_typing
    };
    assert!(typing("begin", r#","command_type":"computer.text""#));
    assert!(typing("begin", r#","command_type":"computer.text","preview":{"at":[1,2]}"#));
    assert!(!typing("begin", r#","command_type":"computer.click""#));
    assert!(!typing("begin", ""));
    assert!(!typing("delta", r#","command_type":"computer.text","field":"text","append":"a""#));
    assert!(!typing("delta", r#","field":"points","append":["1,2"," 3 , 4 "]"#));
    assert!(!typing("cancelled", r#","command_type":"computer.text""#));
    // A delta with no `field` is accepted, as the reference accepts it (the recordings strip it).
    assert!(!typing("delta", ""));
    assert!(!typing("delta", r#","append":"a""#));
}

/// Plan 8.5, M8: `computer.confirm` accepts its bounds, `at` in `0..=32 768` and `ms` up to 10 000.
#[test]
fn confirm_accepts_the_edges_of_its_bounds() {
    for (at, ms) in [("[0,32768]", "10000"), ("[32768,0]", "1"), ("[0,0]", "0.5")] {
        let t = format!(
            r#"{{"type":"computer.commands","batch_seq":1,"updates":[{{"op":"ready","command_id":"c","command":{{"type":"computer.confirm","at":{at},"ms":{ms},"action":"click"}}}}]}}"#
        );
        let mut a = arena();
        let In::Commands(b) = decode_text(&t, &mut *a).unwrap() else { panic!() };
        let Some(Command::Confirm { at: Some(p), ms: Some(got), .. }) = b.updates.get(&a, 0).unwrap().command else { panic!("{t}") };
        assert_eq!(got, ms.parse::<f64>().unwrap(), "{t}");
        assert!(p.x >= 0.0 && p.x <= 32_768.0 && p.y >= 0.0 && p.y <= 32_768.0, "{t}");
    }
}

#[test]
fn ink_keeps_escaped_relative_markers_and_speed_after_copying() {
    let mut source = arena();
    let batch = ready_ink(r#""10,5","\u002b0,-1","-3,2"," +3, 9""#).replace(r#""tool":"bg""#, r#""tool":"erase","speed":7.25"#);
    let In::Commands(b) = decode_text(&batch, &mut *source).unwrap() else { panic!() };
    let command = b.updates.get(&source, 0).unwrap().command.unwrap();
    let mut dest = arena();
    dest.alloc_zeroed(17).unwrap(); // different alignment and bitmap offset from the source
    let Command::Ink(ink) = command.copy_into(source.read(), &mut dest).unwrap() else { panic!() };
    source.reset();
    assert_eq!(ink.style.speed(), Some(7.25));
    let points: Vec<_> = ink.points.marked_in(dest.read()).collect();
    assert_eq!(
        points,
        [
            (Point { x: 10.0, y: 5.0 }, false),
            (Point { x: 0.0, y: -1.0 }, true),
            (Point { x: -3.0, y: 2.0 }, true),
            (Point { x: 3.0, y: 9.0 }, true)
        ]
    );
}

#[test]
fn dense_signed_lists_use_only_the_original_coordinate_capacity() {
    let mut a = arena();
    let count = (65_536 - UpdateList::RECORD_LEN - "bg".len()) / Points::POINT_BYTES;
    let points = [r#""+1,1""#, r#""1,1""#].repeat(count.div_ceil(2));
    let batch = ready_ink(&points[..count].join(","));
    let In::Commands(b) = decode_text(&batch, &mut a).unwrap() else { panic!() };
    let Some(Command::Ink(ink)) = b.updates.get(&a, 0).unwrap().command else { panic!() };
    assert_eq!(a.used(), UpdateList::RECORD_LEN + 2 + count * Points::POINT_BYTES);
    assert_eq!(ink.points.len(), count);
    assert!(ink.points.marked_in(a.read()).enumerate().all(|(i, (_, signed))| signed == i.is_multiple_of(2)));
}
