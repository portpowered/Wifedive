//! Device threads (std only, so the supervisor and its tests build
//! everywhere): each runs one device, reports once what it opened (or why it
//! could not), then runs until told to stop or the device fails. However it
//! ends, a panic included, its guard records why in an [`ExitStatus`] the
//! lane reads: a dead device is never silent.

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::counters::{AudioCounters, FrameTally, Stage};
use crate::{AudioError, RATE};

/// How long a device thread may take to open its stream, and how long a
/// lane's (or a session's two lanes') start-up waits in all.
pub const START_TIMEOUT: Duration = Duration::from_secs(5);

/// A start-up's wait for its devices: until `deadline`, or until `stop` is
/// set. Share one between the microphone and the speaker so the two wait
/// [`START_TIMEOUT`] in all, not one after the other.
#[derive(Debug, Clone)]
pub struct StartWait {
    pub deadline: Instant,
    pub stop: Arc<AtomicBool>,
}

impl StartWait {
    /// [`START_TIMEOUT`] from now; nothing cuts it short.
    #[must_use]
    pub fn new() -> Self {
        Self::within(START_TIMEOUT)
    }

    /// `timeout` from now; nothing cuts it short.
    #[must_use]
    pub fn within(timeout: Duration) -> Self {
        Self { deadline: Instant::now() + timeout, stop: Arc::default() }
    }

    /// [`START_TIMEOUT`] from now, or until `stop` is set.
    #[must_use]
    pub fn until_stopped(stop: Arc<AtomicBool>) -> Self {
        Self { deadline: Instant::now() + START_TIMEOUT, stop }
    }

    pub(crate) fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

impl Default for StartWait {
    fn default() -> Self {
        Self::new()
    }
}
/// The capture queue holds at most one second; older samples are dropped.
const MAX_CAPTURED: usize = RATE as usize;

/// Locks `m`, through a poisoned lock too (the data are plain samples and flags).
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

/// How a device thread ended. Set once, by the thread's guard.
#[derive(Debug, Default)]
pub(crate) struct ExitStatus(Mutex<Exit>);

#[derive(Debug, Default)]
struct Exit {
    ended: bool,
    error: Option<AudioError>,
}

impl ExitStatus {
    fn record(&self, error: Option<AudioError>) {
        let mut exit = lock(&self.0);
        if !exit.ended {
            exit.ended = true;
            exit.error = error;
        }
    }

    /// The thread has ended (stopped, failed or panicked).
    pub(crate) fn ended(&self) -> bool {
        lock(&self.0).ended
    }

    /// Why it ended, once; `None` if it was told to stop.
    pub(crate) fn take_error(&self) -> Option<AudioError> {
        lock(&self.0).error.take()
    }
}

/// Records the thread's end on any exit: its error, or [`AudioError::Panicked`].
struct ExitGuard {
    name: &'static str,
    status: Arc<ExitStatus>,
    error: Option<AudioError>,
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        let error = if thread::panicking() { Some(AudioError::Panicked(self.name)) } else { self.error.take() };
        self.status.record(error);
    }
}

/// Where a device thread sends its one start report.
pub(crate) type Ready<T> = SyncSender<Result<T, AudioError>>;

/// Sends `e` as the start report and gives it back, for `?`.
pub(crate) fn failed<T>(ready: &Ready<T>, e: AudioError) -> AudioError {
    let _ = ready.send(Err(e.clone()));
    e
}

/// A device thread. Dropping it stops and joins it.
#[derive(Debug)]
pub(crate) struct DeviceThread {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl DeviceThread {
    /// Starts `body` on a thread named `name`. It sends one report on
    /// `ready` (the returned receiver), then runs until its stop flag is
    /// set; however it ends is recorded in `status`. Does not wait.
    pub(crate) fn start<T, F>(
        name: &'static str,
        status: Arc<ExitStatus>,
        body: F,
    ) -> Result<(Self, Receiver<Result<T, AudioError>>), AudioError>
    where
        T: Send + 'static,
        F: FnOnce(&AtomicBool, &Ready<T>) -> Result<(), AudioError> + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready, started) = mpsc::sync_channel(1);
        let flag = stop.clone();
        let handle = thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let mut guard = ExitGuard { name, status, error: None };
                guard.error = body(&flag, &ready).err();
            })
            .map_err(|e| AudioError::Os { what: "spawn the audio thread", message: e.to_string() })?;
        Ok((Self { stop, handle: Some(handle) }, started))
    }

    /// [`start`](Self::start), then waits up to `timeout` for the report. On
    /// a timeout the thread is told to stop and left to end on its own (it
    /// may be stuck in a driver call): the caller gets [`AudioError::Timeout`]
    /// at once.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn spawn<T, F>(name: &'static str, timeout: Duration, body: F) -> Result<(Self, T), AudioError>
    where
        T: Send + 'static,
        F: FnOnce(&AtomicBool, &Ready<T>) -> Result<(), AudioError> + Send + 'static,
    {
        let status = Arc::new(ExitStatus::default());
        let (thread, started) = Self::start(name, status.clone(), body)?;
        match started.recv_timeout(timeout) {
            Ok(Ok(info)) => Ok((thread, info)),
            Ok(Err(e)) => Err(e),
            Err(RecvTimeoutError::Timeout) => {
                thread.detach();
                Err(AudioError::Timeout("the audio device did not open in time"))
            }
            Err(RecvTimeoutError::Disconnected) => {
                drop(thread);
                Err(status.take_error().unwrap_or(AudioError::Stopped))
            }
        }
    }

    /// Tells the thread to stop (and wakes it if it is parked); does not wait.
    pub(crate) fn signal(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = &self.handle {
            handle.thread().unpark();
        }
    }

    /// The thread has returned.
    pub(crate) fn is_finished(&self) -> bool {
        self.handle.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Tells the thread to stop and lets it go without waiting.
    pub(crate) fn detach(mut self) {
        self.signal();
        drop(self.handle.take());
    }
}

impl Drop for DeviceThread {
    fn drop(&mut self) {
        self.signal();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Default)]
struct Captured {
    anchors: VecDeque<(usize, crate::SampleAnchor)>,
    samples: VecDeque<f32>,
    dropped: FrameTally,
}

/// What a capture thread hands the up lane: 48 kHz mono, at most a second.
/// Also carries whether the echo canceller's reference is pointed at a
/// speaker now, as the capture thread last set it (it can change while the
/// device runs: the reference follows the default speaker).
pub(crate) struct CaptureQueue {
    captured: Mutex<Captured>,
    counters: Arc<AudioCounters>,
    /// [`REFERENCE_UNTRACKED`], [`REFERENCE_SET`] or [`REFERENCE_UNSET`].
    reference: AtomicU8,
}

const REFERENCE_UNTRACKED: u8 = 0;
const REFERENCE_SET: u8 = 1;
const REFERENCE_UNSET: u8 = 2;

impl CaptureQueue {
    pub(crate) fn new(counters: Arc<AudioCounters>) -> Arc<Self> {
        Arc::new(Self { captured: Mutex::default(), counters, reference: AtomicU8::new(REFERENCE_UNTRACKED) })
    }

    /// The capture thread pointed the echo reference at a speaker (`true`) or failed to.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn set_reference(&self, set: bool) {
        self.reference.store(if set { REFERENCE_SET } else { REFERENCE_UNSET }, Ordering::Relaxed);
    }

    /// Whether the echo reference is pointed now; `None` if the capture
    /// thread does not say (the device's open report stands).
    pub(crate) fn reference_set(&self) -> Option<bool> {
        match self.reference.load(Ordering::Relaxed) {
            REFERENCE_SET => Some(true),
            REFERENCE_UNSET => Some(false),
            _ => None,
        }
    }

    /// Queues captured samples; past a second the oldest go (`dropped_up`).
    #[cfg(any(test, feature = "test-util"))]
    pub(crate) fn push(&self, mono: &[f32]) {
        self.push_at(mono, crate::SampleAnchor::default());
    }

    pub(crate) fn push_at(&self, mono: &[f32], anchor: crate::SampleAnchor) {
        if mono.is_empty() {
            return;
        }
        let mut q = lock(&self.captured);
        let offset = q.samples.len();
        q.anchors.push_back((offset, anchor));
        q.samples.extend(mono);
        if q.samples.len() > MAX_CAPTURED {
            let extra = q.samples.len() - MAX_CAPTURED;
            q.samples.drain(..extra);
            while q.anchors.get(1).is_some_and(|(n, _)| *n <= extra) {
                q.anchors.pop_front();
            }
            for (offset, stamp) in &mut q.anchors {
                if *offset < extra {
                    stamp.advance(extra - *offset);
                }
                *offset = offset.saturating_sub(extra);
            }
            if let Some((_, stamp)) = q.anchors.front_mut() {
                stamp.dropped += extra as u64;
            }
            let frames = q.dropped.add(extra);
            self.counters.add(Stage::DroppedUp, frames);
        }
    }

    /// The device reported a gap in what it captured.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn glitch(&self) {
        self.counters.bump(Stage::Glitches);
    }

    /// Moves everything queued to `out`; returns how many samples.
    #[cfg(test)]
    pub(crate) fn drain(&self, out: &mut Vec<f32>) -> usize {
        self.drain_at(out, &mut VecDeque::new())
    }

    pub(crate) fn drain_at(&self, out: &mut Vec<f32>, anchors: &mut VecDeque<(usize, crate::SampleAnchor)>) -> usize {
        let mut q = lock(&self.captured);
        let n = q.samples.len();
        anchors.extend(q.anchors.drain(..).map(|(offset, stamp)| (offset + out.len(), stamp)));
        out.extend(q.samples.drain(..));
        n
    }

    /// Throws everything queued away; returns how many samples.
    pub(crate) fn clear(&self) -> usize {
        let mut q = lock(&self.captured);
        let n = q.samples.len();
        q.anchors.clear();
        q.samples.clear();
        n
    }

    pub(crate) fn len(&self) -> usize {
        lock(&self.captured).samples.len()
    }
}

/// Lengths only: never the audio.
impl fmt::Debug for CaptureQueue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaptureQueue").field("queued", &self.len()).finish_non_exhaustive()
    }
}

#[cfg(test)]
#[allow(clippy::panic)] // the threads under test panic on purpose
mod tests {
    use super::*;
    use std::time::Instant;

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            thread::yield_now();
        }
    }

    #[test]
    fn a_thread_that_fails_or_panics_says_so_once() {
        for panics in [false, true] {
            let status = Arc::new(ExitStatus::default());
            let (thread, started) = DeviceThread::start("test-device", status.clone(), move |_, ready: &Ready<()>| {
                let _ = ready.send(Ok(()));
                assert!(!panics, "the device thread panics");
                Err(AudioError::Os { what: "IAudioClient::GetCurrentPadding", message: "invalidated".into() })
            })
            .unwrap();
            assert_eq!(started.recv().unwrap(), Ok(()));
            wait_until("the thread to end", || status.ended());
            let expected = if panics {
                AudioError::Panicked("test-device")
            } else {
                AudioError::Os { what: "IAudioClient::GetCurrentPadding", message: "invalidated".into() }
            };
            assert_eq!(status.take_error(), Some(expected));
            assert_eq!(status.take_error(), None, "once");
            drop(thread);
        }
    }

    #[test]
    fn a_device_that_does_not_open_in_time_is_let_go_at_once() {
        let (gone, ended) = mpsc::channel();
        let started = Instant::now();
        let result = DeviceThread::spawn("test-slow", Duration::from_millis(50), move |stop, _: &Ready<()>| {
            // A driver call that takes its time: it ends once told to stop.
            while !stop.load(Ordering::Relaxed) {
                thread::park();
            }
            let _ = gone.send(());
            Ok(())
        });
        assert_eq!(result.err(), Some(AudioError::Timeout("the audio device did not open in time")));
        assert!(started.elapsed() < Duration::from_secs(4), "did not wait for the thread");
        // Detached, not leaked: it was told to stop and ends by itself.
        ended.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn the_capture_queue_keeps_the_newest_second() {
        let counters = Arc::new(AudioCounters::default());
        let q = CaptureQueue::new(counters.clone());
        q.push(&vec![0.5; MAX_CAPTURED + 2 * crate::FRAME]);
        assert_eq!(q.len(), MAX_CAPTURED);
        assert_eq!(counters.snapshot().dropped_up, 2);
        assert_eq!(format!("{q:?}"), "CaptureQueue { queued: 48000, .. }");
        let mut out = Vec::new();
        assert_eq!(q.drain(&mut out), MAX_CAPTURED);
        assert_eq!(q.clear(), 0);
    }
}
