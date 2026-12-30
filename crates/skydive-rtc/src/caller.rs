//! The caller: offers a call to a service with a model that watches, listens and talks.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use str0m::change::{SdpAnswer, SdpPendingOffer};
use str0m::channel::ChannelId;
use str0m::media::{Direction, MediaKind as StrKind, Mid};
use str0m::{Rtc, RtcConfig};

use crate::codec::{AudioIn, AudioOut, VideoEncoder};
use crate::driver::{self, AUDIO_QUEUE, Driver, Inbound, OUTGOING_QUEUE, Shared, TEXTS_IN, TEXTS_OUT, Texts};
use crate::path::PacketPath;
use crate::streamer::{FrameSlot, RawFrame, encode};
use crate::viewer::{STATS_INTERVAL, take};
use crate::{AudioChunk, RtcError};

/// The label of the call's data channel.
pub const EVENTS_CHANNEL: &str = "oai-events";
/// The least time between two pictures sent. A model samples what it is sent, and a doorbell's
/// scene changes slowly.
const PICTURE_EVERY: Duration = Duration::from_millis(125);
/// The rate the encoder plans for: 1 / [`PICTURE_EVERY`].
const PICTURE_RATE: f32 = 8.0;
/// How many packets of sound are kept back until the one before them comes: 60 ms.
const REORDERED: usize = 3;
/// The video's bitrate.
const PICTURE_BITRATE: u32 = 1_000_000;
/// The most 16-pixel blocks in a picture: what H.264 level 3.1, which is offered, allows (1280×720).
const MOST_BLOCKS: u64 = 3600;

/// A caller that has made its offer and waits for the answer.
pub struct Caller {
    rtc: Rtc,
    path: Box<dyn PacketPath>,
    pending: SdpPendingOffer,
    audio: Mid,
    video: Mid,
    channel: ChannelId,
}

impl Caller {
    /// Makes the offer: Opus audio both ways, H.264 video to send and the reliable, ordered data
    /// channel [`EVENTS_CHANNEL`], with all of the path's candidates. Returns the caller and the
    /// SDP offer.
    pub fn offer(path: Box<dyn PacketPath>) -> Result<(Caller, String), RtcError> {
        let mut rtc = RtcConfig::new()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .clear_codecs()
            .enable_h264(true)
            .enable_opus(true, false)
            .set_stats_interval(Some(STATS_INTERVAL))
            // The default of 15 holds the sound back for 300 ms at each lost packet.
            .set_reordering_size_audio(REORDERED)
            .build(Instant::now());
        let candidates = path.candidates();
        if candidates.is_empty() {
            return Err(RtcError::Sdp("the packet path has no ICE candidate".into()));
        }
        for candidate in candidates {
            rtc.add_local_candidate(candidate);
        }
        let mut api = rtc.sdp_api();
        let audio = api.add_media(StrKind::Audio, Direction::SendRecv, Some("caller".into()), Some("microphone".into()), None);
        let video = api.add_media(StrKind::Video, Direction::SendOnly, Some("caller".into()), Some("camera".into()), None);
        let channel = api.add_channel(EVENTS_CHANNEL.into());
        let (offer, pending) = api.apply().ok_or_else(|| RtcError::Sdp("str0m made no offer".into()))?;
        Ok((Caller { rtc, path, pending, audio, video, channel }, offer.to_sdp_string()))
    }

    /// Applies the answer and starts the session's threads (`skydive-rtc-caller` and
    /// `skydive-rtc-encode`).
    pub fn accept(self, answer_sdp: &str) -> Result<CallerSession, RtcError> {
        let Caller { mut rtc, path, pending, audio, video, channel } = self;
        // The parse error would quote the SDP: leave it out.
        let answer = SdpAnswer::from_sdp_string(answer_sdp).map_err(|_| RtcError::Sdp("the answer is not valid SDP".into()))?;
        rtc.sdp_api().accept_answer(pending, answer).map_err(|e| RtcError::Sdp(format!("cannot apply the answer: {e}")))?;

        let encoder = VideoEncoder::planned(PICTURE_BITRATE, PICTURE_RATE)?;
        let shared = Shared::new();
        let (out_tx, out_rx) = mpsc::sync_channel(OUTGOING_QUEUE);
        let (audio_tx, audio_rx) = mpsc::sync_channel::<AudioChunk>(AUDIO_QUEUE);
        let (text_tx, outgoing) = mpsc::sync_channel(TEXTS_OUT);
        let (incoming, text_rx) = mpsc::sync_channel(TEXTS_IN);
        let slot = Arc::new(FrameSlot::default());
        let mut session = CallerSession {
            shared: Arc::clone(&shared),
            slot: Arc::clone(&slot),
            audio: Mutex::new(Some(audio_rx)),
            audio_out: Mutex::new(AudioOut::new(out_tx.clone())?),
            texts: Mutex::new(Some(text_rx)),
            text_out: text_tx,
            threads: Vec::new(),
        };
        let mut driver = Driver::new("caller", rtc, path, Arc::clone(&shared), out_rx);
        driver.audio_mid = Some(audio);
        driver.video_mid = Some(video);
        driver.inbound = Inbound { video: None, audio: Some(AudioIn::new(audio_tx)?), on_packet: None };
        driver.texts = Some(Texts { label: EVENTS_CHANNEL, id: Some(channel), outgoing, unsent: None, incoming });
        let encode_shared = Arc::clone(&shared);
        // On failure the session drops here, which stops and joins what did start.
        session.threads.push(driver::spawn("skydive-rtc-encode", &shared, move || {
            encode(&slot, encoder, &encode_shared, &out_tx, Some(PICTURE_EVERY));
        })?);
        session.threads.push(driver::spawn("skydive-rtc-caller", &shared, move || driver.run())?);
        Ok(session)
    }
}

/// A connected (or connecting) caller. Dropping it closes it.
pub struct CallerSession {
    shared: Arc<Shared>,
    slot: Arc<FrameSlot>,
    audio: Mutex<Option<Receiver<AudioChunk>>>,
    audio_out: Mutex<AudioOut>,
    texts: Mutex<Option<Receiver<String>>>,
    text_out: SyncSender<String>,
    threads: Vec<JoinHandle<()>>,
}

impl CallerSession {
    /// Sends a picture of `width * height` RGBA pixels (row by row, no padding). Up to eight a
    /// second go out, always the newest; one larger than 1280×720 pixels goes out smaller. The last
    /// one is kept for the start of the session and for a keyframe that the other side asks for, so
    /// a picture that doesn't change need not be pushed again. A buffer shorter than the size says
    /// is dropped.
    pub fn push_frame(&self, rgba: Vec<u8>, width: u32, height: u32) {
        let (rgba, width, height) = fitted(rgba, width, height);
        self.slot.put(RawFrame { rgba, width, height, at: Instant::now() });
    }

    /// Sends 48 kHz mono PCM, in 20 ms Opus frames (a remainder waits for the next call).
    /// Dropped before the session is connected.
    pub fn push_audio(&self, pcm: &[i16]) {
        self.audio_out.lock().unwrap_or_else(PoisonError::into_inner).push(pcm, self.shared.connected());
    }

    /// The decoded audio from the other side: 48 kHz mono, 20 ms chunks, dropped when a second
    /// is waiting. The first call takes the receiver; later calls get one that is already closed.
    pub fn audio(&self) -> Receiver<AudioChunk> {
        take(&self.audio)
    }

    /// Sends `text` on the data channel, after those sent before it. A session that is
    /// closed goes on until the other side has them all, for a second and a half at most.
    ///
    /// # Errors
    /// [`RtcError::Closed`] while the channel isn't open, [`RtcError::Io`] (`WouldBlock`) when too
    /// many wait.
    pub fn send_text(&self, text: String) -> Result<(), RtcError> {
        if !self.channel_open() {
            return Err(RtcError::Closed);
        }
        self.text_out.try_send(text).map_err(|e| match e {
            TrySendError::Full(_) => RtcError::Io(std::io::ErrorKind::WouldBlock.into()),
            TrySendError::Disconnected(_) => RtcError::Closed,
        })
    }

    /// The texts from the data channel, in order; those that came before the end can still be read
    /// after it. The first call takes the receiver; later calls get one that is already closed. Read
    /// it: the session ends when a thousand wait.
    pub fn texts(&self) -> Receiver<String> {
        take(&self.texts)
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

    /// Whether the session is over by itself: the other side went away, never came or the path
    /// failed. It doesn't come back.
    #[must_use]
    pub fn gone(&self) -> bool {
        self.shared.ended.load(Ordering::Acquire)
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

impl Drop for CallerSession {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.slot.close();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

/// The picture as it is, or scaled (nearest pixel, whole blocks) to at most [`MOST_BLOCKS`].
fn fitted(rgba: Vec<u8>, width: u32, height: u32) -> (Vec<u8>, u32, u32) {
    let (w, h) = (u64::from(width), u64::from(height));
    if w.div_ceil(16) * h.div_ceil(16) <= MOST_BLOCKS || (rgba.len() as u64) < w.saturating_mul(h).saturating_mul(4) {
        return (rgba, width, height);
    }
    // The most blocks across with which the height, in proportion, still fits.
    let across = (MOST_BLOCKS * w / h).isqrt().clamp(1, MOST_BLOCKS);
    let down = (across * h / w).clamp(1, MOST_BLOCKS / across);
    let (to_w, to_h) = (across * 16, down * 16);
    let mut out = Vec::with_capacity(usize::try_from(to_w * to_h * 4).unwrap_or(0));
    for y in 0..to_h {
        for x in 0..to_w {
            // Within the buffer, whose length was checked.
            #[allow(clippy::cast_possible_truncation)]
            let from = ((y * h / to_h * w + x * w / to_w) * 4) as usize;
            out.extend_from_slice(&rgba[from..from + 4]);
        }
    }
    #[allow(clippy::cast_possible_truncation)]
    let size = (to_w as u32, to_h as u32);
    (out, size.0, size.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_picture_beyond_the_level_is_scaled_and_keeps_its_shape() {
        let size = |w: u32, h: u32| {
            let (rgba, to_w, to_h) = fitted(vec![7; (w * h * 4) as usize], w, h);
            assert_eq!(rgba.len(), (to_w * to_h * 4) as usize);
            (to_w, to_h)
        };
        assert_eq!(size(1280, 720), (1280, 720));
        assert_eq!(size(641, 361), (641, 361));
        assert_eq!(size(1920, 1080), (1280, 720));
        assert_eq!(size(1440, 1440), (960, 960));
        assert_eq!(size(1080, 1920), (720, 1280));
        assert!(size(60_000, 17).0 <= 57_600);
        assert_eq!(fitted(vec![0; 8], 5000, 5000).1, 5000, "a short buffer is left for the encoder to refuse");
    }
}
