#![allow(clippy::unwrap_used, reason = "the software replacement should succeed in the fixture")]

use super::*;
use crate::clock::{ClockMap, MonoTime, NtpMs};
use crate::flow::{StreamGate, SurfaceRing};
use crate::geom::Letterbox;
use crate::pipeline::{FrameJob, FrameScheduler, Lane, MediaConfig};
use crate::schedule::{InflightMarks, KeyframeLatch};
use crate::{Epoch, FrameSeq, MonitorRect, Size};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Create(bool),
    Bind(bool),
}

struct Encoder {
    hardware: bool,
    bound: bool,
}

struct Factory<'a> {
    fail_at: Operation,
    operations: &'a mut Vec<Operation>,
}

impl Factory<'_> {
    fn attempt(&mut self, op: Operation) -> Result<(), MediaError> {
        self.operations.push(op);
        if op == self.fail_at {
            return Err(MediaError::Unsupported("injected encoder failure"));
        }
        Ok(())
    }
}

impl EncoderFactory for Factory<'_> {
    type Encoder = Encoder;

    fn create(&mut self, hardware: bool) -> Result<Encoder, MediaError> {
        self.attempt(Operation::Create(hardware))?;
        Ok(Encoder { hardware, bound: false })
    }

    fn bind(&mut self, encoder: &mut Encoder) -> Result<(), MediaError> {
        self.attempt(Operation::Bind(encoder.hardware))?;
        encoder.bound = true;
        Ok(())
    }

    fn info(&self, encoder: &Encoder) -> EncoderInfo {
        assert!(encoder.bound);
        info(encoder.hardware)
    }
}

struct FakeDevice {
    fail_at: Operation,
    operations: Vec<Operation>,
}

impl EncoderDevice for FakeDevice {
    type Encoder = Encoder;
    type Scaler = ();

    fn encoder_factory<'a>(&'a mut self, (): &'a (), _: EncodeParams) -> impl EncoderFactory<Encoder = Encoder> + 'a {
        Factory { fail_at: self.fail_at, operations: &mut self.operations }
    }
}

const DISPLAY: Size = Size::new(1920, 1080);

fn info(hardware: bool) -> EncoderInfo {
    EncoderInfo {
        name: "fixture encoder".into(),
        hardware,
        asynchronous: hardware,
        size: DISPLAY,
        accepted: crate::CodecSettings::default(),
        refused: crate::CodecSettings::default(),
        mmcss_events: false,
        mmcss_threads: false,
    }
}

fn lane(kind: FrameKind, epoch: Epoch, config: MediaConfig) -> Lane<FakeDevice> {
    let letterbox = Letterbox::new(DISPLAY, kind, 1.0, epoch);
    let params = EncodeParams {
        size: letterbox.picture,
        fps: config.pacing.max_fps,
        bitrate: config.context_bitrate,
        gop: u32::MAX,
        level: None,
        wait_ms: config.encode_wait_ms,
        quality_vs_speed: Some(config.quality_vs_speed),
    };
    Lane {
        kind,
        params,
        encoder: Some(Encoder { hardware: true, bound: true }),
        info: info(true),
        scaler: (),
        letterbox,
        inflight: InflightMarks::default(),
        ring: SurfaceRing::default(),
        level: 0,
        keyframe: KeyframeLatch::default(),
    }
}

fn stalled_pipeline(kind: FrameKind, fail_at: Operation) -> MediaPipeline<FakeDevice> {
    let now = MonoTime(0);
    let config = MediaConfig::new(ClockMap { mono0: now, ntp0: NtpMs(0) });
    let epoch = Epoch(1);
    MediaPipeline {
        context: lane(FrameKind::Context, epoch, config),
        inspect: lane(FrameKind::Inspect, epoch, config),
        device: FakeDevice { fail_at, operations: Vec::new() },
        scheduler: FrameScheduler::new(config.pacing),
        gate: StreamGate::default(),
        config,
        rect: MonitorRect { left: 0, top: 0, width: DISPLAY.width, height: DISPLAY.height, dpi: 96 },
        epoch,
        last_mono: now,
        dpi_unaware: false,
        stalled: Some(FrameJob { seq: FrameSeq(1), kind, force_idr: true, send: None }),
        fatal: Fatal::default(),
        out: Vec::new(),
        last_source: now,
        resized: false,
        input: None,
        avatar: None,
    }
}

fn fallback(kind: FrameKind, fail_at: Operation, expected: &[Operation]) {
    let mut pipeline = stalled_pipeline(kind, fail_at);
    assert_eq!(pipeline.stalled_encoder(), Some(kind));
    pipeline.restart_encoder(false).unwrap();
    let (replaced, unchanged) = match kind {
        FrameKind::Context => (&pipeline.context, &pipeline.inspect),
        FrameKind::Inspect => (&pipeline.inspect, &pipeline.context),
    };
    assert!(replaced.encoder.as_ref().is_some_and(|encoder| !encoder.hardware && encoder.bound));
    assert!(!replaced.info.hardware);
    assert!(unchanged.encoder.as_ref().is_some_and(|encoder| encoder.hardware && encoder.bound));
    assert_eq!(pipeline.device.operations, expected);
    assert_eq!(pipeline.stalled_encoder(), None);
}

#[test]
fn a_create_failure_starts_software_in_the_same_recovery() {
    use Operation::{Bind, Create};
    fallback(FrameKind::Context, Create(true), &[Create(true), Create(false), Bind(false)]);
}

#[test]
fn a_bind_failure_starts_software_in_the_same_recovery() {
    use Operation::{Bind, Create};
    fallback(FrameKind::Inspect, Bind(true), &[Create(true), Bind(true), Create(false), Bind(false)]);
}
