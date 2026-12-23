//! The speaker: a WASAPI render stream on a device thread, fed from the
//! down lane's play queue (48 kHz mono, resampled and copied to every
//! channel). Each attempt opens the endpoint as it is then.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use windows::Win32::Media::Audio::{IAudioRenderClient, eRender};

use super::watch::watch;
use super::{Com, Stream, WAIT_MS, endpoint, os};
use portos_skydive_audio::backend::PlayQueue;
use portos_skydive_audio::backend::{Attempt, DeviceEvents, Flow, Open, Opened, Supervisor};
use portos_skydive_audio::backend::{Ready, failed};
use portos_skydive_audio::resample::Linear;
use portos_skydive_audio::{AudioError, RATE};

/// Which speaker, and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeakerConfig {
    /// The render endpoint's id; `None` for the default communications
    /// speaker, followed when Windows switches it.
    pub endpoint: Option<String>,
    /// Open in the communications category (as the microphone is).
    pub communications: bool,
}

impl Default for SpeakerConfig {
    fn default() -> Self {
        Self { endpoint: None, communications: true }
    }
}

/// The speaker `config` names, kept open by a supervisor; it plays from
/// `queue`. Waits until `deadline` at most for device notifications.
pub(crate) fn speaker(config: SpeakerConfig, queue: Arc<PlayQueue>, deadline: Instant) -> Supervisor<()> {
    let events = Arc::new(DeviceEvents::default());
    let watcher = watch(events.clone(), deadline);
    let follow_default = config.endpoint.is_none();
    let open: Open<()> = Box::new(move || {
        let (config, queue) = (config.clone(), queue.clone());
        Attempt::start("skydive-speaker", move |stop, ready| run(&config, &queue, stop, ready))
    });
    Supervisor::new(Flow::Render, follow_default, events, watcher, open)
}

/// One attempt: open, report, play until stopped or the device fails.
fn run(config: &SpeakerConfig, queue: &PlayQueue, stop: &AtomicBool, ready: &Ready<Opened<()>>) -> Result<(), AudioError> {
    let com = Com::init().map_err(|e| failed(ready, e))?;
    let (stream, render, opened) = open(config).map_err(|e| failed(ready, e))?;
    let _ = ready.send(Ok(opened));
    let result = pump(&stream, &render, queue, stop);
    drop((render, stream));
    drop(com);
    result
}

fn open(config: &SpeakerConfig) -> Result<(Stream, IAudioRenderClient, Opened<()>), AudioError> {
    let endpoint = endpoint(eRender, config.endpoint.as_deref())?;
    let stream = Stream::open(&endpoint.device, config.communications)?;
    // SAFETY: plain call on an initialised client.
    let render: IAudioRenderClient = unsafe { stream.client.GetService() }.map_err(os("IAudioClient::GetService(render)"))?;
    stream.start()?;
    Ok((stream, render, Opened { id: endpoint.id, name: endpoint.name, aec: None, report: () }))
}

/// Keeps the device buffer full from the queue until `stop`.
fn pump(stream: &Stream, render: &IAudioRenderClient, queue: &PlayQueue, stop: &AtomicBool) -> Result<(), AudioError> {
    let channels = usize::from(stream.channels);
    let device_rate = stream.rate as usize;
    let mut resampler = Linear::new(RATE, stream.rate);
    let mut ready: VecDeque<f32> = VecDeque::new();
    while !stop.load(Ordering::Relaxed) {
        stream.event.wait(WAIT_MS);
        // SAFETY: plain call on a started client.
        let padding = unsafe { stream.client.GetCurrentPadding() }.map_err(os("IAudioClient::GetCurrentPadding"))?;
        let free = stream.buffer_frames.saturating_sub(padding);
        if free == 0 {
            continue;
        }
        let need = (free as usize).saturating_sub(ready.len());
        // 48 kHz samples for `need` device frames, rounded up.
        let want = (need * RATE as usize).div_ceil(device_rate.max(1));
        let held = ready.len();
        if queue.pop(want, |x| resampler.push(x, |y| ready.push_back(y))).flushed {
            // A clear (barge-in) came: what was resampled before it goes too.
            ready.drain(..held);
        }
        fill(render, free, channels, &mut ready)?;
    }
    Ok(())
}

/// Writes `frames` device frames: each sample from `ready` (silence when it
/// runs out) on every channel.
fn fill(render: &IAudioRenderClient, frames: u32, channels: usize, ready: &mut VecDeque<f32>) -> Result<(), AudioError> {
    // SAFETY: `frames` is at most the free space the client reported; released below.
    let data = unsafe { render.GetBuffer(frames) }.map_err(os("IAudioRenderClient::GetBuffer"))?;
    if !data.is_null() {
        // SAFETY: `GetBuffer` gave room for `frames` frames of `channels` 32-bit floats
        // at `data`, ours until `ReleaseBuffer`; written as bytes, so alignment does not matter.
        let bytes = unsafe { std::slice::from_raw_parts_mut(data, frames as usize * channels * 4) };
        for frame in bytes.chunks_exact_mut(channels * 4) {
            let y = ready.pop_front().unwrap_or(0.0).to_le_bytes();
            for sample in frame.as_chunks_mut::<4>().0 {
                *sample = y;
            }
        }
    }
    // SAFETY: releases exactly the frames `GetBuffer` gave; `bytes` is no longer used.
    unsafe { render.ReleaseBuffer(frames, 0) }.map_err(os("IAudioRenderClient::ReleaseBuffer"))
}
