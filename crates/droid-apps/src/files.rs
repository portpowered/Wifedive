//! Files that are never half written.

use std::io::{self, Write};
use std::path::Path;

/// Replaces `path` with `bytes`, or leaves it as it was.
///
/// # Errors
/// The folder cannot be written.
pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut f = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    f.write_all(bytes)?;
    f.as_file().sync_all()?;
    f.persist(path)?;
    Ok(())
}

/// Writes RGBA8 pixels as a PNG.
///
/// # Errors
/// The folder cannot be written, or `rgba` is not `width` x `height` pixels.
pub fn write_png(path: &Path, rgba: &[u8], size: (u32, u32)) -> io::Result<()> {
    write(path, &png(rgba, size)?)
}

/// RGBA8 pixels as a PNG file.
///
/// # Errors
/// `rgba` is not `width` x `height` pixels.
pub fn png(rgba: &[u8], (width, height): (u32, u32)) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    let mut encoder = png::Encoder::new(&mut data, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_compression(png::Compression::Fast);
    encoder.write_header()?.write_image_data(rgba)?;
    Ok(data)
}
