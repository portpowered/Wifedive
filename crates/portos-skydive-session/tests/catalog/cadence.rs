//! Gate only the synthetic camera. The worker, hooks, RTC link and server run normally.
//! Video and data can arrive in either order, so never assign a NACK by arrival time.
use super::{call, scope_for, until};
use portos_skydive_core::time::{ClockMap, MonoTime};
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_input::edge::{Kind, PhysicalInput};
use portos_skydive_session::edge::hooks::FakeHooks;
use portos_skydive_session::edge::{LoopClock, MediaCtx, MediaStart};
use portos_skydive_session::session::{Session, SessionHandle};
use portos_skydive_transport::profile::Size;
use portos_testkit::skydive::{FakeSkydive, Script};
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Instant;

struct Camera {
    lane: Box<dyn MediaStart>,
    paused: Arc<AtomicBool>,
}

impl MediaStart for Camera {
    fn sizes(&self) -> (Size, Size) {
        self.lane.sizes()
    }

    fn start(self: Box<Self>, mut ctx: MediaCtx) -> std::io::Result<JoinHandle<()>> {
        ctx.time = Arc::new(FrameClock { clock: ctx.time, paused: self.paused, stop: ctx.stop.clone() });
        self.lane.start(ctx)
    }
}

struct FrameClock {
    clock: Arc<dyn LoopClock>,
    paused: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl LoopClock for FrameClock {
    fn now(&self) -> MonoTime {
        self.clock.now()
    }

    fn map(&self) -> ClockMap {
        self.clock.map()
    }

    fn sleep_until(&self, deadline: MonoTime) {
        // The synthetic lane has queued both the video and its matching capture mark.
        self.paused.store(true, Ordering::Release);
        until(|| (!self.paused.load(Ordering::Acquire) || self.stop.load(Ordering::Acquire)).then_some(()));
        self.clock.sleep_until(deadline);
    }
}

// The first text follows the mark but can enter the outbox in phase A, before
// Guard adds NACKs in phase B of that tick. Wait for a second text on the ordered
// channel so the peer has received the whole tick before the next capture.
fn drain_frame(peer: &FakeSkydive, session: &SessionHandle, frame: usize) -> Vec<Value> {
    for i in 0..2 {
        let barrier = format!("frame-{frame}-{i}");
        session.say(barrier.clone(), TextSource::Typed).unwrap();
        until(|| peer.received().iter().any(|m| m["type"] == "input.text.append" && m["text"] == barrier).then_some(()));
    }
    peer.received()
}

fn matches_frame(wire: &[Value], expected: &[&str]) -> bool {
    let mut nacks = wire.iter().filter(|m| m["type"] == "computer.input.nack");
    expected.iter().all(|scope| {
        let prefix = format!("NACK user-input scope={scope} since=");
        nacks.next().and_then(|m| m["nack"].as_str()).is_some_and(|text| text.starts_with(&prefix))
    }) && nacks.next().is_none()
}

pub(super) fn stream(scopes: &[&str]) -> Vec<Value> {
    let peer = FakeSkydive::start(Script::input_text());
    let (mut deps, _) = call::deps(&peer.endpoint());
    let (source, hooks) = FakeHooks::new();
    deps.hooks = Box::new(source);
    let paused = Arc::new(AtomicBool::new(false));
    deps.media = Box::new(Camera { lane: deps.media, paused: paused.clone() });
    let session = Session::start(deps).unwrap();
    until(|| (session.status().opened && paused.load(Ordering::Acquire)).then_some(()));
    let mut stamp = peer.seen().newest_stime.unwrap();
    let mut cursor = 0;
    // One idle frame, three held frames, one release frame, then three quiet frames.
    for frame in 1..=8 {
        if frame == 2 || frame == 5 {
            let kind = if frame == 2 { Kind::Down } else { Kind::Up };
            for scope in scopes {
                assert!(hooks.send(PhysicalInput { scope: scope_for(scope), kind, at: Instant::now() }));
            }
        }
        paused.store(false, Ordering::Release);
        until(|| (paused.load(Ordering::Acquire) && peer.video_frames().len() > frame).then_some(()));
        let frames = peer.video_frames();
        assert_eq!(frames.len(), frame + 1);
        let next = frames[frame].stime.unwrap();
        assert!(next > stamp, "expected a newer capture on frame {frame}");
        stamp = next;
        let wire = drain_frame(&peer, &session, frame);
        let expected = if (2..=5).contains(&frame) { scopes } else { &[] };
        assert!(matches_frame(&wire[cursor..], expected), "wrong NACK cadence on frame {frame}");
        cursor = wire.len();
    }
    let report = session.stop();
    assert!(report.loop_report.unwrap().schedule.is_closed());
    let wire = peer.received();
    assert!(matches_frame(&wire[cursor..], &[]), "late NACK after release");
    peer.shutdown();
    wire
}

#[test]
fn simultaneous_scopes_each_nack_once_per_frame() {
    stream(&["pointer", "keyboard", "all"]);
}

#[test]
fn three_held_nacks_in_one_frame_fail_cadence() {
    let nack = serde_json::json!({"type":"computer.input.nack","nack":"NACK user-input scope=keyboard since=1 latest=1"});
    let burst = vec![nack; 3];
    assert!(matches_frame(&burst[..1], &["keyboard"]));
    assert!(!matches_frame(&burst, &["keyboard"]));
    assert!(!matches_frame(&[], &["keyboard"]));
    assert!(!matches_frame(&burst[..1], &[]));
}
