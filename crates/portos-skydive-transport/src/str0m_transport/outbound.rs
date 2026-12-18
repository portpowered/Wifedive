//! Outbound application payloads at the str0m write boundary.

use std::sync::Arc;
use std::time::Instant;

use str0m::format::Codec;
use str0m::media::{Frequency, MediaTime, Mid};

use super::{Driver, SEND_BUFFER, WireEvent, WireTap};
use crate::timing::{Timing, VideoTiming};
use crate::transport::{Inbound, Outbound, VideoMark};

pub(super) struct DcMessage {
    binary: bool,
    history: bool,
    tag: Option<crate::timing::TextTiming>,
    data: Vec<u8>,
}

impl Driver {
    /// Takes one message the caller queued: messages wait for the channel,
    /// media goes out now or is dropped (before DTLS is up).
    pub(super) fn take(&mut self, message: Outbound) {
        match message {
            Outbound::Text(text) => {
                self.pending_messages.push_back(DcMessage { binary: false, history: false, data: text.into_bytes(), tag: None });
            }
            Outbound::HistoryText(text) => self.take_history(false, text.into_bytes()),
            Outbound::Binary(bytes) => self.take_history(true, bytes),
            Outbound::ObservedText(text, tag) => {
                self.pending_messages.push_back(DcMessage { binary: false, history: false, data: text.into_bytes(), tag: Some(tag) });
            }
            Outbound::Video { annex_b, rtp_time, mark } => self.write_video(annex_b, rtp_time, mark, None),
            Outbound::ObservedVideo { annex_b, rtp_time, mark, timing } => self.write_video(annex_b, rtp_time, mark, Some(timing)),
            Outbound::Audio { opus, rtp_time, pcm } => {
                let sent = self.write_media(self.audio_mid, Codec::Opus, Frequency::FORTY_EIGHT_KHZ, rtp_time, opus, |tap, data| {
                    tap(WireEvent::Audio { incoming: false, rtp_time, data, pcm: &pcm });
                });
                if sent.is_some() {
                    self.count(|s| s.audio_packets_sent += 1);
                }
            }
        }
    }

    fn take_history(&mut self, binary: bool, bytes: Vec<u8>) {
        self.history_taken = self.history_taken.wrapping_add(1);
        self.report_due = true;
        self.pending_messages.push_back(DcMessage { binary, history: true, data: bytes, tag: None });
    }

    pub(super) fn write_messages(&mut self) -> Result<(), String> {
        if !self.channel_open || !self.connected {
            return Ok(());
        }
        let Some(id) = self.channel else { return Ok(()) };
        while let Some(message) = self.pending_messages.front() {
            let Some(mut channel) = self.rtc.channel(id) else { return Ok(()) };
            match channel.write(message.binary, &message.data) {
                Ok(true) => {
                    if let Some(tag) = message.tag {
                        self.observe(Timing::TextWritten { tag, at: Instant::now() });
                    }
                    if let Some(tap) = &self.tap {
                        tap(WireEvent::Message { incoming: false, binary: message.binary, data: &message.data });
                    }
                    self.report_due |= message.history;
                    self.pending_messages.pop_front();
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
        let waiting: usize = self.pending_messages.iter().map(|message| message.data.len()).sum();
        let free = u32::try_from(SEND_BUFFER.saturating_sub(buffered.saturating_add(waiting))).unwrap_or(u32::MAX);
        self.report_due = false;
        let report = Inbound::Buffered { free, taken: self.history_taken };
        match self.backlog.back_mut() {
            Some(last @ Inbound::Buffered { .. }) => *last = report,
            _ => self.backlog.push_back(report),
        }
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
        event: impl FnOnce(&WireTap, &[u8]),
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
