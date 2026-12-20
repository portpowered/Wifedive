//! Outbound application payloads at the str0m write boundary.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;

use str0m::format::Codec;
use str0m::media::{Frequency, MediaTime, Mid};

use super::{Driver, HISTORY_IN_CHANNEL, OUTBOUND_TEXT_BYTES, SEND_BUFFER, WireEvent, WireTap};
use crate::timing::{Timing, VideoTiming};
use crate::transport::{CloseReason, Inbound, Outbound, VideoMark};

pub(super) struct DcMessage {
    binary: bool,
    history: bool,
    tag: Option<crate::timing::TextTiming>,
    data: Vec<u8>,
}

/// Data-channel messages waiting for the channel to open or for room: texts go first, history
/// after, each queue in the order it was taken. The core orders history frames only among
/// themselves (core spec 8, O5), and its other guarantees order texts among themselves, so a text
/// may overtake waiting history. Not past `session.close` (O7): once it is taken, it and
/// everything after it wait behind the history, so the wire order from there is the order taken.
#[derive(Default)]
pub(super) struct Pending {
    texts: VecDeque<DcMessage>,
    text_bytes: usize,
    history: VecDeque<DcMessage>,
    history_bytes: usize,
    /// `session.close` was taken.
    closing: bool,
}

impl Pending {
    /// Queues a text: first in line unless the session is closing. Over [`OUTBOUND_TEXT_BYTES`]
    /// of texts waiting, the session ends.
    fn text(&mut self, message: DcMessage) -> Result<(), CloseReason> {
        if self.closing || is_session_close(&message.data) {
            self.closing = true;
            self.later(message);
            return Ok(());
        }
        self.text_bytes = self.text_bytes.saturating_add(message.data.len());
        self.texts.push_back(message);
        if self.text_bytes > OUTBOUND_TEXT_BYTES {
            return Err(CloseReason::OutboundBacklog { capacity: OUTBOUND_TEXT_BYTES, fill: self.text_bytes });
        }
        Ok(())
    }

    /// Queues a message behind the history.
    fn later(&mut self, message: DcMessage) {
        self.history_bytes = self.history_bytes.saturating_add(message.data.len());
        self.history.push_back(message);
    }

    /// The next message to write, and whether it is a text.
    fn front(&self) -> Option<(&DcMessage, bool)> {
        self.texts.front().map(|m| (m, true)).or_else(|| self.history.front().map(|m| (m, false)))
    }

    fn pop(&mut self, text: bool) {
        let (queue, bytes) = if text { (&mut self.texts, &mut self.text_bytes) } else { (&mut self.history, &mut self.history_bytes) };
        if let Some(message) = queue.pop_front() {
            *bytes = bytes.saturating_sub(message.data.len());
        }
    }

    /// Bytes waiting, texts and history.
    fn bytes(&self) -> usize {
        self.text_bytes.saturating_add(self.history_bytes)
    }
}

/// `session.close`, which nothing may follow. Only a short text is parsed for its type.
fn is_session_close(data: &[u8]) -> bool {
    const LONGEST: usize = 256;
    const NEEDLE: &[u8] = b"\"session.close\"";
    data.len() <= LONGEST
        && data.windows(NEEDLE.len()).any(|w| w == NEEDLE)
        && std::str::from_utf8(data).ok().and_then(crate::events::event_type_borrowed).is_some_and(|t| t == "session.close")
}

impl Driver {
    /// Takes one message the caller queued: messages wait for the channel,
    /// media goes out now or is dropped (before DTLS is up). Too many texts waiting end the
    /// session.
    pub(super) fn take(&mut self, message: Outbound) -> Result<(), CloseReason> {
        match message {
            Outbound::Text(text) => {
                self.pending.text(DcMessage { binary: false, history: false, data: text.into_bytes(), tag: None })?;
            }
            Outbound::HistoryText(text) => self.take_history(false, text.into_bytes()),
            Outbound::Binary(bytes) => self.take_history(true, bytes),
            Outbound::ObservedText(text, tag) => {
                self.pending.text(DcMessage { binary: false, history: false, data: text.into_bytes(), tag: Some(tag) })?;
            }
            Outbound::Video { annex_b, rtp_time, mark } => self.write_video(annex_b, rtp_time, mark, None),
            Outbound::ObservedVideo { annex_b, rtp_time, mark, timing } => self.write_video(annex_b, rtp_time, mark, Some(timing)),
            Outbound::Audio { opus, rtp_time, pcm } => {
                let sent = self.write_media(self.audio_mid, Codec::Opus, Frequency::FORTY_EIGHT_KHZ, rtp_time, opus, |tap, data| {
                    tap(WireEvent::Audio { incoming: false, rtp_time, data, pcm: pcm.as_ref() });
                });
                if sent.is_some() {
                    self.count(|s| s.audio_packets_sent += 1);
                }
            }
        }
        Ok(())
    }

    fn take_history(&mut self, binary: bool, bytes: Vec<u8>) {
        self.history_taken = self.history_taken.wrapping_add(1);
        self.report_due = true;
        self.pending.later(DcMessage { binary, history: true, data: bytes, tag: None });
    }

    /// Writes waiting messages while the channel takes them: texts first, then history while the
    /// channel buffers less than [`HISTORY_IN_CHANNEL`].
    pub(super) fn write_messages(&mut self) -> Result<(), String> {
        if !self.channel_open || !self.connected {
            return Ok(());
        }
        let Some(id) = self.channel else { return Ok(()) };
        #[cfg(feature = "test-util")]
        if self.hold_channel.as_ref().is_some_and(|hold| hold.load(std::sync::atomic::Ordering::Acquire)) {
            return Ok(());
        }
        while let Some((message, text)) = self.pending.front() {
            let Some(mut channel) = self.rtc.channel(id) else { return Ok(()) };
            if !text && channel.buffered_amount() >= HISTORY_IN_CHANNEL {
                return Ok(()); // the rest when the channel drains
            }
            match channel.write(message.binary, &message.data) {
                Ok(true) => {
                    if let Some(tag) = message.tag {
                        self.observe(Timing::TextWritten { tag, at: Instant::now() });
                    }
                    if let Some(tap) = &self.tap {
                        tap(WireEvent::Message { incoming: false, binary: message.binary, data: &message.data });
                    }
                    self.report_due |= message.history;
                    self.pending.pop(text);
                    self.count(|s| s.messages_sent += 1);
                }
                Ok(false) => return Ok(()), // no room in SCTP yet
                Err(e) => return Err(format!("data channel write: {e}")),
            }
        }
        Ok(())
    }

    /// Reports the send buffer's room when due (after the writes, so `free` is what is left).
    /// One report waits for the caller at a time: a newer one replaces it.
    pub(super) fn report_buffered(&mut self) {
        if !self.report_due || !self.channel_open || !self.connected {
            return;
        }
        let Some(mut channel) = self.channel.and_then(|id| self.rtc.channel(id)) else { return };
        let buffered = channel.buffered_amount();
        let free = u32::try_from(SEND_BUFFER.saturating_sub(buffered.saturating_add(self.pending.bytes()))).unwrap_or(u32::MAX);
        self.report_due = false;
        self.backlog.report(Inbound::Buffered { free, taken: self.history_taken });
    }

    fn write_video(&mut self, annex_b: Vec<u8>, rtp_time: u64, mark: Option<VideoMark>, timing: Option<VideoTiming>) {
        let sent = self.write_media(self.video_mid, Codec::H264, Frequency::NINETY_KHZ, rtp_time, annex_b, |tap, data| {
            if let Some(mark) = mark {
                tap(WireEvent::Video { rtp_time, mark, timing, data });
            }
        });
        #[cfg(feature = "test-util")]
        if sent.is_some()
            && let Some(note) = self.video_written
        {
            note(rtp_time);
        }
        if let (Some(at), Some(tag)) = (sent, timing) {
            if let (Some(request), Some(mark)) = (tag.inspect_for, mark)
                && mark.inspect
                && tag.inspect_size.is_some()
            {
                self.backlog.push_back(Inbound::InspectWritten { request, capture: mark.ntp_ms, at });
            }
            self.observe(Timing::VideoWritten { tag, at });
        }
        self.count(|s| if sent.is_some() { s.video_frames_sent += 1 } else { s.video_frames_dropped += 1 });
    }

    fn write_media(
        &mut self,
        mid: Option<Mid>,
        codec: Codec,
        clock: Frequency,
        rtp_time: u64,
        data: Vec<u8>,
        event: impl FnOnce(&WireTap, &Arc<[u8]>),
    ) -> Option<Instant> {
        let mid = mid.filter(|_| self.connected)?;
        let writer = self.rtc.writer(mid)?;
        let pt = writer.payload_params().find(|p| p.spec().codec == codec).map(str0m::format::PayloadParams::pt)?;
        // A negotiated payload type is seven bits. str0m rejects this test type in write().
        #[cfg(feature = "test-util")]
        let pt = if self.reject_media_writes.is_some() { str0m::media::Pt::from(u8::MAX) } else { pt };
        let data: Arc<[u8]> = data.into();
        if writer.write(pt, Instant::now(), MediaTime::new(rtp_time, clock), data.clone()).is_err() {
            #[cfg(feature = "test-util")]
            if let Some(rejected) = &self.reject_media_writes {
                rejected.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            return None;
        }
        let written = Instant::now();
        if let Some(tap) = &self.tap {
            event(tap, &data);
        }
        Some(written)
    }
}
