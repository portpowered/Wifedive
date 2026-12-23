//! Session-local recording and diagnostic trace. Producers only offer owned data to a bounded queue.

mod files;
mod redact;

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use portos_jsonrpc::{RpcError, error_codes};
use portos_skydive_transport::SkydiveError;
use portos_skydive_transport::credentials::{CredentialSource, Credentials, Secret};
use portos_skydive_transport::profile::SessionInit;
use portos_skydive_transport::signalling::PostStamps;
use portos_skydive_transport::transport::VideoMark;
use serde_json::{Value, json};

use crate::session::{Counted, Refusal};

const SLOTS: usize = 1_024;
const CAP: u64 = 2 * 1024 * 1024 * 1024;
const QUEUE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_FRAME: usize = 16 * 1024 * 1024;
const OPEN_FAILED: Refusal = Refusal {
    code: error_codes::UNAVAILABLE,
    reason: "SKYDIVE_RECORDING_UNAVAILABLE",
    message: "the local call recording or trace could not be opened",
};

#[derive(Default)]
pub struct Options {
    pub data_dir: Option<PathBuf>,
    pub record: bool,
    pub trace: bool,
    /// What the call's first row notes about the client that made it (`client`): the host's build
    /// stamp (Wifedive's is `build_info::json()`); `null` when the host gives none.
    pub client: serde_json::Value,
}

#[repr(u8)]
#[derive(Clone, Copy)]
enum State {
    Active,
    Finished,
    SizeLimit,
    WriteFailed,
}

#[derive(Clone)]
pub struct View {
    recording: Option<PathBuf>,
    shared: Arc<Shared>,
    trace: bool,
}

#[derive(Default)]
struct Shared {
    recording: AtomicU8,
    trace: AtomicU8,
    queued: AtomicU64,
    dropped: AtomicU64,
    trace_dropped: AtomicU64,
    #[cfg(feature = "test-util")]
    partial_audio_write: std::sync::atomic::AtomicBool,
}

#[derive(Debug, Clone)]
pub struct RecordingStatus {
    path: PathBuf,
    state: u8,
    dropped: u64,
}

impl RecordingStatus {
    /// The `recording` object of `get-status`: path, whether it is active, rows dropped, notice.
    #[must_use]
    pub fn json(&self) -> Value {
        let mut v = json!({"path": self.path, "active": self.state == State::Active as u8, "dropped": self.dropped});
        v["notice"] = match self.state {
            s if s == State::SizeLimit as u8 => json!({"type":"UNAVAILABLE", "reason":"SKYDIVE_RECORDING_SIZE_LIMIT"}),
            s if s == State::WriteFailed as u8 => json!({"type":"UNAVAILABLE", "reason":"SKYDIVE_RECORDING_WRITE_FAILED"}),
            _ => Value::Null,
        };
        v
    }
}

impl View {
    #[cfg(feature = "test-util")]
    pub(crate) fn fail_next_mic_write(&self) {
        self.shared.partial_audio_write.store(true, Ordering::Release);
    }

    pub(crate) fn recording(&self) -> Option<RecordingStatus> {
        Some(RecordingStatus {
            path: self.recording.clone()?,
            state: self.shared.recording.load(Ordering::Acquire),
            dropped: self.shared.dropped.load(Ordering::Relaxed),
        })
    }

    pub(crate) fn trace_dropped(&self) -> Option<u64> {
        self.trace.then(|| self.shared.trace_dropped.load(Ordering::Relaxed))
    }
}

/// What a producer queues. Media is shared with the send path (`Arc`), never copied on its thread;
/// a video's `bytes` is `None` for a trace without a recording, which keeps no screen bytes.
enum Data {
    Text { incoming: bool, bytes: Vec<u8> },
    Binary { incoming: bool, bytes: Vec<u8> },
    Video { mark: VideoMark, rtp: u64, bytes: Option<Arc<[u8]>>, inspect_size: Option<[u32; 2]>, send: Option<VideoSend> },
    Audio { incoming: bool, rtp: u64, opus: Vec<u8>, pcm: Option<Arc<[f32]>> },
    Signal { offer_ns: u64, post: PostStamps, client: Arc<serde_json::Value> },
    Diagnostic(Box<crate::latency::e2e::Event>),
    ChannelOpen,
}

/// Why a frame went out and where its time went, measured as str0m took it. Fixed-size: it is
/// built on the transport thread for every frame.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct VideoSend {
    /// Why the pacer sent a context frame (`change`, `after_action`, `steady` or `keyframe`,
    /// `SendReason::as_str`); `None` for an inspect still.
    pub reason: Option<&'static str>,
    pub postponed: bool,
    /// The frame re-sends a picture an earlier frame already carried (no new composition since).
    pub repeat: bool,
    /// The picture's composition time (a refresh before the compositor's present target, never after
    /// it was taken from capture), on the `capture_mark.mono_ns` clock. A repeat keeps its picture's.
    pub composed_mono_ns: u64,
    /// Written minus composed, for the first send of a picture only (`None` for a repeat, whose
    /// difference is the picture's age). Negative only in recordings from before the composition time
    /// replaced the present target.
    pub composition_to_send_us: Option<i64>,
    /// Written minus `capture_mark.mono_ns`: never negative.
    pub capture_to_send_us: u64,
    /// `capture_mark.mono_ns` (for an inspect, when the still was selected) to the encoder submission.
    pub capture_to_encoder_us: u64,
    /// Composed to the pipeline taking the picture from capture, for the first send of a picture
    /// only. Never negative since the composition time replaced the present target (older
    /// recordings: about −12 ms at 60 Hz).
    pub composed_to_arrived_us: Option<i64>,
    /// The pipeline taking the picture from capture to the encoder submission (the wait for the
    /// send slot, plus scaling), for the first send of a picture only.
    pub arrived_to_encoder_us: Option<u64>,
    /// Encoder submission to its output: queue and work.
    pub encode_us: u64,
    /// The encoder accepting the sample to its output, where Media Foundation reports acceptance.
    pub encoder_work_us: Option<u64>,
    /// Encoder output to str0m taking the frame.
    pub encoded_to_send_us: u64,
}

impl VideoSend {
    /// The frame's stages, given when str0m took it (`written`, session clock).
    pub(crate) fn of(t: &portos_skydive_transport::timing::VideoTiming, written: u64) -> Self {
        let us = |from: u64, to: u64| to.saturating_sub(from) / portos_skydive_core::time::NS_PER_US;
        let ahead = |from: u64, to: u64| {
            let (late, early) = (us(from, to), us(to, from));
            i64::try_from(late).unwrap_or(i64::MAX).saturating_sub(i64::try_from(early).unwrap_or(i64::MAX))
        };
        Self {
            reason: t.reason,
            postponed: t.postponed,
            repeat: !t.fresh,
            composed_mono_ns: t.captured,
            composition_to_send_us: t.fresh.then(|| ahead(t.captured, written)),
            capture_to_send_us: us(t.marked, written),
            capture_to_encoder_us: us(t.inspect_selected.unwrap_or(t.marked), t.submitted),
            composed_to_arrived_us: t.fresh.then(|| ahead(t.captured, t.arrived)),
            arrived_to_encoder_us: t.fresh.then(|| us(t.arrived, t.submitted)),
            encode_us: us(t.submitted, t.encoded),
            encoder_work_us: t.accepted.map(|accepted| us(accepted, t.encoded)),
            encoded_to_send_us: us(t.encoded, written),
        }
    }
}

struct Entry {
    at: u64,
    bytes: u64,
    data: Data,
}

/// All copies go through the same bounded queue, without waiting on disk or redaction.
#[derive(Clone)]
pub struct Tap {
    tx: SyncSender<Entry>,
    view: View,
    origin: Instant,
    client: Arc<serde_json::Value>,
}

impl Tap {
    pub(crate) fn origin(&self) -> Instant {
        self.origin
    }
    pub(crate) fn dropped(&self) -> u64 {
        self.view.shared.dropped.load(Ordering::Relaxed)
    }

    #[allow(clippy::large_types_passed_by_value)] // `e2e.action_stages` makes rows large; there is one per action
    pub(crate) fn diagnostic(&self, event: crate::latency::e2e::Event) {
        self.offer(size_of_val(&event), true, || Data::Diagnostic(Box::new(event)));
    }

    pub(crate) fn recording(&self) -> bool {
        self.view.recording.is_some() && self.view.shared.recording.load(Ordering::Acquire) == State::Active as u8
    }

    fn tracing(&self) -> bool {
        self.view.trace && self.view.shared.trace.load(Ordering::Acquire) == State::Active as u8
    }

    fn offer(&self, bytes: usize, wire: bool, build: impl FnOnce() -> Data) {
        let (record, trace) = (self.recording(), wire && self.tracing());
        if !record && !trace {
            return;
        }
        let at = ns(self.origin.elapsed());
        let bytes = bytes as u64;
        let s = &self.view.shared;
        let reserved = s.queued.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(bytes).filter(|n| *n <= QUEUE_BYTES));
        if reserved.is_ok() {
            if self.tx.try_send(Entry { at, bytes, data: build() }).is_ok() {
                return;
            }
            s.queued.fetch_sub(bytes, Ordering::Relaxed);
        }
        if record {
            s.dropped.fetch_add(1, Ordering::Relaxed);
        }
        if trace {
            s.trace_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn message(&self, incoming: bool, binary: bool, data: &[u8]) {
        self.offer(data.len(), true, || {
            if binary { Data::Binary { incoming, bytes: data.to_vec() } } else { Data::Text { incoming, bytes: data.to_vec() } }
        });
    }

    pub(crate) fn channel_open(&self) {
        self.offer(0, false, || Data::ChannelOpen);
    }

    /// On the transport thread as str0m takes the frame: the recording keeps a reference to the
    /// frame str0m sends, not a copy.
    pub(crate) fn video(
        &self,
        bytes: &Arc<[u8]>,
        mark: VideoMark,
        rtp: u64,
        timing: Option<portos_skydive_transport::timing::VideoTiming>,
    ) {
        let bytes = self.recording().then_some(bytes);
        let len = bytes.map_or(0, |b| b.len());
        let inspect_size = timing.and_then(|t| t.inspect_size);
        if len > MAX_FRAME {
            self.view.shared.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.offer(len, inspect_size.is_some(), || {
            // Called as str0m takes the frame: now is when it was written.
            let send = timing.map(|t| VideoSend::of(&t, crate::clock::now().0));
            Data::Video { bytes: bytes.cloned(), mark, rtp, inspect_size, send }
        });
    }

    /// The Opus packet is copied (a hundred bytes or so); the microphone samples are shared.
    pub(crate) fn audio(&self, incoming: bool, rtp: u64, opus: &[u8], pcm: Option<&Arc<[f32]>>) {
        let pcm_bytes = pcm.map_or(0, |p| std::mem::size_of_val(&**p));
        self.offer(opus.len() + pcm_bytes, false, || Data::Audio { incoming, rtp, opus: opus.to_vec(), pcm: pcm.cloned() });
    }

    pub(crate) fn signal(&self, offered: Instant, post: PostStamps) {
        let offer_ns = ns(offered.saturating_duration_since(self.origin));
        self.offer(0, false, || Data::Signal { offer_ns, post, client: Arc::clone(&self.client) });
    }
}

fn ns(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// The writer is joined after all producers have stopped, including on failed starts.
pub(crate) struct Output {
    tap: Option<Tap>,
    view: View,
    secrets: redact::Secrets,
    join: Option<Counted<JoinHandle<()>>>,
}

impl Output {
    pub(crate) fn start(options: Options, origin: Instant) -> Result<Option<Self>, RpcError> {
        if !options.record && !options.trace {
            return Ok(None);
        }
        Self::open(options, origin, CAP).map(Some).map_err(|e| {
            tracing::warn!("skydive local call output could not open: {:?}", e.kind());
            OPEN_FAILED.to_rpc_error()
        })
    }

    fn open(options: Options, origin: Instant, cap: u64) -> io::Result<Self> {
        let dir = options.data_dir.ok_or(io::ErrorKind::NotFound)?;
        let (files, recording) = files::Files::open(&dir, options.record, options.trace, cap)?;
        let view = View { recording, shared: Arc::default(), trace: options.trace };
        let secrets = redact::Secrets::default();
        let (tx, rx) = sync_channel(SLOTS);
        let (writer_view, writer_secrets) = (view.clone(), secrets.clone());
        let join = thread::Builder::new().name("skydive-trace".into()).spawn(move || {
            files.run(&rx, &writer_view, origin, writer_secrets);
        })?;
        let tap = Some(Tap { tx, view: view.clone(), origin, client: Arc::new(options.client) });
        Ok(Self { tap, view, secrets, join: Some(Counted::new(join)) })
    }

    pub(crate) fn tap(&self) -> Option<Tap> {
        self.tap.clone()
    }

    pub(crate) fn view(&self) -> View {
        self.view.clone()
    }

    pub(crate) fn sdp(&self, sdp: &str) {
        for line in sdp.lines() {
            if let Some(value) = line.strip_prefix("a=ice-ufrag:").or_else(|| line.strip_prefix("a=ice-pwd:")) {
                self.secrets.add(Secret::new(value), "<redacted>");
            }
        }
    }

    pub(crate) fn session_init(&self, init: &SessionInit) {
        self.secrets.add(Secret::new(&init.history.id), "hist:1");
        self.secrets.add(Secret::new(&init.dot_id), "<device>");
        self.secrets.learn(&init.state_snapshot, "state_snapshot");
        for value in &init.input {
            self.secrets.learn(value, "input");
        }
    }

    pub(crate) fn session_id(&self, id: &str) {
        self.secrets.add(Secret::new(id), "<session>");
    }

    pub(crate) fn credentials(&self, original: Arc<dyn CredentialSource>) -> Arc<dyn CredentialSource> {
        Arc::new(ObservedCredentials { original, secrets: self.secrets.clone() })
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        drop(self.tap.take());
        if let Some(join) = self.join.take()
            && join.finish(JoinHandle::join).is_err()
        {
            self.view.shared.recording.store(State::WriteFailed as u8, Ordering::Release);
            tracing::warn!("skydive local call writer stopped unexpectedly");
        }
    }
}

struct ObservedCredentials {
    original: Arc<dyn CredentialSource>,
    secrets: redact::Secrets,
}

impl ObservedCredentials {
    fn remember(&self, creds: Credentials) -> Credentials {
        self.secrets.add(creds.access_token.clone(), "<redacted>");
        self.secrets.add(creds.account_id.clone(), "<account>");
        creds
    }
}

impl CredentialSource for ObservedCredentials {
    fn current(&self) -> Result<Credentials, SkydiveError> {
        self.original.current().map(|creds| self.remember(creds))
    }

    fn refresh(&self, rejected: &Credentials) -> Result<Credentials, SkydiveError> {
        self.original.refresh(rejected).map(|creds| self.remember(creds))
    }

    fn is_real(&self) -> bool {
        self.original.is_real()
    }
}

#[cfg(test)]
mod tests;
