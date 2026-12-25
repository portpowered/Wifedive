//! What the model hears: the device's microphone, for as long as the run lasts. Camera sessions and
//! calls come and go, each on its own; this joins the one that is open to the one that is open.

use std::sync::{Arc, Mutex, PoisonError};

use droid_devices::{MicPump, MicSink, OpenDevice, SAMPLE_RATE};
use droid_model::{AudioIn, Samples, audio_in};

/// The way from the device to the call.
pub struct Hearing {
    /// The last call's end.
    call: Arc<Mutex<Option<AudioIn>>>,
    /// Whether devices are heard ([`super::env::RunEnv::microphone`]).
    wanted: bool,
    /// The open device's end.
    device: Option<MicPump>,
}

impl Hearing {
    /// Hears the devices it is given if `wanted`, else none.
    #[must_use]
    pub fn new(wanted: bool) -> Hearing {
        Hearing { call: Arc::default(), wanted, device: None }
    }

    /// Listens to `device`, which has just been opened, if it is to be heard.
    pub fn listen(&mut self, device: &dyn OpenDevice) {
        self.device = None;
        if self.wanted {
            let call = Arc::clone(&self.call);
            let sink: MicSink = Box::new(move |pcm| {
                if let Some(call) = call.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
                    call.push(pcm);
                }
            });
            self.device = device.hear(sink);
        }
    }

    /// Hears nothing more of the device, and lets go of it: it is closed once this is dropped.
    pub fn stop(&mut self) -> Option<MicPump> {
        self.device.take().inspect(MicPump::shut)
    }

    /// Whether the device is heard.
    #[must_use]
    pub fn on(&self) -> bool {
        self.device.is_some()
    }

    /// The audio of a call that is about to be made: it takes the place of the last one's. `None` when
    /// there is nothing to hear.
    #[must_use]
    pub fn for_call(&self) -> Option<Samples> {
        self.on().then(|| {
            let (call, samples) = audio_in(SAMPLE_RATE);
            *self.call.lock().unwrap_or_else(PoisonError::into_inner) = Some(call);
            samples
        })
    }
}
