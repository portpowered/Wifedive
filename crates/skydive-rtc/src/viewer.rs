//! The viewer: the controller's side, which offers, receives the camera and talks back.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use str0m::change::{SdpAnswer, SdpPendingOffer};
use str0m::media::{Direction, MediaKind as StrKind, Mid};
use str0m::{Rtc, RtcConfig};

use crate::codec::{AudioIn, AudioOut, VideoDecoder, contains_idr};
use crate::driver::{self, AUDIO_QUEUE, DECODE_QUEUE, Driver, Inbound, OUTGOING_QUEUE, PacketHook, Shared, VideoUnit};
use crate::path::PacketPath;
use crate::{AudioChunk, MediaPacket, RtcError, RtcStats, VideoFrame};

/// How often str0m reports stats (round trip, counters).
pub(crate) const STATS_INTERVAL: Duration = Duration::from_secs(1);
/// How often the decoder thread retries handing over a picture the consumer has not taken yet.
const HANDOVER_RETRY: Duration = Duration::from_millis(5);
/// How long the decoder thread waits for an access unit when it has nothing to hand over.
const DECODE_WAIT: Duration = Duration::from_millis(100);

/// What the viewer offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewerOptions {
    /// Receive H.264 video.
    pub video: bool,
    /// Opus audio both ways.
    pub audio: bool,
}

impl Default for ViewerOptions {
    fn default() -> Self {
        ViewerOptions { video: true, audio: true }
    }
}

/// A viewer that has made its offer and waits for the answer.
pub struct Viewer {
    rtc: Rtc,
    path: Box<dyn PacketPath>,
    pending: SdpPendingOffer,
    video_mid: Option<Mid>,
    audio_mid: Option<Mid>,
}

impl Viewer {
    /// Makes the offer: H.264 video to receive, Opus audio both ways, full ICE with the path's
    /// candidates. Returns the viewer and the SDP offer.
    pub fn offer(path: Box<dyn PacketPath>, opts: ViewerOptions) -> Result<(Viewer, String), RtcError> {
        Self::offer_with_speaker(path, opts, true)
    }

    /// Offer receive-only Opus when another shared viewer owns the device speaker.
    pub fn offer_with_speaker(path: Box<dyn PacketPath>, opts: ViewerOptions, speaker: bool) -> Result<(Viewer, String), RtcError> {
        let direction = if speaker { Direction::SendRecv } else { Direction::RecvOnly };
        if !opts.video && !opts.audio {
            return Err(RtcError::Sdp("an offer needs video or audio".into()));
        }
        let mut rtc = RtcConfig::new()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .clear_codecs()
            .enable_h264(opts.video)
            .enable_opus(opts.audio, false)
            .set_stats_interval(Some(STATS_INTERVAL))
            .build(Instant::now());
        let candidates = path.candidates();
        if candidates.is_empty() {
            return Err(RtcError::Sdp("the packet path has no ICE candidate".into()));
        }
        for candidate in candidates {
            rtc.add_local_candidate(candidate);
        }
        let mut api = rtc.sdp_api();
        let audio_mid = opts.audio.then(|| api.add_media(StrKind::Audio, direction, Some("skydive".into()), Some("voice".into()), None));
        let video_mid =
            opts.video.then(|| api.add_media(StrKind::Video, Direction::RecvOnly, Some("skydive".into()), Some("camera".into()), None));
        let (offer, pending) = api.apply().ok_or_else(|| RtcError::Sdp("str0m made no offer".into()))?;
        Ok((Viewer { rtc, path, pending, video_mid, audio_mid }, offer.to_sdp_string()))
    }

    /// Applies the answer and starts the session's threads (`skydive-rtc-viewer`, and
    /// `skydive-rtc-decode` when video was offered).
    pub fn accept(self, answer_sdp: &str) -> Result<ViewerSession, RtcError> {
        let Viewer { mut rtc, path, pending, video_mid, audio_mid } = self;
        // The parse error would quote the SDP: leave it out.
        let answer = SdpAnswer::from_sdp_string(answer_sdp).map_err(|_| RtcError::Sdp("the answer is not valid SDP".into()))?;
        rtc.sdp_api().accept_answer(pending, answer).map_err(|e| RtcError::Sdp(format!("cannot apply the answer: {e}")))?;
        // The answer may refuse our audio (port 0, recvonly or inactive): then nothing is sent.
        let sends_audio = audio_mid.and_then(|mid| rtc.media(mid)).is_some_and(|m| !m.disabled() && m.direction().is_sending());

        let shared = Shared::new();
        let (out_tx, out_rx) = mpsc::sync_channel(OUTGOING_QUEUE);
        let (frames_tx, frames_rx) = mpsc::sync_channel::<VideoFrame>(1);
        let (audio_tx, audio_rx) = mpsc::sync_channel::<AudioChunk>(AUDIO_QUEUE);
        let on_packet: PacketHook = Arc::new(Mutex::new(None));
        let audio_out = AudioOut::for_speaker(out_tx)?;

        let mut session = ViewerSession {
            shared: Arc::clone(&shared),
            frames: Mutex::new(Some(frames_rx)),
            audio: Mutex::new(Some(audio_rx)),
            audio_out: Mutex::new(audio_out),
            on_packet: Arc::clone(&on_packet),
            audio_enabled: sends_audio,
            threads: Vec::new(),
        };
        let mut driver = Driver::new("viewer", rtc, path, Arc::clone(&shared), out_rx);
        driver.video_mid = video_mid;
        driver.audio_mid = audio_mid;
        driver.inbound = Inbound { video: None, audio: audio_mid.map(|_| AudioIn::new(audio_tx)).transpose()?, on_packet: Some(on_packet) };
        if video_mid.is_some() {
            let decoder = VideoDecoder::new()?;
            let (units_tx, units_rx) = mpsc::sync_channel::<VideoUnit>(DECODE_QUEUE);
            driver.inbound.video = Some(units_tx);
            let decode_shared = Arc::clone(&shared);
            // On failure the session drops here, which stops and joins what did start.
            session
                .threads
                .push(driver::spawn("skydive-rtc-decode", &shared, move || decode(&units_rx, decoder, &frames_tx, &decode_shared))?);
        }
        session.threads.push(driver::spawn("skydive-rtc-viewer", &shared, move || driver.run())?);
        Ok(session)
    }
}

/// The decoder thread: decodes every access unit in order and hands the newest picture over.
pub(crate) fn decode(units: &Receiver<VideoUnit>, mut decoder: VideoDecoder, frames: &SyncSender<VideoFrame>, shared: &Shared) {
    let mut pending: Option<VideoFrame> = None;
    let mut waiting_for_idr = false;
    loop {
        let wait = if pending.is_some() { HANDOVER_RETRY } else { DECODE_WAIT };
        match units.recv_timeout(wait) {
            Ok(unit) => {
                waiting_for_idr |= unit.resync;
                if waiting_for_idr && !contains_idr(&unit.data) {
                    continue;
                }
                waiting_for_idr = false;
                match decoder.decode(&unit.data) {
                    Ok(Some((rgba, width, height))) => {
                        shared.picture_decoded();
                        // Newest wins: a picture the consumer has not taken yet is replaced.
                        pending = Some(VideoFrame { rgba, width, height, received: unit.received, rtp_time: unit.rtp_time });
                    }
                    Ok(None) => {}
                    Err(e) => {
                        // A broken unit is not the end: start a fresh decoder at the next keyframe.
                        tracing::debug!("skydive-rtc: {e}");
                        match VideoDecoder::new() {
                            Ok(fresh) => decoder = fresh,
                            Err(e) => {
                                tracing::warn!("skydive-rtc: {e}");
                                return;
                            }
                        }
                        waiting_for_idr = true;
                        shared.pli_wanted.store(true, Ordering::Relaxed);
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if let Some(frame) = pending.take() {
            match frames.try_send(frame) {
                Ok(()) | Err(TrySendError::Disconnected(_)) => {}
                Err(TrySendError::Full(frame)) => pending = Some(frame),
            }
        }
    }
}

/// A connected (or connecting) viewer. Dropping it closes it.
pub struct ViewerSession {
    shared: Arc<Shared>,
    frames: Mutex<Option<Receiver<VideoFrame>>>,
    audio: Mutex<Option<Receiver<AudioChunk>>>,
    audio_out: Mutex<AudioOut>,
    on_packet: PacketHook,
    audio_enabled: bool,
    threads: Vec<JoinHandle<()>>,
}

impl ViewerSession {
    /// The decoded pictures. At most one waits in the channel; when the consumer is slow, newer
    /// pictures replace the one not yet handed over. The first call takes the receiver; later calls
    /// get one that is already closed.
    pub fn frames(&self) -> Receiver<VideoFrame> {
        take(&self.frames)
    }

    /// The decoded audio from the other side: 48 kHz mono, 20 ms chunks, dropped when a second
    /// is waiting. The first call takes the receiver; later calls get one that is already closed.
    pub fn audio(&self) -> Receiver<AudioChunk> {
        take(&self.audio)
    }

    /// Sends 48 kHz mono PCM, in 20 ms Opus frames (a remainder waits for the next call).
    /// Dropped before the session is connected.
    pub fn send_audio(&self, pcm: &[i16]) {
        let _ = self.try_audio(pcm);
    }

    /// False if the encoder or network queue dropped any of these samples.
    #[must_use]
    pub fn try_audio(&self, pcm: &[i16]) -> bool {
        self.audio_enabled && self.audio_out.lock().unwrap_or_else(PoisonError::into_inner).push(pcm, self.shared.connected())
    }

    /// Opus packets successfully submitted to the RTC writer (not a remote playout acknowledgement).
    #[must_use]
    pub fn outgoing_audio(&self) -> u64 {
        self.shared.outgoing_audio.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether the answer took the audio this side sends: [`ViewerSession::send_audio`] goes
    /// nowhere otherwise.
    #[must_use]
    pub fn sends_audio(&self) -> bool {
        self.audio_enabled
    }

    /// Sees every received access unit and Opus packet as it arrived (for recording). Runs on the
    /// network thread: it must return quickly. A second call replaces the first.
    pub fn on_packet(&self, f: impl FnMut(MediaPacket) + Send + 'static) {
        *self.on_packet.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(f));
    }

    #[must_use]
    pub fn stats(&self) -> RtcStats {
        self.shared.stats()
    }

    /// Whether ICE and DTLS are up.
    #[must_use]
    pub fn connected(&self) -> bool {
        self.shared.connected()
    }

    /// Asks the other side for a keyframe (PLI).
    pub fn request_keyframe(&self) {
        self.shared.pli_wanted.store(true, Ordering::Relaxed);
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

impl Drop for ViewerSession {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

/// Takes a receiver once; later a closed one.
pub(crate) fn take<T>(slot: &Mutex<Option<Receiver<T>>>) -> Receiver<T> {
    slot.lock().unwrap_or_else(PoisonError::into_inner).take().unwrap_or_else(|| mpsc::sync_channel(0).1)
}
