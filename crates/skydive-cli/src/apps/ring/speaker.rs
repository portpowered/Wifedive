//! One 20 ms clock for overlapping camera voices. No microphone samples enter this lane.
use super::{Device, Failure, Memory, book::Audio, io_failure};
use skydive_roborock::portos::PortOsCamera;
use std::{
    sync::{Arc, Mutex, PoisonError},
    thread::JoinHandle,
    time::{Duration, Instant},
};

struct Voice {
    key: Option<usize>,
    samples: Vec<i16>,
    cursor: usize,
    start: Instant,
}
#[derive(Default)]
struct Mix {
    voices: Vec<Voice>,
    expected: u64,
    flush: u8,
    level: i32,
    tail: Option<Instant>,
    failed: bool,
    closed: bool,
}
impl Mix {
    fn frame(&mut self, now: Instant) -> Option<[i16; 960]> {
        let mut sum = [0_i32; 960];
        let mut ready = false;
        self.voices.retain_mut(|v| {
            if v.start > now {
                return true;
            }
            ready = true;
            let n = 960.min(v.samples.len() - v.cursor);
            for (total, &x) in sum.iter_mut().zip(&v.samples[v.cursor..v.cursor + n]) {
                *total += i32::from(x);
            }
            v.cursor += n;
            v.cursor < v.samples.len()
        });
        if ready {
            // Flush the Opus lookahead and bridge brief gaps between notes. Without
            // this the receiver can conceal a missing packet by repeating the tail.
            self.flush = 6;
        } else if self.flush > 0 {
            self.flush -= 1;
        } else {
            self.level = 0;
            return None;
        }
        Some(limit(&sum, &mut self.level))
    }
    fn pump(&mut self, c: &PortOsCamera, now: Instant) {
        let rtc = c.rtc();
        if !self.voices.is_empty() && !rtc.connected() {
            self.failed = true;
        }
        if !self.failed
            && let Some(frame) = self.frame(now)
        {
            if rtc.send_mixed_frame(&frame) {
                self.expected += 1;
                self.tail = Some(now + Duration::from_millis(100));
            } else {
                self.failed = true;
            }
        }
        if let Some(t) = self.tail
            && now >= t
        {
            if rtc.outgoing_audio() >= self.expected {
                self.tail = None;
            } else if now >= t + Duration::from_millis(350) {
                self.failed = true;
            }
        }
        if self.failed {
            // A dropped frame must not poison every later cue's drain target.
            self.expected = rtc.outgoing_audio();
            self.voices.clear();
            self.flush = 0;
            self.tail = None;
        }
    }
}
// Sum in a wide accumulator before applying gain. Look one frame ahead
// for peaks, then release gently instead of hard-clipping overlapping keys.
fn limit(sum: &[i32; 960], level: &mut i32) -> [i16; 960] {
    const CEILING: i32 = 26_000;
    let peak = sum.iter().map(|v| v.abs()).max().unwrap_or_default().max(CEILING);
    let previous = (*level).max(peak);
    *level = peak.max(previous - (previous - CEILING) / 6 - 1);
    let mut out = [0; 960];
    for (i, (&sample, dest)) in sum.iter().zip(&mut out).enumerate() {
        let t = i32::try_from(i + 1).unwrap_or(960);
        let gain = previous + (*level - previous) * t / 960;
        *dest = i16::try_from(i64::from(sample) * i64::from(CEILING) / i64::from(gain)).unwrap_or_default();
    }
    out
}
#[derive(Default)]
pub struct Lane {
    pub trace: super::super::Timings,
    inner: Arc<Mutex<Mix>>,
    worker: Option<JoinHandle<()>>,
    simulated: Option<Instant>,
}
impl Lane {
    fn state(&self) -> std::sync::MutexGuard<'_, Mix> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub fn ready(d: &Device) -> bool {
        matches!(d, Device::TestHead(_)) || d.camera().is_some_and(|c| c.rtc().connected() && c.rtc().sends_audio())
    }
    pub fn busy(&self) -> bool {
        let state = self.state();
        !state.voices.is_empty() || state.flush > 0 || state.tail.is_some() || self.simulated.is_some_and(|t| t > Instant::now())
    }
    pub fn stop(&mut self) {
        self.simulated = None;
        self.state().voices.clear();
    }
    pub fn failed(&self) -> bool {
        std::mem::take(&mut self.state().failed)
    }
    pub fn play(&mut self, device: &Device, m: &Memory, a: Audio) -> Result<(), Failure> {
        self.submit(device, m, a, None)
    }
    pub fn release(&mut self, n: usize) {
        for v in &mut self.state().voices {
            if v.key != Some(n) {
                continue;
            }
            v.key = None;
            v.samples.truncate((v.cursor + 480).max(5760));
            for (i, x) in v.samples.iter_mut().rev().take(480).enumerate() {
                *x = i16::try_from(i32::from(*x) * i32::try_from(i).unwrap_or(0) / 480).unwrap_or_default();
            }
        }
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
            super::super::memory::write(&m.dir.join(format!("{}.wav", a.name)), &skydive_roborock::portos::wav(&a.samples))
                .map_err(io_failure)?;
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
        if self.worker.is_none() {
            let shared = Arc::clone(&self.inner);
            let c = Arc::clone(camera);
            self.state().expected = c.rtc().outgoing_audio();
            self.worker = Some(std::thread::spawn(move || {
                let mut next = Instant::now();
                let period = Duration::from_millis(20);
                loop {
                    let now = Instant::now();
                    {
                        let mut state = shared.lock().unwrap_or_else(PoisonError::into_inner);
                        if state.closed {
                            break;
                        }
                        state.pump(&c, now);
                    }
                    next += period;
                    if next <= Instant::now() {
                        next = Instant::now() + period;
                    }
                    std::thread::sleep(next.saturating_duration_since(Instant::now()));
                }
            }));
        }
        let mut state = self.state();
        if state.failed || state.voices.len() >= 8 {
            return Err(Failure::failed("Camera speaker busy or interrupted"));
        }
        state.voices.push(Voice { key, samples: a.samples, cursor: 0, start: Instant::now() + Duration::from_millis(u64::from(a.delay)) });
        Ok(())
    }
}
impl Drop for Lane {
    fn drop(&mut self) {
        self.state().closed = true;
        if let Some(t) = self.worker.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mixes_only_due_voices_and_clears_the_last_block() {
        let mut mix = Mix::default();
        let now = Instant::now();
        for start in [now, now, now + Duration::from_millis(20)] {
            mix.voices.push(Voice { key: None, start, cursor: 0, samples: vec![500; 480] });
        }
        let frame = mix.frame(now).unwrap();
        assert_eq!((frame[0], frame[480]), (1000, 0));
        assert_eq!(mix.frame(now + Duration::from_millis(20)).unwrap()[0], 500);
        assert!(mix.voices.is_empty());
    }

    #[test]
    fn overlapping_voices_keep_headroom_and_drain_before_idle() {
        let mut mix = Mix::default();
        let start = Instant::now();
        for value in [25_000, 25_000, -25_000, 24_000] {
            mix.voices.push(Voice { key: None, samples: vec![value; 960], cursor: 0, start });
        }
        let block = mix.frame(start).unwrap();
        assert!(block.iter().all(|&v| (25_999..=26_000).contains(&v)));
        for _ in 0..6 {
            assert_eq!(mix.frame(start).unwrap(), [0; 960]);
        }
        assert!(mix.frame(start).is_none());
    }
}
