//! Owner-run M5 experiment and its loopback twin. Neither uses the desktop.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use portos_jsonrpc::RpcError;
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_session::edge::store::history;
use portos_skydive_session::session::{Session, SessionDeps, SessionHandle, SessionReport, unjoined_threads};
use portos_skydive_transport::{CredentialSource, Secret};
use serde_json::json;

use crate::call;
use crate::g3::{calibration_output::close_label, tap_lock};
use crate::reconnect_trace::Trace;

const BACKOFF: Duration = Duration::from_secs(4);
pub(crate) const REUSE_BUDGET: Duration = Duration::from_secs(5);
// Reserve during the last second of backoff. Answer exposes no separate
// reservation TTL. Never use an answer already past the answer-to-DC budget.
const PREFETCH: Duration = Duration::from_secs(1);
const TURN_LIMIT: Duration = Duration::from_secs(90);
const HISTORY_WINDOW: Duration = Duration::from_secs(3);
pub(crate) const PROMPT: &str = "Press the letter a once and then stop.";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Resume,
    Reuse,
}

impl Mode {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Resume => "resume",
            Self::Reuse => "reuse",
        }
    }
}

pub(crate) enum Target<'a> {
    Loopback(&'a portos_testkit::skydive::FakeSkydive),
    #[cfg(windows)]
    Live(Arc<portos_skydive_transport::AuthFile>),
}

impl Target<'_> {
    fn deps(&self) -> SessionDeps {
        match self {
            Self::Loopback(server) => call::deps(&server.endpoint()).0,
            #[cfg(windows)]
            Self::Live(auth) => {
                let profile = portos_skydive_transport::Profile::macos_recorded().unwrap();
                let (mut deps, _) = call::deps(&profile.endpoint);
                deps.credentials = auth.clone();
                deps.transport = portos_skydive_transport::str0m_transport::Str0mConfig::from_profile(&profile);
                deps
            }
        }
    }
}

fn until(deadline: Instant) {
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        std::thread::park_timeout(left);
    }
}

fn wait(call: &SessionHandle, trace: &mut Trace, limit: Duration, ready: impl Fn(&Trace) -> bool) {
    let deadline = Instant::now() + limit;
    while !ready(trace) {
        assert!(!call.is_finished() && Instant::now() < deadline, "initial probe call ended or timed out");
        trace.poll(deadline);
    }
}

fn turn_and_cut(mut deps: SessionDeps, trace: &mut Trace) -> SessionReport {
    let cut = Arc::new(AtomicBool::new(false));
    deps.transport.cut_link = Some(cut.clone());
    trace.offer(&deps.init);
    let call = Session::start(deps).unwrap_or_else(|_| panic!("initial probe connection failed"));
    wait(&call, trace, call::LIMIT, |_| call.status().phase == Phase::Open);
    assert!(call.say(PROMPT.into(), TextSource::Typed).is_ok());
    wait(&call, trace, TURN_LIMIT, Trace::completed_turn);
    cut.store(true, Ordering::Release);
    let deadline = Instant::now() + call::LIMIT;
    while !call.is_finished() {
        assert!(Instant::now() < deadline, "cut link did not end the call");
        trace.poll(deadline);
    }
    let report = call.join();
    trace.drain();
    assert!(report.close_reason == Some(CloseReason::ConnectionLost) && !trace.has("initial.close"));
    assert_eq!(unjoined_threads(), 0);
    trace.meta(json!({"type":"probe.dropped"}));
    report
}

fn reconnect(
    target: &Target<'_>,
    mut deps: SessionDeps,
    mode: Mode,
    dropped: Instant,
    trace: &mut Trace,
) -> Result<SessionHandle, RpcError> {
    let activate = dropped + BACKOFF;
    let reuse = mode == Mode::Reuse;
    until(if reuse { activate.checked_sub(PREFETCH).unwrap() } else { activate });
    deps.init.instant_connect = reuse;
    trace.offer(&deps.init);
    if !reuse {
        return Session::start(deps);
    }
    deps.transport.connect_timeout = REUSE_BUDGET;
    let cached = Session::reserve(deps)?;
    let received = cached.answer_body.expect("successful reservation missing answer-body timestamp");
    trace.meta_at(received, json!({"type":"probe.reserved"}));
    until(activate);
    match target {
        Target::Loopback(server) => {
            assert_eq!(server.offers(), 2, "the reservation must exist before activation");
            // SNAP can open SCTP from SDP alone. ICE and media require a running client socket.
            let seen = server.seen();
            assert!(!seen.ice_up && seen.video_frames == 0 && seen.texts.is_empty(), "the reserved socket started too early");
        }
        #[cfg(windows)]
        Target::Live(_) => {}
    }
    let now = Instant::now();
    let age = reuse_age(received, now).expect("reservation expired before use");
    trace.meta_at(now, json!({"type":"probe.reuse","cached_ms":age.as_millis()}));
    (cached.activate)()
}

fn reuse_age(received: Instant, now: Instant) -> Option<Duration> {
    let age = now.checked_duration_since(received)?;
    (age < REUSE_BUDGET).then_some(age)
}

/// Keep listening even after the first request. No request is itself a result.
fn observe(call: SessionHandle, trace: &mut Trace) -> SessionReport {
    let deadline = Instant::now() + call::LIMIT;
    let mut listen_until = None;
    while !call.is_finished() {
        if call.status().opened {
            let end = *listen_until.get_or_insert_with(|| Instant::now() + HISTORY_WINDOW);
            if Instant::now() >= end {
                break;
            }
        }
        assert!(Instant::now() < deadline, "reconnect did not resolve");
        trace.poll(deadline);
    }
    let report = if call.is_finished() { call.join() } else { call.stop() };
    trace.drain();
    report
}

fn outcome(result: Result<SessionHandle, RpcError>, mode: Mode, trace: &mut Trace, secrets: &mut Vec<Secret>) -> Option<Duration> {
    let call = match result {
        Ok(call) => call,
        Err(error) => {
            let data = error.data.unwrap_or_default();
            let reason = data["reason"].as_str().filter(|r| portos_skydive_transport::SkydiveError::ALL_REASONS.contains(r));
            trace.meta(json!({"type":"probe.result","accepted":false,"reason":reason,"http_status":data["status"].as_u64()}));
            return None;
        }
    };
    let report = observe(call, trace);
    let dc = record_result(&report, mode, trace);
    secrets.push(report.session_id.expect("missing reconnect session for leak scan"));
    dc
}

fn record_result(report: &SessionReport, mode: Mode, trace: &mut Trace) -> Option<Duration> {
    // The UI may publish only Closed when creation and close share a tick.
    let accepted = report.loop_report.as_ref().and_then(|r| r.schedule.session()).is_some();
    let t = report.timings;
    let dc = t.channel_open.zip(t.answer_body).map(|(open, answer)| open.saturating_sub(answer));
    let budget = if mode == Mode::Reuse { REUSE_BUDGET } else { Duration::from_secs(8) };
    trace.meta(json!({"type":"probe.result","accepted":accepted,"close":close_label(report.close_reason),
        "dc_budget_ms":budget.as_millis(),"within_budget":dc.is_some_and(|d| d <= budget),
        "answer_to_dc_ms":dc.map(|d| d.as_secs_f64()*1000.0), "history_frames":report.transport.frames_sent,
        "dc_to_created_ms":t.session_created.zip(t.channel_open).map(|(c,d)| c.saturating_sub(d).as_secs_f64()*1000.0)}));
    dc
}

fn credentials(source: &dyn CredentialSource, secrets: &mut Vec<Secret>) {
    let creds = source.current().unwrap_or_else(|_| panic!("probe credentials unavailable"));
    secrets.extend([creds.access_token, creds.account_id]);
}

pub(crate) fn run(target: &Target<'_>, mode: Mode, dir: &Path) -> String {
    let _lock = tap_lock();
    #[cfg(windows)]
    let logs = crate::g3::desk::logs();
    let data = tempfile::tempdir().unwrap();
    let mut trace = Trace::start();
    let mut first = target.deps();
    let source = first.credentials.clone();
    let mut secrets = Vec::new();
    credentials(source.as_ref(), &mut secrets);
    (first.init, first.store) = history::for_call(data.path(), &first.profile, 1).unwrap();
    let original = first.init.clone();
    let report = turn_and_cut(first, &mut trace);
    let dropped = Instant::now();
    secrets.push(report.session_id.expect("missing initial session for leak scan"));
    secrets.push(Secret::new(original.history.id.clone()));
    credentials(source.as_ref(), &mut secrets);
    let mut next = target.deps();
    (next.init, next.store) = history::resume_probe(data.path(), &next.profile).expect("no durable history to resume");
    assert!(next.init.history.id == original.history.id && next.init.history.number == original.history.number);
    assert!(next.init.state_snapshot["revision"].as_u64() > original.state_snapshot["revision"].as_u64());
    let result = reconnect(target, next, mode, dropped, &mut trace);
    let dc = outcome(result, mode, &mut trace, &mut secrets);
    assert_eq!(unjoined_threads(), 0);
    credentials(source.as_ref(), &mut secrets);
    let jsonl = trace.jsonl();
    let timing = format!("{} answer to data channel (ms) {:?}", mode.name(), dc.map(|d| d.as_millis()));
    let surfaces = format!("{jsonl}\n{timing}");
    #[cfg(windows)]
    let surfaces = format!("{surfaces}\n{}", String::from_utf8_lossy(&logs.0.lock().unwrap()));
    assert!(!secrets.iter().any(|s| surfaces.contains(s.expose())), "probe output contained a secret");
    assert!(!surfaces.contains("rtc_") && !surfaces.contains("Bearer"));
    let dest = dir.join(mode.name());
    std::fs::create_dir(&dest).unwrap();
    std::fs::write(dest.join("client-trace.jsonl"), jsonl).unwrap();
    timing
}

#[test]
fn reservation_age_includes_preparation_and_expires_at_five_seconds() {
    let received = Instant::now();
    let prepared = received + Duration::from_millis(400);
    let activate = prepared + Duration::from_millis(4599);
    assert_eq!(reuse_age(received, activate), Some(Duration::from_millis(4999)));
    assert_eq!(reuse_age(received, activate + Duration::from_millis(1)), None);
}

#[test]
fn creation_and_close_in_one_tick_still_accept_the_resume() {
    use portos_skydive_core::{effects::Effect, sim::Sent};
    use portos_skydive_transport::transport::Inbound;

    let _lock = tap_lock();
    let mut trace = Trace::start();
    let mut rig = crate::support::rig(&[]);
    rig.asleep();
    rig.tx().transport.send(Inbound::ChannelOpen { at: Instant::now() }).unwrap();
    rig.text(crate::support::CREATED);
    rig.text(r#"{"type":"session.closed","reason":"server_closed"}"#);
    let end = rig.run_out();
    assert_eq!(end.stats.ticks, 2, "one empty tick and one with both messages");
    assert!(matches!(end.close_reason, Some(CloseReason::Server(_))));
    assert!(!rig.sent().iter().any(|(_, s)| matches!(s, Sent::Effect(Effect::UiState(ui)) if ui.phase == Phase::Open)));
    let report = SessionReport { close_reason: end.close_reason, loop_report: Some(end), ..SessionReport::default() };
    record_result(&report, Mode::Resume, &mut trace);
    let result: serde_json::Value = serde_json::from_str(&trace.jsonl()).unwrap();
    assert!(result["data"]["accepted"] == true && result["data"]["dc_to_created_ms"].is_null());
}
