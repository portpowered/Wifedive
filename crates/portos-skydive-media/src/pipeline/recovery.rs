//! Rebuilds an encoder on the capture thread, keeping the capture device and cached picture.

use super::{EncodeParams, EncoderInfo, Gpu, H264Encoder, IMFDXGIDeviceManager, MediaError, MediaPipeline, Scaler, WindowsCapture};
use crate::flow::reopen_encoder;
use crate::{Fatal, FrameKind};

impl<D: EncoderDevice> MediaPipeline<D> {
    /// The encoder that stalled during the last step, if any.
    #[must_use]
    pub fn stalled_encoder(&self) -> Option<FrameKind> {
        self.stalled.map(|job| job.kind)
    }

    /// Replaces the stalled encoder, keeping capture, its display epoch and the send clock.
    /// The caller can re-request an inspect that has not reached the receiver.
    ///
    /// # Errors
    /// Windows could not create or bind the replacement encoder.
    pub fn restart_encoder(&mut self, prefer_software: bool) -> Result<(), MediaError> {
        let Some(job) = self.stalled.take() else { return Ok(()) };
        let lane = match job.kind {
            FrameKind::Context => &mut self.context,
            FrameKind::Inspect => &mut self.inspect,
        };
        // Drop the old MFT first. Its samples own the scaler's surfaces.
        lane.encoder = None;
        let mut factory = self.device.encoder_factory(&lane.scaler, lane.params);
        let encoder = reopen_encoder(lane.info.hardware && !prefer_software, |hardware| -> Result<_, MediaError> {
            let mut encoder = factory.create(hardware)?;
            factory.bind(&mut encoder)?;
            Ok(encoder)
        })?;
        lane.info = factory.info(&encoder);
        lane.encoder = Some(encoder);
        lane.inflight.clear();
        lane.ring.release_all();
        lane.keyframe.reset();
        self.gate.replace_lane(job.kind);
        self.scheduler.force_idr();
        self.fatal = Fatal::default();
        Ok(())
    }
}

pub trait EncoderFactory {
    type Encoder;

    fn create(&mut self, hardware: bool) -> Result<Self::Encoder, MediaError>;
    fn bind(&mut self, encoder: &mut Self::Encoder) -> Result<(), MediaError>;
    fn info(&self, encoder: &Self::Encoder) -> EncoderInfo;
}

pub trait EncoderDevice {
    type Encoder;
    type Scaler;

    /// Uses the existing scaler and device to create and bind a replacement.
    fn encoder_factory<'a>(
        &'a mut self,
        scaler: &'a Self::Scaler,
        params: EncodeParams,
    ) -> impl EncoderFactory<Encoder = Self::Encoder> + 'a;
}

impl EncoderDevice for WindowsCapture {
    type Encoder = H264Encoder;
    type Scaler = Scaler;

    fn encoder_factory<'a>(&'a mut self, scaler: &'a Scaler, params: EncodeParams) -> impl EncoderFactory<Encoder = H264Encoder> + 'a {
        WindowsEncoderFactory { gpu: &self.gpu, manager: &self.manager, scaler, params }
    }
}

struct WindowsEncoderFactory<'a> {
    gpu: &'a Gpu,
    manager: &'a IMFDXGIDeviceManager,
    scaler: &'a Scaler,
    params: EncodeParams,
}

impl EncoderFactory for WindowsEncoderFactory<'_> {
    type Encoder = H264Encoder;

    fn create(&mut self, hardware: bool) -> Result<H264Encoder, MediaError> {
        if hardware {
            H264Encoder::on_adapter(self.gpu, self.manager, self.params)?.ok_or(MediaError::Unsupported("hardware H.264 encoder"))
        } else {
            H264Encoder::open_software(self.params)
        }
    }

    fn bind(&mut self, encoder: &mut H264Encoder) -> Result<(), MediaError> {
        encoder.bind(self.gpu, self.scaler.surfaces())
    }

    fn info(&self, encoder: &H264Encoder) -> EncoderInfo {
        encoder.info.clone()
    }
}

#[cfg(test)]
mod tests;
