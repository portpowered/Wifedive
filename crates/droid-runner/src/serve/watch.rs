//! Keeping the two connections a run lives on: the device's camera and the call to the model. Each is
//! opened on a thread of its own, watched, and opened again when it stops; two minutes without it end
//! the run.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use droid_devices::{DeviceDriver, OpenDevice, OpenError};
use droid_model::{CallSetup, CallState, EndKind, Ended, Model, ModelCall, ModelError, Stop};
use portos_cloud::agent_runs::ExitReason;

/// How long either connection may be gone.
pub const LOST_LIMIT: Duration = Duration::from_secs(120);
/// How long without a new picture is a stopped camera. A shared camera also stops like this when its
/// hour is over.
const FROZEN: Duration = Duration::from_secs(5);
/// How long a stopped camera may take to come back by itself. A robot vacuum that lost its connection
/// was back within 12 seconds, but keeps a camera session that was closed meanwhile for about 35 more,
/// and refuses a new one until then.
const GIVEN_UP: Duration = Duration::from_secs(20);
/// How long an opened camera has for its first picture.
const FIRST_PICTURE: Duration = Duration::from_secs(20);
/// How long after a failure the next try comes.
const RETRY: Duration = Duration::from_secs(3);
/// A call that stayed open this long was a good one: the two minutes start again after it.
const STEADY: Duration = Duration::from_secs(30);

/// Why the run cannot go on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fatal {
    pub reason: ExitReason,
    pub message: String,
}

fn fatal(reason: ExitReason, message: impl Into<String>) -> Fatal {
    Fatal { reason, message: message.into() }
}

/// Runs `open` on a thread; `late` gets what it opened when nobody waits any more.
fn on_thread<T: Send + 'static>(
    name: &str,
    open: impl FnOnce() -> T + Send + 'static,
    late: impl FnOnce(T) + Send + 'static,
) -> Option<Receiver<T>> {
    let (tx, rx) = channel();
    let run = move || {
        if let Err(unwanted) = tx.send(open()) {
            late(unwanted.0);
        }
    };
    match std::thread::Builder::new().name(name.into()).spawn(run) {
        Ok(_) => Some(rx),
        Err(e) => {
            tracing::error!(error = %e, "a thread could not be started");
            None
        }
    }
}

type Opening = Receiver<Result<Box<dyn OpenDevice>, OpenError>>;

/// What changed about the camera.
pub enum CameraNews {
    /// The device is open: put it in the slot.
    Opened(Arc<dyn OpenDevice>),
    /// Pictures come (again).
    Seeing,
    /// Pictures stopped. The device is to be stopped; they may come back by themselves.
    Frozen,
    /// Pictures did not come back. The device is to be stopped and let go; it is being opened again.
    Stopped(Arc<dyn OpenDevice>),
}

/// The device and its camera.
pub struct CameraWatch {
    driver: Arc<dyn DeviceDriver>,
    device: Option<Arc<dyn OpenDevice>>,
    opening: Option<Opening>,
    retry_at: Duration,
    pictures: u64,
    changed_at: Duration,
    lost_since: Option<Duration>,
    last_error: Option<OpenError>,
}

impl CameraWatch {
    #[must_use]
    pub fn new(driver: Arc<dyn DeviceDriver>, now: Duration) -> CameraWatch {
        CameraWatch {
            driver,
            device: None,
            opening: None,
            retry_at: now,
            pictures: 0,
            changed_at: now,
            lost_since: Some(now),
            last_error: None,
        }
    }

    /// Starts now with opening the device and with the time that may take.
    pub fn begin(&mut self, now: Duration) {
        self.retry_at = now;
        self.changed_at = now;
        self.lost_since = Some(now);
    }

    /// Whether pictures come.
    #[must_use]
    pub fn seeing(&self) -> bool {
        self.lost_since.is_none()
    }

    pub(super) fn revoked(&self) -> bool {
        self.device.as_ref().is_some_and(|device| device.revoked())
    }

    /// Looks at the camera.
    ///
    /// # Errors
    /// The device is lost for good.
    pub fn look(&mut self, now: Duration) -> Result<Option<CameraNews>, Fatal> {
        if let Some(opening) = &self.opening {
            match opening.try_recv() {
                Ok(Ok(device)) => {
                    let device: Arc<dyn OpenDevice> = Arc::from(device);
                    self.opening = None;
                    self.pictures = 0;
                    self.changed_at = now;
                    self.device = Some(Arc::clone(&device));
                    return Ok(Some(CameraNews::Opened(device)));
                }
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "the device did not open");
                    self.opening = None;
                    self.retry_at = now + RETRY;
                    if let OpenError::SignIn(_) = &e {
                        // A new run gets a new sign-in.
                        return Err(fatal(ExitReason::Renew, "Port OS no longer takes this run's sign-in"));
                    }
                    self.last_error = Some(e);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.opening = None;
                    self.retry_at = now + RETRY;
                }
            }
        } else if let Some(device) = &self.device {
            let pictures = device.pictures();
            if pictures == self.pictures {
                let still = now.saturating_sub(self.changed_at);
                if still >= if pictures == 0 { FIRST_PICTURE } else { GIVEN_UP } || (still >= FROZEN && device.over()) {
                    self.lost_since.get_or_insert(now);
                    self.retry_at = now;
                    return Ok(self.device.take().map(CameraNews::Stopped));
                }
                if still >= FROZEN && self.lost_since.is_none() {
                    self.lost_since = Some(now);
                    return Ok(Some(CameraNews::Frozen));
                }
            } else {
                self.pictures = pictures;
                self.changed_at = now;
                self.last_error = None;
                if self.lost_since.take().is_some() {
                    return Ok(Some(CameraNews::Seeing));
                }
            }
        } else if now >= self.retry_at {
            let driver = Arc::clone(&self.driver);
            self.opening = on_thread(
                "droid-device-open",
                move || driver.open(),
                |late| {
                    if let Ok(device) = late {
                        device.close();
                    }
                },
            );
            self.retry_at = now + RETRY;
        }
        if self.lost_since.is_some_and(|since| now.saturating_sub(since) >= LOST_LIMIT) {
            return Err(match self.last_error.take() {
                Some(OpenError::Refused(why)) => fatal(ExitReason::DeviceRefused, format!("The device refused the camera: {why}")),
                _ => fatal(ExitReason::DeviceLost, "No camera picture for 2 minutes"),
            });
        }
        Ok(None)
    }

    /// The open device, to be closed at the end of the run.
    pub fn take(&mut self) -> Option<Arc<dyn OpenDevice>> {
        self.opening = None;
        self.device.take()
    }
}

/// What changed about the call.
pub enum CallNews {
    Open,
    /// The call has ended like this. It is made again unless the run ends for it.
    Ended(Ended),
}

/// How long the run waits for the call's thread: it answers in much less unless the call is stuck.
const GRACE: Duration = Duration::from_millis(200);
/// How long without an answer from it is a call nobody can rely on: it is being connected anew, say.
const STALLED: Duration = Duration::from_secs(2);

enum Ask {
    Look,
    Say(String, Option<Instant>),
}

enum Reply {
    State(CallState),
    Said(bool),
}

/// The run's end of one call. The call itself lives on a thread of its own, where asking how it is
/// or saying something may block, as when the service makes it connect again. Dropping this ends it.
struct Line {
    asks: Sender<Ask>,
    replies: Receiver<Reply>,
    thread: JoinHandle<()>,
    stop: Stop,
    /// Asked how the call is, and not answered yet, since then.
    asked: Option<Instant>,
    /// Things said whose answer was not waited for.
    late: usize,
    state: CallState,
}

impl Line {
    fn take(&mut self, reply: Reply) {
        match reply {
            Reply::State(state) => {
                self.state = state;
                self.asked = None;
            }
            Reply::Said(ok) => {
                self.late = self.late.saturating_sub(1);
                if !ok {
                    tracing::warn!("the model could not be told something");
                }
            }
        }
    }

    fn gone(&mut self) {
        self.state.ended.get_or_insert_with(|| Ended { why: EndKind::Lost, reason: "its thread ended".into() });
    }

    fn look(&mut self) {
        let asked = if let Some(asked) = self.asked {
            asked
        } else {
            if self.asks.send(Ask::Look).is_err() {
                return self.gone();
            }
            *self.asked.insert(Instant::now())
        };
        while self.asked.is_some() {
            match self.replies.recv_timeout(GRACE.saturating_sub(asked.elapsed())) {
                Ok(reply) => self.take(reply),
                Err(RecvTimeoutError::Timeout) => return,
                Err(RecvTimeoutError::Disconnected) => return self.gone(),
            }
        }
    }

    fn say(&mut self, text: &str, requested: Option<Instant>) -> bool {
        if self.state.ended.is_some() || self.asks.send(Ask::Say(text.to_owned(), requested)).is_err() {
            return false;
        }
        if self.asked.is_some() || self.late > 0 {
            self.late += 1;
            return true;
        }
        match self.replies.recv_timeout(GRACE) {
            Ok(Reply::Said(ok)) => ok,
            Ok(state @ Reply::State(_)) => {
                self.take(state);
                self.late += 1;
                true
            }
            Err(RecvTimeoutError::Timeout) => {
                self.late += 1;
                true
            }
            Err(RecvTimeoutError::Disconnected) => false,
        }
    }

    fn stalled(&self) -> bool {
        self.asked.is_some_and(|since| since.elapsed() >= STALLED)
    }

    /// Ends the call; the thread that does.
    fn end(self) -> JoinHandle<()> {
        self.stop.stop();
        self.thread
    }
}

/// Makes the call, tells `opened` how that went, and serves it until the other end is dropped.
fn hold_line(model: &dyn Model, setup: CallSetup, opened: &Sender<Result<(), ModelError>>, asks: &Receiver<Ask>, replies: &Sender<Reply>) {
    let call = match model.start(setup) {
        Ok(call) => call,
        Err(e) => {
            let _ = opened.send(Err(e));
            return;
        }
    };
    if opened.send(Ok(())).is_ok() {
        let mut waiting = VecDeque::new();
        while let Ok(ask) = asks.recv() {
            let reply = match ask {
                // Asked ten times a second: often enough to try again what could not be said.
                Ask::Look => {
                    say(call.as_ref(), &mut waiting);
                    Reply::State(call.state())
                }
                Ask::Say(text, requested) => {
                    waiting.push_back((text, requested));
                    Reply::Said(say(call.as_ref(), &mut waiting))
                }
            };
            if replies.send(reply).is_err() {
                break;
            }
        }
    }
    call.end();
}

/// Says what is waiting to be said, in order, until the call is too busy or over; false when it is
/// over.
fn say(call: &dyn ModelCall, waiting: &mut VecDeque<(String, Option<Instant>)>) -> bool {
    while let Some((text, requested)) = waiting.front() {
        match call.say_with_origin(text, *requested) {
            Ok(()) => waiting.pop_front(),
            Err(ModelError::Unavailable(_)) => return true,
            Err(e) => {
                tracing::debug!(error = %e, "the model could not be told something");
                return false;
            }
        };
    }
    true
}

/// The call to the model.
pub struct CallWatch {
    model: Arc<dyn Model>,
    /// The model takes one call only: another would know nothing of the first ([`Model::calls_again`]).
    once: bool,
    call: Option<Line>,
    calling: Option<(Receiver<Result<(), ModelError>>, Line)>,
    /// The thread ending the last call: its memory folder is free once that has finished.
    ending: Option<JoinHandle<()>>,
    retry_at: Duration,
    opened_at: Duration,
    lost_since: Option<Duration>,
    last_error: Option<ModelError>,
}

impl CallWatch {
    #[must_use]
    pub fn new(model: Arc<dyn Model>) -> CallWatch {
        CallWatch {
            once: !model.calls_again(),
            model,
            call: None,
            calling: None,
            ending: None,
            retry_at: Duration::ZERO,
            opened_at: Duration::ZERO,
            lost_since: None,
            last_error: None,
        }
    }

    /// Whether a call is open.
    #[must_use]
    pub fn open(&self) -> bool {
        self.call.is_some()
    }

    /// Whether a call is being made.
    #[must_use]
    pub fn calling(&self) -> bool {
        self.calling.is_some()
    }

    /// Says something to the model; false when it cannot fit or there is nobody to hear it. One that the call is too
    /// slow to take now is said as soon as it can be.
    pub fn say(&mut self, text: &str, requested: Option<Instant>) -> bool {
        text.len() <= self.model.max_text_bytes() && self.call.as_mut().is_some_and(|c| c.say(text, requested))
    }

    /// How the open call was when it last answered.
    #[must_use]
    pub fn state(&self) -> Option<&CallState> {
        self.call.as_ref().map(|c| &c.state)
    }

    /// Whether there is no call that works, nor one being made.
    #[must_use]
    pub fn idle(&self) -> bool {
        self.calling.is_none() && self.call.as_ref().is_none_or(Line::stalled)
    }

    /// Whether a call should be started now.
    #[must_use]
    pub fn wants_call(&self, now: Duration) -> bool {
        self.call.is_none() && self.calling.is_none() && self.ended() && now >= self.retry_at
    }

    /// Whether the last call has ended for good.
    #[must_use]
    pub fn ended(&self) -> bool {
        self.ending.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Starts a call.
    pub fn start(&mut self, setup: CallSetup, now: Duration) {
        self.lost_since.get_or_insert(now);
        self.retry_at = now + RETRY;
        let (model, stop) = (Arc::clone(&self.model), setup.stop.clone());
        let ((opened, opening), (asks, asked), (answer, replies)) = (channel(), channel(), channel());
        let run = move || hold_line(model.as_ref(), setup, &opened, &asked, &answer);
        match std::thread::Builder::new().name("droid-model-call".into()).spawn(run) {
            Ok(thread) => {
                let line = Line { asks, replies, thread, stop, asked: None, late: 0, state: CallState::default() };
                self.calling = Some((opening, line));
            }
            Err(e) => tracing::error!(error = %e, "a thread could not be started"),
        }
    }

    /// Looks at the call. Never waits for it long.
    ///
    /// # Errors
    /// The model is lost for good.
    pub fn look(&mut self, now: Duration) -> Result<Option<CallNews>, Fatal> {
        if let Some((opening, _)) = &self.calling {
            match opening.try_recv() {
                Ok(Ok(())) => {
                    self.call = self.calling.take().map(|(_, line)| line);
                    self.opened_at = now;
                    return Ok(Some(CallNews::Open));
                }
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "the call to the model failed");
                    self.calling = None;
                    self.retry_at = now + RETRY;
                    if let ModelError::Closed(ended) = e {
                        return Ok(Some(CallNews::Ended(ended)));
                    }
                    if let Some(fatal) = no_use(&e).or_else(|| self.once.then(|| not_opened(&e.to_string()))) {
                        return Err(fatal);
                    }
                    self.last_error = Some(e);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) if self.once => return Err(not_opened("its thread ended")),
                Err(TryRecvError::Disconnected) => self.calling = None,
            }
        } else if let Some(call) = &mut self.call {
            call.look();
            if let Some(ended) = call.state.ended.clone() {
                self.lost_since.get_or_insert(now);
                self.retry_at = now + RETRY;
                self.ending = self.call.take().map(Line::end);
                return Ok(Some(CallNews::Ended(ended)));
            }
            if call.stalled() {
                self.lost_since.get_or_insert(now);
                self.opened_at = now;
            } else if now.saturating_sub(self.opened_at) >= STEADY {
                self.lost_since = None;
                self.last_error = None;
            }
        }
        if self.lost_since.is_some_and(|since| now.saturating_sub(since) >= LOST_LIMIT) {
            let why = self.last_error.take().map_or_else(String::new, |e| format!(": {e}"));
            return Err(fatal(ExitReason::ModelLost, format!("The model could not be reached for 2 minutes{why}")));
        }
        Ok(None)
    }

    /// Ends the call, or gives up connecting. [`CallWatch::ended`] says when that is done.
    pub fn end(&mut self) {
        if let Some(line) = self.calling.take().map(|(_, line)| line).or_else(|| self.call.take()) {
            self.ending = Some(line.end());
        }
    }
}

/// Why the run ends when the only call did not open.
fn not_opened(why: &str) -> Fatal {
    fatal(ExitReason::ModelLost, format!("The call to the model did not open: {why}"))
}

/// Why calling again is no use, if it is not.
fn no_use(e: &ModelError) -> Option<Fatal> {
    match e {
        ModelError::SignInRefused(_) => Some(fatal(ExitReason::ModelTokenRefused, "ChatGPT refused the sign-in")),
        ModelError::UsageLimit(_) => Some(fatal(ExitReason::UsageLimit, "The ChatGPT plan's allowance is used up")),
        ModelError::Refused(why) => Some(fatal(ExitReason::ModelRefused, format!("The model refused the call: {why}"))),
        ModelError::Setup(why) => Some(fatal(ExitReason::InternalError, format!("The call could not be set up: {why}"))),
        ModelError::Unavailable(_) | ModelError::OutcomeUnknown(_) | ModelError::Ended | ModelError::Closed(_) => None,
    }
}
