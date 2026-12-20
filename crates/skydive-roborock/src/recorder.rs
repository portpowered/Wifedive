//! Recording into a directory the caller names, and nowhere else:
//!
//! - `camera.h264`: the robot's video as received (Annex B access units, playable with ffplay).
//! - `camera-audio.jsonl`: the robot's microphone as received, one Opus packet a line:
//!   `{"t_ms", "rtp", "opus"}` with the packet in base64.
//! - `sent.h264`: the panel exactly as the model was sent it (STIME SEI first in each unit).
//! - `timeline.jsonl`: see [`crate::timeline`].
//!
//! Every `t_ms` is on the timeline's clock.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use base64::Engine as _;
use serde_json::json;
use skydive_rtc::{MediaKind, MediaPacket};

use crate::timeline::Timeline;

/// The open files of one recording.
pub struct Recorder {
    camera: Mutex<BufWriter<File>>,
    audio: Mutex<BufWriter<File>>,
    sent: Arc<Mutex<BufWriter<File>>>,
    timeline: Arc<Timeline>,
}

impl Recorder {
    /// Creates the files in `dir`.
    ///
    /// # Errors
    /// A file could not be created.
    pub fn create(dir: &Path, timeline: Arc<Timeline>) -> io::Result<Recorder> {
        let open = |name: &str| File::create(dir.join(name)).map(BufWriter::new);
        Ok(Recorder {
            camera: Mutex::new(open("camera.h264")?),
            audio: Mutex::new(open("camera-audio.jsonl")?),
            sent: Arc::new(Mutex::new(open("sent.h264")?)),
            timeline,
        })
    }

    /// Writes one received packet.
    pub fn packet(&self, p: &MediaPacket) {
        let result = match p.kind {
            MediaKind::Video => self.camera.lock().unwrap_or_else(PoisonError::into_inner).write_all(&p.data),
            MediaKind::Audio => {
                let line = json!({
                    "t_ms": self.timeline.ms(p.at),
                    "rtp": p.rtp_time,
                    "opus": base64::engine::general_purpose::STANDARD.encode(&p.data),
                });
                writeln!(self.audio.lock().unwrap_or_else(PoisonError::into_inner), "{line}")
            }
        };
        if let Err(e) = result {
            tracing::warn!(error = %e, "could not record the camera");
        }
    }

    /// The tap for [`skydive::ConfigBuilder::on_sent`]: writes what the model was sent.
    pub fn sent_tap(&self) -> impl FnMut(&[u8], bool) + Send + 'static {
        let sent = Arc::clone(&self.sent);
        move |unit, _keyframe| {
            if let Err(e) = sent.lock().unwrap_or_else(PoisonError::into_inner).write_all(unit) {
                tracing::warn!(error = %e, "could not record what the model saw");
            }
        }
    }

    /// Flushes every file.
    pub fn flush(&self) {
        let _ = self.camera.lock().unwrap_or_else(PoisonError::into_inner).flush();
        let _ = self.audio.lock().unwrap_or_else(PoisonError::into_inner).flush();
        let _ = self.sent.lock().unwrap_or_else(PoisonError::into_inner).flush();
        self.timeline.flush();
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.flush();
    }
}
