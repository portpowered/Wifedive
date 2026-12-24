//! Keeping the two connections a run lives on: the device's camera and the call to the model. Each is
//! opened on a thread of its own, watched, and opened again when it stops; two minutes without it end
//! the run.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use droid_devices::{DeviceDriver, OpenDevice, OpenError};
use droid_model::{CallSetup, CallState, Model, ModelCall, ModelError, Stop};
use portos_cloud::agent_runs::ExitReason;

/// How long either connection may be gone.
pub const LOST_LIMIT: Duration = Duration::from_secs(120);
/// How long without a new picture is a stopped camera. A shared camera also stops like this when its
/// hour is over.
const FROZEN: Duration = Duration::from_secs(5);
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
    /// Pictures stopped. The device is to be stopped and let go; it is being opened again.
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

    /// Whether pictures come.
    #[must_use]
    pub fn seeing(&self) -> bool {
        self.lost_since.is_none()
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
            if pictures != self.pictures {
                self.pictures = pictures;
                self.changed_at = now;
                self.last_error = None;
                if self.lost_since.take().is_some() {
                    return Ok(Some(CameraNews::Seeing));
                }
            } else if now.saturating_sub(self.changed_at) >= if pictures == 0 { FIRST_PICTURE } else { FROZEN } {
                self.lost_since.get_or_insert(now);
                self.retry_at = now;
                return Ok(self.device.take().map(CameraNews::Stopped));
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

type Calling = Receiver<Result<Box<dyn ModelCall>, ModelError>>;

/// What changed about the call.
pub enum CallNews {
    Open,
    /// The call dropped, for this reason; it is being made again.
    Dropped(String),
}

/// The call to the model.
pub struct CallWatch {
    model: Arc<dyn Model>,
    call: Option<Box<dyn ModelCall>>,
    calling: Option<(Calling, Stop)>,
    retry_at: Duration,
    opened_at: Duration,
    lost_since: Option<Duration>,
    last_error: Option<ModelError>,
}

impl CallWatch {
    #[must_use]
    pub fn new(model: Arc<dyn Model>) -> CallWatch {
        CallWatch {
            model,
            call: None,
            calling: None,
            retry_at: Duration::ZERO,
            opened_at: Duration::ZERO,
            lost_since: None,
            last_error: None,
        }
    }

    #[must_use]
    pub fn open(&self) -> Option<&dyn ModelCall> {
        self.call.as_deref()
    }

    /// How the open call is doing.
    #[must_use]
    pub fn state(&self) -> Option<CallState> {
        self.call.as_ref().map(|c| c.state())
    }

    /// Whether there is no call, nor one being made.
    #[must_use]
    pub fn idle(&self) -> bool {
        self.call.is_none() && self.calling.is_none()
    }

    /// Whether a call should be started now.
    #[must_use]
    pub fn wants_call(&self, now: Duration) -> bool {
        self.idle() && now >= self.retry_at
    }

    /// Starts a call.
    pub fn start(&mut self, setup: CallSetup, now: Duration) {
        self.lost_since.get_or_insert(now);
        self.retry_at = now + RETRY;
        let (model, stop) = (Arc::clone(&self.model), setup.stop.clone());
        let calling = on_thread(
            "droid-model-call",
            move || model.start(setup),
            |late| {
                if let Ok(call) = late {
                    call.end();
                }
            },
        );
        self.calling = calling.map(|c| (c, stop));
    }

    /// Looks at the call.
    ///
    /// # Errors
    /// The model is lost for good.
    pub fn look(&mut self, now: Duration) -> Result<Option<CallNews>, Fatal> {
        if let Some((calling, _)) = &self.calling {
            match calling.try_recv() {
                Ok(Ok(call)) => {
                    self.calling = None;
                    self.call = Some(call);
                    self.opened_at = now;
                    return Ok(Some(CallNews::Open));
                }
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "the call to the model failed");
                    self.calling = None;
                    self.retry_at = now + RETRY;
                    match &e {
                        ModelError::SignInRefused(_) => {
                            return Err(fatal(ExitReason::ModelTokenRefused, "ChatGPT refused the sign-in"));
                        }
                        ModelError::UsageLimit(_) => return Err(fatal(ExitReason::UsageLimit, "The ChatGPT plan's allowance is used up")),
                        ModelError::Refused(why) => {
                            return Err(fatal(ExitReason::ModelRefused, format!("The model refused the call: {why}")));
                        }
                        ModelError::Setup(why) => {
                            return Err(fatal(ExitReason::InternalError, format!("The call could not be set up: {why}")));
                        }
                        ModelError::Unavailable(_) | ModelError::OutcomeUnknown(_) | ModelError::Ended => {}
                    }
                    self.last_error = Some(e);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.calling = None,
            }
        } else if let Some(call) = &self.call {
            if let Some(reason) = call.state().ended {
                self.lost_since.get_or_insert(now);
                self.retry_at = now + RETRY;
                if let Some(call) = self.call.take() {
                    call.end();
                }
                return Ok(Some(CallNews::Dropped(reason)));
            }
            if now.saturating_sub(self.opened_at) >= STEADY {
                self.lost_since = None;
                self.last_error = None;
            }
            return Ok(None);
        }
        if self.lost_since.is_some_and(|since| now.saturating_sub(since) >= LOST_LIMIT) {
            let why = self.last_error.take().map_or_else(String::new, |e| format!(": {e}"));
            return Err(fatal(ExitReason::ModelLost, format!("The model could not be reached for 2 minutes{why}")));
        }
        Ok(None)
    }

    /// Ends the call, or gives up connecting.
    pub fn end(&mut self) {
        if let Some((_, stop)) = self.calling.take() {
            stop.stop();
        }
        if let Some(call) = self.call.take() {
            call.end();
        }
    }
}
