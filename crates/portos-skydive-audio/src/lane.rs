//! Keeping a lane on a device. A device can fail (a headset unplugged:
//! `AUDCLNT_E_DEVICE_INVALIDATED`), panic, or stop being the default
//! communications device; the call goes on, and the lane reopens by itself:
//!
//! ```text
//! Live --fails, or a new default--> Lost --notification or backoff--> Reopening
//! Reopening --opened--> Live    --no device--> Absent    --other failure--> Lost
//! Absent --notification or backoff--> Reopening
//! ```
//!
//! The backoff is 250 ms, 500 ms, 1 s, then every 2 s, from the loss; any
//! device notification (added, removed, state or default changed) tries at
//! once. Each attempt opens the default communications endpoint as it is
//! then (or the one endpoint the lane was given). The [`Supervisor`] runs on
//! the lane's own calls (the worker's loop) and never waits: an attempt
//! opens on a device thread of its own and reports through a channel.
//!
//! The system's notification callback only bumps [`DeviceEvents`]; nothing
//! touches a device from it.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::device::{DeviceThread, ExitStatus, Ready, START_TIMEOUT, StartWait, lock};
use crate::{AecEffect, AudioError, DeviceState, DeviceStatus};

/// The waits after a loss and after each failed attempt; the last repeats.
pub(crate) const BACKOFF: [Duration; 4] =
    [Duration::from_millis(250), Duration::from_millis(500), Duration::from_secs(1), Duration::from_secs(2)];
/// State changes kept for the worker; older ones go.
const MAX_CHANGES: usize = 32;
/// How often a start-up wait looks at its stop flag.
const SETTLE_SLICE: Duration = Duration::from_millis(20);

/// The wait after `failures` failed attempts since the loss.
pub(crate) fn backoff(failures: u32) -> Duration {
    BACKOFF[usize::try_from(failures).unwrap_or(usize::MAX).min(BACKOFF.len() - 1)]
}

/// A direction of audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    /// The microphone.
    Capture,
    /// The speaker.
    Render,
}

/// Device changes as the system reports them (a notification callback on a
/// system thread, or the fake in tests): counted, and the latest default
/// communications endpoint of each direction.
#[derive(Debug, Default)]
pub(crate) struct DeviceEvents {
    changes: AtomicU64,
    defaults: Mutex<[Option<String>; 2]>,
}

impl DeviceEvents {
    /// A device was added or removed, or changed state.
    pub(crate) fn device_changed(&self) {
        self.changes.fetch_add(1, Ordering::Relaxed);
    }

    /// The default communications endpoint of `flow` is now `id` (`None`: there is none).
    pub(crate) fn default_changed(&self, flow: Flow, id: Option<String>) {
        lock(&self.defaults)[flow as usize] = id;
        self.changes.fetch_add(1, Ordering::Relaxed);
    }

    /// How many changes so far.
    pub(crate) fn changes(&self) -> u64 {
        self.changes.load(Ordering::Relaxed)
    }

    /// The default endpoint of `flow` as last notified; `None` if no
    /// notification said.
    pub(crate) fn default_id(&self, flow: Flow) -> Option<String> {
        lock(&self.defaults)[flow as usize].clone()
    }
}

/// What a device thread opened.
#[derive(Debug, Clone)]
pub(crate) struct Opened<R> {
    /// The endpoint id.
    pub(crate) id: String,
    pub(crate) name: Option<String>,
    pub(crate) aec: Option<AecEffect>,
    /// What else the lane reports about it.
    pub(crate) report: R,
}

/// One attempt to open a device: its thread and the report to come.
#[derive(Debug)]
pub(crate) struct Attempt<R> {
    thread: DeviceThread,
    status: Arc<ExitStatus>,
    started: Receiver<Result<Opened<R>, AudioError>>,
}

impl<R: Send + 'static> Attempt<R> {
    /// Starts `body` on a device thread named `name` (see [`DeviceThread::start`]).
    pub(crate) fn start<F>(name: &'static str, body: F) -> Result<Self, AudioError>
    where
        F: FnOnce(&AtomicBool, &Ready<Opened<R>>) -> Result<(), AudioError> + Send + 'static,
    {
        let status = Arc::new(ExitStatus::default());
        let (thread, started) = DeviceThread::start(name, status.clone(), body)?;
        Ok(Self { thread, status, started })
    }
}

/// Starts an attempt on the device as it is now.
pub(crate) type Open<R> = Box<dyn FnMut() -> Result<Attempt<R>, AudioError> + Send>;

#[derive(Debug)]
enum Phase<R> {
    Live { thread: DeviceThread, status: Arc<ExitStatus>, opened: Opened<R> },
    Lost { retry_at: Instant },
    Reopening { attempt: Attempt<R>, began: Instant },
    Absent { retry_at: Instant },
}

/// Keeps one lane on a device, reopening it as devices come and go.
pub(crate) struct Supervisor<R> {
    flow: Flow,
    /// Reopen when the default communications endpoint changes.
    follow_default: bool,
    open: Open<R>,
    events: Arc<DeviceEvents>,
    /// `events.changes()` when last looked at.
    seen: u64,
    phase: Phase<R>,
    /// Failed attempts since the loss (the backoff step).
    failures: u32,
    /// The device's name, kept while it is lost.
    name: Option<String>,
    last_error: Option<AudioError>,
    emitted: Option<DeviceState>,
    changes: VecDeque<DeviceStatus>,
    /// Stopped device threads, joined once they have returned.
    retiring: Vec<DeviceThread>,
    /// The notification registration; dropped (unregistered) with the lane.
    _watch: Option<DeviceThread>,
}

impl<R: Send + 'static> Supervisor<R> {
    /// Starts the first attempt at once (see [`settle`](Self::settle)).
    pub(crate) fn new(flow: Flow, follow_default: bool, events: Arc<DeviceEvents>, watch: Option<DeviceThread>, open: Open<R>) -> Self {
        let now = Instant::now();
        let mut lane = Self {
            flow,
            follow_default,
            open,
            seen: events.changes(),
            events,
            phase: Phase::Lost { retry_at: now },
            failures: 0,
            name: None,
            last_error: None,
            emitted: None,
            changes: VecDeque::new(),
            retiring: Vec::new(),
            _watch: watch,
        };
        lane.begin(now);
        lane
    }

    /// Waits for an attempt in progress to end (at start-up): until the
    /// wait's deadline, or less if its stop flag is set.
    pub(crate) fn settle(&mut self, wait: &StartWait) {
        self.settle_at(wait, None);
    }

    /// [`settle`](Self::settle), taking the result as at `now` (tests), else when it came.
    fn settle_at(&mut self, wait: &StartWait, now: Option<Instant>) {
        let Phase::Reopening { attempt, .. } = &self.phase else { return };
        let result = loop {
            let left = wait.deadline.saturating_duration_since(Instant::now());
            match attempt.started.recv_timeout(left.min(SETTLE_SLICE)) {
                Ok(report) => break Some(report),
                Err(RecvTimeoutError::Disconnected) => break Some(Err(attempt.status.take_error().unwrap_or(AudioError::Stopped))),
                Err(RecvTimeoutError::Timeout) if left <= SETTLE_SLICE || wait.stopped() => break None,
                Err(RecvTimeoutError::Timeout) => {}
            }
        };
        self.finish(result, now.unwrap_or_else(Instant::now));
    }

    /// Moves the lane on: notices a dead device or a new default, starts an
    /// attempt when one is due, takes an attempt's report. Never waits.
    /// Returns whether the device is live.
    pub(crate) fn tick(&mut self, now: Instant) -> bool {
        self.retiring.retain(|t| !t.is_finished());
        match &self.phase {
            Phase::Live { .. } => self.check_live(now),
            Phase::Lost { retry_at } | Phase::Absent { retry_at } => {
                let due = now >= *retry_at;
                if self.notified() || due {
                    self.begin(now);
                }
            }
            Phase::Reopening { .. } => self.check_attempt(now),
        }
        matches!(self.phase, Phase::Live { .. })
    }

    fn check_live(&mut self, now: Instant) {
        let Phase::Live { status, .. } = &self.phase else { return };
        if status.ended() {
            self.last_error = Some(status.take_error().unwrap_or(AudioError::Stopped));
            self.lose(now + backoff(0));
            return;
        }
        if !(self.notified() && self.follow_default) {
            return;
        }
        let default = self.events.default_id(self.flow);
        if let Phase::Live { opened, .. } = &self.phase
            && default.is_some_and(|id| id != opened.id)
        {
            // A new default communications device: move to it now.
            self.lose(now);
            self.begin(now);
        }
    }

    fn check_attempt(&mut self, now: Instant) {
        let Phase::Reopening { attempt, began } = &self.phase else { return };
        let report = match attempt.started.try_recv() {
            Ok(report) => Some(report),
            Err(TryRecvError::Empty) if now.duration_since(*began) < START_TIMEOUT => return,
            Err(TryRecvError::Empty) => None,
            // Ended without a report (a panic while opening).
            Err(TryRecvError::Disconnected) => Some(Err(attempt.status.take_error().unwrap_or(AudioError::Stopped))),
        };
        self.finish(report, now);
    }

    /// Whether a device notification came since the last look.
    fn notified(&mut self) -> bool {
        let changes = self.events.changes();
        let new = changes != self.seen;
        self.seen = changes;
        new
    }

    fn begin(&mut self, now: Instant) {
        self.phase = match (self.open)() {
            Ok(attempt) => Phase::Reopening { attempt, began: now },
            Err(e) => {
                self.last_error = Some(e);
                self.failures += 1;
                Phase::Lost { retry_at: now + backoff(self.failures) }
            }
        };
        self.emit();
    }

    /// Takes an attempt's report: `None` if it timed out.
    fn finish(&mut self, report: Option<Result<Opened<R>, AudioError>>, now: Instant) {
        let Phase::Reopening { attempt, .. } = std::mem::replace(&mut self.phase, Phase::Lost { retry_at: now }) else { return };
        let Attempt { thread, status, .. } = attempt;
        let error = match report {
            Some(Ok(opened)) => {
                self.failures = 0;
                self.name.clone_from(&opened.name);
                self.phase = Phase::Live { thread, status, opened };
                self.emit();
                return;
            }
            Some(Err(e)) => {
                thread.signal();
                self.retiring.push(thread);
                e
            }
            None => {
                thread.detach();
                AudioError::Timeout("the audio device did not open in time")
            }
        };
        self.failures += 1;
        let retry_at = now + backoff(self.failures);
        self.phase = if error == AudioError::NoDevice { Phase::Absent { retry_at } } else { Phase::Lost { retry_at } };
        self.last_error = Some(error);
        self.emit();
    }

    /// The live device is gone: stop its thread (joined later) and wait for `retry_at`.
    fn lose(&mut self, retry_at: Instant) {
        if let Phase::Live { thread, .. } = std::mem::replace(&mut self.phase, Phase::Lost { retry_at }) {
            thread.signal();
            self.retiring.push(thread);
        }
        self.failures = 0;
        self.emit();
    }

    fn emit(&mut self) {
        let status = self.status();
        if self.emitted != Some(status.state) {
            self.emitted = Some(status.state);
            if self.changes.len() == MAX_CHANGES {
                self.changes.pop_front();
            }
            self.changes.push_back(status);
        }
    }

    pub(crate) fn status(&self) -> DeviceStatus {
        let (state, name, aec) = match &self.phase {
            Phase::Live { opened, .. } => (DeviceState::Live, opened.name.clone(), opened.aec),
            Phase::Lost { .. } => (DeviceState::Lost, self.name.clone(), None),
            Phase::Reopening { .. } => (DeviceState::Reopening, self.name.clone(), None),
            Phase::Absent { .. } => (DeviceState::Absent, None, None),
        };
        DeviceStatus { state, name, echo_cancellation: aec }
    }

    /// The state changes since the last call, oldest first; each differs
    /// from the one before.
    pub(crate) fn take_changes(&mut self) -> Vec<DeviceStatus> {
        self.changes.drain(..).collect()
    }

    /// The live device.
    pub(crate) fn opened(&self) -> Option<&Opened<R>> {
        match &self.phase {
            Phase::Live { opened, .. } => Some(opened),
            _ => None,
        }
    }

    /// Why the device last failed (for the log).
    pub(crate) fn last_error(&self) -> Option<&AudioError> {
        self.last_error.as_ref()
    }

    #[cfg(test)]
    fn retry_at(&self) -> Option<Instant> {
        match &self.phase {
            Phase::Lost { retry_at } | Phase::Absent { retry_at } => Some(*retry_at),
            _ => None,
        }
    }
}

/// A device thread still opening may be stuck in a driver call: it is told
/// to stop and let go, not joined. A live one is stopped and joined (its
/// loop looks at the stop flag every wake).
impl<R> Drop for Supervisor<R> {
    fn drop(&mut self) {
        if let Phase::Reopening { attempt, .. } = std::mem::replace(&mut self.phase, Phase::Lost { retry_at: Instant::now() }) {
            attempt.thread.detach();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// An opener whose attempts fail at once with `NoDevice`, counting them.
    /// With `first_opens`, the first one opens a device that dies at once.
    fn nothing_plugged_in(attempts: Arc<AtomicUsize>, first_opens: bool) -> Open<()> {
        Box::new(move || {
            let n = attempts.fetch_add(1, Ordering::Relaxed);
            Attempt::start("test-device", move |_, ready: &Ready<Opened<()>>| {
                if first_opens && n == 0 {
                    let _ = ready.send(Ok(Opened { id: "gone".into(), name: None, aec: None, report: () }));
                    return Err(AudioError::Os { what: "IAudioClient::GetCurrentPadding", message: "invalidated".into() });
                }
                Err(crate::device::failed(ready, AudioError::NoDevice))
            })
        })
    }

    #[test]
    fn the_backoff_is_250_500_1000_then_every_2000_ms_from_the_loss() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let events = Arc::new(DeviceEvents::default());
        let mut lane = Supervisor::new(Flow::Capture, true, events, None, nothing_plugged_in(attempts.clone(), true));
        let mut now = Instant::now();
        lane.settle_at(&StartWait::within(Duration::from_secs(5)), Some(now));
        assert_eq!(lane.status().state, DeviceState::Live);
        let deadline = Instant::now() + Duration::from_secs(5);
        while lane.tick(now) {
            assert!(Instant::now() < deadline, "the device never died");
            std::thread::yield_now();
        }
        assert_eq!(lane.status().state, DeviceState::Lost);
        let mut waits = vec![lane.retry_at().unwrap().duration_since(now)];
        for _ in 0..5 {
            let retry_at = lane.retry_at().unwrap();
            // Not before it is due...
            lane.tick(retry_at.checked_sub(Duration::from_millis(1)).unwrap());
            assert!(lane.retry_at().is_some(), "tried too early");
            // ...then at once.
            now = retry_at;
            lane.tick(now);
            assert_eq!(lane.status().state, DeviceState::Reopening);
            lane.settle_at(&StartWait::within(Duration::from_secs(5)), Some(now));
            assert_eq!(lane.status().state, DeviceState::Absent);
            waits.push(lane.retry_at().unwrap().duration_since(now));
        }
        let ms: Vec<u128> = waits.iter().map(Duration::as_millis).collect();
        assert_eq!(ms, [250, 500, 1000, 2000, 2000, 2000]);
        assert_eq!(attempts.load(Ordering::Relaxed), 6);
        drop(lane);
    }

    #[test]
    fn a_notification_tries_at_once_and_changes_are_reported_once_each() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let events = Arc::new(DeviceEvents::default());
        let mut lane = Supervisor::new(Flow::Render, true, events.clone(), None, nothing_plugged_in(attempts.clone(), false));
        lane.settle(&StartWait::within(Duration::from_secs(5)));
        let now = Instant::now();
        lane.tick(now);
        assert_eq!(attempts.load(Ordering::Relaxed), 1, "the backoff is not over");
        events.device_changed();
        lane.tick(now);
        assert_eq!(attempts.load(Ordering::Relaxed), 2, "a device came: try now");
        lane.settle(&StartWait::within(Duration::from_secs(5)));
        let states: Vec<DeviceState> = lane.take_changes().iter().map(|s| s.state).collect();
        assert_eq!(states, [DeviceState::Reopening, DeviceState::Absent, DeviceState::Reopening, DeviceState::Absent]);
        assert_eq!(lane.take_changes().len(), 0, "each change reported once");
        assert_eq!(lane.last_error(), Some(&AudioError::NoDevice));
    }

    #[test]
    fn a_lane_dropped_while_its_device_opens_lets_the_thread_go() {
        // The device thread is stuck in a "driver call" until the test lets it out.
        let (release, stuck) = std::sync::mpsc::channel::<()>();
        let (gone, ended) = std::sync::mpsc::channel();
        let parts = Mutex::new(Some((stuck, gone)));
        let open: Open<()> = Box::new(move || {
            let parts = lock(&parts).take();
            Attempt::start("test-stuck", move |stop, _: &Ready<Opened<()>>| {
                if let Some((stuck, gone)) = parts {
                    let _ = stuck.recv_timeout(Duration::from_secs(10));
                    let _ = gone.send(stop.load(Ordering::Relaxed));
                }
                Ok(())
            })
        });
        let lane = Supervisor::new(Flow::Capture, true, Arc::new(DeviceEvents::default()), None, open);
        assert_eq!(lane.status().state, DeviceState::Reopening);
        let dropping = Instant::now();
        drop(lane);
        assert!(dropping.elapsed() < Duration::from_secs(5), "the drop waited for the stuck thread");
        release.send(()).unwrap();
        // Detached, not leaked: it was told to stop and ends by itself.
        assert_eq!(ended.recv_timeout(Duration::from_secs(5)), Ok(true));
    }

    #[test]
    fn the_backoff_steps() {
        let ms: Vec<u128> = (0..6).map(|n| backoff(n).as_millis()).collect();
        assert_eq!(ms, [250, 500, 1000, 2000, 2000, 2000]);
    }
}
