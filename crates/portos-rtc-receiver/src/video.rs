//! H.264 decoding and where decoded pictures go.

use minifb::{Key, ScaleMode, Window, WindowOptions};

/// Where decoded pictures go.
pub trait FrameSink {
    /// Shows one picture: `pixels` is `width * height` 0RGB values, row by row.
    fn show(&mut self, width: usize, height: usize, pixels: &[u32]);
    /// Keeps the sink responsive between pictures. False once it has been
    /// closed, which ends the session.
    fn pump(&mut self) -> bool;
}

/// Discards pictures (a headless instance, and tests).
pub struct NullSink;

impl FrameSink for NullSink {
    fn show(&mut self, _width: usize, _height: usize, _pixels: &[u32]) {}
    fn pump(&mut self) -> bool {
        true
    }
}

/// A window on this computer's screen, opened with the first picture.
struct WindowSink {
    title: String,
    window: Option<Window>,
    size: (usize, usize),
    closed: bool,
}

/// A sink that shows pictures in a window titled `title`.
#[cfg(not(target_os = "macos"))]
#[must_use]
pub fn window_sink(title: String) -> Box<dyn FrameSink> {
    Box::new(WindowSink::new(title))
}

/// A sink that shows pictures in a window titled `title`, which the main
/// thread draws (see [`run_windows`]).
#[cfg(target_os = "macos")]
#[must_use]
pub fn window_sink(title: String) -> Box<dyn FrameSink> {
    main_thread::sink(title)
}

#[cfg(target_os = "macos")]
pub use main_thread::run_windows;

impl WindowSink {
    fn new(title: String) -> Self {
        Self { title, window: None, size: (0, 0), closed: false }
    }
}

impl FrameSink for WindowSink {
    fn show(&mut self, width: usize, height: usize, pixels: &[u32]) {
        if self.closed {
            return;
        }
        if self.window.is_none() || self.size != (width, height) {
            #[cfg(windows)]
            crate::dpi::make_dpi_aware();
            // Pictures open at their own size, pixel for pixel; bigger than
            // 1080p opens at half. The window scales them and can be resized.
            let (w, h) = if width > 1920 { (width / 2, height / 2) } else { (width, height) };
            let options = WindowOptions { resize: true, scale_mode: ScaleMode::AspectRatioStretch, ..WindowOptions::default() };
            match Window::new(&self.title, w, h, options) {
                Ok(window) => {
                    self.window = Some(window);
                    self.size = (width, height);
                }
                Err(e) => {
                    eprintln!("rtc-receiver: cannot open the video window: {e}");
                    self.closed = true;
                    return;
                }
            }
        }
        if let Some(window) = self.window.as_mut()
            && let Err(e) = window.update_with_buffer(pixels, width, height)
        {
            eprintln!("rtc-receiver: cannot draw the picture: {e}");
        }
    }

    fn pump(&mut self) -> bool {
        if self.closed {
            return false;
        }
        match self.window.as_mut() {
            None => true,
            Some(window) => {
                if !window.is_open() || window.is_key_down(Key::Escape) {
                    self.closed = true;
                    return false;
                }
                window.update();
                true
            }
        }
    }
}

/// macOS: the windows live on the main thread, the only one `AppKit` lets
/// create and drive them. The worker serves the plugin on another thread
/// and runs [`run_windows`] on the main one; a session's sink leaves its
/// newest picture for it and learns from it when the window was closed.
#[cfg(target_os = "macos")]
mod main_thread {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, RecvTimeoutError, Sender};
    use std::sync::{Arc, Mutex, OnceLock, PoisonError};
    use std::time::Duration;

    use super::{FrameSink, NullSink, WindowSink};

    /// One session's window, shared between its sink and the main thread.
    struct Shared {
        title: String,
        /// The newest picture not yet drawn: width, height, 0RGB pixels.
        picture: Mutex<Option<(usize, usize, Vec<u32>)>>,
        /// Set by the main thread when the window was closed.
        closed: AtomicBool,
        /// Set by the sink when the session is over.
        ended: AtomicBool,
    }

    /// Where sinks announce their windows, once the main thread runs the loop.
    static WINDOWS: OnceLock<Mutex<Sender<Arc<Shared>>>> = OnceLock::new();

    struct MainThreadSink(Arc<Shared>);

    pub(super) fn sink(title: String) -> Box<dyn FrameSink> {
        let shared = Arc::new(Shared { title, picture: Mutex::new(None), closed: AtomicBool::new(false), ended: AtomicBool::new(false) });
        let announced =
            WINDOWS.get().is_some_and(|windows| windows.lock().unwrap_or_else(PoisonError::into_inner).send(Arc::clone(&shared)).is_ok());
        if announced {
            Box::new(MainThreadSink(shared))
        } else {
            eprintln!("rtc-receiver: no window loop on the main thread; the video is not shown");
            Box::new(NullSink)
        }
    }

    impl FrameSink for MainThreadSink {
        fn show(&mut self, width: usize, height: usize, pixels: &[u32]) {
            let mut picture = self.0.picture.lock().unwrap_or_else(PoisonError::into_inner);
            match picture.as_mut() {
                // Reuse the buffer the main thread has not drawn yet.
                Some((w, h, buffer)) => {
                    (*w, *h) = (width, height);
                    buffer.clear();
                    buffer.extend_from_slice(pixels);
                }
                None => *picture = Some((width, height, pixels.to_vec())),
            }
        }

        fn pump(&mut self) -> bool {
            !self.0.closed.load(Ordering::Relaxed)
        }
    }

    impl Drop for MainThreadSink {
        fn drop(&mut self) {
            self.0.ended.store(true, Ordering::Relaxed);
        }
    }

    /// Runs the video windows on this thread, which must be the main one,
    /// until `done` says to stop.
    pub fn run_windows(done: impl Fn() -> bool) {
        let (sender, receiver) = mpsc::channel();
        if WINDOWS.set(Mutex::new(sender)).is_err() {
            eprintln!("rtc-receiver: the window loop is already running");
            return;
        }
        let mut windows: Vec<(Arc<Shared>, WindowSink)> = Vec::new();
        while !done() {
            // About 100 times a second while a window is open, so it stays
            // responsive; idle, only often enough to notice `done`.
            let wait = if windows.is_empty() { Duration::from_millis(100) } else { Duration::from_millis(10) };
            match receiver.recv_timeout(wait) {
                Ok(shared) => windows.push((Arc::clone(&shared), WindowSink::new(shared.title.clone()))),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            windows.retain_mut(|(shared, window)| {
                if shared.ended.load(Ordering::Relaxed) {
                    return false;
                }
                let picture = shared.picture.lock().unwrap_or_else(PoisonError::into_inner).take();
                if let Some((width, height, pixels)) = picture {
                    window.show(width, height, &pixels);
                }
                if window.pump() {
                    true
                } else {
                    shared.closed.store(true, Ordering::Relaxed);
                    false
                }
            });
        }
    }
}

/// A decoded picture, borrowed from the decoder until the next decode.
pub struct Picture<'a> {
    pub width: usize,
    pub height: usize,
    pub pixels: &'a [u32],
}

/// An H.264 decoder that turns Annex B access units into 0RGB pictures,
/// with the decoder the system ships where there is one: Media Foundation on
/// Windows and `VideoToolbox` on macOS (every profile, the GPU when it can).
/// Elsewhere `OpenH264`, which handles Constrained Baseline and only some of
/// what cameras send at higher profiles.
pub struct Decoder {
    #[cfg(windows)]
    inner: crate::mf::MfDecoder,
    #[cfg(target_os = "macos")]
    inner: crate::vt::VtDecoder,
    #[cfg(not(any(windows, target_os = "macos")))]
    inner: openh264::decoder::Decoder,
    #[cfg(not(any(windows, target_os = "macos")))]
    rgb: Vec<u8>,
    pixels: Vec<u32>,
}

impl Decoder {
    pub fn new() -> Result<Self, String> {
        #[cfg(windows)]
        let decoder = Self { inner: crate::mf::MfDecoder::new()?, pixels: Vec::new() };
        #[cfg(target_os = "macos")]
        let decoder = Self { inner: crate::vt::VtDecoder::new()?, pixels: Vec::new() };
        #[cfg(not(any(windows, target_os = "macos")))]
        let decoder = Self {
            inner: openh264::decoder::Decoder::new().map_err(|e| format!("H.264 decoder: {e}"))?,
            rgb: Vec::new(),
            pixels: Vec::new(),
        };
        Ok(decoder)
    }

    /// Decodes one access unit (Annex B, start codes included). `None` while
    /// the decoder has no complete picture yet, as before the first keyframe.
    #[cfg(any(windows, target_os = "macos"))]
    pub fn decode(&mut self, annex_b: &[u8]) -> Result<Option<Picture<'_>>, String> {
        let Some((width, height)) = self.inner.decode(annex_b, &mut self.pixels)? else { return Ok(None) };
        Ok(Some(Picture { width, height, pixels: &self.pixels }))
    }

    /// Decodes one access unit (Annex B, start codes included). `None` while
    /// the decoder has no complete picture yet, as before the first keyframe.
    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn decode(&mut self, annex_b: &[u8]) -> Result<Option<Picture<'_>>, String> {
        use openh264::formats::YUVSource;
        let Some(yuv) = self.inner.decode(annex_b).map_err(|e| e.to_string())? else { return Ok(None) };
        let (width, height) = yuv.dimensions();
        self.rgb.resize(width * height * 3, 0);
        yuv.write_rgb8(&mut self.rgb);
        self.pixels.clear();
        self.pixels.extend(self.rgb.as_chunks::<3>().0.iter().map(|&[r, g, b]| (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)));
        Ok(Some(Picture { width, height, pixels: &self.pixels }))
    }

    /// The picture the decoder is still holding back, if any: a decoder that keeps one returns
    /// `None` from `decode` and gives it here. Only Windows' decoder can hold one.
    pub fn flush(&mut self) -> Result<Option<Picture<'_>>, String> {
        #[cfg(windows)]
        if let Some((width, height)) = self.inner.flush(&mut self.pixels)? {
            return Ok(Some(Picture { width, height, pixels: &self.pixels }));
        }
        Ok(None)
    }
}

/// The NAL units of an Annex B stream, without their start codes (three
/// bytes, or four with a leading zero).
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) fn nal_units(annex_b: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= annex_b.len() {
        if annex_b[i..i + 3] == [0, 0, 1] {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut units = Vec::with_capacity(starts.len());
    for (n, &start) in starts.iter().enumerate() {
        let mut end = starts.get(n + 1).map_or(annex_b.len(), |&next| next - 3);
        // A NAL unit never ends in a zero byte: these belong to the next start code.
        while end > start && annex_b[end - 1] == 0 {
            end -= 1;
        }
        if end > start {
            units.push(&annex_b[start..end]);
        }
    }
    units
}

/// Converts the `crop` rectangle (x, y, width, height) of an NV12 picture
/// to 0RGB in `out`, returning its size. `luma` and `chroma` are the two
/// planes, `stride` bytes a row. BT.709, limited range, as HD cameras send.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn nv12_to_0rgb(
    luma: &[u8],
    chroma: &[u8],
    stride: usize,
    crop: (usize, usize, usize, usize),
    out: &mut Vec<u32>,
) -> (usize, usize) {
    let (x0, y0, width, height) = crop;
    out.clear();
    out.reserve(width * height);
    for row in y0..y0 + height {
        let y_row = luma.get(row * stride..).unwrap_or(&[]);
        let uv_row = chroma.get((row / 2) * stride..).unwrap_or(&[]);
        for col in x0..x0 + width {
            let y = i32::from(y_row.get(col).copied().unwrap_or(16)) - 16;
            let u = i32::from(uv_row.get(col & !1).copied().unwrap_or(128)) - 128;
            let v = i32::from(uv_row.get(col | 1).copied().unwrap_or(128)) - 128;
            let c = 298 * y + 128;
            let r = (c + 459 * v) >> 8;
            let g = (c - 55 * u - 136 * v) >> 8;
            let b = (c + 541 * u) >> 8;
            #[allow(clippy::cast_sign_loss)] // clamped to 0..=255 first
            let px = ((r.clamp(0, 255) as u32) << 16) | ((g.clamp(0, 255) as u32) << 8) | (b.clamp(0, 255) as u32);
            out.push(px);
        }
    }
    (width, height)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three keyframes, 64x40 of one red (220, 30, 30), Constrained
    /// Baseline, BT.709, each access unit opening with a delimiter. Made with
    /// ffmpeg: `-f lavfi -i color=c=0xDC1E1E:s=64x40 -frames:v 3 -c:v libx264
    /// -profile:v baseline -g 1 -x264-params aud=1`, SEI removed.
    const RED: &[u8] = include_bytes!("testdata/red-64x40.h264");

    #[test]
    fn splits_annex_b_into_nal_units() {
        let stream = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 0, 1, 0x65, 0, 4];
        assert_eq!(nal_units(&stream), [&[0x67, 1, 2][..], &[0x68, 3], &[0x65, 0, 4]]);
        assert_eq!(nal_units(&[1, 2, 3]), Vec::<&[u8]>::new());
        let types: Vec<u8> = nal_units(RED).iter().map(|n| n[0] & 0x1f).collect();
        assert_eq!(types, [9, 7, 8, 5, 9, 7, 8, 5, 9, 7, 8, 5]);
    }

    /// The decoder this system uses (Media Foundation, `VideoToolbox` or
    /// `OpenH264`) shows the picture at its own size, in its own colour.
    #[test]
    fn decodes_a_keyframe_to_the_picture_size_and_colour() {
        let mut decoder = Decoder::new().unwrap();
        let mut units = Vec::new();
        let delimiter = [0, 0, 0, 1, 0x09];
        let mut rest = RED;
        while !rest.is_empty() {
            let next =
                rest[delimiter.len()..].windows(delimiter.len()).position(|w| w == delimiter).map_or(rest.len(), |p| p + delimiter.len());
            units.push(&rest[..next]);
            rest = &rest[next..];
        }
        assert_eq!(units.len(), 3);
        let mut shown = None;
        for unit in units {
            if let Some(picture) = decoder.decode(unit).unwrap() {
                shown = Some((picture.width, picture.height, picture.pixels[picture.width * 20 + 32]));
            }
        }
        let (width, height, centre) = shown.expect("no picture from three keyframes");
        assert_eq!((width, height), (64, 40));
        let [_, r, g, b] = centre.to_be_bytes();
        assert!(r > 170 && g < 80 && b < 80, "centre pixel {centre:#08x} is not red");
    }
}
