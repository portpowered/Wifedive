//! One X11 screen, captured on demand: the root window (every monitor), or a part of it, as 4-byte
//! BGRX pixels.
//!
//! With MIT-SHM (a local server, version 1.2) the server writes each picture straight into one
//! shared buffer that is reused for every picture. Without it each picture is a plain `GetImage`
//! reply, read into the connection's reply buffer (one allocation of the picture's size a picture).

use std::io;

use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::shm::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _, ImageFormat, ImageOrder};
use x11rb::rust_connection::RustConnection;

use crate::session::X11Session;
use crate::shm::{Mapping, bytes_for, fits};
use crate::windows::Rect;

/// The `GetImage` reply's header before the pixels.
const REPLY_HEADER: usize = 32;

/// A picture: 4-byte BGRX pixels (the fourth byte is not alpha), `stride` bytes a row. It borrows
/// the [`Screen`]'s buffer until the next picture.
#[derive(Debug, Clone, Copy)]
pub struct Image<'a> {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub pixels: &'a [u8],
}

/// An X11 screen to capture. Not shared between threads: a capture thread owns one.
pub struct Screen {
    conn: RustConnection,
    root: xproto::Window,
    size: (u16, u16),
    grab: Grab,
}

enum Grab {
    /// MIT-SHM: the server writes into `map`, attached as `seg`.
    Shared { seg: shm::Seg, map: Mapping },
    /// Plain `GetImage`: the last reply, header included.
    Plain { reply: Vec<u8> },
}

fn x_error(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("X11: {e}"))
}

impl Screen {
    /// Connects to the session's display and checks that its pixels are 32-bit BGRX.
    ///
    /// # Errors
    /// The server refuses the connection, or its pixel format is not 24-bit colour in 32-bit
    /// little-endian pixels.
    pub fn open(session: &X11Session) -> io::Result<Screen> {
        let name = &session.display;
        let (conn, screen_num) = crate::conn::connect(session)?;
        let setup = conn.setup();
        let screen = setup.roots.get(screen_num).ok_or_else(|| x_error(format!("display {name} has no screen {screen_num}")))?;
        check_format(setup, screen)?;
        let (root, size) = (screen.root, (screen.width_in_pixels, screen.height_in_pixels));
        let mut s = Screen { conn, root, size, grab: Grab::Plain { reply: Vec::new() } };
        if let Some(grab) = s.shared(size) {
            s.grab = grab;
        }
        Ok(s)
    }

    /// The screen's size (width, height) as of the last picture.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        (u32::from(self.size.0), u32::from(self.size.1))
    }

    /// Whether pictures come through MIT-SHM (else plain `GetImage`).
    #[must_use]
    pub fn shared_memory(&self) -> bool {
        matches!(self.grab, Grab::Shared { .. })
    }

    /// Captures through plain `GetImage` from now on, even where MIT-SHM works (to compare the two,
    /// or where shared memory is not wanted).
    #[must_use]
    pub fn without_shared_memory(mut self) -> Screen {
        if let Grab::Shared { seg, .. } = std::mem::replace(&mut self.grab, Grab::Plain { reply: Vec::new() }) {
            let _ = self.conn.shm_detach(seg);
        }
        self
    }

    /// A shared buffer for a `size` screen, attached; `None` when the server has no usable MIT-SHM
    /// (a remote display, an old server, or a refusal).
    fn shared(&self, size: (u16, u16)) -> Option<Grab> {
        let conn = &self.conn;
        conn.extension_information(shm::X11_EXTENSION_NAME).ok()??;
        let version = conn.shm_query_version().ok()?.reply().ok()?;
        if (version.major_version, version.minor_version) < (1, 2) {
            return None;
        }
        let map = Mapping::new(bytes_for(size.0, size.1)).ok()?;
        let seg = conn.generate_id().ok()?;
        conn.shm_attach_fd(seg, map.file().ok()?, false).ok()?.check().ok()?;
        Some(Grab::Shared { seg, map })
    }

    /// The whole screen now. The picture borrows this screen's buffer until the next one.
    ///
    /// # Errors
    /// The connection broke or the server refused the request.
    pub fn grab(&mut self) -> io::Result<Image<'_>> {
        self.grab_area(None)
    }

    /// The part of the screen in `rect` (root coordinates), clipped to the screen; an empty
    /// part is an error.
    ///
    /// # Errors
    /// The part is off the screen, the connection broke or the server refused the request.
    pub fn grab_rect(&mut self, rect: Rect) -> io::Result<Image<'_>> {
        self.grab_area(Some(rect))
    }

    fn grab_area(&mut self, rect: Option<Rect>) -> io::Result<Image<'_>> {
        let geometry = self.conn.get_geometry(self.root).map_err(x_error)?.reply().map_err(x_error)?;
        let size = (geometry.width, geometry.height);
        if size != self.size {
            self.resize(size);
        }
        let (x, y, w, h) = match rect {
            None => (0, 0, size.0, size.1),
            Some(r) => clip(r, size).ok_or_else(|| x_error(format!("{r:?} is not on the {}x{} screen", size.0, size.1)))?,
        };
        let len = bytes_for(w, h);
        let pixels = match &mut self.grab {
            Grab::Shared { seg, map } => {
                let cookie = self.conn.shm_get_image(self.root, x, y, w, h, !0, ImageFormat::Z_PIXMAP.into(), *seg, 0).map_err(x_error)?;
                let reply = cookie.reply().map_err(x_error)?;
                let n = usize::try_from(reply.size).unwrap_or(usize::MAX);
                if n < len {
                    return Err(x_error(format!("ShmGetImage gave {n} bytes for a {w}x{h} picture")));
                }
                map.bytes(len)
            }
            Grab::Plain { reply } => {
                let cookie = self.conn.get_image(ImageFormat::Z_PIXMAP, self.root, x, y, w, h, !0).map_err(x_error)?;
                *reply = cookie.raw_reply().map_err(x_error)?;
                reply
                    .get(REPLY_HEADER..REPLY_HEADER + len)
                    .ok_or_else(|| x_error(format!("GetImage gave too few bytes for a {w}x{h} picture")))?
            }
        };
        Ok(Image { width: u32::from(w), height: u32::from(h), stride: usize::from(w) * 4, pixels })
    }

    /// The screen changed size: keep the shared buffer if it still fits, else make a larger one
    /// (or fall back to plain `GetImage`).
    fn resize(&mut self, size: (u16, u16)) {
        self.size = size;
        if let Grab::Shared { map, .. } = &self.grab
            && fits(map.len(), size.0, size.1)
        {
            return;
        }
        let shared = matches!(self.grab, Grab::Shared { .. });
        if let Grab::Shared { seg, .. } = std::mem::replace(&mut self.grab, Grab::Plain { reply: Vec::new() }) {
            let _ = self.conn.shm_detach(seg);
        }
        if let Some(grab) = shared.then(|| self.shared(size)).flatten() {
            self.grab = grab;
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        if let Grab::Shared { seg, .. } = &self.grab {
            let _ = self.conn.shm_detach(*seg);
            let _ = self.conn.flush();
        }
    }
}

/// `rect` clipped to a `size` screen, as `GetImage` takes it; `None` when nothing is left.
fn clip(r: Rect, size: (u16, u16)) -> Option<(i16, i16, u16, u16)> {
    let (sw, sh) = (i64::from(size.0), i64::from(size.1));
    let (x0, y0) = (i64::from(r.x).max(0), i64::from(r.y).max(0));
    let (x1, y1) = ((i64::from(r.x) + i64::from(r.width)).min(sw), (i64::from(r.y) + i64::from(r.height)).min(sh));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some((i16::try_from(x0).ok()?, i16::try_from(y0).ok()?, u16::try_from(x1 - x0).ok()?, u16::try_from(y1 - y0).ok()?))
}

/// The root's pixels must be 24-bit colour in 32-bit little-endian pixels (BGRX in memory): what
/// Xorg, Xwayland and Xvfb use at depth 24 or 32.
fn check_format(setup: &xproto::Setup, screen: &xproto::Screen) -> io::Result<()> {
    let depth = screen.root_depth;
    let bpp = setup.pixmap_formats.iter().find(|f| f.depth == depth).map(|f| f.bits_per_pixel);
    let visual = screen.allowed_depths.iter().flat_map(|d| &d.visuals).find(|v| v.visual_id == screen.root_visual);
    let masks = visual.map(|v| (v.red_mask, v.green_mask, v.blue_mask));
    let ok = matches!(depth, 24 | 32)
        && bpp == Some(32)
        && setup.image_byte_order == ImageOrder::LSB_FIRST
        && masks == Some((0x00ff_0000, 0x0000_ff00, 0x0000_00ff));
    if ok {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "the X11 screen's pixel format is not supported (depth {depth}, {} bits a pixel, {:?} byte order, masks {masks:x?}); \
                 desktop capture needs 24-bit colour",
                bpp.unwrap_or(0),
                setup.image_byte_order
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_is_clipped_to_the_screen() {
        let r = |x, y, width, height| Rect { x, y, width, height };
        assert_eq!(clip(r(10, 20, 100, 50), (1280, 720)), Some((10, 20, 100, 50)));
        assert_eq!(clip(r(-10, -20, 100, 50), (1280, 720)), Some((0, 0, 90, 30)));
        assert_eq!(clip(r(1200, 700, 200, 200), (1280, 720)), Some((1200, 700, 80, 20)));
        assert_eq!(clip(r(1280, 0, 10, 10), (1280, 720)), None);
        assert_eq!(clip(r(0, 0, 0, 10), (1280, 720)), None);
    }
}
