//! Virtual-time replay for G0 and G1. G1 installs the real component adapter.
use super::{cases, support};
use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::{Epoch, Revision};
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::input::{ExecReport, InputKind, PhysicalInput, PhysicalKind, Scope};
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::sim::Sent;
use portos_skydive_core::sim::{Component, FakeCapture, FakeStore, Sim};
use portos_skydive_core::time::{NtpMs, TICK_NS};
use portos_skydive_core::wire::types::{HeldKey, HeldKeys, Out, ResultCode, ResultStatus, TextSource};
use serde_json::{Value, json};
use support::{ms, ntp};

pub fn run(c: &Value, component: Option<Component>) {
    let mut fixture = c.clone();
    cases::resolve_wait(&mut fixture, ms(2000).0);
    let c = &fixture;
    let mut cfg = support::cfg(portos_skydive_core::systems::guard::QuietPeriods::default());
    cfg.epoch = Epoch(0);
    cfg.lifecycle.expect.revision = Some(Revision(0));
    let mut s = Sim::new(cfg, ms(1000), NtpMs(support::NTP0));
    s.capture = Some(FakeCapture::new(ms(1000), Epoch(0)));
    s.attach_store(FakeStore::new(5));
    s.push(ms(1131), InputKind::DcOpen);
    let mut created: Value = serde_json::from_str(support::CREATED).unwrap();
    created["session"]["state_revision"] = 0.into();
    s.push_text(ms(1131), &created.to_string());
    s.run_until(ms(1200));
    assert_eq!(s.schedule().phase(), Phase::Open);
    if c["steps"].is_array() {
        s.executor = None;
        s.component = Some(component.unwrap_or_else(|| scripted(c.clone())));
        s.schedule_mut().require_overlay_ack();
        commands(c, &mut s);
    } else {
        event(c, &mut s);
    }
    s.run_until(ms(6000));
    let wire = support::wire_texts(s.sent());
    if c["steps"].is_array() {
        cases::check_answers(c, &wire);
        check_lifecycle(c, &s);
    } else if c["tool"] == "memory.history.page" {
        check_history(c, &s, &wire);
    } else {
        cases::check_event(c, &wire);
    }
    if c["outcome"] == "protocol_error" {
        assert_eq!(s.schedule().close_reason(), Some(CloseReason::ProtocolError));
    }
    if c["outcome"] == "dropped" {
        assert_eq!(s.schedule().text_input().dropped, 1);
    }
    support::check(&s);
}

fn check_history(c: &Value, s: &Sim, wire: &[Value]) {
    let frames: Vec<_> = s
        .sent()
        .iter()
        .filter_map(|(_, sent)| {
            let Sent::Effect(Effect::WireHistory(f)) = sent else { return None };
            Some(s.store().unwrap().frames()[f.index as usize].bytes().to_vec())
        })
        .collect();
    check_pages(c, &frames);
    if c["variant"] == "during-close" {
        check_closing(s.schedule(), wire);
        assert_eq!(s.store().unwrap().frames().len(), 0);
    }
}

pub fn check_closing(schedule: &portos_skydive_core::schedule::Schedule, wire: &[Value]) {
    assert_eq!(schedule.close_reason(), Some(CloseReason::ProtocolError));
    assert_eq!(schedule.counters().dropped_after_close, 1, "the trailing update reached Closing");
    assert_eq!(schedule.metrics().history_frames, 0);
    assert!(wire.iter().any(|m| m["type"] == "session.close"));
    assert!(!wire.iter().any(|m| m["type"] == "memory.updated" || m["type"] == "memory.history.page"));
}

fn check_lifecycle(c: &Value, s: &Sim) {
    if c["tool"] == "computer.wait" && c["variant"] == "future" {
        let i = support::position(s.sent(), |e| matches!(e, Sent::Wire { out: Out::CommandResult(_), .. }));
        cases::check_deadline(c, std::time::Duration::from_nanos(s.sent()[i].0.0).as_secs_f64());
    }
    if c["tool"] == "computer.hangup" {
        let release = support::position(s.sent(), |e| *e == Sent::Effect(Effect::ReleaseAll));
        let result =
            support::position(s.sent(), |e| matches!(e, Sent::Wire { out: Out::CommandResult(r), .. } if r.command_id.as_str() == "case"));
        assert!(release < result);
        assert_eq!(support::releases(s.sent()), 1);
        assert_eq!(s.schedule().close_reason(), Some(CloseReason::Hangup));
        assert!(s.schedule().is_closed());
    } else if cases::stopped_sleep(c) {
        assert_eq!(s.schedule().close_reason(), Some(CloseReason::UserStop));
        assert!(s.schedule().is_closed());
    }
}

fn commands(c: &Value, s: &mut Sim) {
    let state = &c["desktop"];
    if state["tab"] == true {
        s.overlay.continue_after_ns = Some(TICK_NS);
    }
    if state["physical"].is_string() {
        physical(s, "keyboard");
    }
    s.push_text(ms(2000), &cases::batch(c, Some(ntp(1980))).to_string());
    if cases::stopped_sleep(c) {
        s.run_until(ms(2045));
        assert_eq!(support::results(s.sent()).len(), 1);
        let busy = s.sent().iter().rev().find_map(|(_, e)| match e {
            Sent::Effect(Effect::UiState(state)) => Some(state.busy),
            _ => None,
        });
        assert_eq!(busy, Some(true), "sleep in flight before user stop");
        s.push(ms(2050), InputKind::UserStop);
    }
    if state["interrupt_after"].is_string() {
        s.push(ms(2050), InputKind::Physical(PhysicalInput { scope: Scope::All, kind: PhysicalKind::Motion, at: ms(2050) }));
    }
    if state["inspect"] == "started" {
        s.push_text(ms(2100), &json!({"type":"computer.inspect.started","input_video_capture_ntp_ms":ntp(2030)}).to_string());
    }
}

fn physical(s: &mut Sim, name: &str) {
    let scope = match name {
        "pointer" => Scope::Pointer,
        "keyboard" => Scope::Keyboard,
        "all" => Scope::All,
        _ => unreachable!(),
    };
    s.push(ms(1995), InputKind::Physical(PhysicalInput { scope, kind: PhysicalKind::Down, at: ms(1995) }));
    s.push(ms(2100), InputKind::Physical(PhysicalInput { scope, kind: PhysicalKind::Up, at: ms(2100) }));
}

fn event(c: &Value, s: &mut Sim) {
    if c["tool"] == "client.error" && c["variant"] == "failed" {
        s.executor.as_mut().unwrap().script.push(portos_skydive_core::sim::Scripted {
            id: portos_skydive_core::ids::IdStr::new("example").unwrap(),
            status: ResultStatus::Failed,
            code: Some(ResultCode::ExecutionFailed),
        });
    }
    if let Some(scope) = c["physical"].as_str() {
        physical(s, scope);
    }
    if let Some(text) = c["say"].as_str() {
        let source = if c["variant"] == "spoken_summary" { TextSource::SpokenSummary } else { TextSource::Typed };
        s.push_user_text(ms(2000), text, source);
    }
    if let Some(text) = c["barrier"].as_str() {
        s.push_user_text(ms(2010), text, TextSource::Typed);
    }
    if c["stop"] == true {
        s.push(ms(2000), InputKind::UserStop);
    }
    for (i, msg) in c["send"].as_array().unwrap().iter().enumerate() {
        let mut msg = msg.clone();
        if c["command"] == true {
            msg["updates"][0]["input_video_capture_ntp_ms"] = ntp(1980).into();
        }
        s.push_text(ms(2000 + 50 * i as u64), &msg.to_string());
    }
}

fn scripted(c: Value) -> Component {
    let mut held = HeldKeys::new();
    Box::new(move |t, e| {
        let Emitted::Effect { effect: Effect::Execute { id, cmd, .. }, .. } = e else { return None };
        let step = cases::steps(&c).iter().find(|s| s["command_id"] == id.as_str()).unwrap();
        let answer = &step["answer"];
        let (status, code) = match answer["code"].as_str() {
            None => (ResultStatus::Succeeded, None),
            Some("invalid_command") => (ResultStatus::Failed, Some(ResultCode::InvalidCommand)),
            Some("execution_failed") => (ResultStatus::Failed, Some(ResultCode::ExecutionFailed)),
            _ => panic!("unexpected dispatch in {}", cases::label(&c)),
        };
        match step["command"]["type"].as_str().unwrap() {
            "computer.hold" => {
                if let Some(name @ ("cmd" | "shift")) = step["command"]["key"].as_str() {
                    held.push(HeldKey::from_name(name).unwrap()).unwrap();
                }
            }
            "computer.release" => held = HeldKeys::new(),
            _ => {}
        }
        let report = ExecReport { id, status, code, held, at: t.saturating_add_ns(TICK_NS) };
        // A drawing is answered at hand-off: only a refused hand-off fails it; a presentation is measured.
        Some(match (cmd.is_annotation(), status) {
            (true, ResultStatus::Succeeded) => InputKind::OverlayReport(report),
            (true, _) => InputKind::OverlayRefused(report),
            (false, _) => InputKind::ExecReport(report),
        })
    })
}

/// These small fixtures fit a single gzip chunk per page. Verify exact page bytes,
/// the requested revision and page order after all preceding updates commit.
pub fn check_pages(c: &Value, frames: &[Vec<u8>]) {
    use portos_skydive_core::wire::history::{FRAME_HEADER_LEN, decode_frame, inflate_page};
    let request = c["send"].as_array().unwrap().iter().find(|m| m["type"] == "memory.history.request").unwrap();
    let pages = c["pages"].as_array().unwrap();
    assert_eq!(frames.len(), pages.len());
    for (i, (frame, expected)) in frames.iter().zip(pages).enumerate() {
        let header = decode_frame(frame).unwrap();
        assert_eq!(header.origin.0, request["origin_revision"].as_u64().unwrap());
        assert_eq!(header.page, request["page_index"].as_u64().unwrap() + i as u64);
        assert_eq!((header.chunk_index, header.chunk_count), (0, 1));
        let actual = inflate_page(&frame[FRAME_HEADER_LEN..], 65536).unwrap();
        assert!(actual == serde_json::to_vec(expected).unwrap(), "wrong page in {}", cases::label(c));
    }
}
