use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write as _};
use std::path::Path;

use portos_skydive_audio::RATE;

const HEADER_BYTES: u64 = 44;
const RIFF_OVERHEAD: u32 = 36; // File header after the RIFF signature and length.
const PCM_FORMAT_BYTES: u32 = 16;
const PCM_BITS: u8 = 16;

/// A file written in batches: rows append in memory and [`Stream::write_pending`] writes them in
/// one call, so the writer makes a few writes a second rather than one per row and stream.
pub(super) struct Stream {
    file: File,
    pending: Vec<u8>,
    /// The file's length after the last write that succeeded.
    disk: u64,
}

impl Stream {
    pub(super) fn new(file: File) -> Self {
        Self { file, pending: Vec::new(), disk: 0 }
    }

    /// The stream's length with what is pending: where the next bytes will be.
    pub(super) fn len(&self) -> u64 {
        self.disk + self.pending.len() as u64
    }

    pub(super) fn disk(&self) -> u64 {
        self.disk
    }

    pub(super) fn pending(&self) -> usize {
        self.pending.len()
    }

    pub(super) fn extend(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
    }

    /// Writes what is pending. After an error the file may hold part of it: [`Self::rollback`].
    pub(super) fn write_pending(&mut self) -> io::Result<()> {
        self.file.write_all(&self.pending)?;
        self.disk += self.pending.len() as u64;
        self.pending.clear();
        Ok(())
    }

    /// Writes the first `n` pending bytes only, then fails as a full disk does.
    #[cfg(any(test, feature = "test-util"))]
    pub(super) fn write_partial(&mut self, n: usize) -> io::Result<()> {
        self.file.write_all(&self.pending[..n.min(self.pending.len())])?;
        Err(io::ErrorKind::StorageFull.into())
    }

    /// Drops what is pending and cuts the file back to `disk` bytes.
    pub(super) fn rollback(&mut self, disk: u64) -> io::Result<()> {
        self.pending.clear();
        self.disk = disk;
        self.file.set_len(disk)
    }
}

pub(super) struct Wav {
    stream: Stream,
}

impl Wav {
    pub(super) fn create(path: &Path) -> io::Result<Self> {
        let mut stream = Stream::new(File::create_new(path)?);
        stream.pending.extend_from_slice(&header(0)?);
        stream.write_pending()?;
        Ok(Self { stream })
    }

    pub(super) fn size(&self) -> u64 {
        self.stream.len()
    }

    pub(super) fn pending(&self) -> usize {
        self.stream.pending()
    }

    pub(super) fn stream(&mut self) -> &mut Stream {
        &mut self.stream
    }

    pub(super) fn append(&mut self, pcm: &[f32]) {
        let (min, max) = (f32::from(i16::MIN), f32::from(i16::MAX));
        self.stream.pending.reserve(pcm.len() * 2);
        for &sample in pcm {
            // Clamping and rounding maps the encoder's float input to signed PCM16.
            #[allow(clippy::cast_possible_truncation)]
            let sample = (sample * -min).round().clamp(min, max) as i16;
            self.stream.pending.extend_from_slice(&sample.to_le_bytes());
        }
    }

    /// Writes the header for the samples on disk. Pending samples must have been written first.
    pub(super) fn finish(&mut self) -> io::Result<()> {
        let header = header(self.stream.disk - HEADER_BYTES)?;
        let file = &mut self.stream.file;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&header)?;
        file.flush()
    }
}

fn header(data: u64) -> io::Result<Vec<u8>> {
    let bytes = u32::try_from(data).map_err(|_| io::ErrorKind::InvalidData)?;
    let mut h = Vec::with_capacity(usize::try_from(HEADER_BYTES).unwrap_or_default());
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&(RIFF_OVERHEAD + bytes).to_le_bytes());
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&PCM_FORMAT_BYTES.to_le_bytes());
    h.extend_from_slice(&[1, 0, 1, 0]); // PCM, mono
    h.extend_from_slice(&RATE.to_le_bytes());
    h.extend_from_slice(&(RATE * 2).to_le_bytes());
    h.extend_from_slice(&[2, 0, PCM_BITS, 0]); // block alignment, bits per sample
    h.extend_from_slice(b"data");
    h.extend_from_slice(&bytes.to_le_bytes());
    Ok(h)
}
