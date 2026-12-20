//! The audio thread's work once its lanes are open (Windows, macOS and Linux: libopus).

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, SyncSender};

#[cfg(windows)]
use portos_skydive_audio::{AudioCounters, AudioError, StartWait};
use portos_skydive_audio::{AudioDown, AudioUp, DeviceStatus, LevelReader};
use portos_skydive_transport::transport::Outbound;

use super::{AudioCtx, AudioView, TICK_NS, rtp_at, state_code, what};

/// The lanes, as an [`AudioStart`](super::AudioStart) opens them. `down` is `None` for a call
/// that only listens (the model has no voice): the server's packets are then thrown away.
pub struct AudioLanes {
    pub up: AudioUp,
    pub down: Option<AudioDown>,
}

/// The system's microphone and speaker: by default the default communications devices, followed
/// as Windows switches them, the microphone with the OS echo cancellation pointed at the speaker.
#[cfg(windows)]
#[derive(Debug, Clone, Default)]
pub struct SystemAudio {
    pub microphone: portos_skydive_audio::MicConfig,
    pub speaker: portos_skydive_audio::SpeakerConfig,
}

#[cfg(windows)]
impl super::AudioStart for SystemAudio {
    fn open(self: Box<Self>, counters: Arc<AudioCounters>, wait: &StartWait) -> Result<AudioLanes, AudioError> {
        // The speaker first: it is the microphone's echo reference. One wait for the two.
        let down = AudioDown::speaker_within(self.speaker, counters.clone(), wait)?;
        let up = AudioUp::microphone_within(self.microphone, counters, wait)?;
        Ok(AudioLanes { up, down: Some(down) })
    }
}

/// Sends one packet; whether the link took it (full or gone: the up lane counts it dropped).
fn send(link: &SyncSender<Outbound>, opus: &[u8], rtp_time: u64, pcm: Option<&[f32]>) -> bool {
    link.try_send(Outbound::Audio { opus: opus.to_vec(), rtp_time, pcm: pcm.map(std::sync::Arc::from) }).is_ok()
}

/// The audio thread with its lanes open.
pub(super) struct Running {
    lanes: AudioLanes,
    ctx: AudioCtx,
    view: Arc<AudioView>,
    /// The up and down levels.
    levels: [LevelReader; 2],
    /// Added to the up lane's RTP time: set when the transport connects (RTP 0 is the session
    /// clock's origin).
    base: Option<u64>,
    /// The up lane still runs (its source or encoder has not failed).
    up_live: bool,
    speech: crate::latency::Speech,
}

impl Running {
    pub(super) fn new(lanes: AudioLanes, ctx: AudioCtx, view: Arc<AudioView>) -> Self {
        let levels = [lanes.up.level(), lanes.down.as_ref().map_or_else(LevelReader::default, AudioDown::level)];
        view.opened.store(true, Ordering::Release);
        Self { lanes, ctx, view, levels, base: None, up_live: true, speech: crate::latency::Speech::default() }
    }

    /// Every [`TICK_NS`] until the session stops the lane; never catches up in a burst.
    pub(super) fn run(mut self, inbox: &Receiver<Vec<u8>>) {
        let mut next = self.ctx.time.now();
        while !self.ctx.stop.load(Ordering::Acquire) {
            self.tick(inbox);
            self.publish();
            let now = self.ctx.time.now();
            next = next.saturating_add_ns(TICK_NS);
            if next.as_ns() < now.as_ns() {
                next = now;
            }
            self.ctx.time.sleep_until(next);
        }
        let c = self.view.counters.snapshot();
        tracing::info!(
            "skydive audio ended: {} sent, {} dropped up, {} received, {} rendered, {} dropped down, {} not played (no speaker), {} behind",
            c.sent,
            c.dropped_up,
            c.received,
            c.rendered,
            c.dropped_down,
            c.dropped_no_device,
            self.view.inbox_dropped.load(Ordering::Relaxed),
        );
    }

    fn tick(&mut self, inbox: &Receiver<Vec<u8>>) {
        if !self.ctx.signals.connected.load(Ordering::Acquire) {
            // Nothing can be sent yet: what was captured goes.
            if self.up_live {
                self.lanes.up.discard();
            }
            if let Some(down) = &mut self.lanes.down {
                down.poll();
            }
            return;
        }
        if self.up_live {
            self.send_up();
        }
        while let Ok(opus) = inbox.try_recv() {
            // No down lane: the call only listens, and what the server sends goes nowhere.
            match &mut self.lanes.down {
                Some(down) => {
                    down.push(&opus);
                }
                None => {
                    self.view.unheard.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        if let Some(down) = &mut self.lanes.down {
            down.poll();
        }
    }

    /// Every whole 20 ms frame captured since the last tick, to the link.
    fn send_up(&mut self) {
        let (clock, time, up) = (&self.ctx.clock, &self.ctx.time, &self.lanes.up);
        let base = *self.base.get_or_insert_with(|| rtp_at(clock, time.now()).saturating_sub(up.next_rtp_time()));
        let link = &self.ctx.link;
        let recording = &self.ctx.recording;
        if let Err(e) = self.lanes.up.poll_anchored(&mut |p, pcm, anchors| {
            let rtp_time = base.saturating_add(p.rtp_time);
            if let Some(tx) = &self.ctx.speech {
                let fallback =
                    clock.core.mono0.0 + rtp_time.saturating_mul(portos_skydive_audio::NS_PER_S) / u64::from(portos_skydive_audio::RATE);
                self.speech.pcm(p.rtp_time, fallback, pcm, anchors, |e| tx.observe(e));
            }
            send(link, p.opus, rtp_time, recording.as_ref().filter(|tap| tap.recording()).map(|_| pcm))
        }) {
            self.up_live = false;
            self.view.up_stopped.store(true, Ordering::Release);
            tracing::warn!("skydive audio: the up lane stopped: {}", what(&e));
        }
    }

    /// Device states and levels, for [`AudioView`].
    fn publish(&mut self) {
        let mic = self.lanes.up.device_changes();
        note("microphone", &mic, &self.view.microphone);
        if let Some(down) = &mut self.lanes.down {
            let speaker = down.device_changes();
            note("speaker", &speaker, &self.view.speaker);
        }
        for (i, level) in self.levels.iter().enumerate() {
            self.view.levels[i].store(level.get().to_bits(), Ordering::Relaxed);
            self.view.level_updates[i].store(level.updates(), Ordering::Relaxed);
        }
    }
}

/// Publishes a lane's state changes and logs each (the state only: never the device's name or id).
fn note(lane: &str, changes: &[DeviceStatus], cell: &std::sync::atomic::AtomicU8) {
    for change in changes {
        cell.store(state_code(Some(change.state)), Ordering::Relaxed);
        tracing::info!("skydive audio: the {lane} is {:?}", change.state);
    }
}
