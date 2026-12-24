//! Local, opt-in diagnostics. Never log typed text, endpoint IDs or raw audio here.
use super::{Action, Device, Failure, Memory, Panel, io_failure, sessions};
use serde_json::{Value, json};
use skydive::Key;
use std::fs::File;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Default)]
pub(super) struct Timings(Option<Arc<Log>>);
struct Log {
    file: Mutex<File>,
    start: Instant,
}
impl Timings {
    pub fn open(memory: &Memory, enabled: bool) -> Result<Self, Failure> {
        if !enabled {
            return Ok(Self::default());
        }
        let file = File::options().append(true).create(true).open(memory.dir.join("timings.jsonl")).map_err(io_failure)?;
        let log = Self(Some(Arc::new(Log { file: Mutex::new(file), start: Instant::now() })));
        let wall = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
        log.write(json!({"run_start":sessions::rfc3339(sessions::wall_now()),"unix_ms":wall,"trace_version":2}))?;
        Ok(log)
    }
    pub fn at(&self, t: Instant) -> Option<u128> {
        self.0.as_ref().map(|log| t.saturating_duration_since(log.start).as_millis())
    }
    pub fn write(&self, mut value: Value) -> Result<(), Failure> {
        if let Some(log) = &self.0 {
            let mut f = log.file.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            value["elapsed_ms"] = json!(log.start.elapsed().as_millis());
            writeln!(f, "{value}").map_err(io_failure)?;
        }
        Ok(())
    }
    // Logging must never delay a Stop or turn a completed device action into a retry.
    pub fn event(&self, f: impl FnOnce() -> Value) {
        if self.0.is_some() && self.write(f()).is_err() {
            tracing::warn!("cannot append application trace");
        }
    }
    pub fn error(&self, stage: &str, e: &Failure) {
        let category = match e.message() {
            "Camera speaker unavailable" => "speaker_unavailable",
            "Waiting for camera receipt. STOP cancels motion" => "turn_pending",
            "Check camera and Set origin before moving" => "needs_origin",
            "Wait for fresh video" => "stale_video",
            "Camera speaker interrupted" => "speaker_interrupted",
            "Ring video stale. Motion cancelled" | "Ring video stalled during movement" => "stale_video",
            "Ring reached a limit before home" => "home_limit",
            "Ring return exceeded travel budget" => "home_budget",
            "Ring reference changed. Set origin before Home" => "home_origin",
            "camera video missing or stopped" => "video_lost",
            "Ring macro interrupted before completion" => "macro_interrupted",
            _ if e.0.code == portos_jsonrpc::error_codes::OUTCOME_UNKNOWN => "outcome_unknown",
            _ => "request_failed",
        };
        self.event(
            || json!({"failure":stage,"category":category,"rpc_code":e.0.code,"exit":e.code(),"reason":e.reason(),"type":e.0.kind()}),
        );
    }
    pub fn action(&self, a: &Action) -> Option<Value> {
        self.0.as_ref()?;
        #[cfg(feature = "viewer")]
        let (source, a) = if let Action::Local(inner) = a { ("local", inner.as_ref()) } else { ("agent", a) };
        #[cfg(not(feature = "viewer"))]
        let source = "agent";
        let mut v = match a {
            Action::Pointer((x, y)) => json!({"input":"pointer","x":x,"y":y}),
            Action::Button(down) => json!({"input":"button","down":down}),
            Action::Key(k) | Action::Release(k) => {
                let key = match *k {
                    Key::ARROW_LEFT => "left",
                    Key::ARROW_RIGHT => "right",
                    Key::ARROW_UP => "up",
                    Key::ARROW_DOWN => "down",
                    Key::TAB => "tab",
                    _ => "other",
                };
                json!({"input":"key","key":key,"down":matches!(a,Action::Key(_))})
            }
            Action::Text(_) => json!({"input":"text"}),
            Action::Cancel => json!({"input":"cancel"}),
            #[cfg(feature = "viewer")]
            Action::Local(_) => return None,
        };
        v["source"] = source.into();
        Some(v)
    }
    pub fn status(&self, status: &skydive::Status, render: Duration, panel: &Panel, audio: &AudioStats, sent: u64, dropped: u64) {
        let t = status.timing;
        self.event(||json!({"network_ms":t.network_ms,"server_inference_estimate_ms":t.model_ms,
            "client_render_us":render.as_micros(),"action_ms":t.action_ms,"reaction_ms":t.reaction_ms,"samples":t.samples,"actions":status.actions,
            "tab":panel.tab.label(),"device_frames":panel.pictures,"frame_age_ms":panel.frame_age_ms(),
            "audio_samples":audio.samples,"peak":audio.peak,"mic_age_ms":audio.last.map(|t|t.elapsed().as_millis()),
            "mic_dropped":dropped,"audio_sent":sent,
            "speaker_packets":panel.device.camera().map(|c|c.rtc().outgoing_audio())}));
    }
}

#[derive(Default)]
pub(super) struct AudioStats {
    pub samples: usize,
    pub peak: u16,
    pub last: Option<Instant>,
}
impl AudioStats {
    pub fn push(&mut self, pcm: &[i16], at: Instant) {
        self.samples += pcm.len();
        self.peak = self.peak.max(pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or_default());
        self.last = Some(at);
    }
    pub fn feedback(&self, panel: &Panel, has_agent: bool, since: Duration) -> &'static str {
        if !matches!(panel.device, Device::Ring(_)) {
            return "";
        }
        if panel.frame_age_ms().is_none_or(|ms| ms > 2000) {
            return "Video stale - motion paused";
        }
        if !has_agent {
            return "Local controls";
        }
        if self.last.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            return "Waiting for camera audio";
        }
        if since > Duration::from_secs(6) { "Mic live - no new input" } else { "Mic live - agent connected" }
    }
}
