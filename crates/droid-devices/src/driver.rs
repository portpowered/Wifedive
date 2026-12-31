//! Opening a device, and opening it again: a run that lasts a day outlives its camera sessions.
//!
//! A [`DeviceDriver`] opens the device behind it; what it gives ([`OpenDevice`]) is used until its
//! camera stops, then closed and opened anew. [`PortOsDriver`] is the real one.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use portos_cloud::controller::{ControllerError, HoldCancel, HoldEnd, Sent};
use serde_json::Value;
use skydive_rtc::PacketPath;

use crate::gate::{MicGate, MicPump, MicSink};
use crate::portos::{CameraOptions, CameraSession, EndpointMessenger, Messenger, PortOsRig, RemoteControl};
use crate::{Parts, RobotError};

/// Opens a device: its camera, and its controls ready to be used. Opening never moves the device.
pub trait DeviceDriver: Send + Sync {
    /// Opens the device. Blocks until its camera session is set up; pictures may take a little
    /// longer.
    ///
    /// # Errors
    /// See [`OpenError`].
    fn open(&self) -> Result<Box<dyn OpenDevice>, OpenError>;
}

/// An open device.
pub trait OpenDevice: Send + Sync {
    fn parts(&self) -> Parts;
    /// Camera pictures received so far: when this stops rising, the camera has stopped.
    fn pictures(&self) -> u64;
    /// Whether the camera session has ended for good: its pictures cannot come back.
    fn over(&self) -> bool;
    /// The host ended this attachment, even if packets are still arriving.
    fn revoked(&self) -> bool {
        self.over()
    }
    /// Hands what the device hears to `sink` until the pump is dropped, also while its own speaker
    /// plays: the device cancels its echo itself. `None` when that cannot be done. Only the first call
    /// for an open device gets anything.
    fn hear(&self, sink: MicSink) -> Option<MicPump>;
    /// Halts the device if it was driven, leaves remote control and closes the camera. Twice is fine.
    fn close(&self);
    /// Closes the camera and sends nothing else: somebody else has the controls now. Twice is fine.
    fn let_go(&self);
}

/// Why a device did not open.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum OpenError {
    /// The device, or the service it belongs to, said no.
    #[error("the device refused: {0}")]
    Refused(String),
    /// It cannot be reached now.
    #[error("the device cannot be reached: {0}")]
    Unavailable(String),
    /// The sign-in the device is reached with is no longer taken.
    #[error("not signed in to the device: {0}")]
    SignIn(String),
}

/// How a message to a device went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandOutcome {
    Succeeded,
    Failed(Option<String>),
    /// The device or Port OS said no before doing anything; the code it gave.
    Refused(String),
    /// It may have been carried out.
    Unknown,
}

/// Told of each message sent to the device: interface, message name, outcome.
pub type CommandLog = Arc<dyn Fn(&str, &str, CommandOutcome) + Send + Sync>;

/// A messenger that tells of every message it carries.
pub struct LoggedMessenger {
    inner: Arc<dyn Messenger>,
    log: CommandLog,
}

impl LoggedMessenger {
    #[must_use]
    pub fn new(inner: Arc<dyn Messenger>, log: CommandLog) -> LoggedMessenger {
        LoggedMessenger { inner, log }
    }

    fn tell<T>(&self, interface: &str, message: &str, result: &Result<T, ControllerError>) {
        let outcome = match result {
            Ok(_) => CommandOutcome::Succeeded,
            Err(ControllerError::Refused { code, .. }) => CommandOutcome::Refused(code.clone()),
            Err(ControllerError::OutcomeUnknown | ControllerError::Timeout) => CommandOutcome::Unknown,
            Err(ControllerError::NotLinked | ControllerError::TokenExpired | ControllerError::Unauthorized) => {
                CommandOutcome::Failed(Some("NOT_SIGNED_IN".into()))
            }
            Err(ControllerError::Http(_)) => CommandOutcome::Failed(None),
        };
        (self.log)(interface, message, outcome);
    }
}

impl Messenger for LoggedMessenger {
    fn send(&self, interface: &str, message: &str, body: Value, timeout: Duration) -> Result<Value, ControllerError> {
        let result = self.inner.send(interface, message, body, timeout);
        self.tell(interface, message, &result);
        result
    }

    fn send_request(&self, interface: &str, message: &str, body: Value, timeout: Duration) -> Result<Sent, ControllerError> {
        let result = self.inner.send_request(interface, message, body, timeout);
        self.tell(interface, message, &result);
        result
    }

    fn hold(&self, request_id: &str, cancel: &HoldCancel) -> Result<HoldEnd, ControllerError> {
        self.inner.hold(request_id, cancel)
    }
}

/// What a Port OS endpoint is, as far as driving it goes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DeviceKind {
    /// Drives, and goes back to a dock.
    Vacuum(RemoteControl),
    /// Stays where it is and turns its camera. Which ways (up, down, left, right) it turns until it
    /// is stopped; the others only in steps.
    PanTilt([bool; 4]),
    /// Only looks.
    Fixed,
}

impl DeviceKind {
    /// What the endpoint behind `messenger` is, from what it says it can do.
    ///
    /// # Errors
    /// The endpoint cannot be read.
    pub fn of(messenger: &EndpointMessenger) -> Result<DeviceKind, ControllerError> {
        if let Some(remote_control) = messenger.read_remote_control()? {
            return Ok(DeviceKind::Vacuum(remote_control));
        }
        let [steps, turns_on] = messenger.camera_controls()?;
        let turns = steps.iter().chain(&turns_on).any(|way| *way);
        Ok(if turns { DeviceKind::PanTilt(turns_on) } else { DeviceKind::Fixed })
    }
}

/// Makes the network path a camera session runs over: a new one each time.
pub type OpenPath = Box<dyn Fn() -> std::io::Result<Box<dyn PacketPath>> + Send + Sync>;

/// A device behind a Port OS endpoint. Its camera session is a shared one, so that people can keep
/// watching the device while a droid drives it.
pub struct PortOsDriver {
    messenger: Arc<EndpointMessenger>,
    log: CommandLog,
    path: OpenPath,
    kind: Mutex<Option<DeviceKind>>,
    fixed_speaker: bool,
    lease: Option<Box<dyn Fn() -> Duration + Send + Sync>>,
}

impl PortOsDriver {
    /// The device behind `messenger`; `log` is told of every message sent to it.
    #[must_use]
    pub fn new(messenger: Arc<EndpointMessenger>, log: CommandLog, path: OpenPath) -> PortOsDriver {
        PortOsDriver { messenger, log, path, kind: Mutex::new(None), fixed_speaker: false, lease: None }
    }

    /// Opt into two-way audio on fixed cameras. Movement remains unavailable,
    /// and a receive-only camera has no alternative media player.
    #[must_use]
    pub fn with_fixed_speaker(mut self) -> Self {
        self.fixed_speaker = true;
        self
    }

    /// Limit each shared media offer, including a reopen, to the time the
    /// host still has permission to use the device. The service enforces
    /// its own signed limit independently.
    #[must_use]
    pub fn with_media_lease(mut self, remaining: impl Fn() -> Duration + Send + Sync + 'static) -> Self {
        self.lease = Some(Box::new(remaining));
        self
    }

    fn kind(&self) -> Result<DeviceKind, OpenError> {
        let mut kind = self.kind.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(kind) = *kind {
            return Ok(kind);
        }
        let read = DeviceKind::of(&self.messenger).map_err(|e| open_error(&e))?;
        *kind = Some(read);
        Ok(read)
    }
}

fn open_error(e: &ControllerError) -> OpenError {
    match e {
        ControllerError::Refused { .. } => OpenError::Refused(e.to_string()),
        ControllerError::NotLinked | ControllerError::TokenExpired | ControllerError::Unauthorized => OpenError::SignIn(e.to_string()),
        ControllerError::Timeout | ControllerError::OutcomeUnknown | ControllerError::Http(_) => OpenError::Unavailable(e.to_string()),
    }
}

fn camera_options(remaining: Option<Duration>) -> Result<CameraOptions, OpenError> {
    let mut options = CameraOptions { session: CameraSession::Shared, ..CameraOptions::default() };
    if let Some(remaining) = remaining {
        let seconds = u32::try_from(remaining.as_secs()).unwrap_or(u32::MAX);
        if seconds == 0 {
            return Err(OpenError::Refused("the media lease has expired".into()));
        }
        options.session_secs = options.session_secs.min(seconds);
    }
    Ok(options)
}

impl DeviceDriver for PortOsDriver {
    fn open(&self) -> Result<Box<dyn OpenDevice>, OpenError> {
        let kind = self.kind()?;
        let path = (self.path)().map_err(|e| OpenError::Unavailable(format!("camera socket: {e}")))?;
        let refused = Arc::new(Mutex::new(None::<String>));
        let log: CommandLog = {
            let (refused, log) = (Arc::clone(&refused), Arc::clone(&self.log));
            Arc::new(move |interface: &str, message: &str, outcome: CommandOutcome| {
                if let CommandOutcome::Refused(code) = &outcome {
                    *refused.lock().unwrap_or_else(PoisonError::into_inner) = Some(code.clone());
                }
                log(interface, message, outcome);
            })
        };
        let messenger: Arc<dyn Messenger> = Arc::new(LoggedMessenger::new(Arc::clone(&self.messenger) as Arc<dyn Messenger>, log));
        let options = camera_options(self.lease.as_ref().map(|remaining| remaining()))?;
        let opened = match kind {
            DeviceKind::Vacuum(remote_control) => PortOsRig::start_docked(messenger, remote_control, path, &options),
            DeviceKind::PanTilt(turns_on) => PortOsRig::start_pan_tilt(messenger, path, &options).map(|rig| rig.turning_on(turns_on)),
            DeviceKind::Fixed if self.fixed_speaker => PortOsRig::start_fixed_voice(messenger, path, &options),
            DeviceKind::Fixed => PortOsRig::start_stationary(messenger, path, &options),
        };
        let refused = refused.lock().unwrap_or_else(PoisonError::into_inner).take();
        match opened {
            Ok(rig) => Ok(Box::new(rig)),
            Err(e @ (RobotError::NotSignedIn(_) | RobotError::LinkRevoked(_))) => Err(OpenError::SignIn(e.to_string())),
            Err(e) => Err(match refused {
                Some(code) => OpenError::Refused(format!("{e} ({code})")),
                None => OpenError::Unavailable(e.to_string()),
            }),
        }
    }
}

impl OpenDevice for PortOsRig {
    fn parts(&self) -> Parts {
        PortOsRig::parts(self)
    }

    fn pictures(&self) -> u64 {
        self.camera.rtc().frames_received()
    }

    fn over(&self) -> bool {
        self.camera.over()
    }

    fn revoked(&self) -> bool {
        self.camera.revoked()
    }

    fn hear(&self, sink: MicSink) -> Option<MicPump> {
        MicPump::start(self.camera.rtc().microphone(), Arc::new(MicGate::open()), sink)
            .inspect_err(|e| tracing::error!(error = %e, "the device cannot be heard: a thread could not be started"))
            .ok()
    }

    fn close(&self) {
        self.stop();
    }

    fn let_go(&self) {
        self.robot.disown();
        self.camera.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::portos::DEFAULT_SESSION_SECS;

    #[test]
    fn each_media_offer_fits_the_hosts_remaining_permission() {
        for (remaining, expected) in [
            (None, DEFAULT_SESSION_SECS),
            (Some(Duration::MAX), DEFAULT_SESSION_SECS),
            (Some(Duration::from_millis(59_900)), 59),
            (Some(Duration::from_secs(1)), 1),
        ] {
            assert!(camera_options(remaining).is_ok_and(|o| o.session_secs == expected && o.session == CameraSession::Shared));
        }
        assert!(matches!(camera_options(Some(Duration::from_millis(999))), Err(OpenError::Refused(_))));
    }
}
