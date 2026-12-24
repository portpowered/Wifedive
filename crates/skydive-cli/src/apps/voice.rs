//! Explicit, local-only copy of the camera PCM at the agent's input boundary.
use super::Timings;
use serde_json::json;
use std::fs::{self, File};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const NEXT: &str = "record-voice-next";

pub struct Voice {
    file: File,
    bytes: u32,
    trace: Timings,
    marker: Option<PathBuf>,
    last: Option<Instant>,
}

impl Voice {
    pub fn open(dir: &Path, trace: &Timings, once: bool) -> io::Result<(Self, PathBuf)> {
        let name = format!("voice-{}.wav", uuid::Uuid::new_v4());
        let path = dir.join(&name);
        let mut options = File::options();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        file.write_all(&skydive_roborock::portos::wav(&[]))?;
        eprintln!("Recording incoming camera audio locally in {}", path.display());
        trace.event(|| json!({"voice":"start","file":name,"sample_rate":48000}));
        Ok((Self { file, bytes: 0, trace: trace.clone(), marker: once.then(|| dir.join(NEXT)), last: None }, path))
    }

    pub fn push(&mut self, pcm: &[i16], received: Instant) -> io::Result<()> {
        if pcm.is_empty() {
            return Ok(());
        }
        if let Some(marker) = self.marker.take() {
            fs::remove_file(marker)?;
        }
        let data: Vec<_> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
        let before = self.bytes;
        let after = u32::try_from(data.len())
            .ok()
            .and_then(|n| before.checked_add(n))
            .filter(|n| *n <= u32::MAX - 36)
            .ok_or_else(|| io::Error::other("voice recording reached WAV size limit"))?;
        self.file.write_all(&data)?;
        self.bytes = after;
        let gap = self.last.replace(received).map(|at| received.saturating_duration_since(at).as_millis());
        let checkpoint = before / 96000 != after / 96000;
        if checkpoint || gap.is_none_or(|v| v > 100) {
            self.trace.event(|| json!({"voice":"sample","sample_offset":before/2,"received_ms":self.trace.at(received),"interval_ms":gap}));
        }
        if checkpoint {
            self.header()?;
        }
        Ok(())
    }

    // Keep the file playable up to the last full second after an abrupt exit.
    fn header(&mut self) -> io::Result<()> {
        self.file.seek(SeekFrom::Start(4))?;
        self.file.write_all(&(36 + self.bytes).to_le_bytes())?;
        self.file.seek(SeekFrom::Start(40))?;
        self.file.write_all(&self.bytes.to_le_bytes())?;
        self.file.seek(SeekFrom::End(0))?;
        Ok(())
    }
}
impl Drop for Voice {
    fn drop(&mut self) {
        let result = self.header().and_then(|()| self.file.sync_data());
        if let Err(e) = &result {
            eprintln!("Unable to finalize voice recording: {e}");
        }
        self.trace.event(|| json!({"voice":"end","samples":self.bytes/2,"ok":result.is_ok()}));
    }
}
