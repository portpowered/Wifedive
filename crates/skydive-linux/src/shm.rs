//! The MIT-SHM capture buffer: an anonymous memory file (`memfd_create`), mapped read-only here and
//! handed to the X server, which writes each screen picture into it. Allocated once and reused for
//! every picture; replaced only when the screen grows.
//!
//! The one module with `unsafe` in this crate: `mmap`, `munmap` and the slice over the mapping.

#![allow(unsafe_code)]

use std::io;
use std::os::fd::OwnedFd;
use std::ptr::NonNull;

use rustix::fs::{MemfdFlags, ftruncate, memfd_create};
use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};

/// Bytes for a `width`×`height` picture of 4-byte pixels.
#[must_use]
pub fn bytes_for(width: u16, height: u16) -> usize {
    usize::from(width) * usize::from(height) * 4
}

/// Whether a buffer of `capacity` bytes holds a `width`×`height` picture: a buffer is kept while
/// the screen stays the same size or shrinks, and replaced when it grows.
#[must_use]
pub fn fits(capacity: usize, width: u16, height: u16) -> bool {
    bytes_for(width, height) <= capacity
}

/// A shared mapping of `len` bytes and the memory file behind it.
pub struct Mapping {
    ptr: NonNull<u8>,
    len: usize,
    file: OwnedFd,
}

// SAFETY: the mapping is plain bytes owned by this value alone (no thread-local state); moving it
// to another thread moves that ownership.
unsafe impl Send for Mapping {}

impl Mapping {
    /// A zeroed shared mapping of `len` bytes (at least one).
    pub fn new(len: usize) -> io::Result<Mapping> {
        let len = len.max(1);
        let file = memfd_create("skydive-capture", MemfdFlags::CLOEXEC)?;
        ftruncate(&file, len as u64)?;
        // SAFETY: a fresh mapping of a file we own, at an address the kernel chooses: nothing else
        // in this process aliases it. It stays mapped until `Drop` unmaps it.
        let ptr = unsafe { mmap(std::ptr::null_mut(), len, ProtFlags::READ, MapFlags::SHARED, &file, 0) }?;
        let ptr = NonNull::new(ptr.cast::<u8>()).ok_or_else(|| io::Error::other("mmap returned null"))?;
        Ok(Mapping { ptr, len, file })
    }

    /// The mapping's size in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// A new descriptor for the memory file, to send to the X server.
    pub fn file(&self) -> io::Result<OwnedFd> {
        self.file.try_clone()
    }

    /// The first `n` bytes (at most the mapping's size).
    ///
    /// The X server writes the mapping only while it handles a `ShmGetImage`, and the caller asks
    /// for the bytes only after that request's reply came: no write happens while the slice lives.
    /// The caller's borrow (`&self`, held by `Screen::grab`'s `&mut self`) keeps the next request
    /// from being sent before the slice is dropped.
    #[must_use]
    pub fn bytes(&self, n: usize) -> &[u8] {
        // SAFETY: `ptr` points to `len` mapped, readable bytes that live as long as `self`; `n` is
        // clamped to `len`. The server does not write them while this borrow lives (see above).
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), n.min(self.len)) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: `ptr` and `len` are the mapping made in `new`, unmapped only here; no slice from
        // `bytes` outlives `self`.
        let _ = unsafe { munmap(self.ptr.as_ptr().cast(), self.len) };
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_buffer_is_kept_until_the_screen_grows() {
        let full_hd = bytes_for(1920, 1080);
        assert_eq!(full_hd, 8_294_400);
        assert!(fits(full_hd, 1920, 1080));
        assert!(fits(full_hd, 1280, 720), "a smaller screen reuses the buffer");
        assert!(!fits(full_hd, 2560, 1440), "a larger one needs a new buffer");
    }

    #[test]
    fn a_mapping_is_zeroed_and_its_bytes_are_clamped() {
        let m = Mapping::new(4096).unwrap();
        assert_eq!(m.len(), 4096);
        assert!(m.bytes(4096).iter().all(|b| *b == 0));
        assert_eq!(m.bytes(1 << 20).len(), 4096);
        // The same memory every time: the picture buffer is reused, never reallocated.
        assert_eq!(m.bytes(16).as_ptr(), m.bytes(16).as_ptr());
        assert!(m.file().is_ok());
    }
}
