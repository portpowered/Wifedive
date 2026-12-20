//! The drive buttons' behaviour: one move at a time, a click is one step, a hold sends steps back
//! to back until it is released.
//!
//! Moves cannot be preempted, so a release stops the robot at most one step later. A press while a
//! move runs records the hold and one pending step: that step is sent as soon as the running move
//! replies. A second click during the same move is dropped and counted, so clicks never queue up.
//! An error ends the hold, so a failing robot is not sent move after move; the next press works.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Instant;

use skydive_sim::Bounds;

use crate::moves::{Motion, step};
use crate::robot::{Moved, Robot, RobotError};

/// What the controls are doing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ControlStatus {
    /// The `seq` of the move running now.
    pub running: Option<u64>,
    /// The `seq` of the last move whose reply came (carried out or refused by the robot).
    pub last_done: Option<u64>,
    /// The last move's error, cleared by the next move carried out.
    pub last_error: Option<String>,
    /// The drive button held down.
    pub held: Option<Motion>,
}

/// One move, for the latency timeline.
#[derive(Clone, Debug)]
pub struct MoveRecord {
    pub seq: u64,
    pub motion: Motion,
    /// The press that asked for this step; for a hold's later steps, when the previous step ended.
    pub pressed: Instant,
    /// When the move was sent to the robot.
    pub sent: Instant,
    /// When its reply came.
    pub done: Instant,
    pub result: Result<Moved, RobotError>,
}

type Hook = Box<dyn Fn(MoveRecord) + Send>;

#[derive(Default)]
struct State {
    status: ControlStatus,
    /// One step owed by a press: (button, when pressed).
    pending: Option<(Motion, Instant)>,
    next_seq: u64,
    dropped_clicks: u64,
    stopping: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    hooks: Mutex<Vec<Hook>>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The drive controls, with a worker thread (`skydive-controls`) that sends the moves.
pub struct Controls {
    shared: Arc<Shared>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Controls {
    /// Starts the controls for `robot`. The caller opens and closes the robot's session.
    #[must_use]
    pub fn start(robot: Arc<dyn Robot>) -> Controls {
        let shared = Arc::new(Shared {
            state: Mutex::new(State { next_seq: 1, ..State::default() }),
            wake: Condvar::new(),
            hooks: Mutex::new(Vec::new()),
        });
        let bounds = robot.bounds();
        let for_worker = Arc::clone(&shared);
        let worker = std::thread::Builder::new().name("skydive-controls".into()).spawn(move || run(&for_worker, robot.as_ref(), &bounds));
        let worker = match worker {
            Ok(handle) => Some(handle),
            Err(e) => {
                tracing::error!(error = %e, "could not start the controls thread");
                let mut state = shared.lock();
                state.stopping = true;
                state.status.last_error = Some(format!("controls unavailable: {e}"));
                None
            }
        };
        Controls { shared, worker: Mutex::new(worker) }
    }

    /// Presses drive button `m`: one step now (or right after the running move), then more while
    /// it stays held. Pressing the button already held does nothing (key repeat).
    pub fn press(&self, m: Motion) {
        let mut state = self.shared.lock();
        if state.stopping || state.status.held == Some(m) {
            return;
        }
        state.status.held = Some(m);
        if state.pending.is_some() {
            state.dropped_clicks += 1;
            tracing::debug!(motion = ?m, "a step is already pending: press dropped");
        } else {
            state.pending = Some((m, Instant::now()));
        }
        drop(state);
        self.shared.wake.notify_all();
    }

    /// Releases drive button `m`: no step after the one running (or pending from the press).
    pub fn release(&self, m: Motion) {
        let mut state = self.shared.lock();
        if state.status.held == Some(m) {
            state.status.held = None;
        }
    }

    /// One step of `m`: a press and its release.
    pub fn click(&self, m: Motion) {
        self.press(m);
        self.release(m);
    }

    /// Releases whatever is held and drops a pending click: no new move is sent (the running one
    /// still finishes).
    pub fn release_all(&self) {
        let mut state = self.shared.lock();
        state.status.held = None;
        state.pending = None;
    }

    /// What the controls are doing now.
    #[must_use]
    pub fn status(&self) -> ControlStatus {
        self.shared.lock().status.clone()
    }

    /// The `seq` of the last move whose reply came: pictures taken after it show its result.
    #[must_use]
    pub fn acknowledged(&self) -> Option<u64> {
        self.shared.lock().status.last_done
    }

    /// How many presses were dropped because a step was already pending.
    #[must_use]
    pub fn dropped_clicks(&self) -> u64 {
        self.shared.lock().dropped_clicks
    }

    /// Calls `f` with every move once its reply comes (on the controls thread: keep it short).
    pub fn on_move(&self, f: impl Fn(MoveRecord) + Send + 'static) {
        self.shared.hooks.lock().unwrap_or_else(PoisonError::into_inner).push(Box::new(f));
    }

    /// Sends no new move, waits for the running one to reply and stops the thread.
    pub fn stop(&self) {
        {
            let mut state = self.shared.lock();
            state.stopping = true;
            state.pending = None;
            state.status.held = None;
        }
        self.shared.wake.notify_all();
        let worker = self.worker.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(handle) = worker
            && handle.join().is_err()
        {
            tracing::error!("the controls thread panicked");
        }
    }
}

impl Drop for Controls {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The worker: waits for a step to send, sends it, records its reply.
fn run(shared: &Shared, robot: &dyn Robot, bounds: &Bounds) {
    loop {
        let (seq, motion, pressed) = {
            let mut state = shared.lock();
            loop {
                if state.stopping {
                    return;
                }
                let next = state.pending.take().or_else(|| state.status.held.map(|m| (m, Instant::now())));
                if let Some((motion, pressed)) = next {
                    let seq = state.next_seq;
                    state.next_seq += 1;
                    state.status.running = Some(seq);
                    break (seq, motion, pressed);
                }
                state = shared.wake.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let sent = Instant::now();
        let result = robot.move_and_wait(seq, step(motion, bounds));
        let done = Instant::now();
        {
            let mut state = shared.lock();
            state.status.running = None;
            match &result {
                Ok(_) => {
                    state.status.last_done = Some(seq);
                    state.status.last_error = None;
                }
                Err(e) => {
                    if !matches!(e, RobotError::Unavailable(_) | RobotError::OutcomeUnknown(_)) {
                        state.status.last_done = Some(seq);
                    }
                    tracing::warn!(seq, motion = ?motion, error = %e, "move failed");
                    state.status.last_error = Some(e.to_string());
                    state.status.held = None;
                }
            }
        }
        shared.wake.notify_all();
        let record = MoveRecord { seq, motion, pressed, sent, done, result };
        for hook in shared.hooks.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            hook(record.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::Duration;

    use super::*;
    use crate::robot::MoveCmd;

    const DEADLINE: Duration = Duration::from_secs(10);

    /// A robot whose moves end when the test says: each move is reported on `calls`, and waits for
    /// a reply on `replies`.
    struct Scripted {
        calls: Mutex<Sender<(u64, MoveCmd)>>,
        replies: Mutex<Receiver<Result<Moved, RobotError>>>,
    }

    impl Robot for Scripted {
        fn bounds(&self) -> Bounds {
            Bounds::default()
        }
        fn start_session(&self) -> Result<(), RobotError> {
            Ok(())
        }
        fn move_and_wait(&self, seq: u64, m: MoveCmd) -> Result<Moved, RobotError> {
            let _ = self.calls.lock().unwrap_or_else(PoisonError::into_inner).send((seq, m));
            match self.replies.lock().unwrap_or_else(PoisonError::into_inner).recv_timeout(DEADLINE) {
                Ok(reply) => reply,
                Err(_) => Err(RobotError::OutcomeUnknown("the test sent no reply".into())),
            }
        }
        fn send_move(&self, seq: u64, m: MoveCmd) -> Result<(), RobotError> {
            self.move_and_wait(seq, m).map(|_| ())
        }
        fn stop(&self) -> Result<(), RobotError> {
            Ok(())
        }
        fn go_home(&self) -> Result<(), RobotError> {
            Ok(())
        }
        fn end_session(&self) -> Result<(), RobotError> {
            Ok(())
        }
    }

    struct Rig {
        controls: Controls,
        calls: Receiver<(u64, MoveCmd)>,
        replies: Sender<Result<Moved, RobotError>>,
    }

    fn rig() -> Rig {
        let (calls_tx, calls) = channel();
        let (replies, replies_rx) = channel();
        let robot = Scripted { calls: Mutex::new(calls_tx), replies: Mutex::new(replies_rx) };
        Rig { controls: Controls::start(Arc::new(robot)), calls, replies }
    }

    #[allow(clippy::unnecessary_wraps)] // a reply, as the robot gives it
    fn ok(seq: u64) -> Result<Moved, RobotError> {
        Ok(Moved { seq, distance_m: 0.3, turned_deg: 0.0, pose: None })
    }

    impl Rig {
        fn next_call(&self) -> (u64, MoveCmd) {
            match self.calls.recv_timeout(DEADLINE) {
                Ok(call) => call,
                Err(e) => unreachable!("no move was sent: {e}"),
            }
        }

        fn reply(&self, r: Result<Moved, RobotError>) {
            assert!(self.replies.send(r).is_ok());
        }

        fn wait_for(&self, what: &str, f: impl Fn(&ControlStatus) -> bool) {
            let deadline = Instant::now() + DEADLINE;
            loop {
                let status = self.controls.status();
                if f(&status) {
                    return;
                }
                assert!(Instant::now() < deadline, "timed out waiting for {what}: {status:?}");
                std::thread::yield_now();
            }
        }

        /// Stops the controls (answering any move still sent) and returns every move sent after this
        /// call started.
        fn stop_and_drain(self) -> Vec<u64> {
            let Rig { controls, calls, replies } = self;
            let stopper = std::thread::spawn(move || controls.stop());
            let deadline = Instant::now() + DEADLINE;
            let mut late = Vec::new();
            while !stopper.is_finished() {
                assert!(Instant::now() < deadline, "stop did not return");
                if let Ok((seq, _)) = calls.recv_timeout(Duration::from_millis(5)) {
                    late.push(seq);
                    assert!(replies.send(ok(seq)).is_ok());
                }
            }
            assert!(stopper.join().is_ok());
            late.extend(calls.try_iter().map(|(seq, _)| seq));
            late
        }
    }

    #[test]
    fn a_click_is_exactly_one_step() {
        let rig = rig();
        rig.controls.click(Motion::Forward);
        let (seq, cmd) = rig.next_call();
        assert_eq!(seq, 1);
        assert_eq!(cmd, step(Motion::Forward, &Bounds::default()));
        rig.wait_for("move 1 running", |s| s.running == Some(1));
        rig.reply(ok(1));
        rig.wait_for("move 1 done", |s| s.last_done == Some(1) && s.running.is_none());
        assert_eq!(rig.controls.acknowledged(), Some(1));
        assert_eq!(rig.stop_and_drain(), Vec::<u64>::new());
    }

    #[test]
    fn a_hold_sends_steps_back_to_back_and_stops_after_the_release() {
        let rig = rig();
        rig.controls.press(Motion::TurnLeft);
        rig.controls.press(Motion::TurnLeft); // key repeat: nothing more
        for want in 1..=2 {
            let (seq, cmd) = rig.next_call();
            assert_eq!((seq, cmd.duration_ms), (want, 700));
            rig.reply(ok(seq));
        }
        assert_eq!(rig.next_call().0, 3);
        assert_eq!(rig.controls.status().held, Some(Motion::TurnLeft));
        rig.controls.release(Motion::TurnLeft);
        rig.reply(ok(3));
        rig.wait_for("move 3 done", |s| s.last_done == Some(3));
        assert_eq!(rig.stop_and_drain(), Vec::<u64>::new(), "released during move 3: no move 4");
    }

    #[test]
    fn a_release_racing_the_reply_allows_at_most_one_more_step() {
        let rig = rig();
        rig.controls.press(Motion::Forward);
        for want in 1..=3 {
            assert_eq!(rig.next_call().0, want);
            rig.reply(ok(want));
        }
        rig.controls.release(Motion::Forward);
        let late = rig.stop_and_drain();
        assert!(late.len() <= 1 && late.iter().all(|s| *s == 4), "after the release: {late:?}");
    }

    #[test]
    fn one_click_waits_for_the_running_move_and_a_second_is_dropped() {
        let rig = rig();
        rig.controls.click(Motion::Forward);
        assert_eq!(rig.next_call().0, 1);
        rig.controls.click(Motion::Back);
        rig.controls.click(Motion::TurnRight);
        assert_eq!(rig.controls.dropped_clicks(), 1);
        rig.reply(ok(1));
        let (seq, cmd) = rig.next_call();
        assert_eq!(seq, 2);
        assert_eq!(cmd, step(Motion::Back, &Bounds::default()));
        rig.reply(ok(2));
        rig.wait_for("move 2 done", |s| s.last_done == Some(2));
        assert_eq!(rig.stop_and_drain(), Vec::<u64>::new());
    }

    #[test]
    fn move_in_progress_is_reported_and_does_not_wedge() {
        let rig = rig();
        rig.controls.press(Motion::Forward);
        assert_eq!(rig.next_call().0, 1);
        rig.reply(Err(RobotError::MoveInProgress));
        rig.wait_for("the error", |s| s.last_error.as_deref() == Some("another move is in progress") && s.running.is_none());
        assert_eq!(rig.controls.status().held, None, "an error ends the hold");
        rig.controls.release(Motion::Forward);
        rig.controls.click(Motion::Back);
        assert_eq!(rig.next_call().0, 2);
        rig.reply(ok(2));
        rig.wait_for("move 2 done", |s| s.last_done == Some(2) && s.last_error.is_none());
        assert_eq!(rig.stop_and_drain(), Vec::<u64>::new());
    }

    #[test]
    fn release_all_sends_no_new_move() {
        let rig = rig();
        rig.controls.press(Motion::Forward);
        assert_eq!(rig.next_call().0, 1);
        rig.controls.click(Motion::Back); // pending
        rig.controls.release_all();
        rig.reply(ok(1));
        rig.wait_for("move 1 done", |s| s.last_done == Some(1) && s.running.is_none());
        assert_eq!(rig.stop_and_drain(), Vec::<u64>::new());
    }

    #[test]
    fn a_lost_reply_is_not_counted_as_done() {
        let rig = rig();
        rig.controls.click(Motion::Forward);
        assert_eq!(rig.next_call().0, 1);
        rig.reply(Err(RobotError::OutcomeUnknown("link dropped".into())));
        rig.wait_for("the error", |s| s.last_error.is_some() && s.running.is_none());
        assert_eq!(rig.controls.acknowledged(), None);
        assert_eq!(rig.stop_and_drain(), Vec::<u64>::new());
    }

    #[test]
    fn stop_during_a_move_sends_nothing_more() {
        let Rig { controls, calls, replies } = rig();
        let controls = Arc::new(controls);
        controls.press(Motion::Forward);
        let first = calls.recv_timeout(DEADLINE).map(|c| c.0);
        assert_eq!(first, Ok(1));
        let stopper = {
            let controls = Arc::clone(&controls);
            std::thread::spawn(move || controls.stop())
        };
        let deadline = Instant::now() + DEADLINE;
        while controls.status().held.is_some() {
            assert!(Instant::now() < deadline, "stop did not take the hold");
            std::thread::yield_now();
        }
        controls.press(Motion::Back); // ignored once stopping
        assert!(replies.send(ok(1)).is_ok());
        while !stopper.is_finished() {
            assert!(Instant::now() < deadline, "stop did not return");
            std::thread::yield_now();
        }
        assert!(stopper.join().is_ok());
        assert_eq!(calls.try_iter().count(), 0, "no move after stop");
        assert_eq!(controls.status().last_done, Some(1));
    }

    #[test]
    fn on_move_records_every_move_in_order() {
        let rig = rig();
        let (tx, records) = channel();
        rig.controls.on_move(move |r| {
            let _ = tx.send(r);
        });
        rig.controls.click(Motion::TurnAround);
        assert_eq!(rig.next_call().0, 1);
        rig.reply(ok(1));
        let r = match records.recv_timeout(DEADLINE) {
            Ok(r) => r,
            Err(e) => unreachable!("no record: {e}"),
        };
        assert_eq!((r.seq, r.motion), (1, Motion::TurnAround));
        assert!(r.pressed <= r.sent && r.sent <= r.done);
        assert_eq!(r.result, ok(1));
        assert_eq!(rig.stop_and_drain(), Vec::<u64>::new());
    }
}
