//! Test hook (`test-util` only): a copy of every data-channel text the call receives and sends,
//! with when it crossed, for the live gate's client trace (wire Task 21, `tests/g3_piano.rs`).
//!
//! Off until a test [`install`]s it. The pump copies each text it receives; the transport sink
//! each text it hands to the link. With [`install_wire`], the RTC thread instead copies
//! received texts and successful channel writes. A copy goes on a bounded queue with `try_send`, behind a
//! `try_read`, so neither thread ever waits on it (I16); one that does not fit is counted in
//! [`dropped`]. While it is installed it allocates (a `String` per copy) on the pump thread and,
//! through the transport sink, on the loop thread: the loop's no-allocation budget does not hold
//! then, so no budget test installs it. When it is not installed it costs one atomic load. The copies hold the texts as they are, ids included: the test scrubs them before
//! anything is printed or written.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{PoisonError, RwLock};
use std::time::{Instant, SystemTime};

/// Which way a text went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    /// From the server (at the pump, or at RTC receipt in wire mode).
    In,
    /// To the server (at the link queue, or at RTC write in wire mode).
    Out,
    /// Test-only observation of an inspect or input edge.
    Observation,
}

/// One text, as it crossed.
#[derive(Debug, Clone)]
pub struct Tapped {
    pub at: Instant,
    pub dir: Dir,
    pub text: String,
}

static ON: AtomicBool = AtomicBool::new(false);
static WIRE: AtomicBool = AtomicBool::new(false);
static CALIBRATION: AtomicBool = AtomicBool::new(false);
static TAP: RwLock<Option<SyncSender<Tapped>>> = RwLock::new(None);
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Starts copying, onto a queue of `cap`; replaces a tap already installed.
pub fn install(cap: usize) -> Receiver<Tapped> {
    WIRE.store(false, Ordering::Release);
    CALIBRATION.store(false, Ordering::Release);
    let (tx, rx) = sync_channel(cap);
    *TAP.write().unwrap_or_else(PoisonError::into_inner) = Some(tx);
    DROPPED.store(0, Ordering::Release);
    ON.store(true, Ordering::Release);
    rx
}

/// M5 needs both directions ordered by the same RTC thread. In particular, a
/// result queued by the loop may still be waiting for SCTP buffer space.
pub fn install_wire(cap: usize) -> Receiver<Tapped> {
    let rx = install(cap);
    WIRE.store(true, Ordering::Release);
    rx
}

pub(crate) fn attach_wire(transport: &mut portos_skydive_transport::str0m_transport::Str0mTransport) {
    use portos_skydive_transport::str0m_transport::WireEvent;

    if WIRE.load(Ordering::Acquire) {
        transport.observe(|event| {
            if let WireEvent::Message { incoming, binary: false, data } = event
                && let Ok(text) = std::str::from_utf8(data)
            {
                copy_text(if incoming { Dir::In } else { Dir::Out }, text);
            }
        });
    }
}

/// Also records numeric media and wheel observations for a calibration run.
pub fn install_calibration(cap: usize) -> Receiver<Tapped> {
    let rx = install(cap);
    CALIBRATION.store(true, Ordering::Release);
    rx
}

/// Stops copying.
pub fn remove() {
    WIRE.store(false, Ordering::Release);
    CALIBRATION.store(false, Ordering::Release);
    ON.store(false, Ordering::Release);
    TAP.write().unwrap_or_else(PoisonError::into_inner).take();
}

/// Copies that did not fit the queue (or met the tap being replaced) since the last [`install`].
#[must_use]
pub fn dropped() -> u64 {
    DROPPED.load(Ordering::Acquire)
}

/// Records a video write accepted by the RTC stack. This alone does not prove peer receipt.
pub fn video_written(rtp_time: u64) {
    observe(|| serde_json::json!({"type": "video_written", "rtp_time": rtp_time}));
}

fn unix_ms() -> Option<u64> {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).ok().and_then(|d| u64::try_from(d.as_millis()).ok())
}

pub(crate) fn observe_wheel<E>(vertical: bool, delta: i32, inject: impl FnOnce() -> Result<(), E>) -> Result<(), E> {
    if !CALIBRATION.load(Ordering::Acquire) {
        return inject();
    }
    // Use the same clock as the fixture's Date.now(); browser delivery can precede the return.
    let dispatched_at = unix_ms();
    inject()?;
    observe(|| serde_json::json!({"type": "wheel", "vertical": vertical, "delta": delta, "dispatched_at": dispatched_at, "at": unix_ms()}));
    Ok(())
}

pub(crate) fn observe(data: impl FnOnce() -> serde_json::Value) {
    if CALIBRATION.load(Ordering::Acquire) {
        note(Dir::Observation, &data().to_string());
    }
}

pub(crate) fn inspect_frame(request: u64, rtp_time: u64, annex_b: &[u8]) {
    observe(|| {
        use portos_skydive_media::{nal, stime::Stime};
        let au = nal::summarize(annex_b);
        // The synthetic test lane wraps its parameter sets and STIME in a STAP-A NAL.
        let bundled = nal::nal_units(annex_b).next().map_or_else(Vec::new, portos_skydive_transport::synthetic::split_stap_a);
        let sps = au.sps.or_else(|| bundled.iter().find_map(|n| nal::parse_sps(n)));
        let stime = au.stime.or_else(|| bundled.iter().find_map(|n| Stime::parse_nal(n)));
        let sps = sps.map(|s| serde_json::json!({"w": s.width, "h": s.height, "level": s.level_idc}));
        serde_json::json!({"type": "inspect_candidate", "request": request, "rtp_time": rtp_time,
            "capture": stime.map(|s| s.ntp_ms().0), "idr": au.idr, "sps": sps})
    });
}

/// Copies `text`, if a tap is installed. Never waits.
pub(crate) fn note(dir: Dir, text: &str) {
    if !ON.load(Ordering::Acquire) || WIRE.load(Ordering::Acquire) {
        return;
    }
    copy_text(dir, text);
}

fn copy_text(dir: Dir, text: &str) {
    let Ok(tap) = TAP.try_read() else {
        DROPPED.fetch_add(1, Ordering::AcqRel);
        return;
    };
    if let Some(tx) = tap.as_ref()
        && let Err(TrySendError::Full(_)) = tx.try_send(Tapped { at: Instant::now(), dir, text: text.to_owned() })
    {
        DROPPED.fetch_add(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// One test, since the tap is one per process; the pump's own tests may copy texts into it
    /// meanwhile, so it looks only for its own.
    #[test]
    fn it_copies_while_installed_and_counts_what_does_not_fit() {
        const MINE: &str = "tap-test-text";
        note(Dir::In, MINE); // not installed: nothing to see
        let rx = install(64);
        note(Dir::In, MINE);
        note(Dir::Out, MINE);
        let mine: Vec<Dir> = rx.try_iter().filter(|t| t.text == MINE).map(|t| t.dir).collect();
        assert_eq!(mine, [Dir::In, Dir::Out]);

        let rx = install_wire(64);
        note(Dir::Out, MINE);
        note(Dir::In, MINE);
        assert!(!rx.try_iter().any(|t| t.text == MINE), "queue and pump copies cannot count as RTC events");

        let rx = install(1);
        note(Dir::Out, MINE);
        note(Dir::Out, MINE);
        assert!(dropped() >= 1, "the second copy did not fit");
        remove();
        note(Dir::Out, MINE);
        assert!(rx.try_iter().filter(|t| t.text == MINE).count() <= 1, "nothing after remove");

        let rx = install_calibration(64);
        let wheels = || {
            rx.try_iter().filter(|event| event.dir == Dir::Observation).filter_map(|event| {
                let data: serde_json::Value = serde_json::from_str(&event.text).ok()?;
                (data["type"] == "wheel").then_some(data)
            })
        };
        let before_dispatch = unix_ms().unwrap();
        let mut inside_sink = None;
        observe_wheel(true, -120, || {
            assert!(wheels().next().is_none(), "wheel not yet accepted");
            inside_sink = unix_ms();
            Ok::<_, ()>(())
        })
        .unwrap();
        assert_eq!(observe_wheel(true, 120, || Err(())), Err(()));
        remove();
        let mut observations = wheels();
        let accepted = observations.next().unwrap();
        assert_eq!(accepted["delta"], -120);
        assert!(observations.next().is_none(), "failed wheel was not recorded");
        let (dispatch, accepted_at) = (accepted["dispatched_at"].as_u64().unwrap(), accepted["at"].as_u64().unwrap());
        assert!((before_dispatch..=inside_sink.unwrap()).contains(&dispatch));
        assert!(accepted_at >= inside_sink.unwrap());
    }
}
