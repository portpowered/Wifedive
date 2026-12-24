//! Kyutai's Pocket TTS as the droid's [`Voice`]: its `pocket-tts` program, started once a sentence.
//!
//! A program of its own costs nothing while the droid is silent, and can be ended at any moment when
//! a person takes over. Reading its files again for every sentence takes about a tenth of a second.
//!
//! The folder holds the program and all it reads (docker/droid-runner/README.md), so it needs no
//! network. It gets no key: its environment is empty but for its own settings.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use super::speech::Voice;

/// The files in the folder.
const PROGRAM: &str = if cfg!(windows) { "pocket-tts.exe" } else { "pocket-tts" };
const MODEL: &str = "model.yaml";
const SPEAKER: &str = "voice.safetensors";
/// How long one sentence may take. On one CPU they take about a second.
const SAY_LIMIT: Duration = Duration::from_secs(20);
/// How often the program is looked at.
const POLL: Duration = Duration::from_millis(5);
/// What the program writes.
const RATE: u32 = 24_000;
/// The most of one sentence that is played: a model that does not find its end goes on and on.
const LONGEST: usize = 30 * RATE as usize;

/// The voice in a folder.
pub struct PocketVoice {
    folder: PathBuf,
    /// Where the sound is written on its way here.
    sound: PathBuf,
    limit: Duration,
}

/// Ends the program however the wait for it ends.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl PocketVoice {
    /// The voice in `folder`, which writes in `work`.
    ///
    /// # Errors
    /// The file that is missing.
    pub fn new(folder: PathBuf, work: &Path) -> Result<PocketVoice, String> {
        for file in [PROGRAM, MODEL, SPEAKER] {
            if !folder.join(file).is_file() {
                return Err(format!("the voice's folder has no {file}"));
            }
        }
        Ok(PocketVoice { folder, sound: work.join("speech.wav"), limit: SAY_LIMIT })
    }

    /// Gives a sentence this long.
    #[must_use]
    pub fn with_limit(mut self, limit: Duration) -> PocketVoice {
        self.limit = limit;
        self
    }

    fn start(&self, text: &str) -> std::io::Result<Running> {
        let mut command = Command::new(self.folder.join(PROGRAM));
        command
            .arg("generate")
            .arg("--quiet")
            .arg("--config")
            .arg(self.folder.join(MODEL))
            .arg("--voice")
            .arg(self.folder.join(SPEAKER))
            // One argument, or a text that begins with a dash would be an option.
            .arg(format!("--text={text}"))
            .arg("--output-path")
            .arg(&self.sound)
            .current_dir(&self.folder)
            .env_clear()
            .env("RAYON_NUM_THREADS", "1")
            .env("HF_HUB_OFFLINE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // What a program on Windows cannot do without.
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let running = Running(command.spawn()?);
        after_the_droid(&running.0);
        Ok(running)
    }

    fn wait(&self, mut running: Running, stopped: &dyn Fn() -> bool) -> Result<(), String> {
        let deadline = Instant::now() + self.limit;
        loop {
            match running.0.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(Some(status)) => return Err(format!("the voice failed ({status})")),
                Ok(None) if stopped() => return Err("the voice was stopped".into()),
                Ok(None) if Instant::now() >= deadline => {
                    return Err(format!("the voice took longer than {} seconds for a sentence", self.limit.as_secs()));
                }
                Ok(None) => std::thread::sleep(POLL),
                Err(e) => return Err(format!("the voice cannot be waited for: {e}")),
            }
        }
    }
}

impl Voice for PocketVoice {
    fn say(&self, text: &str, stopped: &dyn Fn() -> bool) -> Result<Vec<i16>, String> {
        let running = self.start(text).map_err(|e| format!("the voice does not start: {e}"))?;
        let result = self.wait(running, stopped).and_then(|()| {
            let file = std::fs::read(&self.sound).map_err(|e| format!("the voice left no sound: {e}"))?;
            samples(&file).map(|s| doubled(&s)).ok_or_else(|| "the voice left something that is not its sound".to_owned())
        });
        // What the droid said is not kept, and the next sentence never finds this one's sound.
        let _ = std::fs::remove_file(&self.sound);
        result
    }
}

/// Lets the picture, the controls and the reports go first on a busy CPU. The droid speaks without it
/// too.
#[cfg(target_os = "linux")]
fn after_the_droid(program: &Child) {
    // The group, not the process: that reaches the threads it has started already.
    let group = i32::try_from(program.id()).ok().and_then(rustix::process::Pid::from_raw);
    if let Some(group) = group
        && let Err(e) = rustix::process::setpriority_pgrp(Some(group), 10)
    {
        tracing::debug!(error = %e, "the voice runs at the droid's own priority");
    }
}

#[cfg(not(target_os = "linux"))]
fn after_the_droid(_: &Child) {}

/// The samples of a WAV file as the program writes it: 16 bits, 24 kHz, mono. `None` for any other
/// file and for one with no sound in it.
fn samples(file: &[u8]) -> Option<Vec<i16>> {
    if file.get(..4)? != b"RIFF" || file.get(8..12)? != b"WAVE" {
        return None;
    }
    let mut rest = file.get(12..)?;
    let mut known = false;
    loop {
        let (name, size) = (rest.get(..4)?, u32::from_le_bytes(rest.get(4..8)?.try_into().ok()?));
        let size = usize::try_from(size).ok()?;
        let body = &rest[8..];
        if name == b"fmt " {
            let mut format = [0; 16];
            format.copy_from_slice(body.get(..16)?);
            let (mono, bits) = (format[2..4] == [1, 0], format[14..16] == [16, 0]);
            known = mono && bits && format[4..8] == RATE.to_le_bytes();
        } else if name == b"data" {
            let body = &body[..size.min(body.len())];
            let sound: Vec<i16> = body.as_chunks().0.iter().take(LONGEST).map(|s| i16::from_le_bytes(*s)).collect();
            return (known && !sound.is_empty()).then_some(sound);
        }
        // A chunk of odd length has a byte behind it.
        rest = body.get(size.checked_add(size % 2)?..)?;
    }
}

/// `sound` at twice its rate: every sample, and between two the value a low-pass filter (a windowed
/// sinc over 16 samples) gives.
fn doubled(sound: &[i16]) -> Vec<i16> {
    const SIDE: usize = 8;
    let mut weights = [0.0_f32; SIDE];
    for (weight, k) in weights.iter_mut().zip(0_u8..) {
        let x = f32::from(k) + 0.5;
        let sinc = (std::f32::consts::PI * x).sin() / (std::f32::consts::PI * x);
        *weight = sinc * (std::f32::consts::FRAC_PI_2 * x / 8.0).cos().powi(2);
    }
    let sum: f32 = weights.iter().sum::<f32>() * 2.0;
    let at = |i: Option<usize>| i.and_then(|i| sound.get(i)).map_or(0.0, |s| f32::from(*s));
    let mut out = Vec::with_capacity(sound.len() * 2);
    for (i, sample) in sound.iter().enumerate() {
        out.push(*sample);
        let between: f32 = weights.iter().enumerate().map(|(k, w)| w * (at(i.checked_sub(k)) + at(Some(i + 1 + k)))).sum();
        #[allow(clippy::cast_possible_truncation)] // `as` keeps it in range
        out.push((between / sum).round() as i16);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(rate: u32, sound: &[i16]) -> Vec<u8> {
        let mut file = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
        file.extend(rate.to_le_bytes());
        file.extend((rate * 2).to_le_bytes());
        file.extend(b"\x02\0\x10\0LIST\x03\0\0\0abc\0data");
        file.extend(u32::try_from(sound.len() * 2).unwrap_or(0).to_le_bytes());
        file.extend(sound.iter().flat_map(|s| s.to_le_bytes()));
        file
    }

    #[test]
    fn only_the_programs_own_kind_of_file_is_read() {
        let file = wav(RATE, &[1, -2, 300]);
        assert_eq!(samples(&file), Some(vec![1, -2, 300]));
        assert_eq!(samples(&file[..file.len() - 2]), Some(vec![1, -2]), "cut short");
        assert_eq!(samples(&wav(48_000, &[1])), None);
        assert_eq!(samples(&wav(RATE, &[])), None);
        for end in 0..60 {
            assert_eq!(samples(&file[..end.min(file.len() - 6)]), None);
        }
        assert_eq!(samples(&wav(RATE, &vec![1; LONGEST + 5])).map(|s| s.len()), Some(LONGEST));
    }

    #[test]
    fn a_tone_keeps_its_pitch_and_loudness_at_twice_the_rate() {
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        let tone = |rate: f32, len: usize| -> Vec<i16> {
            (0..len).map(|i| ((i as f32 * 3000.0 * std::f32::consts::TAU / rate).sin() * 20_000.0) as i16).collect()
        };
        let (got, want) = (doubled(&tone(24_000.0, 480)), tone(48_000.0, 960));
        assert_eq!(got.len(), 960);
        // Away from the ends, where the filter has sound on both sides.
        for i in 20..940 {
            assert!((i32::from(got[i]) - i32::from(want[i])).abs() < 200, "{i}: {} is not {}", got[i], want[i]);
        }
        assert!(doubled(&[i16::MAX, i16::MAX, i16::MIN, i16::MIN]).len() == 8, "the loudest sound does not overflow");
    }
}
