use super::*;
use portos_skydive_core::time::{ClockMap, MonoTime, NtpMs, TICK_NS};
use portos_skydive_session::edge::{LoopClock, ManualClock};

pub fn ready(e: &mut Engine, at: u64, id: u64, kind: CommandKind) {
    e.observe(at, Data::BatchReceived { turn: Some(1), batch: id, ready: true });
    e.observe(at, Data::CommandReady { turn: Some(1), batch: id, action: id, kind });
}

pub fn input(e: &mut Engine, at: u64, id: u64, last: u64) {
    e.observe(at, Data::InputFirst { action: id, epoch: 0, region: 1 });
    e.observe(last, Data::InputLast { action: id, accepted: 1 });
    e.observe(last, Data::Result { action: id, outcome: Outcome::Succeeded });
}

pub fn frame(e: &mut Engine, at: u64, tiles: u64, marker: bool) {
    e.observe(at, Data::FrameSample { frame: at, epoch: 0, fresh: true, baseline: true, tiles, marker, masked: 0 });
}

pub fn run(delay: u64, extra_tick: u64, missed: u64) -> Measurement {
    let (start, end, detected) = voice::boundaries();
    let mut e = Engine::default();
    let clock = ManualClock::new(MonoTime(0), ClockMap { mono0: MonoTime(0), ntp0: NtpMs(0) });
    let stamp = |at| {
        clock.set(MonoTime(at));
        clock.now().0
    };
    e.observe(stamp(start), Data::SpeechStart { turn: 1, sample_index: 4800, vad_version: 1 });
    frame(&mut e, stamp(end), 0, false);
    let decision = end + delay;
    ready(&mut e, stamp(decision), 1, CommandKind::Scroll);
    let inject = stamp(decision + TICK_NS + extra_tick);
    input(&mut e, inject, 1, inject);
    frame(&mut e, stamp(inject + 5 * MS), 0, false);
    let c = scene::evidence(CommandKind::Scroll);
    frame(&mut e, stamp(decision + 33_333_000 + extra_tick + missed), c.tiles, c.marker);
    e.evaluate(stamp(decision + 45 * MS + extra_tick + missed), false);
    assert!(e.summary().last.is_none());
    e.observe(
        end,
        Data::SpeechEnd { turn: 1, sample_index: 33600, detected_ns: stamp(detected), vad_version: 1, quality: Quality::VadEstimate },
    );
    e.evaluate(stamp(detected), false);
    e.summary().last.unwrap()
}

pub fn standard() -> Measurement {
    run(budget::DECISION, 0, 0)
}
