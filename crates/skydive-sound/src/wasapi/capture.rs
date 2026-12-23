//! The microphone: a WASAPI capture stream on a device thread, converted to
//! 48 kHz mono into the up lane's queue. Each attempt opens the endpoint as
//! it is then and sets up its echo cancellation again.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, IAudioCaptureClient,
    IAudioClient2, IMMDevice, eCapture, eRender,
};
use windows::Win32::System::Com::CLSCTX_ALL;

use super::watch::watch;
use super::{Com, Stream, WAIT_MS, aec, endpoint, os};
use portos_skydive_audio::backend::{Attempt, DeviceEvents, Flow, Open, Opened, Supervisor};
use portos_skydive_audio::backend::{CaptureQueue, Ready, failed};
use portos_skydive_audio::resample::ToMono48k;
use portos_skydive_audio::{AudioError, MicReport};

/// Which microphone, and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicConfig {
    /// The capture endpoint's id; `None` for the default communications
    /// microphone, followed when Windows switches it.
    pub endpoint: Option<String>,
    /// Open in the communications category, where Windows cancels echo.
    /// `false` (tests only) opens a plain stream, for comparison.
    pub echo_cancellation: bool,
    /// The speaker endpoint the echo canceller takes as its reference.
    /// `None` (the usual case: the down lane plays on the default
    /// communications speaker) follows that default, pointed again whenever
    /// Windows switches it.
    pub echo_reference: Option<String>,
}

impl Default for MicConfig {
    fn default() -> Self {
        Self { endpoint: None, echo_cancellation: true, echo_reference: None }
    }
}

/// The microphone `config` names, kept open by a supervisor; it captures
/// into `queue`. Waits until `deadline` at most for device notifications.
pub(crate) fn microphone(config: MicConfig, queue: Arc<CaptureQueue>, deadline: Instant) -> Supervisor<MicReport> {
    let events = Arc::new(DeviceEvents::default());
    let watcher = watch(events.clone(), deadline);
    let follow_default = config.endpoint.is_none();
    let shared = events.clone();
    let open: Open<MicReport> = Box::new(move || {
        let (config, queue, events) = (config.clone(), queue.clone(), shared.clone());
        Attempt::start("skydive-mic", move |stop, ready| run(&config, &queue, &events, stop, ready))
    });
    Supervisor::new(Flow::Capture, follow_default, events, watcher, open)
}

/// One attempt: open, report, capture until stopped or the device fails.
fn run(
    config: &MicConfig,
    queue: &CaptureQueue,
    events: &DeviceEvents,
    stop: &AtomicBool,
    ready: &Ready<Opened<MicReport>>,
) -> Result<(), AudioError> {
    let com = Com::init().map_err(|e| failed(ready, e))?;
    let (stream, capture, opened, reference) = open(config).map_err(|e| failed(ready, e))?;
    queue.set_reference(opened.report.echo.reference_set);
    // A reference the caller did not fix follows the default speaker.
    let follows = (config.echo_cancellation && config.echo_reference.is_none()).then_some(events);
    let mut follow = Follow::new(follows, reference, opened.report.echo.reference_set);
    let _ = ready.send(Ok(opened));
    let result = pump(&stream, &capture, queue, stop, &mut |client| {
        follow.wake(queue, Instant::now(), |id| aec::point_reference(client, id));
    });
    drop((capture, stream));
    drop(com);
    result
}

/// How long after a failed `SetEchoCancellationRenderEndpoint` to try again.
const REFERENCE_RETRY: Duration = Duration::from_secs(1);

/// Keeps the echo reference pointed: at the speaker the caller fixed, or
/// following the default communications speaker (`events`). Looks at the
/// device notifications on every wake (an atomic load) and reads the
/// default (a lock and a string) only when they changed; a failed point is
/// tried again every [`REFERENCE_RETRY`].
struct Follow<'a> {
    events: Option<&'a DeviceEvents>,
    /// `events.changes()` when last looked at.
    seen: u64,
    /// The speaker the reference should point at.
    target: Option<String>,
    /// When to point it again: it is not pointed at `target` yet.
    retry_at: Option<Instant>,
}

impl<'a> Follow<'a> {
    /// From the reference `open` tried to set (`pointed`: it took).
    fn new(events: Option<&'a DeviceEvents>, target: Option<String>, pointed: bool) -> Self {
        let retry_at = (target.is_some() && !pointed).then(|| Instant::now() + REFERENCE_RETRY);
        Self { events, seen: events.map_or(0, DeviceEvents::changes), target, retry_at }
    }

    /// Looks for a new default speaker and points the reference at it when due (`point`: the
    /// `SetEchoCancellationRenderEndpoint` call; whether it took).
    fn wake(&mut self, queue: &CaptureQueue, now: Instant, point: impl FnOnce(&str) -> bool) {
        if let Some(events) = self.events
            && events.changes() != self.seen
        {
            self.seen = events.changes();
            let default = events.default_id(Flow::Render);
            if default.is_some() && default != self.target {
                // Windows switched the default speaker: point at it now.
                self.target = default;
                self.retry_at = Some(now);
            }
        }
        let (Some(id), Some(at)) = (self.target.as_deref(), self.retry_at) else { return };
        if now < at {
            return;
        }
        let pointed = point(id);
        queue.set_reference(pointed);
        self.retry_at = (!pointed).then(|| now + REFERENCE_RETRY);
    }
}

/// Opens and starts the stream; also returns the echo reference it set.
fn open(config: &MicConfig) -> Result<(Stream, IAudioCaptureClient, Opened<MicReport>, Option<String>), AudioError> {
    let endpoint = endpoint(eCapture, config.endpoint.as_deref())?;
    let stream = Stream::open(&endpoint.device, config.echo_cancellation)?;
    // The reference asked for, else the default communications speaker as it is now.
    let reference = if config.echo_cancellation {
        config.echo_reference.clone().or_else(|| super::endpoint(eRender, None).ok().map(|e| e.id))
    } else {
        None
    };
    let echo = aec::probe(&stream.client, config.echo_cancellation, reference.as_deref());
    // SAFETY: plain call on an initialised client.
    let capture: IAudioCaptureClient = unsafe { stream.client.GetService() }.map_err(os("IAudioClient::GetService(capture)"))?;
    stream.start()?;
    let muted = muted(&endpoint.device);
    let report = MicReport {
        endpoint_id: endpoint.id.clone(),
        name: endpoint.name.clone(),
        device_format: (stream.rate, stream.channels),
        muted,
        echo,
    };
    let opened = Opened { id: endpoint.id, name: endpoint.name, aec: Some(report.echo.effect), report };
    Ok((stream, capture, opened, reference))
}

/// Whether the endpoint is muted in Windows.
fn muted(device: &IMMDevice) -> Option<bool> {
    // SAFETY: plain COM activation on an initialised thread.
    let volume: IAudioEndpointVolume = unsafe { device.Activate(CLSCTX_ALL, None) }.ok()?;
    // SAFETY: plain call.
    unsafe { volume.GetMute() }.ok().map(windows::core::BOOL::as_bool)
}

/// Moves captured audio into the queue until `stop`; `each_wake` runs
/// every time the thread wakes (at least every 20 ms).
fn pump(
    stream: &Stream,
    capture: &IAudioCaptureClient,
    queue: &CaptureQueue,
    stop: &AtomicBool,
    each_wake: &mut dyn FnMut(&IAudioClient2),
) -> Result<(), AudioError> {
    let channels = usize::from(stream.channels);
    let mut convert = ToMono48k::new(stream.rate, stream.channels);
    let (mut interleaved, mut mono) = (Vec::new(), Vec::new());
    // Where the device position should be for the next packet.
    let mut continuity = portos_skydive_audio::Continuity::new(stream.rate);
    while !stop.load(Ordering::Relaxed) {
        // On a timeout too: a missed event must not strand data.
        stream.event.wait(WAIT_MS);
        each_wake(&stream.client);
        loop {
            // SAFETY: plain call on a started capture client.
            let size = unsafe { capture.GetNextPacketSize() }.map_err(os("IAudioCaptureClient::GetNextPacketSize"))?;
            if size == 0 {
                break;
            }
            let anchor = take_packet(capture, (channels, stream.rate), &mut continuity, queue, &mut interleaved)?;
            mono.clear();
            convert.push(&interleaved, &mut mono);
            queue.push_at(&mono, anchor);
        }
    }
    Ok(())
}

/// One packet from the device as interleaved float samples: zeros if the
/// device flagged it silent, and after a glitch (`DATA_DISCONTINUITY`)
/// zeros first for the frames the device position skipped, so the stream
/// keeps time with the device. `format` is (channels, rate). The position is
/// in the device's own frames, which a converted stream (a 16 kHz headset in a
/// 48 kHz stream) does not share: `continuity` learns the scale.
fn take_packet(
    capture: &IAudioCaptureClient,
    format: (usize, u32),
    continuity: &mut portos_skydive_audio::Continuity,
    queue: &CaptureQueue,
    out: &mut Vec<f32>,
) -> Result<portos_skydive_audio::SampleAnchor, AudioError> {
    // IAudioCaptureClient reports its QPC reading in 100 ns units.
    const NS_PER_QPC_UNIT: u64 = 100;
    let (channels, rate) = format;
    let mut qpc = 0u64;
    let mut data = std::ptr::null_mut();
    let (mut frames, mut flags, mut position) = (0u32, 0u32, 0u64);
    // SAFETY: the out-pointers are valid; the buffer is released below.
    unsafe { capture.GetBuffer(&raw mut data, &raw mut frames, &raw mut flags, Some(&raw mut position), Some(&raw mut qpc)) }
        .map_err(os("IAudioCaptureClient::GetBuffer"))?;
    let flag = |f: i32| flags & u32::try_from(f).unwrap_or(0) != 0;
    out.clear();
    let glitch = flag(AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0);
    let packet = continuity.packet(position, frames, glitch);
    // The first packet of a stream may carry the flag too: not a glitch.
    if glitch && !packet.restart {
        queue.glitch();
        out.resize(usize::try_from(packet.fill).unwrap_or(0) * channels, 0.0);
    }
    let fill = (out.len() / channels) as u64;
    let anchor = portos_skydive_audio::SampleAnchor {
        qpc_ns: (!flag(AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0))
            .then(|| qpc.saturating_mul(NS_PER_QPC_UNIT).saturating_sub(fill * portos_skydive_audio::NS_PER_S / u64::from(rate))),
        rate,
        position: position.saturating_sub(packet.missing),
        restart: packet.restart,
        gap: packet.gap,
        synthetic: fill * u64::from(portos_skydive_audio::RATE) / u64::from(rate),
        dropped: 0,
    };
    let n = frames as usize * channels;
    if data.is_null() || flag(AUDCLNT_BUFFERFLAGS_SILENT.0) {
        out.resize(out.len() + n, 0.0);
    } else {
        // SAFETY: `GetBuffer` gave `frames` frames of `channels` 32-bit floats at `data`,
        // valid until `ReleaseBuffer`; read as bytes, so alignment does not matter.
        let bytes = unsafe { std::slice::from_raw_parts(data.cast_const(), n * 4) };
        out.extend(bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)));
    }
    // SAFETY: releases exactly the frames `GetBuffer` gave; `bytes` is no longer used.
    unsafe { capture.ReleaseBuffer(frames) }.map_err(os("IAudioCaptureClient::ReleaseBuffer"))?;
    Ok(anchor)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use super::{Follow, REFERENCE_RETRY};
    use portos_skydive_audio::AudioCounters;
    use portos_skydive_audio::backend::CaptureQueue;
    use portos_skydive_audio::backend::{DeviceEvents, Flow};

    /// Wakes `follow` at `now`; the ids it tried to point at, each answered `took`.
    fn wake(follow: &mut Follow<'_>, queue: &CaptureQueue, now: Instant, took: bool) -> Vec<String> {
        let tried = RefCell::new(Vec::new());
        follow.wake(queue, now, |id| {
            tried.borrow_mut().push(id.to_owned());
            took
        });
        tried.into_inner()
    }

    #[test]
    fn the_reference_follows_the_default_speaker_and_retries_a_failed_point() {
        let events = DeviceEvents::default();
        let queue = CaptureQueue::new(Arc::new(AudioCounters::default()));
        let t0 = Instant::now();
        let mut follow = Follow::new(Some(&events), Some("speaker-a".into()), true);
        assert!(wake(&mut follow, &queue, t0, true).is_empty(), "pointed at open: nothing to do");

        // Windows switches the default speaker: pointed at once; it fails, so retried a second later.
        events.default_changed(Flow::Render, Some("speaker-b".into()));
        assert_eq!(wake(&mut follow, &queue, t0, false), ["speaker-b"]);
        assert_eq!(queue.reference_set(), Some(false), "the report says the reference is not set");
        assert!(wake(&mut follow, &queue, t0 + REFERENCE_RETRY / 2, true).is_empty(), "not before the retry");
        assert_eq!(wake(&mut follow, &queue, t0 + REFERENCE_RETRY, true), ["speaker-b"]);
        assert_eq!(queue.reference_set(), Some(true));
        assert!(wake(&mut follow, &queue, t0 + REFERENCE_RETRY * 3, true).is_empty(), "set: no more calls");

        // A change that is not a new default speaker (a device added, the default unchanged).
        events.device_changed();
        assert_eq!(wake(&mut follow, &queue, t0 + REFERENCE_RETRY * 4, true), Vec::<String>::new());
        // The default speaker gone: the reference stays where it is.
        events.default_changed(Flow::Render, None);
        assert_eq!(wake(&mut follow, &queue, t0 + REFERENCE_RETRY * 5, true), Vec::<String>::new());
    }

    #[test]
    fn a_reference_that_did_not_take_at_open_is_retried_and_a_fixed_one_never_follows() {
        let events = DeviceEvents::default();
        let queue = CaptureQueue::new(Arc::new(AudioCounters::default()));
        let mut follow = Follow::new(Some(&events), Some("speaker-a".into()), false);
        let soon = Instant::now() + REFERENCE_RETRY + Duration::from_millis(1);
        assert_eq!(wake(&mut follow, &queue, soon, true), ["speaker-a"]);

        // A fixed reference (or none): no events to follow.
        let mut fixed = Follow::new(None, Some("speaker-x".into()), true);
        events.default_changed(Flow::Render, Some("speaker-y".into()));
        assert_eq!(wake(&mut fixed, &queue, soon, true), Vec::<String>::new());
    }
}
