//! Offline REC only. Adapt the receiver decoder's NV12 output hook to
//! grayscale samples on the same grid as the live video processor.
use crate::change::{Change, Detector, HEIGHT, WIDTH};

pub(crate) fn nv12_to_0rgb(luma: &[u8], _: &[u8], stride: usize, crop: (usize, usize, usize, usize), out: &mut Vec<u32>) -> (usize, usize) {
    let (left, top, w, h) = crop;
    out.clear();
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let row = top + (2 * y + 1) * h / (2 * HEIGHT);
            let col = left + (2 * x + 1) * w / (2 * WIDTH);
            let Some(v) = luma.get(row * stride + col) else { return (0, 0) };
            out.push(u32::from_be_bytes([0, *v, *v, *v]));
        }
    }
    (WIDTH, HEIGHT)
}

pub struct LegacyDecoder {
    decoder: crate::encode::replay::MfDecoder,
    detector: Detector,
    pixels: Vec<u32>,
}

impl LegacyDecoder {
    #[must_use]
    pub fn open() -> Option<Self> {
        Some(Self { decoder: crate::encode::replay::MfDecoder::new().ok()?, detector: Detector::default(), pixels: Vec::new() })
    }
    pub fn observe(&mut self, unit: &[u8], epoch: u32, source: u64) -> Option<Change> {
        if self.decoder.decode(unit, &mut self.pixels).ok()?? != (WIDTH, HEIGHT) {
            return None;
        }
        let mut image = [[0; WIDTH]; HEIGHT];
        for (sample, rgb) in image.iter_mut().flatten().zip(&self.pixels) {
            *sample = rgb.to_le_bytes()[0];
        }
        Some(self.detector.observe(source, epoch, image, false, false))
    }
}
