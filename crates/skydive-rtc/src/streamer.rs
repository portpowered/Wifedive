//! The streamer: the simulated robot's side, which answers and sends its camera.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use str0m::RtcConfig;
use str0m::change::SdpOffer;

use crate::codec::{AudioIn, AudioOut, I420, VideoEncoder};
use crate::driver::{self, AUDIO_QUEUE, Driver, Inbound, OUTGOING_QUEUE, Outgoing, Shared};
use crate::path::PacketPath;
use crate::viewer::{STATS_INTERVAL, take};
use crate::{AudioChunk, RtcError};

/// A keyframe at least this often, so a viewer that lost one does not wait long.
const KEYFRAME_EVERY: Duration = Duration::from_secs(2);
/// How long the encoder thread waits for a picture before it looks at the session again.
const ENCODE_WAIT: Duration = Duration::from_millis(100);

/// Answers camera offers.
pub struct Streamer;

impl Streamer {
    /// Answers `offer_sdp`: sends H.264 video and Opus audio, receives Opus audio, each as far as the
    /// offer has it. Starts the session's threads (`skydive-rtc-streamer`, and `skydive-rtc-encode`
    /// when video was offered) and returns the session and the SDP answer, which carries the path's
    /// candidates.
    pub fn answer(path: Box<dyn PacketPath>, offer_sdp: &str) -> Result<(StreamerSession, String), RtcError> {
        let mut rtc = RtcConfig::new()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .clear_codecs()
            .enable_h264(true)
            .enable_opus(true, false)
            .set_stats_interval(Some(STATS_INTERVAL))
            .build(Instant::now());
        let candidates = path.candidates();
        if candidates.is_empty() {
            return Err(RtcError::Sdp("the packet path has no ICE candidate".into()));
        }
        for candidate in candidates {
            rtc.add_local_candidate(candidate);
        }
        // The parse error would quote the SDP: leave it out.
        let offer = SdpOffer::from_sdp_string(offer_sdp).map_err(|_| RtcError::Sdp("the offer is not valid SDP".into()))?;
        let answer = rtc.sdp_api().accept_offer(offer).map_err(|e| RtcError::Sdp(format!("cannot answer the offer: {e}")))?.to_sdp_string();

        let offered = |kind: &str| offer_sdp.lines().any(|line| line.starts_with(kind));
        let encoder = offered("m=video").then(VideoEncoder::new).transpose()?;
        let audio_out = |out| offered("m=audio").then(|| AudioOut::new(out)).transpose();
        let shared = Shared::new();
        let (out_tx, out_rx) = mpsc::sync_channel(OUTGOING_QUEUE);
        let (audio_tx, audio_rx) = mpsc::sync_channel::<AudioChunk>(AUDIO_QUEUE);
        let slot = Arc::new(FrameSlot::default());
        let mut session = StreamerSession {
            shared: Arc::clone(&shared),
            slot: Arc::clone(&slot),
            audio: Mutex::new(Some(audio_rx)),
            audio_out: Mutex::new(audio_out(out_tx.clone())?),
            video: encoder.is_some(),
            threads: Vec::new(),
        };
        let mut driver = Driver::new("streamer", rtc, path, Arc::clone(&shared), out_rx);
        driver.inbound = Inbound { video: None, audio: Some(AudioIn::new(audio_tx)?), on_packet: None };
        let encode_shared = Arc::clone(&shared);
        // On failure the session drops here, which stops and joins what did start.
        if let Some(encoder) = encoder {
            let encoding = move || encode(&slot, encoder, &encode_shared, &out_tx, None);
            session.threads.push(driver::spawn("skydive-rtc-encode", &shared, encoding)?);
        }
        session.threads.push(driver::spawn("skydive-rtc-streamer", &shared, move || driver.run())?);
        Ok((session, answer))
    }
}

/// One picture waiting for the encoder.
pub(crate) struct RawFrame {
    pub(crate) rgba: Vec<u8>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) at: Instant,
}

/// The newest picture not yet encoded: a newer one replaces it.
#[derive(Default)]
pub(crate) struct FrameSlot {
    state: Mutex<SlotState>,
    ready: Condvar,
}

#[derive(Default)]
struct SlotState {
    frame: Option<RawFrame>,
    closed: bool,
}

impl FrameSlot {
    pub(crate) fn put(&self, frame: RawFrame) {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).frame = Some(frame);
        self.ready.notify_one();
    }

    pub(crate) fn close(&self) {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).closed = true;
        self.ready.notify_all();
    }

    /// The newest picture, but none before `not_before`: until then a newer one can replace it.
    fn next(&self, not_before: Instant) -> Next {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let give_up = Instant::now().max(not_before) + ENCODE_WAIT;
        loop {
            if state.closed {
                return Next::Closed;
            }
            let now = Instant::now();
            if now >= not_before
                && let Some(frame) = state.frame.take()
            {
                return Next::Picture(frame);
            }
            let until = if now < not_before { not_before } else { give_up };
            if now >= until {
                return Next::Nothing;
            }
            state = self.ready.wait_timeout(state, until - now).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

/// What a [`FrameSlot`] has for the encoder.
enum Next {
    Picture(RawFrame),
    /// No picture came for a while.
    Nothing,
    Closed,
}

/// The encoder thread: one picture at a time, the newest; a keyframe when asked and every 2 s.
///
/// With `every`, at most one picture in that time, and the last one is kept: it is encoded again
/// when a keyframe is wanted and no new one comes (a picture that stands still, or one from before
/// the session was connected).
pub(crate) fn encode(slot: &FrameSlot, mut encoder: VideoEncoder, shared: &Shared, out: &SyncSender<Outgoing>, every: Option<Duration>) {
    let mut last_keyframe: Option<Instant> = None;
    let mut not_before = Instant::now();
    let mut kept: Option<RawFrame> = None;
    loop {
        let next = slot.next(not_before);
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        let frame = match next {
            Next::Closed => return,
            Next::Picture(frame) => frame,
            Next::Nothing if shared.connected() && shared.keyframe_requested.load(Ordering::Relaxed) => match kept.take() {
                Some(frame) => RawFrame { at: Instant::now(), ..frame },
                None => continue,
            },
            Next::Nothing => continue,
        };
        if !shared.connected() {
            last_keyframe = None;
            kept = every.is_some().then_some(frame);
            continue;
        }
        if let Some(every) = every {
            not_before = Instant::now() + every;
        }
        let Some(picture) = I420::from_rgba(&frame.rgba, frame.width, frame.height) else {
            tracing::debug!(width = frame.width, height = frame.height, "skydive-rtc: picture dropped: wrong size");
            continue;
        };
        let asked = shared.keyframe_requested.swap(false, Ordering::Relaxed);
        let due = last_keyframe.is_none_or(|t| t.elapsed() >= KEYFRAME_EVERY);
        let forced = asked || due;
        let encoded = encoder.encode(&picture, forced);
        // Rate control may skip the very picture a keyframe was forced on: force the next one.
        if forced && !matches!(&encoded, Ok(Some(unit)) if unit.keyframe) {
            shared.keyframe_requested.store(true, Ordering::Relaxed);
        }
        match encoded {
            Ok(Some(unit)) => {
                if unit.keyframe {
                    last_keyframe = Some(Instant::now());
                }
                let micros = frame.at.saturating_duration_since(shared.started).as_micros();
                let rtp_time = u64::try_from(micros * 90 / 1000).unwrap_or(0);
                if let Err(TrySendError::Full(_)) = out.try_send(Outgoing::Video { data: unit.data, at: frame.at, rtp_time }) {
                    tracing::debug!("skydive-rtc: picture dropped: the network thread is behind");
                    shared.keyframe_requested.store(true, Ordering::Relaxed);
                }
            }
            Ok(None) => {}
            Err(e) => tracing::debug!("skydive-rtc: {e}"),
        }
        kept = every.is_some().then_some(frame);
    }
}

/// A connected (or connecting) streamer. Dropping it closes it.
pub struct StreamerSession {
    shared: Arc<Shared>,
    slot: Arc<FrameSlot>,
    audio: Mutex<Option<Receiver<AudioChunk>>>,
    /// `None` when the viewer takes no sound.
    audio_out: Mutex<Option<AudioOut>>,
    /// Whether the viewer takes pictures.
    video: bool,
    threads: Vec<JoinHandle<()>>,
}

impl StreamerSession {
    /// Sends a picture of `width * height` RGBA pixels (row by row, no padding). The encoder
    /// takes the newest picture when it is free; older ones it has not started are dropped, as are
    /// pictures before the session is connected, and all when the viewer offered no video. An odd last column or row is left out; a buffer
    /// shorter than the size says is dropped.
    pub fn push_frame(&self, rgba: &[u8], width: u32, height: u32) {
        if !self.video || !self.shared.connected() {
            return;
        }
        self.slot.put(RawFrame { rgba: rgba.to_vec(), width, height, at: Instant::now() });
    }

    /// Sends 48 kHz mono PCM, in 20 ms Opus frames (a remainder waits for the next call).
    /// Dropped before the session is connected, and always when the viewer offered no audio. Whether
    /// all of it went out.
    pub fn push_audio(&self, pcm: &[i16]) -> bool {
        let mut out = self.audio_out.lock().unwrap_or_else(PoisonError::into_inner);
        out.as_mut().is_some_and(|out| out.push(pcm, self.shared.connected()))
    }

    /// The decoded audio from the viewer: 48 kHz mono, 20 ms chunks, dropped when a second is
    /// waiting. The first call takes the receiver; later calls get one that is already closed.
    pub fn audio(&self) -> Receiver<AudioChunk> {
        take(&self.audio)
    }

    /// Whether ICE and DTLS are up.
    #[must_use]
    pub fn connected(&self) -> bool {
        self.shared.connected()
    }

    /// Ends the session and joins its threads.
    pub fn close(self) {
        drop(self);
    }

    #[cfg(test)]
    pub(crate) fn live_threads(&self) -> Arc<std::sync::atomic::AtomicUsize> {
        Arc::clone(&self.shared.live)
    }
}

impl Drop for StreamerSession {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.slot.close();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}
