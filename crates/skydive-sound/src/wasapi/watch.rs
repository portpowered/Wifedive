//! Device-change notifications: an `IMMNotificationClient` registered with
//! the endpoint enumerator for as long as a lane runs. Its callbacks come in
//! on a system thread and only record the change in [`DeviceEvents`]; the
//! lanes look on their own threads. Nothing touches a device from here.
// `#[implement]` generates `#[inline(always)]` helpers.
#![allow(clippy::inline_always)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Instant;

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    DEVICE_STATE, EDataFlow, ERole, IMMNotificationClient, IMMNotificationClient_Impl, eCapture, eCommunications, eRender,
};
use windows::core::{PCWSTR, implement};

use super::{Com, enumerator, os};
use portos_skydive_audio::AudioError;
use portos_skydive_audio::backend::{DeviceEvents, Flow};
use portos_skydive_audio::backend::{DeviceThread, Ready, failed};

#[implement(IMMNotificationClient)]
struct Notifier {
    events: Arc<DeviceEvents>,
}

impl IMMNotificationClient_Impl for Notifier_Impl {
    fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> windows::core::Result<()> {
        self.events.device_changed();
        Ok(())
    }

    fn OnDeviceAdded(&self, _id: &PCWSTR) -> windows::core::Result<()> {
        self.events.device_changed();
        Ok(())
    }

    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> windows::core::Result<()> {
        self.events.device_changed();
        Ok(())
    }

    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, id: &PCWSTR) -> windows::core::Result<()> {
        let flow = match flow {
            f if f == eCapture => Flow::Capture,
            f if f == eRender => Flow::Render,
            _ => return Ok(()),
        };
        if role == eCommunications {
            // SAFETY: the system passes a valid NUL-terminated string (or null) for the call.
            let id = if id.is_null() { None } else { unsafe { id.to_string() }.ok() };
            self.events.default_changed(flow, id);
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _id: &PCWSTR, _key: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Registers for device changes into `events` on a thread of its own (an
/// MTA, whatever the worker's thread is); unregistered when the returned
/// thread is dropped. Waits until `deadline` at most (the lane's start-up
/// budget, shared with its first open). `None` if the system would not
/// register in time: the lane then reopens on its backoff alone.
pub(crate) fn watch(events: Arc<DeviceEvents>, deadline: Instant) -> Option<DeviceThread> {
    let timeout = deadline.saturating_duration_since(Instant::now());
    DeviceThread::spawn("skydive-audio-watch", timeout, move |stop, ready| run(&events, stop, ready)).ok().map(|(thread, ())| thread)
}

fn run(events: &Arc<DeviceEvents>, stop: &AtomicBool, ready: &Ready<()>) -> Result<(), AudioError> {
    let com = Com::init().map_err(|e| failed(ready, e))?;
    let enumerator = enumerator().map_err(|e| failed(ready, e))?;
    let client: IMMNotificationClient = Notifier { events: events.clone() }.into();
    // SAFETY: plain call with a live client, unregistered below.
    unsafe { enumerator.RegisterEndpointNotificationCallback(&client) }
        .map_err(os("RegisterEndpointNotificationCallback"))
        .map_err(|e| failed(ready, e))?;
    let _ = ready.send(Ok(()));
    while !stop.load(Ordering::Relaxed) {
        // Woken by `DeviceThread::signal`.
        thread::park();
    }
    // SAFETY: unregisters the client registered above.
    let _ = unsafe { enumerator.UnregisterEndpointNotificationCallback(&client) };
    drop((client, enumerator));
    drop(com);
    Ok(())
}
