//! A spoken voice for a live call's up lane (Windows; wire Task 24b, shared with 24c): clips made
//! at run time with Windows speech synthesis, replayed as a WAV-style `PcmSource` that is silent
//! until it is handed a clip, a person who speaks when asked to. The default communications
//! speaker is the down lane, dormant: the server sends no audio.

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use portos_skydive_audio::{AudioCounters, AudioDown, AudioError, AudioUp, PcmSource, RATE, SpeakerConfig, StartWait, wav};
use portos_skydive_session::edge::audio::{AudioLanes, AudioStart};

/// A poll interval inside the deadline loops.
const POLL: Duration = Duration::from_millis(10);
/// Speech synthesis, per clip.
const SPEECH_LIMIT: Duration = Duration::from_secs(60);
/// From handing a clip over to its first sample going out: the current clip, if any, ends first.
const START_LIMIT: Duration = Duration::from_secs(5);

/// The replay: silent until it is handed a clip.
pub struct Voice {
    clips: Receiver<Vec<f32>>,
    /// When each clip started to go out.
    started: SyncSender<Instant>,
    clip: Vec<f32>,
    at: usize,
    start: Option<Instant>,
    given: u64,
}

impl PcmSource for Voice {
    fn read(&mut self, out: &mut Vec<f32>) -> Result<(), AudioError> {
        let start = *self.start.get_or_insert_with(Instant::now);
        let due = u64::try_from(start.elapsed().as_nanos() * u128::from(RATE) / 1_000_000_000).unwrap_or(u64::MAX);
        while self.given < due {
            if self.at >= self.clip.len()
                && let Ok(clip) = self.clips.try_recv()
            {
                (self.clip, self.at) = (clip, 0);
                let _ = self.started.try_send(Instant::now());
            }
            out.push(self.clip.get(self.at).copied().unwrap_or(0.0));
            self.at += 1;
            self.given += 1;
        }
        Ok(())
    }
}

/// The voice up; the default communications speaker down, dormant.
pub struct Live(pub Voice);

impl AudioStart for Live {
    fn open(self: Box<Self>, counters: Arc<AudioCounters>, wait: &StartWait) -> Result<AudioLanes, AudioError> {
        let down = AudioDown::speaker_within(SpeakerConfig::default(), counters.clone(), wait)?;
        Ok(AudioLanes { up: AudioUp::new(Box::new(self.0), counters)?, down: Some(down) })
    }
}

/// The test's side of a [`Voice`]: what hands it clips.
pub struct Mouth {
    clips: SyncSender<Vec<f32>>,
    started: Receiver<Instant>,
}

/// A silent voice for a call's up lane, and the mouth that makes it speak.
pub fn voice() -> (Live, Mouth) {
    let (clips, clips_rx) = sync_channel(4);
    let (started_tx, started) = sync_channel(4);
    (Live(Voice { clips: clips_rx, started: started_tx, clip: Vec::new(), at: 0, start: None, given: 0 }), Mouth { clips, started })
}

impl Mouth {
    /// Speaks `clip` once the current one, if any, has ended; when it started to go out and when
    /// it ends (the start plus its length).
    pub fn speak(&self, clip: Vec<f32>) -> (Instant, Instant) {
        let length = clip_length(&clip);
        self.clips.try_send(clip).unwrap();
        let start = self.started.recv_timeout(START_LIMIT).expect("the voice spoke");
        (start, start + length)
    }
}

/// `text` spoken by Windows' speech synthesis, 48 kHz mono, through a WAV file in `dir`. The path
/// and the text go to the child in its environment, never inside the script, so a quote in either
/// cannot break it; a child that takes longer than [`SPEECH_LIMIT`] is killed.
pub fn speech(dir: &std::path::Path, name: &str, text: &str) -> Vec<f32> {
    let path = dir.join(format!("{name}.wav"));
    let script = "Add-Type -AssemblyName System.Speech; $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
                  $s.SetOutputToWaveFile($env:PORTOS_SPEECH_PATH); $s.Speak($env:PORTOS_SPEECH_TEXT); $s.Dispose()";
    let mut child = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("PORTOS_SPEECH_PATH", &path)
        .env("PORTOS_SPEECH_TEXT", text)
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + SPEECH_LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("speech synthesis took longer than {SPEECH_LIMIT:?}");
        }
        std::thread::sleep(POLL);
    };
    assert!(status.success(), "speech synthesis failed");
    wav::read(&std::fs::read(&path).unwrap()).unwrap().to_mono_48k()
}

/// How long `clip` plays.
pub fn clip_length(clip: &[f32]) -> Duration {
    Duration::from_millis(u64::try_from(clip.len()).unwrap_or(u64::MAX) * 1000 / u64::from(RATE))
}
