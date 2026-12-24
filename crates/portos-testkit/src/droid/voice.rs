//! A voice with no model behind it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droid_runner::serve::speech::Voice;

use super::lock;
use crate::workspace_bin;

/// Makes a voice's folder in `home` with `portos-fake-voice` in place of the `pocket-tts` program.
///
/// # Errors
/// The folder cannot be written.
pub fn fake_voice_folder(home: &Path) -> std::io::Result<PathBuf> {
    let folder = home.join("voice");
    std::fs::create_dir_all(&folder)?;
    let program = workspace_bin("portos-fake-voice");
    // Not a copy: a program another test starts meanwhile would hold the new file open for writing for a
    // moment, and Linux does not run a file that is.
    #[cfg(unix)]
    std::os::unix::fs::symlink(program, folder.join("pocket-tts"))?;
    #[cfg(not(unix))]
    std::fs::copy(program, folder.join("pocket-tts.exe"))?;
    for file in ["model.yaml", "voice.safetensors"] {
        std::fs::write(folder.join(file), "nothing: the voice is made up")?;
    }
    Ok(folder)
}

/// How long the tone for one character is.
const PER_CHARACTER: Duration = Duration::from_millis(5);
/// Samples of one wave of the tone: 480 Hz at 48 kHz.
const WAVE: usize = 100;

#[derive(Default)]
struct Script {
    asked: Vec<String>,
    broken: Option<String>,
    stuck: bool,
}

/// A voice that says every text as a tone, as long as the text. Clones share it.
#[derive(Clone, Default)]
pub struct ToneVoice(Arc<Mutex<Script>>);

impl ToneVoice {
    #[must_use]
    pub fn new() -> ToneVoice {
        ToneVoice::default()
    }

    /// The tone `text` is said as, 48 kHz mono.
    #[must_use]
    pub fn tone(text: &str) -> Vec<i16> {
        let samples = text.chars().count() * PER_CHARACTER.as_millis() as usize * 48;
        (0..samples).map(|i| if i % WAVE < WAVE / 2 { 4000 } else { -4000 }).collect()
    }

    /// Every sentence it was asked to say, in order.
    #[must_use]
    pub fn asked(&self) -> Vec<String> {
        lock(&self.0).asked.clone()
    }

    /// Fails with `why` whenever it is asked, until `None`.
    pub fn broken(&self, why: Option<&str>) {
        lock(&self.0).broken = why.map(str::to_owned);
    }

    /// Hangs until it is let go or told to stop.
    pub fn stick(&self, on: bool) {
        lock(&self.0).stuck = on;
    }
}

impl Voice for ToneVoice {
    fn say(&self, text: &str, stopped: &dyn Fn() -> bool) -> Result<Vec<i16>, String> {
        let broken = {
            let mut script = lock(&self.0);
            script.asked.push(text.to_owned());
            script.broken.clone()
        };
        while lock(&self.0).stuck && !stopped() {
            std::thread::sleep(Duration::from_millis(1)); // what is being simulated
        }
        broken.map_or_else(|| Ok(Self::tone(text)), Err)
    }
}
