use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use portos_skydive_core::bounded::{ArenaRef, BumpArena};
use portos_skydive_core::effects::{Effect, OUTBOX_ARENA};
use portos_skydive_core::ids::{Epoch, IdStr};
use portos_skydive_core::input::{ExecReport, InputKind};
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::time::MonoTime;
use portos_skydive_core::wire::types::{Command, HeldKeys, Point, ResultCode, ResultStatus};

use super::{EffectSink, FAIL, InRing, LoopClock, Refused};

const QUEUE: usize = 64;
// Every drawing the schedule hands over in one tick fits beside the reserved slot.
const _: () = assert!(portos_skydive_core::systems::commands::DRAWINGS < QUEUE);
type Slot = Box<BumpArena<OUTBOX_ARENA>>;

pub(super) struct Producer {
    requests: SyncSender<Request>,
    free: Receiver<Slot>,
    control: Arc<Control>,
}

pub(super) struct Consumer {
    pub(super) control: Arc<Control>,
    wake: Receiver<()>,
}

pub(super) struct Control {
    // Reserved latest-value slots, independent of all 64 drawing buffers. A sequence
    // barrier prevents older work in the FIFO from resurrecting a cleared layer.
    clear: AtomicU64,
    hide: AtomicU64,
    pub(super) outside: AtomicU32,
    pub(super) spotlight: super::BoxQueue,
    closed: AtomicBool,
    admission: Mutex<()>,
    state: Mutex<State>,
    wake: SyncSender<()>,
    recycle: SyncSender<Slot>,
}

struct State {
    requests: Receiver<Request>,
    painting: Option<Completion>,
}

pub(super) fn channel() -> io::Result<(Producer, Consumer)> {
    // Drawings are answered at hand-off; a hand-off past QUEUE is refused and the drawing
    // fails. Reserve a slot for a clear too, so it need not borrow a drawing buffer.
    let (tx, rx) = sync_channel(QUEUE + 1);
    let (recycle, free) = sync_channel(QUEUE);
    let (notify, wake) = sync_channel(1);
    for _ in 0..QUEUE {
        recycle.try_send(Box::new(BumpArena::new())).map_err(|_| io::ErrorKind::InvalidData)?;
    }
    let state = crate::edge::prepared_mutex(State { requests: rx, painting: None });
    let control = Arc::new(Control {
        clear: AtomicU64::new(0),
        hide: AtomicU64::new(0),
        outside: AtomicU32::new(0),
        spotlight: super::BoxQueue::new(),
        closed: AtomicBool::new(false),
        admission: crate::edge::prepared_mutex(()),
        state,
        wake: notify,
        recycle,
    });
    Ok((Producer { requests: tx, free, control: control.clone() }, Consumer { control, wake }))
}

impl Control {
    pub(super) fn closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub(super) fn close(&self) {
        let _admission = self.admission.lock().unwrap_or_else(PoisonError::into_inner);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.closed.store(true, Ordering::Release);
        if let Some(work) = state.painting.take() {
            work.publish(Err(FAIL));
        }
        while let Ok(work) = state.requests.try_recv() {
            if let Some(done) = work.completion {
                done.publish(Err(FAIL));
            }
            self.recycle(work.slot);
        }
        self.wake();
    }

    pub(super) fn barriers(&self) -> (u64, u64) {
        (self.clear.load(Ordering::Acquire), self.hide.load(Ordering::Acquire))
    }

    pub(super) fn wake(&self) {
        let _ = self.wake.try_send(());
    }

    fn recycle(&self, slot: Option<Slot>) {
        if let Some(slot) = slot {
            let _ = self.recycle.try_send(slot);
        }
    }
}

impl Producer {
    pub(super) fn sink(self, reports: InRing<InputKind>, time: Arc<dyn LoopClock>) -> Box<dyn EffectSink> {
        Box::new(OverlaySink { queue: self, reports, time, seq: 0 })
    }
}

struct OverlaySink {
    queue: Producer,
    reports: InRing<InputKind>,
    time: Arc<dyn LoopClock>,
    seq: u64,
}

impl EffectSink for OverlaySink {
    fn send(&mut self, effect: Emitted<'_>) -> Result<(), Refused> {
        let Emitted::Effect { effect, arena } = effect else { return Ok(()) };
        self.seq = self.seq.saturating_add(1);
        let control = &self.queue.control;
        let (epoch, msg, id) = match effect {
            Effect::ClearAnnotations | Effect::HideReview => {
                let slot = if matches!(effect, Effect::HideReview) { &control.hide } else { &control.clear };
                slot.fetch_max(self.seq, Ordering::Release);
                control.wake();
                return Ok(());
            }
            Effect::Execute { id, cmd, epoch } => (epoch, OverlayMsg::Draw(cmd), Some(id)),
            Effect::Draw(cmd, epoch) => (epoch, OverlayMsg::Draw(cmd), None),
            Effect::ShowReview { generation, at, action, until, epoch } => {
                (epoch, OverlayMsg::Show { generation, at, action, until, clock: self.time.clone() }, None)
            }
            _ => return Ok(()),
        };
        let (msg, slot) = if matches!(msg, OverlayMsg::Draw(Command::AnnotationsClear)) {
            (msg, None)
        } else {
            let mut slot = self.queue.free.try_recv().map_err(|_| Refused::Unavailable)?;
            slot.reset();
            let Ok(msg) = msg.copy_into(arena, &mut slot) else {
                control.recycle(Some(slot));
                return Err(Refused::Unavailable);
            };
            (msg, Some(slot))
        };
        let completion = id.map(|id| Completion { id, reports: self.reports.clone(), time: self.time.clone() });
        self.submit(Request { epoch, msg, slot, seq: self.seq, completion })
    }

    fn end_overlay(&mut self) {
        let control = &self.queue.control;
        control.clear.store(u64::MAX, Ordering::Release);
        control.hide.store(u64::MAX, Ordering::Release);
        control.wake();
        #[cfg(any(test, feature = "test-util"))]
        crate::edge::shutdown_trace::record(crate::edge::shutdown_trace::Dispatch::Clear);
    }

    fn outside_points(&self) -> u32 {
        self.queue.control.outside.load(Ordering::Relaxed)
    }
}

impl OverlaySink {
    fn submit(&self, work: Request) -> Result<(), Refused> {
        let control = &self.queue.control;
        let Ok(_admission) = control.admission.try_lock() else {
            control.recycle(work.slot);
            return Err(Refused::Unavailable);
        };
        if control.closed() {
            control.recycle(work.slot);
            return Err(Refused::Unavailable);
        }
        self.queue.requests.try_send(work).map_err(|(TrySendError::Full(work) | TrySendError::Disconnected(work))| {
            control.recycle(work.slot);
            Refused::Unavailable
        })?;
        control.wake();
        Ok(())
    }
}

pub(super) enum OverlayMsg {
    Draw(Command),
    Show { generation: u64, at: Option<Point>, action: Option<ArenaRef>, until: MonoTime, clock: Arc<dyn LoopClock> },
}

impl OverlayMsg {
    fn copy_into(
        self,
        arena: portos_skydive_core::bounded::ArenaRead<'_>,
        slot: &mut Slot,
    ) -> Result<Self, portos_skydive_core::bounded::Full> {
        Ok(match self {
            Self::Draw(cmd) => Self::Draw(cmd.copy_into(arena, slot)?),
            Self::Show { generation, at, action, until, clock } => {
                Self::Show { generation, at, action: action.map(|r| slot.alloc(arena.get(r))).transpose()?, until, clock }
            }
        })
    }
}

pub(super) struct Request {
    pub(super) epoch: Epoch,
    pub(super) msg: OverlayMsg,
    pub(super) slot: Option<Slot>,
    pub(super) seq: u64,
    completion: Option<Completion>,
}

#[derive(Clone)]
struct Completion {
    id: IdStr,
    reports: InRing<InputKind>,
    time: Arc<dyn LoopClock>,
}

impl Completion {
    fn publish(self, result: Result<(), ResultCode>) {
        let status = if result.is_ok() { ResultStatus::Succeeded } else { ResultStatus::Failed };
        let at = self.time.now();
        let report = InputKind::OverlayReport(ExecReport { id: self.id, status, code: result.err(), held: HeldKeys::new(), at });
        // Measured only: the schedule answered the drawing when it was handed over.
        let _ = self.reports.send_last(report);
    }
}

impl Consumer {
    pub(super) fn take(&self) -> Option<Request> {
        let mut state = self.control.state.lock().unwrap_or_else(PoisonError::into_inner);
        let work = state.requests.try_recv().ok()?;
        state.painting.clone_from(&work.completion);
        Some(work)
    }

    pub(super) fn wait(&self, timeout: Duration) {
        let _ = self.wake.recv_timeout(timeout);
    }

    pub(super) fn report(&self, result: Result<(), ResultCode>) {
        let mut state = self.control.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(work) = state.painting.take() {
            work.publish(result);
        }
    }

    pub(super) fn recycle(&self, work: Request) {
        self.control.recycle(work.slot);
    }
}

impl Drop for Consumer {
    fn drop(&mut self) {
        // The receiver lives in the shared revocation state, even if the presenter unwinds.
        self.control.close();
    }
}
