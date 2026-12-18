use super::base64::{base64_decoded_len, decode_base64};
use super::types::{ClientErrorCode, HeldKey, NackScope, ResultCode, ResultStatus, TextSource, ToolStatus, UpdateOutcome, arena_str, *};
use super::{decode_text, encode};
use crate::bounded::{ArenaRef, BumpArena};
use crate::ids::{BatchSeq, IdStr, Revision};
use crate::time::{MonoTime, NtpMs};
use serde_json::Value;

mod events;
mod memory;
mod preview;

type Arena = BumpArena<65_536>;

fn arena() -> Box<Arena> {
    Box::new(Arena::new())
}

fn id(s: &str) -> IdStr {
    IdStr::new(s).unwrap()
}

fn reason(text: &str) -> RejectReason {
    decode_text(text, &mut *arena()).unwrap_err().reason
}

fn held(names: &[&str]) -> HeldKeys {
    let mut h = HeldKeys::new();
    for n in names {
        h.push(HeldKey::from_name(n).unwrap()).unwrap();
    }
    h
}

#[test]
fn decodes_every_command_type() {
    let t = r#"{"type":"computer.commands","batch_seq":7,"updates":[
        {"op":"ready","command_id":"m","input_video_capture_ntp_ms":4006386108514,"command":{"type":"computer.move","x":{"absolute":120},"y":{"relative":-5}}},
        {"op":"ready","command_id":"c","input_video_capture_ntp_ms":1,"command":{"type":"computer.click","button":"left"}},
        {"op":"ready","command_id":"d","command":{"type":"computer.drag","button":"middle"}},
        {"op":"ready","command_id":"p1","command":{"type":"computer.press","key":"enter"}},
        {"op":"ready","command_id":"p2","command":{"type":"computer.press","character":"r"}},
        {"op":"ready","command_id":"h","command":{"type":"computer.hold","character":"a"}},
        {"op":"ready","command_id":"r","command":{"type":"computer.release"}},
        {"op":"ready","command_id":"t","command":{"type":"computer.text","text":"Controls aren’t \"here\""}},
        {"op":"ready","command_id":"hk","command":{"type":"computer.hotkey","name":"space_left"}},
        {"op":"ready","command_id":"s","command":{"type":"computer.scroll","dy":-120,"dx":0}},
        {"op":"ready","command_id":"sl","command":{"type":"computer.sleep","ms":1.0}},
        {"op":"ready","command_id":"w","command":{"type":"computer.wait","timestamp":123.0}},
        {"op":"ready","command_id":"st","command":{"type":"computer.stop"}},
        {"op":"ready","command_id":"hu","command":{"type":"computer.hangup"}},
        {"op":"ready","command_id":"i","command":{"type":"computer.inspect"}},
        {"op":"ready","command_id":"cf","command":{"type":"computer.confirm","at":[10,20],"ms":100,"action":"click"}},
        {"op":"ready","command_id":"cc","command":{"type":"computer.confirm.cancel"}},
        {"op":"ready","command_id":"ink","command":{"type":"computer.ink","tool":"text1","points":["365,450"],"color":"black","size":11.9,"text":"Hi"}},
        {"op":"ready","command_id":"ink2","command":{"type":"computer.ink","tool":"bg","points":[],"gesture":"on"}},
        {"op":"ready","command_id":"lb","command":{"type":"computer.label","points":["0,0"],"text":"lbl"}},
        {"op":"ready","command_id":"pl","command":{"type":"computer.polyline","points":["0,0","10.5, 10"]}},
        {"op":"ready","command_id":"an","command":{"type":"computer.angle","degrees":90}},
        {"op":"ready","command_id":"ac","command":{"type":"computer.annotations.clear"}},
        {"op":"ready","command_id":"cl","command":{"type":"computer.canvas.list"}},
        {"op":"ready","command_id":"cv","command":{"type":"computer.canvas","points":["1,2"]}},
        {"op":"ready","command_id":"ta","command":{"type":"computer.task.dismiss","task_id":1}},
        {"op":"ready","command_id":"u","command":{"type":"computer.not.a.real.command"}},
        {"op":"ready","command_id":"bad","command":{"type":"computer.move","x":{"relative":"abc"},"y":{"relative":0}}},
        {"op":"ready","command_id":"none"},
        {"op":"begin","command_id":"pv","command_type":"computer.ink","preview":{"type":"computer.ink","tool":"text1","points":[]}},
        {"op":"delta","command_id":"pv","field":"text","append":"My ke"},
        {"op":"cancelled","command_id":"pv"}
    ]}"#;
    let mut a = arena();
    let In::Commands(b) = decode_text(t, &mut *a).unwrap() else { panic!() };
    assert_eq!(b.batch_seq, BatchSeq(7));
    let ups: Vec<CommandUpdate> = b.updates.iter(&a).collect();
    assert_eq!(ups.len(), 32);
    assert_eq!(b.updates.get(&a, 32), None);
    let cmd = |i: usize| ups[i].command.unwrap();
    let s = |r: ArenaRef| arena_str(&a, r).to_string();
    assert_eq!(ups[0].capture, Some(NtpMs(4_006_386_108_514)));
    assert_eq!((ups[1].capture, ups[2].capture), (Some(NtpMs(1)), None));
    assert_eq!(ups[0].command_id, id("m"));
    assert_eq!(cmd(0), Command::Move { x: Coord::Absolute(120.0), y: Coord::Relative(-5.0) });
    let Command::Click { button: Some(bt) } = cmd(1) else { panic!() };
    assert_eq!(s(bt), "left");
    let Command::Drag { button: Some(bt) } = cmd(2) else { panic!() };
    assert_eq!(s(bt), "middle");
    let Command::Press { key: Key::Named(k) } = cmd(3) else { panic!() };
    assert_eq!(s(k), "enter");
    let Command::Press { key: Key::Character(k) } = cmd(4) else { panic!() };
    assert_eq!(s(k), "r");
    let Command::Hold { key: Key::Character(k) } = cmd(5) else { panic!() };
    assert_eq!(s(k), "a");
    assert_eq!(cmd(6), Command::Release);
    let Command::Text { text } = cmd(7) else { panic!() };
    assert_eq!(s(text), "Controls aren\u{2019}t \"here\"");
    let Command::Hotkey { name, argument: None } = cmd(8) else { panic!() };
    assert_eq!(s(name), "space_left");
    assert_eq!(cmd(9), Command::Scroll { dx: 0.0, dy: -120.0 });
    assert_eq!(cmd(10), Command::Sleep { ms: 1.0 });
    assert_eq!(cmd(11), Command::Wait { timestamp: 123.0 });
    assert_eq!((cmd(12), cmd(13), cmd(14)), (Command::Stop, Command::Hangup, Command::Inspect));
    let Command::Confirm { at, ms, action: Some(act) } = cmd(15) else { panic!() };
    assert_eq!((at, ms, s(act)), (Some(Point { x: 10.0, y: 20.0 }), Some(100.0), "click".to_string()));
    assert_eq!(cmd(16), Command::ConfirmCancel);
    let Command::Ink(ink) = cmd(17) else { panic!() };
    assert_eq!((s(ink.tool.unwrap()), s(ink.color.unwrap()), s(ink.text.unwrap())), ("text1".into(), "black".into(), "Hi".into()));
    assert_eq!((ink.style.size(), ink.gesture), (Some(11.9), None));
    assert_eq!(ink.points.iter(&a).collect::<Vec<_>>(), [Point { x: 365.0, y: 450.0 }]);
    let Command::Ink(bg) = cmd(18) else { panic!() };
    assert!(bg.points.is_empty());
    assert_eq!(s(bg.gesture.unwrap()), "on");
    let Command::Draw { form: DrawForm::Label, points, text: Some(lt) } = cmd(19) else { panic!() };
    assert_eq!((points.len(), s(lt)), (1, "lbl".to_string()));
    let Command::Draw { form: DrawForm::Polyline, points, text: None } = cmd(20) else { panic!() };
    assert_eq!(points.iter(&a).collect::<Vec<_>>(), [Point { x: 0.0, y: 0.0 }, Point { x: 10.5, y: 10.0 }]);
    assert_eq!(cmd(21), Command::Angle { degrees: 90.0 });
    assert_eq!((cmd(22), cmd(23)), (Command::AnnotationsClear, Command::CanvasList));
    assert!(matches!(cmd(24), Command::Draw { form: DrawForm::Canvas, .. }));
    assert_eq!(cmd(25), Command::Task { action: TaskAction::Dismiss, task_id: 1 });
    assert_eq!(cmd(26), Command::Unknown { type_name: id("computer.not.a.real.command") });
    assert_eq!(cmd(27), Command::Invalid { type_name: id("computer.move") }, "a malformed command fails only itself");
    assert_eq!(cmd(28), Command::Invalid { type_name: id("") });
    assert_eq!(
        ups[29..].iter().map(|u| (u.op, u.command)).collect::<Vec<_>>(),
        [(UpdateOp::Begin, None), (UpdateOp::Delta, None), (UpdateOp::Cancelled, None)]
    );
}

#[test]
fn malformed_command_fields_become_invalid() {
    let cases = [
        r#"{"type":"computer.press"}"#,
        r#"{"type":"computer.hotkey"}"#,
        r#"{"type":"computer.wait"}"#,
        r#"{"type":"computer.angle","degrees":"ninety"}"#,
        r#"{"type":"computer.task.finish","task_id":"one"}"#,
        r#"{"type":"computer.confirm","at":[1]}"#,
        r#"{"type":"computer.ink","points":["1;2"]}"#,
        r#"{"type":"computer.box","points":"0,0"}"#,
        r#"{"type":"computer.click","button":1}"#,
        r#"{"type":"computer.move","x":5}"#,
        r#"{"type":7}"#,
    ];
    for c in cases {
        let t = format!(r#"{{"type":"computer.commands","batch_seq":1,"updates":[{{"op":"ready","command_id":"k","command":{c}}}]}}"#);
        let mut a = arena();
        let In::Commands(b) = decode_text(&t, &mut *a).unwrap() else { panic!() };
        let used = a.used();
        assert!(matches!(b.updates.get(&a, 0).unwrap().command, Some(Command::Invalid { .. })), "{c}");
        assert_eq!(used, UpdateList::RECORD_LEN, "{c}: text of an invalid command is given back");
    }
}

#[test]
fn rejects_with_the_expected_reason_and_rewinds_the_arena() {
    assert_eq!(reason("nope"), RejectReason::InvalidJson);
    assert_eq!(reason("[1,2]"), RejectReason::InvalidJson);
    assert_eq!(reason(r#"{"event_id":"e"}"#), RejectReason::MissingField("type"));
    assert_eq!(reason(r#"{"type":null}"#), RejectReason::MissingField("type"));
    assert_eq!(reason(r#"{"type":5}"#), RejectReason::BadField("type"));
    assert_eq!(reason(r#"{"type":"computer.teleport"}"#), RejectReason::UnknownType);
    // An op the protocol does not have is a protocol error, not a preview (reference: required enum).
    assert_eq!(
        reason(r#"{"type":"computer.commands","batch_seq":1,"updates":[{"op":"weird","command_id":"x"}]}"#),
        RejectReason::UnknownOp
    );
    // So is an update with no op at all: one ruling for both, the session closes (spec 2.3).
    for op in ["", r#""op":null,"#, r#""op":7,"#] {
        let text = format!(r#"{{"type":"computer.commands","batch_seq":1,"updates":[{{{op}"command_id":"x"}}]}}"#);
        assert_eq!(reason(&text), RejectReason::UnknownOp, "{text}");
    }
    // A batch read in part is a batch with a hole: every such rejection closes (spec 2.3).
    let batch = |f| RejectReason::BadBatch(f);
    assert_eq!(reason(r#"{"type":"computer.commands","updates":[]}"#), batch("batch_seq"));
    assert_eq!(reason(r#"{"type":"computer.commands","batch_seq":-1,"updates":[]}"#), batch("batch_seq"));
    assert_eq!(reason(r#"{"type":"computer.commands","batch_seq":1}"#), batch("updates"));
    assert_eq!(reason(r#"{"type":"computer.commands","batch_seq":1,"updates":{}}"#), batch("updates"));
    assert_eq!(reason(r#"{"type":"computer.commands","batch_seq":1,"updates":[3]}"#), batch("updates[]"));
    assert_eq!(reason(r#"{"type":"computer.commands","batch_seq":1,"updates":[{"op":"ready"}]}"#), batch("updates[].command_id"));
    assert_eq!(reason(r#"{"type":"tool.call"}"#), RejectReason::MissingField("call_id"));
    assert_eq!(reason(r#"{"type":"computer.safety.started","check_id":3}"#), RejectReason::BadEvent("check_id"));
    assert_eq!(reason(r#"{"type":"memory.history.request","page_index":0}"#), RejectReason::MissingField("origin_revision"));
    assert_eq!(reason(r#"{"type":"error"}"#), RejectReason::BadEvent("error"));
    let long = "x".repeat(65);
    assert_eq!(reason(&format!(r#"{{"type":"tool.call","call_id":"{long}"}}"#)), RejectReason::IdTooLong);
    let t = format!(
        r#"{{"type":"computer.commands","batch_seq":1,"updates":[{{"op":"ready","command_id":"ok","command":{{"type":"computer.text","text":"a"}}}},{{"op":"ready","command_id":"{long}"}}]}}"#
    );
    let mut a = arena();
    a.alloc_str("keep").unwrap();
    assert_eq!(decode_text(&t, &mut *a).unwrap_err().reason, RejectReason::BadBatch("updates[].command_id"));
    assert_eq!(a.used(), 4, "a rejected message leaves the arena as it was");

    let mut small: BumpArena<200> = BumpArena::new();
    let t = r#"{"type":"computer.commands","batch_seq":1,"updates":[{"op":"ready","command_id":"a","command":{"type":"computer.text","text":"0123456789012345678901234567890123456789012345678901234567890123456789"}}]}"#;
    assert_eq!(decode_text(t, &mut small).unwrap_err().reason, RejectReason::ArenaFull);
    assert_eq!(small.used(), 0);
    let two = r#"{"type":"computer.commands","batch_seq":1,"updates":[{"op":"begin","command_id":"a"},{"op":"begin","command_id":"b"}]}"#;
    assert_eq!(decode_text(two, &mut small).unwrap_err().reason, RejectReason::ArenaFull);
    let mut tiny: BumpArena<4> = BumpArena::new();
    assert_eq!(
        decode_text(r#"{"type":"error","error":{"code":"c","message":"long message"}}"#, &mut tiny).unwrap_err().reason,
        RejectReason::ArenaFull
    );
}

/// Review 32: a malformed hotkey name is `invalid_command` however full the arena is, escaped or
/// not; it is checked without the arena, and only a name that passes is kept.
#[test]
fn an_invalid_hotkey_fails_alone_with_no_room_left_for_its_name() {
    let batch = |name: &str| {
        format!(
            r#"{{"type":"computer.commands","batch_seq":1,"updates":[{{"op":"ready","command_id":"k","command":{{"type":"computer.hotkey","name":"{name}"}}}}]}}"#
        )
    };
    // Room for the one command record, and not a byte more.
    let full = || {
        let mut a = arena();
        a.alloc_zeroed(65_536 - UpdateList::RECORD_LEN).unwrap();
        a
    };
    for name in ["bogus", r"bog\u0075s", r"fn\u002ba"] {
        let mut a = full();
        let In::Commands(b) = decode_text(&batch(name), &mut *a).unwrap() else { panic!("{name}") };
        let cmd = b.updates.get(&a, 0).unwrap().command;
        assert_eq!(cmd, Some(Command::Invalid { type_name: id("computer.hotkey") }), "{name}");
    }
    // A name that passes is kept, so it needs room: none left is the arena full, as for any text.
    assert_eq!(decode_text(&batch(r"cmd\u002ba"), &mut *full()).unwrap_err().reason, RejectReason::ArenaFull);
}

#[test]
fn every_event_over_65_536_bytes_is_oversized() {
    let pad = "x".repeat(super::EVENT_MAX);
    let mut a = arena();
    for t in [
        format!(r#"{{"type":"computer.commands","batch_seq":1,"updates":[],"pad":"{pad}"}}"#),
        format!(r#"{{"type":"tool.call","call_id":"c","name":"{pad}"}}"#),
        format!(r#"{{"type":"computer.label.updated","title":"{pad}"}}"#),
        format!(r#"{{"type":"error","error":{{"message":"{pad}"}}}}"#),
        format!(r#"{{"type":"no.such.type","pad":"{pad}"}}"#),
        format!(r#"{{"pad":"{pad}"}}"#),
        format!(r#"{{"type":"computer.commands","pad":"{pad}""#),
        format!(r#"{{"type":"memory.update","update":{{"update_id":"u","base_revision":1,"pad":"{pad}"}}}}"#),
        format!(r#"{{"type":"memory.update","chunk":{{"update_id":"u","index":0,"count":1,"data":"{pad}"}}}}"#),
    ] {
        assert_eq!(decode_text(&t, &mut *a).unwrap_err().reason, RejectReason::Oversized, "{}", &t[..30]);
        assert_eq!(a.used(), 0);
    }
    assert_eq!(RejectReason::Oversized.message(), Some("Skydive event exceeds 65,536 bytes."));
    // At the cap exactly, an event is not oversized.
    let head = r#"{"type":"computer.label.updated","label_id":"l","pad":""}"#;
    let at_cap = head.replace(r#""pad":"""#, &format!(r#""pad":"{}""#, "x".repeat(super::EVENT_MAX - head.len())));
    assert_eq!(at_cap.len(), super::EVENT_MAX);
    assert!(matches!(decode_text(&at_cap, &mut *a), Ok(In::LabelUpdated { .. })));
}

#[test]
fn base64_matches_the_standard_alphabet() {
    let cases: [(&str, &[u8]); 6] =
        [("", b""), ("Zg==", b"f"), ("Zm8=", b"fo"), ("Zm9v", b"foo"), ("Zm9vYg==", b"foob"), ("+/+/", &[0xfb, 0xff, 0xbf])];
    for (s, want) in cases {
        let mut out = [0u8; 8];
        assert_eq!(super::encode_base64(want), s);
        assert_eq!(base64_decoded_len(s.as_bytes()), Some(want.len()), "{s}");
        assert_eq!(decode_base64(s, &mut out), Some(want.len()));
        assert_eq!(&out[..want.len()], want);
    }
    for s in ["Zg=", "Z===", "Zg=a", "Zm9v!A==", "===="] {
        assert_eq!(base64_decoded_len(s.as_bytes()), None, "{s}");
    }
    assert_eq!(decode_base64("Zm9v", &mut [0u8; 2]), None, "output too short");
}

/// Expected strings are the service's compact JSON, with the event id and clock fixed.
#[test]
fn encodes_exactly_like_the_reference_builders() {
    let mut a = arena();
    let text = a.alloc_str("H\u{e9}llo \"q\" \\ \n\t\u{1}\u{7f}\u{2028} \u{20ac}").unwrap();
    let tool_out = a.alloc_str("Tool not declared by Skydive.").unwrap();
    let invalid = a.alloc_str("Invalid Skydive command.").unwrap();
    let full = a.alloc_str("Client command queue is full.").unwrap();
    let stale = a.alloc_str("stale").unwrap();
    let cases: Vec<(Out, &str)> = vec![
        (
            Out::Telemetry(TelemetryRecord::Startup {
                observed_at: NtpMs(3_999_999_999_000),
                offer_to_data_channel_open_ms: 1756,
                data_channel_open_to_session_created_ms: 482,
            }),
            r#"{"type":"telemetry.report","event_id":"E1","records":[{"type":"startup","observed_at_ntp_ms":3999999999000,"data":{"offer_to_data_channel_open_ms":1756,"data_channel_open_to_session_created_ms":482}}]}"#,
        ),
        (
            Out::Telemetry(TelemetryRecord::Command {
                observed_at: NtpMs(3_999_999_999_123),
                command_id: id("cmd_A"),
                capture: NtpMs(4_006_385_860_294),
                capture_to_ready_ms: 717,
                ready_to_start_ms: 0,
                execution_ms: 8,
            }),
            r#"{"type":"telemetry.report","event_id":"E1","records":[{"type":"command","observed_at_ntp_ms":3999999999123,"data":{"command_id":"cmd_A","input_video_capture_ntp_ms":4006385860294,"capture_to_ready_ms":717,"ready_to_start_ms":0,"execution_ms":8}}]}"#,
        ),
        (
            Out::Telemetry(TelemetryRecord::Guardian { observed_at: NtpMs(3_999_999_999_123), check_id: id("chk_1"), client_wait_ms: 12 }),
            r#"{"type":"telemetry.report","event_id":"E1","records":[{"type":"guardian","observed_at_ntp_ms":3999999999123,"data":{"check_id":"chk_1","client_wait_ms":12}}]}"#,
        ),
        (
            Out::CommandResult(CommandResult {
                held: held(&["shift", "a"]),
                command_id: id("cmd_A"),
                status: ResultStatus::Succeeded,
                code: None,
                timestamp: Some(MonoTime(235_623_577_000)),
                output: None,
            }),
            r#"{"type":"computer.command.results","event_id":"E1","held_modifiers":["shift","a"],"results":[{"command_id":"cmd_A","status":"succeeded","timestamp":235.623577}]}"#,
        ),
        (
            Out::CommandResult(CommandResult {
                held: HeldKeys::new(),
                command_id: id("cmd_B"),
                status: ResultStatus::Skipped,
                code: Some(ResultCode::StaleContext),
                timestamp: None,
                output: None,
            }),
            r#"{"type":"computer.command.results","event_id":"E1","held_modifiers":[],"results":[{"command_id":"cmd_B","status":"skipped","code":"stale_context"}]}"#,
        ),
        (
            Out::ToolResult { call_id: id("call_1"), status: ToolStatus::Failed, output: tool_out },
            r#"{"type":"tool.result.submit","event_id":"E1","call_id":"call_1","status":"failed","output":"Tool not declared by Skydive."}"#,
        ),
        (
            Out::InputText { text, source: TextSource::Typed },
            "{\"type\":\"input.text.append\",\"event_id\":\"E1\",\"submission_id\":\"E1\",\"source\":\"typed\",\"text\":\"H\u{e9}llo \\\"q\\\" \\\\ \\n\\t\\u0001\u{7f}\u{2028} \u{20ac}\"}",
        ),
        (Out::SessionClose, r#"{"type":"session.close","event_id":"E1"}"#),
        (
            Out::MemoryUpdated(MemoryUpdated {
                update_id: id("upd_1"),
                outcome: UpdateOutcome::Committed,
                revision: Some(Revision(11145)),
                reason: None,
            }),
            r#"{"type":"memory.updated","event_id":"E1","update_id":"upd_1","outcome":"committed","revision":11145}"#,
        ),
        (
            Out::MemoryUpdated(MemoryUpdated {
                update_id: id("upd_2"),
                outcome: UpdateOutcome::Rejected,
                revision: None,
                reason: Some(stale),
            }),
            r#"{"type":"memory.updated","event_id":"E1","update_id":"upd_2","outcome":"rejected","reason":"stale"}"#,
        ),
        (
            Out::InputNack(InputNack {
                scope: NackScope::Pointer,
                since: MonoTime(2_963_093_000),
                latest: MonoTime(1_819_695_501_000),
                held: held(&["cmd"]),
            }),
            r#"{"type":"computer.input.nack","event_id":"E1","nack":"NACK user-input scope=pointer since=2.963093 latest=1819.695501","held_modifiers":["cmd"]}"#,
        ),
        (
            Out::ClientError(ClientError {
                code: ClientErrorCode::CommandFailed,
                message: invalid,
                command_id: Some(id("cmd_42")),
                observed_at: NtpMs(3_999_999_999_123),
            }),
            r#"{"type":"client.error","event_id":"E1","code":"command_failed","message":"Invalid Skydive command.","observed_at_ntp_ms":3999999999123,"command_id":"cmd_42"}"#,
        ),
        (
            Out::ClientError(ClientError {
                code: ClientErrorCode::CommandFailed,
                message: full,
                command_id: None,
                observed_at: NtpMs(3_999_999_999_123),
            }),
            r#"{"type":"client.error","event_id":"E1","code":"command_failed","message":"Client command queue is full.","observed_at_ntp_ms":3999999999123}"#,
        ),
    ];
    for (out, want) in cases {
        assert_eq!(encode(&out, "E1", &a), want);
    }
}

#[test]
fn encodes_the_messages_protocol_py_has_no_builder_for() {
    let mut a = arena();
    let out = Out::AttachmentUnavailable(AttachmentRef { transfer_id: id("t1"), attachment_id: id("a1") });
    assert_eq!(
        encode(&out, "E1", &a),
        r#"{"type":"memory.attachment.unavailable","event_id":"E1","transfer_id":"t1","attachment_id":"a1"}"#
    );
    let result = CommandResult {
        held: HeldKeys::new(),
        command_id: id("c"),
        status: ResultStatus::Succeeded,
        code: None,
        timestamp: Some(MonoTime(1_999_999_999_600)),
        output: None,
    };
    let out = Out::ReviewResult { result, review: ReviewOutcome::Continued };
    assert_eq!(
        encode(&out, "E1", &a),
        r#"{"type":"computer.command.results","event_id":"E1","held_modifiers":[],"results":[{"command_id":"c","status":"succeeded","timestamp":2000.000000,"output":{"review":"continued"}}]}"#,
        "six decimals, rounded to the microsecond; the output is an object (F12)"
    );
    let elapsed = Out::ReviewResult { result: CommandResult { timestamp: Some(MonoTime(0)), ..result }, review: ReviewOutcome::Elapsed };
    assert!(encode(&elapsed, "E1", &a).ends_with(r#""output":{"review":"elapsed"}}]}"#));
    let all =
        Out::InputNack(InputNack { scope: NackScope::All, since: MonoTime(1_000_000), latest: MonoTime(2_000_000), held: HeldKeys::new() });
    assert!(encode(&all, "E1", &a).contains(r#""nack":"NACK user-input scope=all since=0.001000 latest=0.002000""#));
    let out = Out::InputNack(InputNack { scope: NackScope::Keyboard, since: MonoTime(0), latest: MonoTime(1_000), held: HeldKeys::new() });
    assert_eq!(
        encode(&out, "E1", &a),
        r#"{"type":"computer.input.nack","event_id":"E1","nack":"NACK user-input scope=keyboard since=0.000000 latest=0.000001","held_modifiers":[]}"#
    );
    let spoken = a.alloc_str("hi").unwrap();
    let v: Value = serde_json::from_str(&encode(&Out::InputText { text: spoken, source: TextSource::SpokenSummary }, "E2", &a)).unwrap();
    assert_eq!(v["source"], "spoken_summary");
    assert_eq!(v["submission_id"], "E2");
    let bad = a.alloc(&[0xff, b'x']).unwrap();
    let out = Out::ToolResult { call_id: id("c"), status: ToolStatus::Succeeded, output: bad };
    assert_eq!(
        encode(&out, "E1", &a),
        "{\"type\":\"tool.result.submit\",\"event_id\":\"E1\",\"call_id\":\"c\",\"status\":\"succeeded\",\"output\":\"\u{fffd}x\"}"
    );
    for code in [
        ResultCode::StaleContext,
        ResultCode::UserInput,
        ResultCode::InvalidCommand,
        ResultCode::ExecutionFailed,
        ResultCode::InspectionTimeout,
        ResultCode::InspectionPending,
        ResultCode::ReviewCancelled,
        ResultCode::NoMoreDetail,
    ] {
        for status in [ResultStatus::Failed, ResultStatus::Interrupted] {
            let out = Out::CommandResult(CommandResult {
                held: HeldKeys::new(),
                command_id: id("c"),
                status,
                code: Some(code),
                timestamp: None,
                output: None,
            });
            let v: Value = serde_json::from_str(&encode(&out, "E", &a)).unwrap();
            assert_eq!(v["results"][0]["code"], code.as_str());
            assert_eq!(v["results"][0]["status"], status.as_str());
        }
    }
}
