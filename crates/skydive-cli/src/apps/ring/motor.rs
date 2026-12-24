//! At most one gesture owns the head. Reap both requests before accepting a new turn.
use super::{DIRECTIONS, RobotError};
use skydive_roborock::portos::{PortOsCamera, Position};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

type Receipt = Result<Position, RobotError>;
pub struct Motor {
    pub direction: usize,
    pub ms: Option<u32>,
    pub started: Instant,
    cancel: Arc<AtomicBool>,
    task: JoinHandle<Result<Option<Position>, RobotError>>,
}
impl Motor {
    pub fn start(cam: Arc<PortOsCamera>, direction: usize, ms: Option<u32>, trace: super::super::Timings) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::clone(&cancel);
        let started = Instant::now();
        let task = thread::spawn(move || {
            let result = execute(
                direction,
                ms,
                &cancelled,
                || {
                    trace.event(|| serde_json::json!({"ptz":"request","direction":DIRECTIONS[direction],"duration_ms":ms}));
                    cam.turn(DIRECTIONS[direction], ms)
                },
                || {
                    let t = Instant::now();
                    let response = cam.stop_axis(direction >= 2);
                    trace.event(|| {
                        serde_json::json!({"ptz":"stop","direction":DIRECTIONS[direction],"wait_ms":t.elapsed().as_millis(),
                    "ok":response.is_ok(),"moved_deg":response.as_ref().ok().map(|p|p.moved)})
                    });
                    response
                },
            );
            eprintln!("Ring motor {} elapsed={}ms", DIRECTIONS[direction], started.elapsed().as_millis());
            result
        });
        Self { direction, ms, started, cancel, task }
    }
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
    pub fn interrupt(&self) {
        if !self.cancel.swap(true, Ordering::AcqRel) {
            self.task.thread().unpark();
        }
    }
    pub fn finished(&self) -> bool {
        self.task.is_finished()
    }
    pub fn join(self) -> Result<Option<Position>, RobotError> {
        self.task.join().unwrap_or_else(|_| Err(unknown()))
    }
}

fn unknown() -> RobotError {
    RobotError::OutcomeUnknown("no reliable Ring movement receipt".into())
}

fn execute(
    direction: usize,
    ms: Option<u32>,
    cancel: &AtomicBool,
    turn: impl FnOnce() -> Receipt + Send,
    stop: impl Fn() -> Receipt,
) -> Result<Option<Position>, RobotError> {
    if cancel.load(Ordering::Acquire) {
        return Ok(None);
    }
    let Some(ms) = ms else { return turn().map(Some) };
    thread::scope(|scope| {
        let watchdog = Instant::now() + Duration::from_millis(u64::from(ms) + 1200);
        let task = scope.spawn(turn);
        let mut interrupted = None;
        while !task.is_finished() {
            if cancel.load(Ordering::Acquire) || Instant::now() >= watchdog {
                // Verification of a direction at the provider can delay Start past the first Stop.
                // Never repeat a turn or retry a Stop whose effect is uncertain.
                let mut backoff = Duration::from_millis(75);
                while !task.is_finished() {
                    let t = Instant::now();
                    let reply = stop();
                    eprintln!("Ring stop {} elapsed={}ms", DIRECTIONS[direction], t.elapsed().as_millis());
                    if !matches!(&reply,Ok(p) if p.moved==0.0) {
                        interrupted = Some(reply);
                        break;
                    }
                    thread::park_timeout(backoff);
                    backoff = (backoff * 2).min(Duration::from_millis(400));
                }
                break;
            }
            thread::park_timeout(Duration::from_millis(10));
        }
        let timed = task.join().unwrap_or_else(|_| Err(unknown()));
        if matches!(&timed, Err(RobotError::OutcomeUnknown(_))) && interrupted.is_none() {
            let _ = stop();
        }
        let stopped = interrupted.transpose().map_err(|_| unknown())?;
        let timed = timed?;
        // A successfully interrupted timed turn answers later, normally with zero distance.
        Ok(Some(stopped.unwrap_or(timed)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_racing_start_stops_again_and_uses_distance_once() {
        let cancel = AtomicBool::new(false);
        let (tx, rx) = std::sync::mpsc::channel();
        let calls = std::cell::Cell::new(0);
        let pos = |moved| Ok(Position { moved, degrees: [0., moved], anchored: [false; 2] });
        let flag = &cancel;
        let receipt = execute(
            3,
            Some(1000),
            &cancel,
            move || {
                flag.store(true, Ordering::Release);
                rx.recv_timeout(Duration::from_secs(3)).unwrap();
                pos(0.)
            },
            || {
                calls.set(calls.get() + 1);
                if calls.get() < 5 {
                    return pos(0.);
                }
                tx.send(()).unwrap();
                pos(7.)
            },
        )
        .unwrap();
        assert_eq!(calls.get(), 5);
        assert_eq!(receipt.unwrap().moved, 7.);
    }

    #[test]
    fn lost_move_requests_one_stop_and_preserves_unknown() {
        let count = std::cell::Cell::new(0);
        let flag = AtomicBool::new(false);
        let result = execute(
            2,
            Some(200),
            &flag,
            || Err(unknown()),
            || {
                count.set(count.get() + 1);
                Err(unknown())
            },
        );
        assert!(matches!(result, Err(RobotError::OutcomeUnknown(_))));
        assert_eq!(count.get(), 1);
        flag.store(true, Ordering::Release);
        let result = execute(2, Some(200), &flag, || unreachable!(), || unreachable!());
        assert!(matches!(result, Ok(None)));
    }
}
