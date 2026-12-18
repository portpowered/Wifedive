//! Lifecycle rules of the service: the `session.created` history echo (G6) and the server `error`
//! codes that end the session (G10).

#![allow(clippy::disallowed_methods, clippy::unwrap_used, clippy::indexing_slicing)]

use portos_skydive_core::ids::{Epoch, Revision};
use portos_skydive_core::input::InputKind;
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::schedule::SessionConfig;
use portos_skydive_core::sim::{FakeCapture, Sim};
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_core::systems::lifecycle::{HistoryEcho, LifecycleConfig, SessionExpect};
use portos_skydive_core::time::{MonoTime, NtpMs};
use portos_skydive_core::wire::types::Out;
use serde_json::{Value, json};

type Patch = Box<dyn Fn(&mut Value)>;

const NTP0: u64 = 4_006_385_000_000;

fn ms(n: u64) -> MonoTime {
    MonoTime::from_ms(n)
}

/// What the request asked for: history 91, a fresh call of 14 784 items, no `last_item_sequence`.
const ECHO: HistoryEcho = HistoryEcho { resume: false, retention_days: 30, remaining_items: 14_784, last_item_sequence: None };

fn sim(echo: HistoryEcho) -> Sim {
    let cfg = SessionConfig {
        seed: 3,
        epoch: Epoch(1),
        lifecycle: LifecycleConfig {
            t_offer: ms(1_000),
            t_answer: ms(1_050),
            expect: SessionExpect {
                ids: None,
                window_index: 0,
                revision: Some(Revision(11_144)),
                history_number: Some(91),
                history: Some(echo),
            },
        },
        quiet: QuietPeriods::default(),
    };
    let mut s = Sim::new(cfg, ms(1_000), NtpMs(NTP0));
    s.capture = Some(FakeCapture::new(ms(1_000), Epoch(1)));
    s.push(ms(1_131), InputKind::DcOpen);
    s
}

fn created(history: Value) -> String {
    json!({"type":"session.created","event_id":"evt:1","session":{"id":"sess_1","state_revision":11144,"window_index":0,
        "history":history,"tools":[]}})
    .to_string()
}

fn history(patch: impl FnOnce(&mut Value)) -> Value {
    let mut h = json!({"id":"hist:1","number":91,"resume":false,"retention_days":30,"remaining_items":14784});
    patch(&mut h);
    h
}

fn closes(s: &Sim) -> usize {
    s.sent().iter().filter(|(_, e)| matches!(e, portos_skydive_core::sim::Sent::Wire { out: Out::SessionClose, .. })).count()
}

/// `session.created.history` must equal the request's history object, `last_item_sequence`
/// included whether present or not; a mismatch is rejected and terminal.
#[test]
fn session_created_history_must_echo_the_request_exactly() {
    let mut s = sim(ECHO);
    s.push_text(ms(1_131), &created(history(|_| {})));
    s.run_until(ms(1_300));
    assert_eq!(s.schedule().phase(), Phase::Open, "a byte-equal echo opens");
    assert_eq!(closes(&s), 0);

    let cases: [(&str, Patch); 5] = [
        ("resume flipped", Box::new(|h| h["resume"] = json!(true))),
        ("remaining_items off by one", Box::new(|h| h["remaining_items"] = json!(14_785))),
        ("last_item_sequence added", Box::new(|h| h["last_item_sequence"] = json!(7))),
        ("retention_days changed", Box::new(|h| h["retention_days"] = json!(31))),
        ("resume missing", Box::new(|h| _ = h.as_object_mut().unwrap().remove("resume"))),
    ];
    for (name, patch) in cases {
        let mut s = sim(ECHO);
        s.push_text(ms(1_131), &created(history(patch)));
        s.push_text(ms(1_140), &created(history(|_| {})));
        s.run_until(ms(1_300));
        assert_eq!(s.schedule().close_reason(), Some(CloseReason::ProtocolError), "{name}");
        assert_ne!(s.schedule().phase(), Phase::Open, "{name}");
        assert_eq!(closes(&s), 1, "{name}: session.close once, the later valid retry is not accepted");
    }
}

/// A resumed call echoes `last_item_sequence` too.
#[test]
fn a_resumed_history_echoes_last_item_sequence() {
    let echo = HistoryEcho { resume: true, last_item_sequence: Some(7), ..ECHO };
    let mut s = sim(echo);
    s.push_text(
        ms(1_131),
        &created(history(|h| {
            h["resume"] = json!(true);
            h["last_item_sequence"] = json!(7);
        })),
    );
    s.run_until(ms(1_300));
    assert_eq!(s.schedule().phase(), Phase::Open);

    let mut s = sim(echo);
    s.push_text(ms(1_131), &created(history(|h| h["resume"] = json!(true))));
    s.run_until(ms(1_300));
    assert_eq!(s.schedule().close_reason(), Some(CloseReason::ProtocolError), "last_item_sequence omitted by the server");
}

fn error(code: &str) -> String {
    json!({"type":"error","event_id":"e","error":{"type":"server_error","code":code,"message":"m"}}).to_string()
}

/// These codes are fatal to the session loop; any other server error is logged and the session
/// goes on.
#[test]
fn a_fatal_server_error_ends_the_session_and_a_generic_one_does_not() {
    for code in
        ["state_resync_required", "history_unavailable", "history_writer_fenced", "history_checkpoint_failed", "history_store_unavailable"]
    {
        let mut s = sim(ECHO);
        s.push_text(ms(1_131), &created(history(|_| {})));
        s.push_text(ms(1_300), &error(code));
        s.run_until(ms(1_400));
        let reason = s.schedule().close_reason();
        assert!(matches!(reason, Some(CloseReason::Server(Some(c))) if c.as_str() == code), "{code}: {reason:?}");
        assert_eq!(closes(&s), 1, "{code}");
    }
    for code in ["protocol_error", "history_already_started", "server_error"] {
        let mut s = sim(ECHO);
        s.push_text(ms(1_131), &created(history(|_| {})));
        s.push_text(ms(1_300), &error(code));
        s.run_until(ms(1_400));
        assert_eq!((s.schedule().phase(), s.schedule().close_reason()), (Phase::Open, None), "{code}");
        assert_eq!(closes(&s), 0, "{code}");
    }
}
