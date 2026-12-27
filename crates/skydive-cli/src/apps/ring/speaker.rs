//! The camera's speaker: the shared mixer, or a clock that stands for a simulated speaker.
use super::{Device, Failure, Memory, book::Audio, io_failure};
use droid_apps::files;
use droid_sound::Mixer;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Lane {
    pub trace: super::super::Timings,
    mixer: Mixer,
    simulated: Option<Instant>,
}
impl Lane {
    pub fn ready(d: &Device) -> bool {
        matches!(d, Device::TestHead(_)) || d.camera().is_some_and(|c| c.rtc().connected() && c.rtc().sends_audio())
    }
    pub fn busy(&self) -> bool {
        self.mixer.busy() || self.simulated.is_some_and(|t| t > Instant::now())
    }
    pub fn stop(&mut self) {
        self.simulated = None;
        self.mixer.stop();
    }
    pub fn failed(&self) -> bool {
        self.mixer.failed()
    }
    pub fn play(&mut self, device: &Device, m: &Memory, a: Audio) -> Result<(), Failure> {
        self.submit(device, m, a, None)
    }
    pub fn release(&mut self, n: usize) {
        self.mixer.release(n);
    }
    pub fn submit(&mut self, device: &Device, m: &Memory, a: Audio, key: Option<usize>) -> Result<(), Failure> {
        self.trace.event(|| {
            let name = match a.name.trim_start_matches('@') {
                "happy" | "pet happy" => "happy",
                "sad" | "pet sad" => "sad",
                "curious" | "pet curious" => "curious",
                "pop" | "chirp" | "initiate" | "die" => a.name.trim_start_matches('@'),
                _ if key.is_some() => "piano",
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
        let Some(camera) = device.camera() else {
            let until = Instant::now() + Duration::from_millis(u64::from(a.ms()));
            self.simulated = Some(self.simulated.map_or(until, |t| t.max(until)));
            return Ok(());
        };
        self.mixer.play(camera, a.samples, Duration::from_millis(u64::from(a.delay)), key).map_err(Failure::failed)
    }
}
