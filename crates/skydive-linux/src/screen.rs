//! One X11 screen, captured on demand: the root window (every monitor) as 4-byte BGRX pixels.
//!
//! With MIT-SHM (a local server, version 1.2) the server writes each picture straight into one
//! shared buffer that is reused for every picture. Without it each picture is a plain `GetImage`
//! reply, read into the connection's reply buffer (one allocation of the picture's size a picture).

use std::io;

use skydive::{Frame, Size};
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::shm::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _, ImageFormat, ImageOrder};
use x11rb::rust_connection::RustConnection;

use crate::display;
use crate::shm::{Mapping, bytes_for, fits};

/// The `GetImage` reply's header before the pixels.
const REPLY_HEADER: usize = 32;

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
    /// Connects to the X11 display (`DISPLAY`) and checks that its pixels are 32-bit BGRX.
    ///
    /// # Errors
    /// No display or a Wayland session ([`crate::x11_display`]), the server refuses the connection,
    /// or its pixel format is not 24-bit colour in 32-bit little-endian pixels.
    pub fn open() -> io::Result<Screen> {
        let name = display::x11_display()?;
        let (conn, screen_num) = x11rb::connect(Some(&name))
            .map_err(|e| io::Error::new(io::ErrorKind::ConnectionRefused, format!("cannot open the X11 display {name}: {e}")))?;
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

    /// The screen's size as of the last picture.
    #[must_use]
    pub fn size(&self) -> Size {
        Size::new(u32::from(self.size.0), u32::from(self.size.1))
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

    /// The screen now, as BGRX pixels (`Frame::Bgra`; the fourth byte is not alpha). The frame
    /// borrows this screen's buffer until the next picture.
    ///
    /// # Errors
    /// The connection broke or the server refused the request.
    pub fn grab(&mut self) -> io::Result<Frame<'_>> {
        let geometry = self.conn.get_geometry(self.root).map_err(x_error)?.reply().map_err(x_error)?;
        let size = (geometry.width, geometry.height);
        if size != self.size {
            self.resize(size);
        }
        let (w, h) = size;
        let len = bytes_for(w, h);
        let pixels = match &mut self.grab {
            Grab::Shared { seg, map } => {
                let cookie = self.conn.shm_get_image(self.root, 0, 0, w, h, !0, ImageFormat::Z_PIXMAP.into(), *seg, 0).map_err(x_error)?;
                let reply = cookie.reply().map_err(x_error)?;
                let n = usize::try_from(reply.size).unwrap_or(usize::MAX);
                if n < len {
                    return Err(x_error(format!("ShmGetImage gave {n} bytes for a {w}x{h} screen")));
                }
                map.bytes(len)
            }
            Grab::Plain { reply } => {
                let cookie = self.conn.get_image(ImageFormat::Z_PIXMAP, self.root, 0, 0, w, h, !0).map_err(x_error)?;
                *reply = cookie.raw_reply().map_err(x_error)?;
                reply
                    .get(REPLY_HEADER..REPLY_HEADER + len)
                    .ok_or_else(|| x_error(format!("GetImage gave too few bytes for a {w}x{h} screen")))?
            }
        };
        Ok(Frame::Bgra { width: u32::from(w), height: u32::from(h), stride: usize::from(w) * 4, pixels })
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
