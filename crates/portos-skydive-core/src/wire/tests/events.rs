//! Inbound lifecycle, computer, tool, input and error events, which the reference decodes strictly
//! (plan 8.5, M8). Memory events are in `memory.rs`.

use super::*;

#[test]
fn decodes_session_created_in_the_captured_shape() {
    let t = r#"{"event_id":"event_-SyntheticEvent0000001","type":"session.created","session":{"id":"rtc_u1_00000000000000000000000000000001","computer":{"platform":"macos","inspect":true},"tools":[],"state_revision":11144,"history":{"id":"00000000-0000-4000-8000-000000000001","number":144,"resume":false},"window_index":0}}"#;
    let In::SessionCreated(s) = decode_text(t, &mut *arena()).unwrap() else { panic!() };
    assert_eq!(s.session_id.as_str(), "rtc_u1_00000000000000000000000000000001");
    assert_eq!(s.state_revision, Some(Revision(11144)));
    assert_eq!(s.window_index, Some(0));
    assert_eq!(s.history_id.unwrap().as_str(), "00000000-0000-4000-8000-000000000001");
    assert_eq!(s.history_number, Some(144));
    assert_eq!(s.tools_count, 0);
    assert_eq!(
        reason(r#"{"type":"session.created","session":{"id":"s","window_index":-1}}"#),
        RejectReason::BadEvent("session.window_index")
    );
    assert_eq!(reason(r#"{"type":"session.created","session":{}}"#), RejectReason::BadEvent("session.id"));
    assert_eq!(reason(r#"{"type":"session.created"}"#), RejectReason::BadEvent("session"));
}

/// Plan 8.5, M8: the fields the reference's closed decoder requires; each refusal is `BadEvent`,
/// which closes the session `protocol_error`.
#[test]
fn an_event_without_a_field_the_reference_requires_is_refused() {
    let cases = [
        (r#"{"type":"computer.label.updated","title":"T"}"#, "label_id"),
        (r#"{"type":"computer.label.updated","label_id":5}"#, "label_id"),
        (r#"{"type":"computer.safety.finished","check_id":"c"}"#, "outcome"),
        (r#"{"type":"computer.safety.finished","check_id":"c","outcome":"maybe"}"#, "outcome"),
        (r#"{"type":"computer.safety.finished","check_id":"c","outcome":"blocked"}"#, "explanation"),
        (r#"{"type":"computer.safety.finished","check_id":"c","outcome":"blocked","explanation":7}"#, "explanation"),
        (r#"{"type":"computer.safety.finished","outcome":"allowed"}"#, "check_id"),
        (r#"{"type":"computer.inspect.started"}"#, "input_video_capture_ntp_ms"),
        (r#"{"type":"error","error":{"message":"m"}}"#, "error.code"),
        (r#"{"type":"error","error":{"code":"c"}}"#, "error.message"),
        (r#"{"type":"error"}"#, "error"),
        (r#"{"type":"session.closed"}"#, "reason"),
        (r#"{"type":"session.closed","reason":7}"#, "reason"),
        (r#"{"type":"memory.update"}"#, "memory.update"),
        (r#"{"type":"memory.update","update":{"update_id":"u","base_revision":1},"chunk":{}}"#, "memory.update"),
        (r#"{"type":"input.accepted","client_event_id":"x","delivery":"other"}"#, "delivery"),
        (r#"{"type":"input.accepted","client_event_id":"x"}"#, "delivery"),
        (r#"{"type":"input.accepted","delivery":"inference_transport"}"#, "client_event_id"),
        (r#"{"type":"memory.update","update":{"base_revision":1}}"#, "update.update_id"),
        (r#"{"type":"memory.update","update":{"update_id":5,"base_revision":1}}"#, "update.update_id"),
        (r#"{"type":"memory.update","update":{"update_id":"u"}}"#, "update.base_revision"),
        (r#"{"type":"memory.update","update":{"update_id":"u","base_revision":"x"}}"#, "update.base_revision"),
        (r#"{"type":"session.created","session":{"id":"s","window_index":1.0}}"#, "session.window_index"),
    ];
    for (t, field) in cases {
        assert_eq!(reason(t), RejectReason::BadEvent(field), "{t}");
    }
    // A required id over 64 bytes cannot be kept, so the event cannot be read: it closes too.
    let long = "x".repeat(65);
    for t in [
        format!(r#"{{"type":"computer.safety.started","check_id":"{long}"}}"#),
        format!(r#"{{"type":"computer.safety.finished","check_id":"{long}","outcome":"allowed"}}"#),
        format!(r#"{{"type":"computer.label.updated","label_id":"{long}"}}"#),
        format!(r#"{{"type":"input.accepted","client_event_id":"{long}","delivery":"inference_transport"}}"#),
    ] {
        assert_eq!(reason(&t), RejectReason::BadEvent("id"), "{t}");
    }
    // Every outcome of the reference passes; `blocked` with its explanation. Any close reason passes:
    // the server's own (`idle_timeout`) are product labels (CX C3), not a protocol error.
    let mut a = arena();
    for o in ["allowed", "cancelled", "unavailable"] {
        decode_text(&format!(r#"{{"type":"computer.safety.finished","check_id":"c","outcome":"{o}"}}"#), &mut *a).unwrap();
    }
    decode_text(r#"{"type":"computer.safety.finished","check_id":"c","outcome":"blocked","explanation":"e"}"#, &mut *a).unwrap();
    for r in ["client_closed", "expired", "protocol_error", "server_closed", "idle_timeout", "bye"] {
        decode_text(&format!(r#"{{"type":"session.closed","reason":"{r}"}}"#), &mut *a).unwrap();
    }
    // A reason longer than an id (65 bytes) is still a close: kept as no reason, shown as `server`.
    let t = format!(r#"{{"type":"session.closed","reason":"{}"}}"#, "r".repeat(65));
    assert_eq!(decode_text(&t, &mut *a).unwrap(), In::SessionClosed { reason: None, client_event_id: None });
    assert_eq!(RejectReason::BadEvent("x").message(), Some("Skydive event does not match the v1 protocol."));
}

#[test]
fn decodes_the_small_computer_tool_input_and_session_messages() {
    let mut a = arena();
    let cases: Vec<(&str, In)> = vec![
        (
            r#"{"type":"computer.inspect.started","input_video_capture_ntp_ms":4006385837665}"#,
            In::InspectStarted { capture: Some(NtpMs(4_006_385_837_665)) },
        ),
        // A time below 1 is nil, as in the reference; 1 is the smallest time.
        (r#"{"type":"computer.inspect.started","input_video_capture_ntp_ms":0}"#, In::InspectStarted { capture: None }),
        (r#"{"type":"computer.inspect.started","input_video_capture_ntp_ms":-5}"#, In::InspectStarted { capture: None }),
        (r#"{"type":"computer.inspect.started","input_video_capture_ntp_ms":1.5}"#, In::InspectStarted { capture: None }),
        (r#"{"type":"computer.inspect.started","input_video_capture_ntp_ms":"1"}"#, In::InspectStarted { capture: None }),
        (r#"{"type":"computer.inspect.started","input_video_capture_ntp_ms":1}"#, In::InspectStarted { capture: Some(NtpMs(1)) }),
        (r#"{"type":"computer.safety.started","check_id":"adv_chk"}"#, In::SafetyStarted { check_id: id("adv_chk") }),
        (
            r#"{"type":"computer.safety.finished","check_id":"adv_chk","outcome":"allowed"}"#,
            In::SafetyFinished { check_id: id("adv_chk"), outcome: Some(id("allowed")) },
        ),
        (r#"{"type":"tool.call","call_id":"adv_call_unknown"}"#, In::ToolCall { call_id: id("adv_call_unknown"), name: None }),
        (
            r#"{"type":"input.accepted","client_event_id":"5D43","submission_id":"5D43","delivery":"inference_transport"}"#,
            In::InputAccepted { delivery: Delivery::InferenceTransport, client_event_id: id("5D43"), submission_id: Some(id("5D43")) },
        ),
        (
            r#"{"type":"telemetry.frame","event_id":"evt_tf","frame_id":1,"input_video_capture_ntp_ms":4006386109144,"metrics":{"input_tokens":1}}"#,
            In::TelemetryFrame { frame_id: Some(1), capture: Some(NtpMs(4_006_386_109_144)) },
        ),
        (
            r#"{"type":"session.closed","event_id":"e","reason":"client_closed","client_event_id":"A79F"}"#,
            In::SessionClosed { reason: Some(id("client_closed")), client_event_id: Some(id("A79F")) },
        ),
    ];
    for (t, want) in cases {
        assert_eq!(decode_text(t, &mut *a).unwrap(), want, "{t}");
    }
    let In::ToolCall { name: Some(n), .. } = decode_text(r#"{"type":"tool.call","call_id":"c","tool":"echo"}"#, &mut *a).unwrap() else {
        panic!()
    };
    assert_eq!(arena_str(&a, n), "echo");
    let In::LabelUpdated { label_id, title: Some(t) } =
        decode_text(r#"{"type":"computer.label.updated","label_id":"L1","title":"T"}"#, &mut *a).unwrap()
    else {
        panic!()
    };
    assert_eq!((label_id, arena_str(&a, t)), (id("L1"), "T"));
}

#[test]
fn decodes_a_server_error() {
    let mut a = arena();
    let t = r#"{"type":"error","event_id":"evt:4","error":{"type":"invalid_request_error","code":"invalid_event","message":"Expected a valid computer-profile event.","param":null,"client_event_id":"evt:3"}}"#;
    let In::Error(e) = decode_text(t, &mut *a).unwrap() else { panic!() };
    assert_eq!(e.kind, Some(id("invalid_request_error")));
    assert_eq!(e.code, Some(id("invalid_event")));
    assert_eq!(arena_str(&a, e.message.unwrap()), "Expected a valid computer-profile event.");
    assert_eq!((e.param, e.client_event_id), (None, Some(id("evt:3"))));
}
