//! The far side of a [`Caller`](crate::Caller), for tests: it answers, watches, hears and talks.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Instant;

use str0m::RtcConfig;
use str0m::change::SdpOffer;

use crate::codec::{AudioIn, AudioOut, VideoDecoder};
use crate::driver::{self, AUDIO_QUEUE, DECODE_QUEUE, Driver, Inbound, OUTGOING_QUEUE, Shared, TEXTS_IN, TEXTS_OUT, Texts, VideoUnit};
use crate::path::PacketPath;
use crate::viewer::{STATS_INTERVAL, decode, take};
use crate::{AudioChunk, EVENTS_CHANNEL, RtcError, VideoFrame};

/// Answers the offers of a [`Caller`](crate::Caller).
pub struct Answerer;

impl Answerer {
    /// Answers `offer_sdp` and starts the session's threads. Returns the session and the SDP
    /// answer, which carries the path's candidates.
    pub fn answer(path: Box<dyn PacketPath>, offer_sdp: &str) -> Result<(AnswererSession, String), RtcError> {
        let mut rtc = RtcConfig::new()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .clear_codecs()
            .enable_h264(true)
            .enable_opus(true, false)
            .set_stats_interval(Some(STATS_INTERVAL))
            .build(Instant::now());
        for candidate in path.candidates() {
            rtc.add_local_candidate(candidate);
        }
        let offer = SdpOffer::from_sdp_string(offer_sdp).map_err(|_| RtcError::Sdp("the offer is not valid SDP".into()))?;
        let answer = rtc.sdp_api().accept_offer(offer).map_err(|e| RtcError::Sdp(format!("cannot answer the offer: {e}")))?.to_sdp_string();

        let decoder = VideoDecoder::new()?;
        let shared = Shared::new();
        let (out_tx, out_rx) = mpsc::sync_channel(OUTGOING_QUEUE);
        let (units_tx, units_rx) = mpsc::sync_channel::<VideoUnit>(DECODE_QUEUE);
        let (frames_tx, frames_rx) = mpsc::sync_channel::<VideoFrame>(1);
        let (audio_tx, audio_rx) = mpsc::sync_channel::<AudioChunk>(AUDIO_QUEUE);
        let (text_tx, outgoing) = mpsc::sync_channel(TEXTS_OUT);
        let (incoming, text_rx) = mpsc::sync_channel(TEXTS_IN);
        let mut session = AnswererSession {
            shared: Arc::clone(&shared),
            frames: Mutex::new(Some(frames_rx)),
            audio: Mutex::new(Some(audio_rx)),
            audio_out: Mutex::new(AudioOut::new(out_tx)?),
            texts: Mutex::new(Some(text_rx)),
            text_out: text_tx,
            threads: Vec::new(),
        };
        let mut driver = Driver::new("answerer", rtc, path, Arc::clone(&shared), out_rx);
        driver.inbound = Inbound { video: Some(units_tx), audio: Some(AudioIn::new(audio_tx)?), on_packet: None };
        driver.texts = Some(Texts { label: EVENTS_CHANNEL, id: None, outgoing, unsent: None, incoming });
        let decode_shared = Arc::clone(&shared);
        session.threads.push(driver::spawn("skydive-rtc-decode", &shared, move || decode(&units_rx, decoder, &frames_tx, &decode_shared))?);
        session.threads.push(driver::spawn("skydive-rtc-answerer", &shared, move || driver.run())?);
        Ok((session, answer))
    }
}

/// A connected (or connecting) answerer. Dropping it says goodbye and closes it.
pub struct AnswererSession {
    shared: Arc<Shared>,
    frames: Mutex<Option<Receiver<VideoFrame>>>,
    audio: Mutex<Option<Receiver<AudioChunk>>>,
    audio_out: Mutex<AudioOut>,
    texts: Mutex<Option<Receiver<String>>>,
    text_out: SyncSender<String>,
    threads: Vec<JoinHandle<()>>,
}

impl AnswererSession {
    /// The decoded pictures, as [`ViewerSession::frames`](crate::ViewerSession::frames).
    pub fn frames(&self) -> Receiver<VideoFrame> {
        take(&self.frames)
    }

    /// The decoded audio from the caller, as [`CallerSession::audio`](crate::CallerSession::audio).
    pub fn audio(&self) -> Receiver<AudioChunk> {
        take(&self.audio)
    }

    /// Sends 48 kHz mono PCM, in 20 ms Opus frames.
    pub fn push_audio(&self, pcm: &[i16]) {
        self.audio_out.lock().unwrap_or_else(PoisonError::into_inner).push(pcm, self.shared.connected());
    }

    /// Queues `text` for the data channel; it goes once that is open.
    pub fn send_text(&self, text: String) {
        let _ = self.text_out.try_send(text);
    }

    /// The caller's texts; the first call takes the receiver.
    pub fn texts(&self) -> Receiver<String> {
        take(&self.texts)
    }

    /// Asks the caller for a keyframe (PLI).
    pub fn request_keyframe(&self) {
        self.shared.pli_wanted.store(true, Ordering::Relaxed);
    }

    /// Whether ICE and DTLS are up.
    #[must_use]
    pub fn connected(&self) -> bool {
        self.shared.connected()
    }

    /// Whether the data channel is open.
    #[must_use]
    pub fn channel_open(&self) -> bool {
        self.shared.channel_open.load(Ordering::Acquire)
    }

    /// Whether the caller has gone.
    #[must_use]
    pub fn gone(&self) -> bool {
        self.shared.ended.load(Ordering::Acquire)
    }
}

impl Drop for AnswererSession {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}
