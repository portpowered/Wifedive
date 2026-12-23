//! The physical input monitor on X11: `XInput2` raw events from every device, on a thread of its
//! own, telling the person's keyboard and mouse apart from injected input.
//!
//! Raw events reach the root window whatever grabs are active (`XInput` 2.1 and later), and each
//! names its source device. Events from an XTEST device (`… XTEST pointer`, `… XTEST keyboard`)
//! are injected: ours or any other program's, and never the person (as Windows skips
//! `LLMHF_INJECTED` events). Every other device is physical. The list is read again when devices
//! come and go (`XI_HierarchyChanged`).
//!
//! Pointer motion counts only once the pointer is at least [`DEAD_ZONE_PX`] from where it was when
//! the pointer last went quiet (an injected move, or the last physical mouse event that counted),
//! so a resting hand or sensor jitter does not count. Keys, buttons and the wheel always count.
//!
//! The monitor reports each physical event to its callback; what that means (stop the agent's
//! input for a while, release what it holds) is the caller's policy.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::Event;
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;

use crate::session::X11Session;

/// How far, in pixels, the pointer must move before physical motion counts.
pub const DEAD_ZONE_PX: i32 = 8;

/// One physical input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Physical {
    Key,
    Button,
    Wheel,
    Motion,
}

/// The monitor thread: stops and is joined on drop.
pub struct ActivityMonitor {
    conn: Arc<RustConnection>,
    wake: xproto::Window,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn x_error(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("X11: {e}"))
}

/// Whether a device is an XTEST device, by the name the server gives it.
#[must_use]
pub fn is_xtest(name: &str) -> bool {
    name.contains("XTEST")
}

impl ActivityMonitor {
    /// Starts watching the session's display; `on` hears each physical input, on the monitor's
    /// thread (keep it short).
    ///
    /// # Errors
    /// The server refuses the connection or has no `XInput` 2.2.
    pub fn start(session: &X11Session, on: impl FnMut(Physical) + Send + 'static) -> io::Result<ActivityMonitor> {
        let (conn, screen_num) = crate::conn::connect(session)?;
        let root = conn.setup().roots.get(screen_num).map(|s| s.root).ok_or_else(|| x_error("the display has no such screen"))?;
        if conn.extension_information(xinput::X11_EXTENSION_NAME).map_err(x_error)?.is_none() {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "the X11 display has no XInput extension"));
        }
        let v = conn.xinput_xi_query_version(2, 2).map_err(x_error)?.reply().map_err(x_error)?;
        if (v.major_version, v.minor_version) < (2, 2) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("the X11 display has XInput {}.{}, not 2.2", v.major_version, v.minor_version),
            ));
        }
        let raw = xinput::XIEventMask::RAW_KEY_PRESS | xinput::XIEventMask::RAW_BUTTON_PRESS | xinput::XIEventMask::RAW_MOTION;
        let masks = [
            // One raw event per master device, naming the slave that sent it.
            xinput::EventMask { deviceid: xinput::Device::ALL_MASTER.into(), mask: vec![raw] },
            xinput::EventMask { deviceid: xinput::Device::ALL.into(), mask: vec![xinput::XIEventMask::HIERARCHY] },
        ];
        conn.xinput_xi_select_events(root, &masks).map_err(x_error)?.check().map_err(x_error)?;
        // A window of our own to wake the thread with on drop.
        let wake = conn.generate_id().map_err(x_error)?;
        let aux = xproto::CreateWindowAux::new();
        conn.create_window(0, wake, root, -1, -1, 1, 1, 0, xproto::WindowClass::INPUT_ONLY, 0, &aux)
            .map_err(x_error)?
            .check()
            .map_err(x_error)?;
        let injected = xtest_devices(&conn)?;
        let anchor = pointer(&conn, root);
        let conn = Arc::new(conn);
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (conn, stop) = (Arc::clone(&conn), Arc::clone(&stop));
            let mut watch = Watch { root, injected, anchor, on };
            std::thread::Builder::new()
                .name("portos-x11-activity".into())
                .spawn(move || {
                    while !stop.load(Ordering::Acquire) {
                        match conn.wait_for_event() {
                            Ok(event) => watch.event(&conn, event),
                            Err(_) => break,
                        }
                    }
                })
                .map_err(io::Error::other)?
        };
        Ok(ActivityMonitor { conn, wake, stop, thread: Some(thread) })
    }
}

impl Drop for ActivityMonitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let event = xproto::ClientMessageEvent::new(32, self.wake, u32::from(xproto::AtomEnum::NOTICE), [0u32; 5]);
        let _ = self.conn.send_event(false, self.wake, xproto::EventMask::NO_EVENT, event);
        let _ = self.conn.flush();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = self.conn.destroy_window(self.wake);
        let _ = self.conn.flush();
    }
}

struct Watch<F> {
    root: xproto::Window,
    injected: Vec<u16>,
    anchor: Option<(i32, i32)>,
    on: F,
}

impl<F: FnMut(Physical)> Watch<F> {
    fn event(&mut self, conn: &RustConnection, event: Event) {
        let (source, kind) = match event {
            Event::XinputRawKeyPress(e) => (e.sourceid, Some(Physical::Key)),
            // Buttons 4 to 7 are the wheel: a notch is a press and a release, and only presses come.
            Event::XinputRawButtonPress(e) => {
                (e.sourceid, Some(if (4..=7).contains(&e.detail) { Physical::Wheel } else { Physical::Button }))
            }
            Event::XinputRawMotion(e) => (e.sourceid, Some(Physical::Motion)),
            Event::XinputHierarchy(_) => {
                if let Ok(ids) = xtest_devices(conn) {
                    self.injected = ids;
                }
                return;
            }
            _ => return,
        };
        let injected = self.injected.contains(&source);
        match kind {
            Some(Physical::Motion) => {
                let at = pointer(conn, self.root);
                if injected {
                    self.anchor = at.or(self.anchor);
                } else if let Some(p) = at
                    && self.anchor.is_none_or(|a| far(a, p))
                {
                    self.anchor = Some(p);
                    (self.on)(Physical::Motion);
                }
            }
            Some(k) if !injected => {
                if matches!(k, Physical::Button | Physical::Wheel) {
                    self.anchor = pointer(conn, self.root).or(self.anchor);
                }
                (self.on)(k);
            }
            _ => {}
        }
    }
}

fn far(a: (i32, i32), b: (i32, i32)) -> bool {
    let (dx, dy) = (i64::from(a.0) - i64::from(b.0), i64::from(a.1) - i64::from(b.1));
    dx * dx + dy * dy >= i64::from(DEAD_ZONE_PX) * i64::from(DEAD_ZONE_PX)
}

fn pointer(conn: &RustConnection, root: xproto::Window) -> Option<(i32, i32)> {
    let p = conn.query_pointer(root).ok()?.reply().ok()?;
    Some((i32::from(p.root_x), i32::from(p.root_y)))
}

/// The XTEST slave devices now.
fn xtest_devices(conn: &RustConnection) -> io::Result<Vec<u16>> {
    let reply = conn.xinput_xi_query_device(xinput::Device::ALL).map_err(x_error)?.reply().map_err(x_error)?;
    Ok(reply.infos.iter().filter(|d| is_xtest(&String::from_utf8_lossy(&d.name))).map(|d| d.deviceid).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xtest_devices_are_told_by_name() {
        assert!(is_xtest("Virtual core XTEST pointer"));
        assert!(is_xtest("Virtual core XTEST keyboard"));
        assert!(!is_xtest("Xvfb keyboard"));
        assert!(!is_xtest("AT Translated Set 2 keyboard"));
    }

    #[test]
    fn the_dead_zone_is_a_radius() {
        assert!(!far((100, 100), (100, 100)));
        assert!(!far((100, 100), (105, 105)));
        assert!(far((100, 100), (108, 100)));
        assert!(far((100, 100), (94, 94)));
    }
}
