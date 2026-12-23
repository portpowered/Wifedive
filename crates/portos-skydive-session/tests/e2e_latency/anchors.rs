//! A steady 16 kHz microphone that the audio engine converts to a 48 kHz stream, replayed from
//! synthetic `e2e.audio_anchor` rows shaped like a real call's (10 ms packets of 480 stream frames,
//! the device position going up by 160, QPC stamps with a little jitter), through the capture
//! continuity check and the voice detector, into the e2e engine.
use super::{CommandKind, MS, scene};
use portos_skydive_audio::{Continuity, FRAME, SampleAnchor};
use portos_skydive_core::latency::e2e::{Measurement, Outcome, Quality, Reason};
use portos_skydive_session::latency::e2e::{Data, Engine};
use portos_skydive_session::latency::speech::{Audio, Speech};

const FIXTURE: &str = include_str!("../fixtures/audio-anchors-16k.jsonl");
/// Rows (10 ms each) the voice covers: two spoken turns of 600 ms.
const TURNS: [std::ops::Range<usize>; 2] = [50..110, 170..230];

struct Row {
    at_ns: u64,
    position: u64,
    sample_index: u64,
}

fn rows() -> Vec<Row> {
    FIXTURE
        .lines()
        .map(|line| {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            let d = &v["data"];
            assert_eq!((d["rate"].as_u64(), d["qpc"].as_bool()), (Some(48_000), Some(true)));
            Row {
                at_ns: d["at_ns"].as_u64().unwrap(),
                position: d["position"].as_u64().unwrap(),
                sample_index: d["sample_index"].as_u64().unwrap(),
            }
        })
        .collect()
}

/// The capture side's anchors: the continuity check as it is, or (`old`) the one that compared
/// the device position with the stream frames.
fn anchors(rows: &[Row], old: bool) -> Vec<SampleAnchor> {
    let mut continuity = Continuity::new(48_000);
    let mut last: Option<(u64, u64)> = None;
    rows.iter()
        .enumerate()
        .map(|(k, row)| {
            let frames = rows.get(k + 1).map_or(480, |next| next.sample_index - row.sample_index);
            let packet = continuity.packet(row.position, u32::try_from(frames).unwrap(), false);
            let gap = if old { last.is_some_and(|(p, f)| p + f != row.position) } else { packet.gap };
            last = Some((row.position, frames));
            SampleAnchor {
                qpc_ns: Some(row.at_ns),
                position: row.position,
                rate: 48_000,
                restart: packet.restart,
                gap,
                ..SampleAnchor::default()
            }
        })
        .collect()
}

/// Feeds the detector the way the up lane does: 20 ms Opus frames, two packet anchors in each.
fn detect(rows: &[Row], anchors: &[SampleAnchor]) -> Vec<Audio> {
    let pcm: Vec<f32> = (0..rows.len())
        .flat_map(|k| {
            let voiced = TURNS.iter().any(|t| t.contains(&k));
            (0..480).map(move |n| {
                if voiced && n % 120 < 60 {
                    0.12
                } else if voiced {
                    -0.12
                } else {
                    0.0
                }
            })
        })
        .collect();
    let mut speech = Speech::default();
    let mut events = Vec::new();
    for (i, chunk) in pcm.chunks(FRAME).enumerate() {
        let first = i * FRAME / 480;
        let marks: Vec<(usize, SampleAnchor)> = (0..2).filter_map(|j| anchors.get(first + j).map(|a| (j * 480, *a))).collect();
        speech.pcm((i * FRAME) as u64, 0, chunk, &marks, |a| events.push(a));
    }
    events
}

/// What the diagnostics bridge would record, plus one click answered for each spoken turn:
/// decided 150 ms after the speech ends, injected 5 ms later, visible 33 ms after the decision.
/// Observed in time order.
fn measure(events: &[Audio]) -> Vec<Measurement> {
    let mut timeline: Vec<(u64, Data)> = Vec::new();
    let mut turn = 0;
    let mut voice = None;
    let mut decisions: Vec<(u64, u64)> = Vec::new();
    for event in events {
        match *event {
            Audio::Anchor { .. } => {}
            Audio::Gap { at, index } => {
                voice = None;
                timeline.push((at, Data::Discontinuity { sample_index: index }));
            }
            Audio::Start { at, index } => {
                turn += 1;
                voice = Some(turn);
                timeline.push((at, Data::SpeechStart { turn, sample_index: index, vad_version: 1 }));
                // A click decided while the turn is still open, unless its end is heard.
                decisions.push((turn, at + 100 * MS));
            }
            Audio::End { at, index, detected } => {
                let Some(t) = voice.take() else { continue };
                timeline.push((
                    at,
                    Data::SpeechEnd { turn: t, sample_index: index, detected_ns: detected, vad_version: 1, quality: Quality::VadEstimate },
                ));
                if let Some(d) = decisions.iter_mut().find(|(id, _)| *id == t) {
                    d.1 = at + 150 * MS;
                }
            }
        }
    }
    let c = scene::evidence(CommandKind::Click);
    for (action, (t, decision)) in (1..).zip(decisions.into_iter().take(4)) {
        let frame =
            |at: u64, tiles, marker| (at, Data::FrameSample { frame: at, epoch: 0, fresh: true, baseline: true, tiles, marker, masked: 0 });
        timeline.extend([
            frame(decision - MS, 0, false),
            (decision, Data::BatchReceived { turn: Some(t), batch: action, ready: true }),
            (decision, Data::CommandReady { turn: Some(t), batch: action, action, kind: CommandKind::Click }),
            (decision + 5 * MS, Data::InputFirst { action, epoch: 0, region: 1 }),
            (decision + 6 * MS, Data::InputLast { action, accepted: 1 }),
            (decision + 6 * MS, Data::Result { action, outcome: Outcome::Succeeded }),
            frame(decision + 33 * MS, c.tiles, c.marker),
        ]);
    }
    timeline.sort_by_key(|(at, _)| *at);
    let mut e = Engine::default();
    for (at, data) in timeline {
        e.observe(at, data);
    }
    e.evaluate(10_000 * MS, true);
    e.completions().map(|(_, m)| m).collect()
}

fn count(events: &[Audio], f: impl Fn(&Audio) -> bool) -> usize {
    events.iter().filter(|a| f(a)).count()
}

pub fn check() {
    let rows = rows();
    assert_eq!(rows.len(), 300);

    // Before: every packet was a gap, so every voiced 10 ms window started a turn and no voice
    // measurement survived its discontinuity.
    let old = detect(&rows, &anchors(&rows, true));
    assert_eq!(count(&old, |a| matches!(a, Audio::Gap { .. })), rows.len(), "one discontinuity per anchor");
    assert_eq!(count(&old, |a| matches!(a, Audio::Start { .. })), 120, "one start per voiced window");
    assert_eq!(count(&old, |a| matches!(a, Audio::End { .. })), 0);
    let before = measure(&old);
    assert!(!before.is_empty() && before.iter().all(|m| m.reason == Some(Reason::ClockDiscontinuity)), "{before:?}");

    // After: one discontinuity (the stream's start), one start and one end per spoken turn.
    let new = detect(&rows, &anchors(&rows, false));
    let gaps: Vec<u64> = new.iter().filter_map(|a| if let Audio::Gap { index, .. } = a { Some(*index) } else { None }).collect();
    assert_eq!(gaps, [0], "only the stream's start resets");
    assert_eq!(count(&new, |a| matches!(a, Audio::Start { .. })), TURNS.len());
    assert_eq!(count(&new, |a| matches!(a, Audio::End { .. })), TURNS.len());
    let after = measure(&new);
    assert_eq!(after.len(), TURNS.len());
    for m in &after {
        assert_eq!(m.reason, None, "{m:?}");
        assert_eq!(m.request_to_decision_us, Some(150_000), "speech end to decision");
        assert_eq!(m.decision_to_visible_us, Some(33_000));
        assert_eq!(m.request_to_visible_us, Some(183_000), "voice to visible action");
    }
    println!(
        "16 kHz device in a 48 kHz stream, {} anchors: before {} discontinuities, {} speech starts, {} of {} measured; after {} discontinuity, {} starts, {} of {} measured",
        rows.len(),
        count(&old, |a| matches!(a, Audio::Gap { .. })),
        count(&old, |a| matches!(a, Audio::Start { .. })),
        before.iter().filter(|m| m.reason.is_none()).count(),
        before.len(),
        gaps.len(),
        TURNS.len(),
        after.iter().filter(|m| m.reason.is_none()).count(),
        after.len()
    );
}
