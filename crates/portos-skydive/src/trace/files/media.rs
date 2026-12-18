use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write as _};
use std::path::Path;

use portos_skydive_audio::RATE;

const HEADER_BYTES: u64 = 44;
const RIFF_OVERHEAD: u32 = 36; // File header after the RIFF signature and length.
const PCM_FORMAT_BYTES: u32 = 16;
const PCM_BITS: u8 = 16;

pub(super) struct Wav {
    file: File,
    bytes: u64,
}

impl Wav {
    pub(super) fn create(path: &Path) -> io::Result<Self> {
        let mut wav = Self { file: File::create_new(path)?, bytes: 0 };
        wav.header()?;
        Ok(wav)
    }

    pub(super) fn size(&self) -> u64 {
        HEADER_BYTES + self.bytes
    }

    pub(super) fn append(&mut self, pcm: &[f32]) -> io::Result<()> {
        let (min, max) = (f32::from(i16::MIN), f32::from(i16::MAX));
        let mut bytes = Vec::with_capacity(pcm.len() * 2);
        for &sample in pcm {
            // Clamping and rounding maps the encoder's float input to signed PCM16.
            #[allow(clippy::cast_possible_truncation)]
            let sample = (sample * -min).round().clamp(min, max) as i16;
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        self.file.write_all(&bytes)?;
        self.bytes += bytes.len() as u64;
        Ok(())
    }

    pub(super) fn truncate(&mut self, size: u64) -> io::Result<()> {
        self.bytes = size - HEADER_BYTES;
        self.file.set_len(size)
    }

    pub(super) fn finish(&mut self) -> io::Result<()> {
        self.file.seek(SeekFrom::Start(0))?;
        self.header()?;
        self.file.flush()
    }

    fn header(&mut self) -> io::Result<()> {
        let bytes = u32::try_from(self.bytes).map_err(|_| io::ErrorKind::InvalidData)?;
        self.file.write_all(b"RIFF")?;
        self.file.write_all(&(RIFF_OVERHEAD + bytes).to_le_bytes())?;
        self.file.write_all(b"WAVEfmt ")?;
        self.file.write_all(&PCM_FORMAT_BYTES.to_le_bytes())?;
        self.file.write_all(&[1, 0, 1, 0])?; // PCM, mono
        self.file.write_all(&RATE.to_le_bytes())?;
        self.file.write_all(&(RATE * 2).to_le_bytes())?;
        self.file.write_all(&[2, 0, PCM_BITS, 0])?; // block alignment, bits per sample
        self.file.write_all(b"data")?;
        self.file.write_all(&bytes.to_le_bytes())
    }
}
