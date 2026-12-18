//! Helpers the command-path tests (`commands*.rs`) share. Each test crate uses only some of them.
#![allow(dead_code, unreachable_pub)]

#[path = "private_goldens.rs"]
pub mod private_goldens;

use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::{Epoch, Revision};
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::input::{InputKind, PhysicalInput, PhysicalKind, Scope};
use portos_skydive_core::schedule::SessionConfig;
use portos_skydive_core::sim::{FakeCapture, Sent, Sim};
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_core::systems::lifecycle::{LifecycleConfig, SessionExpect};
use portos_skydive_core::time::{MonoTime, NtpMs};
use portos_skydive_core::wire::types::{Out, ResultCode, ResultStatus, ReviewOutcome, TelemetryRecord};
use serde_json::{Value, json};

pub const NTP0: u64 = 4_006_385_000_000;

pub fn ms(n: u64) -> MonoTime {
    MonoTime::from_ms(n)
}

/// The NTP time at mono `at` ms (the sim's map: mono 1 000 ms is `NTP0`).
pub const fn ntp(at: u64) -> u64 {
    NTP0 + at - 1_000
}

pub fn cfg(quiet: QuietPeriods) -> SessionConfig {
    SessionConfig {
        seed: 3,
        epoch: Epoch(1),
        lifecycle: LifecycleConfig {
            t_offer: ms(1_000),
            t_answer: ms(1_050),
            expect: SessionExpect { ids: None, window_index: 0, revision: Some(Revision(11_144)), history_number: Some(91), history: None },
        },
        quiet,
    }
}

pub const CREATED: &str = r#"{"type":"session.created","event_id":"evt:1","session":{"id":"sess_1","state_revision":11144,"window_index":0,"history":{"number":91,"id":"hist:1"},"tools":[]}}"#;

/// An open session at 1 200 ms with frames every 1/30 s from 1 000 ms.
pub fn open_with(quiet: QuietPeriods) -> Sim {
    let mut s = Sim::new(cfg(quiet), ms(1_000), NtpMs(NTP0));
    s.capture = Some(FakeCapture::new(ms(1_000), Epoch(1)));
    s.push(ms(1_131), InputKind::DcOpen);
    s.push_text(ms(1_131), CREATED);
    s.run_until(ms(1_200));
    assert_eq!(s.schedule().phase(), Phase::Open);
    s.take_sent();
    s
}

pub fn open() -> Sim {
    open_with(QuietPeriods::default())
}

/// `computer.commands` with `ready` updates for `(command_id, command)`, each captured at `t`
/// (NTP ms; `None` leaves the capture out).
pub fn batch(seq: u64, cmds: &[(&str, Value)], t: Option<u64>) -> String {
    let ups: Vec<Value> = cmds
        .iter()
        .map(|(id, c)| {
            let mut u = json!({"op": "ready", "command_id": id, "command": c});
            if let Some(t) = t {
                u["input_video_capture_ntp_ms"] = json!(t);
            }
            u
        })
        .collect();
    json!({"type": "computer.commands", "event_id": format!("b{seq}"), "batch_seq": seq, "updates": ups}).to_string()
}

/// Sends `cmds` as batch `seq` at `at` ms, captured 20 ms earlier.
pub fn send(s: &mut Sim, seq: u64, at: u64, cmds: &[(&str, Value)]) {
    s.push_text(ms(at), &batch(seq, cmds, Some(ntp(at - 20))));
}

pub fn press(key: &str) -> Value {
    json!({"type": "computer.press", "key": key})
}

pub type Res = (String, ResultStatus, Option<ResultCode>, Option<ReviewOutcome>);

/// Every command result sent, with the tick it left on.
pub fn results(sent: &[(MonoTime, Sent)]) -> Vec<(MonoTime, Res)> {
    sent.iter()
        .filter_map(|(t, e)| match e {
            Sent::Wire { out: Out::CommandResult(r), .. } => Some((*t, (r.command_id.as_str().to_owned(), r.status, r.code, None))),
            Sent::Wire { out: Out::ReviewResult { result: r, review }, .. } => {
                Some((*t, (r.command_id.as_str().to_owned(), r.status, r.code, Some(*review))))
            }
            Sent::Wire { .. } | Sent::Effect(_) | Sent::Body { .. } => None,
        })
        .collect()
}

pub fn ids(sent: &[(MonoTime, Sent)]) -> Vec<(String, ResultStatus, Option<ResultCode>)> {
    results(sent).into_iter().map(|(_, (id, st, code, _))| (id, st, code)).collect()
}

pub fn wires(sent: &[(MonoTime, Sent)]) -> Vec<Out> {
    sent.iter()
        .filter_map(|(_, e)| match e {
            Sent::Wire { out, .. } => Some(*out),
            Sent::Effect(_) | Sent::Body { .. } => None,
        })
        .collect()
}

pub fn wire_texts(sent: &[(MonoTime, Sent)]) -> Vec<Value> {
    sent.iter()
        .filter_map(|(_, e)| match e {
            Sent::Wire { text, .. } => Some(serde_json::from_str(text).unwrap()),
            Sent::Effect(_) | Sent::Body { .. } => None,
        })
        .collect()
}

pub fn ok(id: &str) -> (String, ResultStatus, Option<ResultCode>) {
    (id.to_owned(), ResultStatus::Succeeded, None)
}

pub fn not_ok(id: &str, status: ResultStatus, code: ResultCode) -> (String, ResultStatus, Option<ResultCode>) {
    (id.to_owned(), status, Some(code))
}

/// O3: every succeeded result is followed at once by its command record; nothing else is.
pub fn assert_o3(sent: &[(MonoTime, Sent)]) {
    let outs = wires(sent);
    for (i, o) in outs.iter().enumerate() {
        let (id, ok) = match o {
            Out::CommandResult(r) | Out::ReviewResult { result: r, .. } => (r.command_id, r.status == ResultStatus::Succeeded),
            _ => continue,
        };
        let next = outs.get(i + 1);
        let telemetry = matches!(next, Some(Out::Telemetry(TelemetryRecord::Command { command_id, .. })) if *command_id == id);
        assert_eq!(telemetry, ok, "{id:?}: result then telemetry exactly on success; next {next:?}");
    }
}

pub fn check(s: &Sim) {
    assert_eq!(s.schedule().check(), Ok(()));
}

pub fn key_input(at: u64, kind: PhysicalKind) -> InputKind {
    InputKind::Physical(PhysicalInput { scope: Scope::Keyboard, kind, at: ms(at) })
}

pub fn client_errors(sent: &[(MonoTime, Sent)]) -> Vec<Value> {
    wire_texts(sent).into_iter().filter(|v| v["type"] == "client.error").collect()
}

pub fn releases(sent: &[(MonoTime, Sent)]) -> usize {
    sent.iter().filter(|(_, e)| *e == Sent::Effect(Effect::ReleaseAll)).count()
}

pub fn position(sent: &[(MonoTime, Sent)], f: impl Fn(&Sent) -> bool) -> usize {
    sent.iter().position(|(_, e)| f(e)).unwrap()
}

pub fn is_close(e: &Sent) -> bool {
    matches!(e, Sent::Wire { out: Out::SessionClose, .. })
}

/// An open session whose executor reports `shift` held from 2 000 ms on.
pub fn holding() -> Sim {
    let mut s = open();
    let mut held = portos_skydive_core::wire::types::HeldKeys::new();
    held.push(portos_skydive_core::wire::types::HeldKey::from_name("shift").unwrap()).unwrap();
    s.executor.as_mut().unwrap().held = held;
    send(&mut s, 1, 2_000, &[("hold", json!({"type": "computer.hold", "key": "shift"}))]);
    s.run_until(ms(2_100));
    assert_eq!(ids(&s.take_sent()), [ok("hold")]);
    s
}
