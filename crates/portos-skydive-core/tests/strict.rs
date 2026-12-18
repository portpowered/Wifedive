//! Plan 8.5, M8 end to end (review 32): raw wire text into the sim, and out the close, the codec
//! metric and the command results. The decoder's own cases are in `src/wire/tests`.

#![allow(clippy::disallowed_methods, clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]

mod support;

use portos_skydive_core::ids::Epoch;
use portos_skydive_core::input::InputKind;
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::metrics::{REJECTION_NAMES, REJECTIONS};
use portos_skydive_core::sim::{FakeCapture, Sim};
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_core::time::NtpMs;
use portos_skydive_core::wire::types::{Out, ResultCode, ResultStatus};
use serde_json::json;
use support::*;

const BAD_EVENT: usize = REJECTIONS - 1;

/// Raw events the reference cannot read: a required id over 64 bytes and an `input.accepted`
/// whose delivery is not `inference_transport`.
fn unreadable() -> Vec<String> {
    let long = "x".repeat(65);
    vec![
        format!(r#"{{"type":"computer.safety.started","event_id":"e","check_id":"{long}"}}"#),
        format!(r#"{{"type":"computer.label.updated","event_id":"e","label_id":"{long}"}}"#),
        r#"{"type":"input.accepted","event_id":"e","client_event_id":"c","delivery":"queued"}"#.to_owned(),
        r#"{"type":"input.accepted","event_id":"e","client_event_id":"c"}"#.to_owned(),
    ]
}

#[test]
fn an_event_the_reference_cannot_read_closes_protocol_error_and_counts_bad_event() {
    assert_eq!(REJECTION_NAMES[BAD_EVENT], "bad_event");
    for t in unreadable() {
        let mut s = open();
        s.push_text(ms(2_000), &t);
        s.run_until(ms(2_100));
        assert_eq!(s.schedule().close_reason(), Some(CloseReason::ProtocolError), "{t}");
        assert!(wires(s.sent()).contains(&Out::SessionClose), "{t}");
        assert_eq!(s.schedule().metrics().rejections[BAD_EVENT], 1, "{t}");
    }
}

/// Before `session.created` too: a codec close is Lifecycle's, never dropped as early input.
#[test]
fn an_unreadable_event_before_the_handshake_still_closes() {
    for t in unreadable() {
        let mut s = Sim::new(cfg(QuietPeriods::default()), ms(1_000), NtpMs(NTP0));
        s.capture = Some(FakeCapture::new(ms(1_000), Epoch(1)));
        s.push(ms(1_131), InputKind::DcOpen);
        s.push_text(ms(1_140), &t);
        s.push_text(ms(1_150), CREATED);
        s.run_until(ms(1_300));
        assert_eq!(s.schedule().close_reason(), Some(CloseReason::ProtocolError), "{t}");
        assert_eq!(s.schedule().metrics().rejections[BAD_EVENT], 1, "{t}");
        assert_ne!(s.schedule().phase(), Phase::Open, "{t}");
    }
}

/// `gap_invalid_json_keeps_session_open` and `gap_unknown_event_keeps_session_open` are gaps of the
/// Python client; the Mac client closes on both, and so do we (ruled: follow the Mac reference).
#[test]
fn invalid_json_and_typeless_events_close_like_the_mac_client() {
    for t in ["{not json", r#"{"event_id":"e"}"#, "[]", r#""str""#] {
        let mut s = open();
        s.push_text(ms(2_000), t);
        s.run_until(ms(2_100));
        assert_eq!(s.schedule().close_reason(), Some(CloseReason::ProtocolError), "{t}");
        let closes = wires(s.sent()).iter().filter(|w| **w == Out::SessionClose).count();
        assert_eq!(closes, 1, "{t}");
    }
}

/// A server close reason of any length is a close: one over 64 bytes is shown as `server`.
#[test]
fn a_65_byte_close_reason_still_ends_the_session() {
    let mut s = open();
    s.push_text(ms(2_000), &json!({"type":"session.closed","event_id":"e","reason":"r".repeat(65)}).to_string());
    s.run_until(ms(2_100));
    assert_eq!((s.schedule().phase(), s.schedule().close_reason()), (Phase::Closed, Some(CloseReason::Server(None))));
}

/// Spec 5.4: a malformed or unknown command is `failed/invalid_command` whatever its capture; only
/// a well-formed one is `skipped/stale_context`.
#[test]
fn a_malformed_command_is_invalid_even_when_its_capture_is_stale_or_missing() {
    let mut s = open();
    let malformed = [("bad", json!({"type": "computer.press"})), ("unknown", json!({"type": "computer.teleport"}))];
    s.push_text(ms(2_000), &batch(1, &malformed, Some(ntp(500))));
    s.push_text(ms(2_010), &batch(2, &[("bad2", json!({"type": "computer.scroll", "dx": 1.5, "dy": 0}))], None));
    s.push_text(ms(2_020), &batch(3, &[("stale", press("a"))], None));
    s.run_until(ms(2_200));
    let invalid = |id| not_ok(id, ResultStatus::Failed, ResultCode::InvalidCommand);
    let stale = not_ok("stale", ResultStatus::Skipped, ResultCode::StaleContext);
    assert_eq!(ids(s.sent()), [invalid("bad"), invalid("unknown"), invalid("bad2"), stale]);
}

/// Review 32: the chords the keymap translates are accepted and run.
#[test]
fn the_keymaps_chords_are_accepted_hotkeys() {
    let mut s = open();
    let names = ["cmd+space", "cmd+left", "spotlight", "Cmd+Shift+F5", "fn+f1", "cmd+shift+3"];
    let cmds: Vec<(&str, serde_json::Value)> = names.iter().map(|n| (*n, json!({"type": "computer.hotkey", "name": n}))).collect();
    send(&mut s, 1, 2_000, &cmds);
    s.run_until(ms(2_400));
    assert_eq!(ids(s.sent()), names.map(ok));
}

/// Review 32: through the wire decoder, `fn` chords follow the keymap (`fn+a` has no fn meaning, so
/// it is an invalid command; `fn+left` and `fn+f5` run), and a name has no length cap: a chord of 16
/// `cmd+` modifiers, 65 bytes, which the keymap translates, runs, escaped on the wire or not.
#[test]
fn a_hotkey_name_follows_the_keymaps_fn_grammar_at_any_length() {
    let mut s = open();
    let long = format!("{}a", "cmd+".repeat(16));
    let cmds = [
        ("fn_a", json!({"type": "computer.hotkey", "name": "fn+a"})),
        ("fn_left", json!({"type": "computer.hotkey", "name": "Fn+Left"})),
        ("fn_f5", json!({"type": "computer.hotkey", "name": "fn+f5"})),
        ("fn", json!({"type": "computer.hotkey", "name": "fn"})),
        ("long", json!({"type": "computer.hotkey", "name": long})),
        ("escaped", json!({"type": "computer.hotkey", "name": "ESCAPED"})),
    ];
    // The last name escaped on the wire (`\u002b` for `+`, `\u0061` for `a`): read in full, decoded.
    let escaped = format!("{}cmd\\u002b\\u0061", "cmd+".repeat(15));
    s.push_text(ms(2_000), &batch(1, &cmds, Some(ntp(1_980))).replace("ESCAPED", &escaped));
    s.run_until(ms(2_400));
    let invalid = |id| not_ok(id, ResultStatus::Failed, ResultCode::InvalidCommand);
    assert_eq!(ids(s.sent()), [invalid("fn_a"), ok("fn_left"), ok("fn_f5"), invalid("fn"), ok("long"), ok("escaped")]);
}
