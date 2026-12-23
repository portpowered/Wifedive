//! G1 event fixtures use the driver's rings and production adapters with a
//! manual tick clock. The transport records phase C without opening a socket.
use super::{cases, g1::replay, scope_for, support, until};
use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::Revision;
use portos_skydive_core::schedule::{Emitted, Schedule};
use portos_skydive_core::sim::Sent;
use portos_skydive_core::time::{ClockMap, NtpMs};
use portos_skydive_input::edge::{InputEpoch, Kind, PhysicalInput};
use portos_skydive_session::edge::hooks::{FakeHooks, HookLane};
use portos_skydive_session::edge::input::InstantMap;
use portos_skydive_session::edge::{
    Assemblies, Discard, EffectSink, FramePool, LoopClock, ManualClock, MemStore, Refused, Sinks, StoreDeps, StoreLane,
};
use portos_skydive_session::rings::Rings;
use portos_skydive_session::run_loop::Loop;
use portos_skydive_transport::transport::Inbound;
use serde_json::Value;
use std::sync::Arc;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::{Duration, Instant};
use support::{LIMIT, NTP0, Rig, Running, START};

pub(super) fn run(c: &Value) {
    match c["tool"].as_str().unwrap() {
        "computer.input.nack" => nack(c),
        "memory.history.page" | "memory.updated" => memory(c),
        _ => panic!("no G1 event adapter for {}", cases::label(c)),
    }
}

fn nack(c: &Value) {
    let mut rig = support::rig(&[]);
    let (source, hooks) = FakeHooks::new();
    let origin = Instant::now();
    let map = InstantMap::new(origin, START);
    let lane = HookLane::spawn(Box::new(source), InputEpoch::new(), rig.tx().hooks.clone(), map).unwrap();
    rig.open();
    let scope = scope_for(c["physical"].as_str().unwrap());
    let mut wire = Vec::new();
    for (i, kind) in [None, Some(Kind::Down), None, Some(Kind::Up), None, None].into_iter().enumerate() {
        let now = rig.clock.now();
        if let Some(kind) = kind {
            let at = origin + Duration::from_nanos(now.saturating_since(START));
            assert!(hooks.send(PhysicalInput { scope, kind, at }));
        }
        rig.tx().capture.send(support::mark(i as u64 + 1, now)).unwrap();
        rig.step();
        let sent = texts(&rig);
        let count = sent.iter().filter(|m| m["type"] == "computer.input.nack").count();
        assert_eq!(count, usize::from((1..=3).contains(&i)), "NACKs on frame {i}");
        wire.extend(sent);
    }
    let _ = rig.stop();
    assert_eq!(lane.forwarded(), 2);
    lane.end();
    assert!(!hooks.is_running());
    cases::check_event(c, &wire);
}

fn texts(rig: &Rig) -> Vec<Value> {
    rig.sent()
        .into_iter()
        .filter_map(|(_, e)| match e {
            Sent::Wire { text, .. } => Some(serde_json::from_str(&text).unwrap()),
            _ => None,
        })
        .collect()
}

struct Transport(SyncSender<(&'static str, Sent)>);

impl EffectSink for Transport {
    fn send(&mut self, e: Emitted<'_>) -> Result<(), Refused> {
        self.0.try_send(("transport", e.into())).map_err(|_| Refused::Unavailable)
    }
}

// Drop the loop (and its store sink) before joining the writer, even on panic.
struct Writer(Option<StoreLane<MemStore>>);

impl Drop for Writer {
    fn drop(&mut self) {
        if let Some(lane) = self.0.take() {
            let _ = lane.join(LIMIT);
        }
    }
}

fn store_rig(pool: FramePool) -> (Writer, Rig) {
    let clock = Arc::new(ManualClock::new(START, ClockMap { mono0: START, ntp0: NtpMs(NTP0) }));
    let time: Arc<dyn LoopClock> = clock.clone();
    let (tx, rings) = Rings::new(&time);
    let (out, log) = sync_channel(64);
    let (lane, sink) = StoreLane::spawn(StoreDeps { store_ring: tx.store.clone(), assemblies: Assemblies::new(), pool }).unwrap();
    let writer = Writer(Some(lane));
    let sinks = Sinks {
        transport: Box::new(Transport(out)),
        store: Box::new(sink),
        executor: Box::new(Discard),
        capture: Box::new(Discard),
        overlay: Box::new(Discard),
        job: Box::new(Discard),
        ui: Box::new(Discard),
    };
    let mut cfg = support::cfg();
    cfg.lifecycle.expect.revision = Some(Revision(0));
    let lp = Loop::new(Schedule::new(cfg), time, rings, sinks);
    let stats = lp.stats();
    let run = Running::spawn(lp, Some(clock.clone()));
    let rig = Rig { clock, tx: Some(tx), run, log, stats };
    rig.tx().transport.send(Inbound::ChannelOpen { at: Instant::now() }).unwrap();
    let mut created: Value = serde_json::from_str(support::CREATED).unwrap();
    created["session"]["state_revision"] = 0.into();
    rig.text(&created.to_string());
    rig.step();
    (writer, rig)
}

fn memory(c: &Value) {
    let pool = FramePool::new();
    let (mut writer, mut rig) = store_rig(pool.clone());
    let stats = writer.0.as_ref().unwrap().stats();
    let mut wire = Vec::new();
    let mut frames = Vec::new();
    let closing = c["variant"] == "during-close";
    let mut accepted = Vec::new();
    for msg in c["send"].as_array().unwrap() {
        rig.text(&msg.to_string());
        rig.step();
        if !closing && msg["type"] == "memory.update" && msg["update"]["base_revision"] == accepted.len() {
            accepted.push(&msg["update"]);
            until(|| {
                wire.extend(texts(&rig));
                if wire.iter().filter(|m| m["type"] == "memory.updated").count() == accepted.len() {
                    return Some(());
                }
                rig.step();
                None
            });
            assert_eq!(stats.committed.load(std::sync::atomic::Ordering::Acquire), accepted.len() as u64);
        }
    }
    if !closing && let Some(pages) = c["pages"].as_array() {
        until(|| {
            for (_, e) in rig.sent() {
                if let Sent::Effect(Effect::WireHistory(f)) = e {
                    frames.push(pool.get(f.index).unwrap().unwrap());
                }
            }
            if frames.len() >= pages.len() {
                return Some(());
            }
            rig.step();
            None
        });
    }
    let report = rig.stop();
    let store = writer.0.take().unwrap().join(LIMIT).unwrap();
    assert_eq!(store.bodies().len(), accepted.len());
    for (body, update) in store.bodies().iter().zip(accepted) {
        assert!(serde_json::from_slice::<Value>(body).unwrap() == *update, "wrong stored update");
    }
    wire.extend(texts(&rig));
    if closing {
        replay::check_closing(&report.schedule, &wire);
        assert_eq!(stats.snapshots.load(std::sync::atomic::Ordering::Acquire), 0);
    } else if c["pages"].is_array() {
        replay::check_pages(c, &frames);
        assert_eq!(report.schedule.metrics().history_frames as usize, frames.len());
    } else {
        cases::check_event(c, &wire);
    }
}
