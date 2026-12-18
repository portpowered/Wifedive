//! A GDI memory DC with a selected 32-bit top-down DIB.

use std::io;
use std::ptr::null_mut;

use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, HDC,
    HGDIOBJ, SelectObject,
};

pub(super) const BPP: usize = 4;
const DIB_BITS_PER_PIXEL: u16 = 32;

pub(super) struct Dib {
    dc: HDC,
    bitmap: HGDIOBJ,
    original: HGDIOBJ,
    data: *mut u8,
    size: (i32, i32),
    len: usize,
}

impl Dib {
    pub(super) fn byte_len(width: i32, height: i32) -> io::Result<usize> {
        if width <= 0 || height <= 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let area = i64::from(width) * i64::from(height);
        usize::try_from(area)
            .ok()
            .and_then(|area| area.checked_mul(BPP))
            .filter(|&len| isize::try_from(len).is_ok())
            .ok_or_else(|| io::ErrorKind::InvalidInput.into())
    }

    pub(super) const fn dc(&self) -> HDC {
        self.dc
    }

    pub(super) const fn size(&self) -> (i32, i32) {
        self.size
    }

    pub(super) fn new(width: i32, height: i32) -> io::Result<Self> {
        let len = Self::byte_len(width, height)?;
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).unwrap_or_default(),
                biWidth: width,
                biHeight: -height, // top-down, like Rgba
                biPlanes: 1,
                biBitCount: DIB_BITS_PER_PIXEL,
                biCompression: BI_RGB,
                ..BITMAPINFOHEADER::default()
            },
            ..BITMAPINFO::default()
        };
        // SAFETY: null makes a memory DC compatible with the screen.
        let dc = unsafe { CreateCompatibleDC(null_mut()) };
        if dc.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut dib = Self { dc, bitmap: null_mut(), original: null_mut(), data: null_mut(), size: (width, height), len };
        let mut data = null_mut();
        // SAFETY: info and the output pointer are live; null section makes GDI allocate the pixel storage.
        dib.bitmap = unsafe { CreateDIBSection(dc, &raw const info, DIB_RGB_COLORS, &raw mut data, null_mut(), 0) };
        if dib.bitmap.is_null() || data.is_null() {
            return Err(io::Error::last_os_error());
        }
        dib.data = data.cast();
        // SAFETY: the 32-bit DIB provides len writable bytes. Initialize them before exposing any
        // of the pixel memory as a Rust slice.
        unsafe { dib.data.write_bytes(0, dib.len) };
        // SAFETY: the DC and bitmap were just created on this thread.
        dib.original = unsafe { SelectObject(dc, dib.bitmap) };
        if dib.original.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(dib)
    }

    /// Flush before touching mapped DIB pixels after drawing through GDI.
    pub(super) fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: flush the owning thread's GDI batch so it no longer writes the pixels.
        unsafe { GdiFlush() };
        // SAFETY: a live 32-bit DIB has width * height * 4 bytes; &mut self excludes other Rust access.
        unsafe { std::slice::from_raw_parts_mut(self.data, self.len) }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        if !self.original.is_null() {
            // SAFETY: restore the original bitmap before deleting ours.
            unsafe { SelectObject(self.dc, self.original) };
        }
        if !self.bitmap.is_null() {
            // SAFETY: we own this bitmap and it is no longer selected.
            unsafe { DeleteObject(self.bitmap) };
        }
        // SAFETY: this DC was created on this thread.
        unsafe { DeleteDC(self.dc) };
    }
}
