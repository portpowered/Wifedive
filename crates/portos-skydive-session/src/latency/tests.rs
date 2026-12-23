use portos_skydive_core::time::MonoTime;

use super::histogram::Histogram;
use super::speech::{Response, Speech};

#[test]
fn histogram_keeps_exact_max_beyond_tick_and_stall_durations() {
    let mut h = Histogram::default();
    for _ in 0..94 {
        h.record(4);
    }
    for _ in 0..5 {
        h.record(5_100);
    }
    h.record(11_777_010);
    let h = h.summary();
    assert_eq!((h.count, h.p50_us, h.max_us), (100, 4, 11_777_010));
    assert!((5_100..6_144).contains(&h.p95_us));
    assert_eq!(h.p90_us, 4, "90 of 100 are 4 µs");
    assert!((5_100..6_144).contains(&h.p99_us), "the 99th is the last 5.1 ms value; only the max is the outlier");
}

#[test]
fn speech_uses_the_first_event_and_command_after_the_last_voiced_sample() {
    let mut speech = Speech::default();
    let mut response = Response::default();
    let mut ended = None;
    let mut pcm = vec![0.1; 180 * 48];
    pcm.resize(420 * 48, 0.0);
    response.observe(MonoTime::from_ms(60), true);
    response.observe(MonoTime::from_ms(210), false);
    speech.pcm(0, 0, &pcm, &[], |event| {
        if let super::speech::Audio::End { at, .. } = event {
            ended = Some(MonoTime(at));
        }
    });
    assert_eq!(ended, Some(MonoTime::from_ms(180)));
    if let Some(ended) = ended {
        response.start(ended);
    }
    assert_eq!(response.measure(MonoTime::from_ms(420)), (Some(30_000), None));
    response.observe(MonoTime::from_ms(440), true);
    assert_eq!(response.measure(MonoTime::from_ms(450)), (None, Some(260_000)));
    assert_eq!(response.measure(MonoTime::from_ms(460)), (None, None));
}
