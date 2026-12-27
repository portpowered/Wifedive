//! The camera's speaker: the shared mixer, or a clock that stands for a simulated speaker.
use super::{Device, Failure, Memory, book::Audio, io_failure};
use droid_apps::files;
use droid_sound::{Desk, Mixer};
use skydive_roborock::{RobotError, Speaker, portos::PortOsCamera, robot::Line};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How much longer than itself a sound may take on its way to the camera.
const SLACK: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct Lane {
    pub trace: super::super::Timings,
    mixer: Arc<Mixer>,
    simulated: Option<Instant>,
    /// When the last sound that was played here is through at the latest.
    until: Option<Instant>,
    /// The MIDI tab has found that the line broke off.
    pub broke: bool,
}
impl Lane {
    pub fn ready(d: &Device) -> bool {
        matches!(d, Device::TestHead(_)) || d.camera().is_some_and(|c| c.rtc().connected() && c.rtc().sends_audio())
    }
    /// The same speaker for the MIDI tab. Both play on one mixer.
    pub fn desk(&self, camera: &Arc<PortOsCamera>) -> Desk {
        self.desk_on(Arc::new(CameraSpeaker(Arc::clone(camera))))
    }
    pub fn desk_on(&self, speaker: Arc<dyn Speaker>) -> Desk {
        Desk::with_mixer(Arc::clone(&self.mixer), speaker)
    }
    pub fn busy(&self) -> bool {
        self.mixer.busy() || self.simulated.is_some_and(|t| t > Instant::now())
    }
    /// Whether an announcement still plays. Music of the MIDI tab may keep the speaker busy after it.
    pub fn announces(&self) -> bool {
        self.busy() && self.until.is_some_and(|t| t > Instant::now())
    }
    pub fn stop(&mut self) {
        self.simulated = None;
        self.mixer.stop();
    }
    pub fn failed(&mut self) -> bool {
        std::mem::take(&mut self.broke) | self.mixer.failed()
    }
    pub fn play(&mut self, device: &Device, m: &Memory, a: Audio) -> Result<(), Failure> {
        self.trace.event(|| {
            let name = match a.name.trim_start_matches('@') {
                "happy" | "pet happy" => "happy",
                "sad" | "pet sad" => "sad",
                "curious" | "pet curious" => "curious",
                "pop" | "chirp" | "initiate" | "die" => a.name.trim_start_matches('@'),
                _ => "custom",
            };
            serde_json::json!({"speaker":name,"duration_ms":a.ms(),"available":Self::ready(device)})
        });
        if !Self::ready(device) {
            return Err(Failure::failed("Camera speaker unavailable"));
        }
        if matches!(a.name.as_str(), "chirp" | "pop") {
            files::write(&m.dir.join(format!("{}.wav", a.name)), &skydive_roborock::portos::wav(&a.samples)).map_err(io_failure)?;
        }
        eprintln!(
            "{} cue {}, {} samples, {}",
            if matches!(device, Device::Robot(_)) { "Roborock" } else { "Ring" },
            a.name,
            a.samples.len(),
            if device.camera().is_some() { "RTC queue" } else { "simulated" }
        );
        let until = Instant::now() + Duration::from_millis(u64::from(a.ms()));
        self.until = Some(until + SLACK);
        let Some(camera) = device.camera() else {
            self.simulated = Some(self.simulated.map_or(until, |t| t.max(until)));
            return Ok(());
        };
        self.mixer.play(camera, a.samples, Duration::from_millis(u64::from(a.delay)), None).map_err(Failure::failed)
    }
}

struct CameraSpeaker(Arc<PortOsCamera>);
impl Speaker for CameraSpeaker {
    fn play(&self, pcm: &[i16]) -> Result<(), RobotError> {
        self.0.rtc().play(pcm)
    }
    fn line(&self) -> Option<&dyn Line> {
        self.0.rtc().sends_audio().then_some(self.0.as_ref())
    }
}
