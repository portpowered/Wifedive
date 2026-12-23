//! Exact G1 timelines and a real worker on isolated loopback with fake peripherals.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
#[path = "e2e_latency/anchors.rs"]
mod anchors;
#[path = "e2e_latency/budget.rs"]
mod budget;
mod call;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
#[path = "e2e_latency/replay.rs"]
mod replay;
#[path = "e2e_latency/scene.rs"]
mod scene;
#[path = "e2e_latency/script.rs"]
mod script;
#[path = "e2e_latency/voice.rs"]
mod voice;

use portos_skydive_core::latency::{CommandKind, e2e::*};
use portos_skydive_core::time::TICK_NS;
use portos_skydive_session::latency::e2e::{Data, Engine};
use script::{frame, input, ready};

const MS: u64 = 1_000_000;

fn typed() -> Engine {
    let mut e = Engine::default();
    e.observe(700 * MS, Data::TextSent { turn: 1 });
    frame(&mut e, 790 * MS, 0, false);
    e
}

fn finish(mut e: Engine) -> Measurement {
    e.evaluate(1000 * MS, true);
    e.summary().last.unwrap()
}

#[test]
fn a_16_khz_microphone_in_a_48_khz_stream_is_measured() {
    anchors::check();
}

#[test]
fn speech_end_uses_sample_time() {
    assert_eq!(voice::boundaries(), (100 * MS, 700 * MS, 940 * MS));
}

#[test]
fn early_response_survives_silence_confirmation() {
    let m = script::standard();
    assert_eq!(m.request_to_decision_us, Some(100_000));
    assert_eq!(m.decision_to_visible_us, Some(33_333));
    assert_eq!(m.request_to_visible_us, Some(133_333));
    assert_eq!(m.decision_to_input_us, Some(5_000));
    assert_eq!(m.input_to_visible_us, Some(28_333));
    assert_eq!(budget::within(m), (true, true, true));
}

#[test]
fn typed_request_starts_at_successful_write() {
    let mut e = typed();
    e.observe(795 * MS, Data::InputAccepted { turn: 1 });
    ready(&mut e, 800 * MS, 1, CommandKind::Click);
    assert_eq!(finish(e).request_to_decision_us, Some(100_000));
}

#[test]
fn first_ready_batch_uses_rtc_receipt() {
    let mut e = typed();
    e.observe(710 * MS, Data::BatchReceived { turn: Some(1), batch: 0, ready: false });
    e.evaluate(900 * MS, false);
    ready(&mut e, 800 * MS, 1, CommandKind::Inspect);
    e.observe(910 * MS, Data::Result { action: 1, outcome: Outcome::Succeeded });
    let m = finish(e);
    assert_eq!(m.reason, Some(Reason::NonVisual));
    assert_eq!(m.request_to_decision_us, Some(100_000));
    assert_eq!(m.execution_us, Some(110_000));
}

#[test]
fn fresh_unchanged_frame_is_not_visible() {
    let mut e = typed();
    ready(&mut e, 800 * MS, 1, CommandKind::Scroll);
    input(&mut e, 805 * MS, 1, 805 * MS);
    frame(&mut e, 810 * MS, 0, false);
    e.observe(830 * MS, Data::FrameSample { frame: 2, epoch: 0, fresh: false, baseline: true, tiles: u64::MAX, marker: true, masked: 0 });
    let m = finish(e);
    assert_eq!(m.reason, Some(Reason::NoVisualChange));
    assert_eq!(m.request_to_visible_us, None);
}

/// Our own avatar animating is not the screen changing: a scroll that moved nothing else is not
/// visible, one that scrolled the document still is.
#[test]
fn the_avatar_alone_redrawing_does_not_make_an_action_visible() {
    let only = scene::avatar(false);
    assert_eq!((only.tiles, only.still), (0, true));
    assert!(only.masked > 0);
    let mut e = typed();
    ready(&mut e, 800 * MS, 1, CommandKind::Scroll);
    input(&mut e, 805 * MS, 1, 805 * MS);
    frame(&mut e, 833 * MS, only.tiles, only.marker);
    assert_eq!(finish(e).reason, Some(Reason::NoVisualChange));

    let scrolled = scene::avatar(true);
    assert!(scrolled.tiles != 0 && !scrolled.still);
    let mut e = typed();
    ready(&mut e, 800 * MS, 1, CommandKind::Scroll);
    input(&mut e, 805 * MS, 1, 805 * MS);
    frame(&mut e, 833 * MS, scrolled.tiles, scrolled.marker);
    assert_eq!(finish(e).input_to_visible_us, Some(28_000));
}

#[test]
fn visible_uses_source_time_before_encode() {
    let mut e = typed();
    ready(&mut e, 800 * MS, 1, CommandKind::Click);
    input(&mut e, 805 * MS, 1, 806 * MS);
    e.evaluate(980 * MS, false);
    frame(&mut e, 833_333_000, 0, true);
    let m = finish(e);
    assert_eq!(m.decision_to_visible_us, Some(33_333));
    assert_eq!(m.visual_quality, Some(Quality::Marker));
}

#[test]
fn scroll_uses_first_effective_step() {
    let mut e = typed();
    ready(&mut e, 800 * MS, 1, CommandKind::Scroll);
    frame(&mut e, 833 * MS, u64::MAX, false);
    input(&mut e, 805 * MS, 1, 880 * MS);
    let m = finish(e);
    assert_eq!(m.input_to_visible_us, Some(28_000));
    assert_eq!(m.execution_us, Some(80_000));
}

#[test]
fn click_ignores_pointer_motion() {
    let mut e = typed();
    ready(&mut e, 800 * MS, 1, CommandKind::Click);
    frame(&mut e, 802 * MS, 1, false);
    input(&mut e, 805 * MS, 1, 806 * MS);
    frame(&mut e, 810 * MS, 2, false);
    let c = scene::evidence(CommandKind::Click);
    frame(&mut e, 850 * MS, c.tiles, c.marker);
    assert_eq!(finish(e).input_to_visible_us, Some(45_000));
}

#[test]
fn later_batch_preserves_turn_identity() {
    let mut e = typed();
    for (i, kind) in [(1, CommandKind::Move), (2, CommandKind::Inspect), (3, CommandKind::Click)] {
        let at = (750 + i * 50) * MS;
        ready(&mut e, at, i, kind);
        if i == 3 {
            input(&mut e, at + 5 * MS, i, at + 6 * MS);
        } else {
            e.observe(at + MS, Data::Result { action: i, outcome: Outcome::Succeeded });
        }
    }
    frame(&mut e, 950 * MS, 1, false);
    e.evaluate(990 * MS, false);
    let s = e.summary();
    let m = s.last.unwrap();
    assert_eq!(m.command_offset_us, Some(100_000));
    assert_eq!(
        m.request_to_visible_us.unwrap(),
        m.request_to_decision_us.unwrap() + m.command_offset_us.unwrap() + m.decision_to_visible_us.unwrap()
    );
    assert_eq!(s.groups[&Source::Typed].values().filter(|g| g.distributions.contains_key("request_to_decision")).count(), 1);
}

#[test]
fn interruption_and_ambiguous_turn_are_unmeasured() {
    let mut e = typed();
    ready(&mut e, 800 * MS, 1, CommandKind::Click);
    e.observe(810 * MS, Data::Interrupted);
    assert_eq!(finish(e).reason, Some(Reason::Interrupted));
    let mut e = typed();
    e.observe(795 * MS, Data::SpeechStart { turn: 2, sample_index: 0, vad_version: 1 });
    ready(&mut e, 800 * MS, 1, CommandKind::Click);
    assert_eq!(finish(e).reason, Some(Reason::AmbiguousTurn));
}

#[test]
fn failed_or_partial_input_has_no_false_success() {
    let mut steps = portos_skydive_input::timing::InputTimes::default();
    let t = std::time::Instant::now();
    for n in [0, 1] {
        steps.attempt(t, t, 2, n);
    }
    assert_eq!(steps.rejected_steps, 2);
    assert!(steps.first_accepted.is_none() && steps.last_accepted.is_none());
    let mut e = typed();
    ready(&mut e, 800 * MS, 1, CommandKind::Click);
    e.observe(805 * MS, Data::Result { action: 1, outcome: Outcome::Failed });
    frame(&mut e, 833 * MS, 1, true);
    let m = finish(e);
    assert_eq!(m.reason, Some(Reason::Failed));
    assert!(m.decision_to_input_us.is_none() && m.decision_to_visible_us.is_none());
}

#[test]
fn epoch_change_discards_baseline() {
    let mut e = typed();
    ready(&mut e, 800 * MS, 1, CommandKind::Scroll);
    input(&mut e, 805 * MS, 1, 805 * MS);
    e.observe(833 * MS, Data::FrameSample { frame: 3, epoch: 1, fresh: true, baseline: false, tiles: u64::MAX, marker: false, masked: 0 });
    assert_eq!(finish(e).reason, Some(Reason::EpochChange));
}

#[test]
fn injected_overrun_breaks_budget() {
    let d = budget::DECISION;
    assert_eq!(budget::within(script::run(d + 10 * MS, 0, 0)), (false, true, false));
    assert_eq!(budget::within(script::run(d, TICK_NS, 0)), (true, false, true));
    assert_eq!(budget::within(script::run(d, 0, budget::FRAME)), (true, false, false));
}

#[test]
fn diagnostics_are_bounded_and_redacted() {
    let mut e = typed();
    for n in 1..=300 {
        ready(&mut e, 800 * MS, n, CommandKind::Scroll);
    }
    e.evaluate(900 * MS, true);
    assert!(e.completions().count() <= 256);
    let s = e.summary();
    assert!(s.dropped_observations >= 44);
    let text = serde_json::json!(s).to_string();
    for secret in portos_testkit::skydive::FAKE_SECRETS {
        assert!(!text.contains(secret));
    }
    assert!(!text.contains("command_id"));
}

#[test]
fn overlapping_actions_cannot_claim_the_same_frame() {
    let mut e = typed();
    for id in 1..=2 {
        ready(&mut e, 800 * MS, id, CommandKind::Scroll);
        input(&mut e, (805 + id) * MS, id, (805 + id) * MS);
    }
    frame(&mut e, 833 * MS, u64::MAX, false);
    e.evaluate(900 * MS, false);
    assert_eq!(e.summary().coverage.ambiguous, 2);
    assert_eq!(e.summary().coverage.measured, 0);
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
#[test]
fn record_replay_matches_live_collector() {
    replay::check();
}

#[test]
fn decision_before_last_voiced_sample_is_signed() {
    let mut e = Engine::default();
    e.observe(100 * MS, Data::SpeechStart { turn: 1, sample_index: 4800, vad_version: 1 });
    ready(&mut e, 680 * MS, 1, CommandKind::Scroll);
    input(&mut e, 685 * MS, 1, 685 * MS);
    e.observe(
        700 * MS,
        Data::SpeechEnd { turn: 1, sample_index: 33600, detected_ns: 940 * MS, vad_version: 1, quality: Quality::VadEstimate },
    );
    let m = finish(e);
    assert_eq!(m.reason, Some(Reason::EarlyDecision));
    assert_eq!(m.early_decision_us, Some(-20_000));
    assert_eq!(m.request_to_decision_us, None);
}

#[test]
fn device_restart_closes_pending_voice_but_preserves_typed_measurement() {
    let mut e = Engine::default();
    e.observe(100 * MS, Data::SpeechStart { turn: 1, sample_index: 4800, vad_version: 1 });
    ready(&mut e, 680 * MS, 1, CommandKind::Scroll);
    e.observe(700 * MS, Data::Discontinuity { sample_index: 33600 });
    assert_eq!(finish(e).reason, Some(Reason::ClockDiscontinuity));
    let mut e = typed();
    ready(&mut e, 800 * MS, 1, CommandKind::Scroll);
    e.observe(802 * MS, Data::Discontinuity { sample_index: 0 });
    input(&mut e, 805 * MS, 1, 805 * MS);
    frame(&mut e, 833 * MS, u64::MAX, false);
    assert_eq!(finish(e).request_to_visible_us, Some(133_000));
}

#[test]
fn gap_filler_cannot_confirm_speech_end() {
    use portos_skydive_audio::SampleAnchor;
    use portos_skydive_session::latency::speech::{Audio, Speech};
    let mut speech = Speech::default();
    let mut events = Vec::new();
    let stamp = SampleAnchor { qpc_ns: Some(123 * MS), rate: 48_000, ..SampleAnchor::default() };
    speech.pcm(0, 0, &[0.1; 480], &[(0, stamp)], |a| events.push(a));
    let gap = SampleAnchor { qpc_ns: Some(133 * MS), gap: true, synthetic: 12000, ..stamp };
    speech.pcm(480, 0, &vec![0.0; 12000], &[(0, gap)], |a| events.push(a));
    assert!(events.iter().any(|a| matches!(a,Audio::Start{at,..} if *at==123*MS)));
    assert!(events.iter().any(|a| matches!(a, Audio::Gap { index: 480, .. })));
    assert!(!events.iter().any(|a| matches!(a, Audio::End { .. })));
}

#[test]
fn explicit_submission_evidence_separates_overlapping_starts() {
    let mut e = typed();
    e.observe(750 * MS, Data::SpeechStart { turn: 2, sample_index: 0, vad_version: 1 });
    e.observe(770 * MS, Data::InputAccepted { turn: 1 });
    ready(&mut e, 800 * MS, 1, CommandKind::Click);
    input(&mut e, 805 * MS, 1, 805 * MS);
    frame(&mut e, 833 * MS, 1, false);
    let m = finish(e);
    assert_eq!(m.source, Source::Typed);
    assert_eq!(m.request_to_visible_us, Some(133_000));
}

#[test]
fn missing_start_preserves_independent_local_intervals() {
    let mut e = Engine::default();
    frame(&mut e, 790 * MS, 0, false);
    e.observe(800 * MS, Data::CommandReady { turn: None, batch: 1, action: 1, kind: CommandKind::Click });
    input(&mut e, 805 * MS, 1, 805 * MS);
    frame(&mut e, 833 * MS, 1, false);
    let m = finish(e);
    assert_eq!(m.reason, Some(Reason::InsufficientEvidence));
    assert_eq!(m.decision_to_visible_us, Some(33_000));
    assert_eq!(m.input_to_visible_us, Some(28_000));
    assert!(m.request_to_visible_us.is_none());
}

#[test]
fn expiry_preserves_an_unchanged_static_baseline() {
    let mut e = typed();
    ready(&mut e, 800 * MS, 1, CommandKind::Scroll);
    input(&mut e, 805 * MS, 1, 805 * MS);
    frame(&mut e, 820 * MS, 0, false);
    e.evaluate(30_795 * MS, false);
    assert!(e.summary().last.is_none());
    e.evaluate(30_800 * MS, false);
    let s = e.summary();
    assert_eq!(s.coverage.expired, 1);
    assert_eq!(s.last.unwrap().reason, Some(Reason::NoVisualChange));
}

#[test]
fn stop_then_inspect_then_click_uses_the_inspect_decision() {
    let mut e = Engine::default();
    e.observe(100 * MS, Data::SpeechStart { turn: 1, sample_index: 4800, vad_version: 1 });
    ready(&mut e, 680 * MS, 1, CommandKind::Stop);
    e.observe(685 * MS, Data::Result { action: 1, outcome: Outcome::Skipped });
    frame(&mut e, 790 * MS, 0, false);
    ready(&mut e, 800 * MS, 2, CommandKind::Inspect);
    e.observe(805 * MS, Data::Result { action: 2, outcome: Outcome::Succeeded });
    ready(&mut e, 850 * MS, 3, CommandKind::Click);
    input(&mut e, 855 * MS, 3, 856 * MS);
    frame(&mut e, 870 * MS, 1, true);
    e.observe(
        700 * MS,
        Data::SpeechEnd { turn: 1, sample_index: 33600, detected_ns: 940 * MS, vad_version: 1, quality: Quality::VadEstimate },
    );
    e.evaluate(940 * MS, false);
    let results: Vec<_> = e.completions().map(|(_, m)| m).collect();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0].outcome, Outcome::Skipped);
    assert_eq!(results[0].request_to_decision_us, None);
    assert_eq!(results[0].reason, Some(Reason::Skipped));
    assert_eq!(results[1].request_to_decision_us, Some(100_000));
    assert_eq!(results[2].command_offset_us, Some(50_000));
    assert_eq!(results[2].request_to_visible_us, Some(170_000));
    assert_eq!(e.summary().groups[&Source::Voice][&CommandKind::Inspect].distributions["request_to_decision"].count, 1);
}

#[test]
fn interrupted_voice_result_waits_for_speech_end_confirmation() {
    let (start, end, detected_ns) = voice::boundaries();
    let mut e = Engine::default();
    e.observe(start, Data::SpeechStart { turn: 1, sample_index: 4800, vad_version: 1 });
    ready(&mut e, 800 * MS, 1, CommandKind::Scroll);
    e.observe(805 * MS, Data::Result { action: 1, outcome: Outcome::Interrupted });
    e.evaluate(810 * MS, false);
    assert!(e.summary().last.is_none());

    e.observe(end, Data::SpeechEnd { turn: 1, sample_index: 33600, detected_ns, vad_version: 1, quality: Quality::VadEstimate });
    e.evaluate(detected_ns, false);
    let s = e.summary();
    let m = s.last.unwrap();
    assert_eq!(m.outcome, Outcome::Interrupted);
    assert_eq!(m.reason, Some(Reason::Interrupted));
    assert_eq!(m.request_to_decision_us, Some(100_000));
    assert_eq!(m.execution_us, Some(5_000));
    assert_eq!(m.request_to_visible_us, None);
    assert_eq!(s.groups[&Source::Voice][&CommandKind::Scroll].distributions["request_to_decision"].count, 1);
}

#[test]
fn interrupted_voice_without_confirmation_finishes_at_expiry_or_shutdown() {
    for (now, closing) in [(30_800, false), (900, true)] {
        let mut e = Engine::default();
        e.observe(100 * MS, Data::SpeechStart { turn: 1, sample_index: 4800, vad_version: 1 });
        ready(&mut e, 800 * MS, 1, CommandKind::Scroll);
        e.observe(805 * MS, Data::Result { action: 1, outcome: Outcome::Interrupted });
        e.evaluate(now * MS, closing);
        let m = e.summary().last.unwrap();
        assert_eq!(m.outcome, Outcome::Interrupted);
        assert_eq!(m.reason, Some(Reason::Interrupted));
        assert_eq!(m.request_to_decision_us, None);
    }
}

#[test]
fn interruption_waits_for_competing_results_before_attributing_a_shared_frame() {
    let mut e = typed();
    ready(&mut e, 800 * MS, 1, CommandKind::Click);
    input(&mut e, 805 * MS, 1, 806 * MS);
    ready(&mut e, 810 * MS, 2, CommandKind::Click);
    e.observe(815 * MS, Data::InputFirst { action: 2, epoch: 0, region: 1 });
    e.observe(816 * MS, Data::InputLast { action: 2, accepted: 1 });
    frame(&mut e, 820 * MS, 0, true);
    e.observe(830 * MS, Data::Interrupted);
    frame(&mut e, 840 * MS, 0, false);
    e.evaluate(845 * MS, false);
    assert!(e.summary().last.is_none());

    e.observe(850 * MS, Data::Result { action: 2, outcome: Outcome::Succeeded });
    e.evaluate(855 * MS, false);
    let results: Vec<_> = e.completions().collect();
    assert_eq!(results.len(), 2);
    for (_, m) in results {
        assert_eq!(m.outcome, Outcome::Succeeded);
        assert_eq!(m.reason, Some(Reason::AmbiguousChange));
        assert_eq!(m.decision_to_visible_us, None);
        assert_eq!(m.request_to_visible_us, None);
    }
    assert_eq!(e.summary().coverage.ambiguous, 2);
    assert_eq!(e.summary().coverage.measured, 0);
}

#[test]
fn interruption_keeps_terminal_results_and_only_pre_cutoff_pixels() {
    for (stamp, visible) in [(820, Some(120_000)), (830, None), (840, None)] {
        let mut e = typed();
        ready(&mut e, 800 * MS, 1, CommandKind::Click);
        input(&mut e, 805 * MS, 1, 806 * MS);
        e.observe(830 * MS, Data::Interrupted);
        e.evaluate(850 * MS, false);
        assert!(e.summary().last.is_none());
        frame(&mut e, stamp * MS, 1, true);
        let m = finish(e);
        assert_eq!(m.outcome, Outcome::Succeeded);
        assert_eq!(m.execution_us, Some(6000));
        assert_eq!(m.request_to_visible_us, visible);
    }
    for outcome in [Outcome::Failed, Outcome::Skipped, Outcome::Declined] {
        let mut e = typed();
        ready(&mut e, 800 * MS, 1, CommandKind::Click);
        e.observe(805 * MS, Data::Result { action: 1, outcome });
        e.observe(830 * MS, Data::Interrupted);
        let m = finish(e);
        assert_eq!(m.outcome, outcome);
        assert_eq!(m.execution_us, Some(5000));
    }
}

#[test]
fn pressure_evicts_even_when_overlapping_successes_await_speech_end() {
    let mut e = Engine::default();
    e.observe(100 * MS, Data::SpeechStart { turn: 1, sample_index: 4800, vad_version: 1 });
    frame(&mut e, 790 * MS, 0, false);
    frame(&mut e, 833 * MS, 1, true);
    for id in 1..=300 {
        ready(&mut e, 800 * MS, id, CommandKind::Click);
        input(&mut e, 805 * MS, id, 806 * MS);
        if id > 256 {
            let evicted: Vec<_> = e.completions().collect();
            assert_eq!(evicted.len(), 1);
            assert_eq!(evicted[0].0, id - 256);
            assert_eq!(evicted[0].1.reason, Some(Reason::Dropped));
        }
    }
    e.evaluate(950 * MS, true);
    assert_eq!(e.completions().count(), 256);
    let s = e.summary();
    assert_eq!(s.dropped_observations, 44);
    assert_eq!(s.coverage.ambiguous, 256);
    assert_eq!(s.coverage.measured, 0);
}

fn click(e: &mut Engine, at: u64, id: u64, region: u64) {
    ready(e, at, id, CommandKind::Click);
    e.observe(at + 5 * MS, Data::InputFirst { action: id, epoch: 0, region });
    e.observe(at + 6 * MS, Data::InputLast { action: id, accepted: 1 });
    e.observe(at + 6 * MS, Data::Result { action: id, outcome: Outcome::Succeeded });
}

fn by_action(e: &mut Engine) -> std::collections::BTreeMap<u64, Measurement> {
    e.evaluate(2000 * MS, true);
    e.completions().collect()
}

#[test]
fn a_later_click_on_the_same_spot_owns_the_change_it_caused() {
    let mut e = typed();
    click(&mut e, 800 * MS, 1, 1);
    frame(&mut e, 840 * MS, 0, false);
    frame(&mut e, 880 * MS, 0, false);
    e.evaluate(900 * MS, false);
    assert!(e.summary().last.is_none());
    click(&mut e, 1300 * MS, 2, 1);
    frame(&mut e, 1340 * MS, 1, false);
    e.evaluate(1350 * MS, false);
    let m = by_action(&mut e);
    assert_eq!(m[&1].reason, Some(Reason::Superseded));
    assert_eq!(m[&1].input_to_visible_us, None);
    assert_eq!(m[&1].request_to_visible_us, None);
    assert_eq!(m[&2].reason, None);
    assert_eq!(m[&2].input_to_visible_us, Some(35_000));
    assert_eq!(e.summary().coverage.measured, 1);
}

#[test]
fn a_later_click_elsewhere_only_owns_the_response_marker() {
    for (marker, first) in [(false, Some(535_000)), (true, None)] {
        let mut e = typed();
        click(&mut e, 800 * MS, 1, 1);
        frame(&mut e, 840 * MS, 0, false);
        click(&mut e, 1300 * MS, 2, 2);
        e.evaluate(1310 * MS, false);
        frame(&mut e, 1340 * MS, 1 | 2, marker);
        let m = by_action(&mut e);
        assert_eq!(m[&1].input_to_visible_us, first);
        assert_eq!(m[&1].reason, first.is_none().then_some(Reason::Superseded));
        assert_eq!(m[&2].input_to_visible_us, Some(35_000));
    }
}
