//! What is on the X11 display: its top-level windows, the window under a point, the window that
//! gets keys, focus, and the monitors. It reports; it decides nothing.
//!
//! A top-level window is a viewable child of the root. With a reparenting window manager that
//! child is the manager's frame and the application's own window (the one with `WM_STATE`) is
//! inside it; the frame counts for hit tests and the application's window for everything else.
//! An application is named by its executable's file name (`/proc/<_NET_WM_PID>/exe`) when the
//! window says which local process owns it, else by its `WM_CLASS` class (`XTerm`). `_NET_WM_PID`
//! is the client's own claim, not verified by the server.

use std::io;

use x11rb::connection::Connection as _;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as _, InputFocus, MapState, WindowClass};
use x11rb::rust_connection::RustConnection;

use crate::session::X11Session;

/// A rectangle in root-window pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    #[must_use]
    pub fn contains(&self, x: i32, y: i32) -> bool {
        let (dx, dy) = (i64::from(x) - i64::from(self.x), i64::from(y) - i64::from(self.y));
        (0..i64::from(self.width)).contains(&dx) && (0..i64::from(self.height)).contains(&dy)
    }
}

/// A top-level window as the display reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopWindow {
    /// The application's own window (the client), which takes focus.
    pub id: u32,
    /// The root's child holding it: the window manager's frame, or the client itself.
    pub frame: u32,
    /// `_NET_WM_PID`, when set.
    pub pid: Option<u32>,
    /// The executable's file name, else the `WM_CLASS` class; empty when neither is known.
    pub app_id: String,
    /// `_NET_WM_NAME`, else `WM_NAME`.
    pub title: String,
    /// The client's area on the root window.
    pub rect: Rect,
    /// The frame's area (what covers the screen there).
    pub outer: Rect,
}

/// A monitor (`RandR` 1.5 `GetMonitors`), or the whole screen where `RandR` has none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Monitor {
    pub name: String,
    pub primary: bool,
    pub rect: Rect,
}

struct Atoms {
    wm_state: u32,
    net_wm_pid: u32,
    net_wm_name: u32,
    utf8_string: u32,
    net_active_window: u32,
    net_supporting_wm_check: u32,
}

/// One display's windows and monitors.
pub struct Observer {
    conn: RustConnection,
    root: xproto::Window,
    atoms: Atoms,
}

fn x_error(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("X11: {e}"))
}

impl Observer {
    /// Connects to the session's display.
    ///
    /// # Errors
    /// The server refuses the connection.
    pub fn open(session: &X11Session) -> io::Result<Observer> {
        let (conn, screen_num) = crate::conn::connect(session)?;
        let root = conn.setup().roots.get(screen_num).map(|s| s.root).ok_or_else(|| x_error("the display has no such screen"))?;
        let atom = |name: &str| -> io::Result<u32> {
            Ok(conn.intern_atom(false, name.as_bytes()).map_err(x_error)?.reply().map_err(x_error)?.atom)
        };
        let atoms = Atoms {
            wm_state: atom("WM_STATE")?,
            net_wm_pid: atom("_NET_WM_PID")?,
            net_wm_name: atom("_NET_WM_NAME")?,
            utf8_string: atom("UTF8_STRING")?,
            net_active_window: atom("_NET_ACTIVE_WINDOW")?,
            net_supporting_wm_check: atom("_NET_SUPPORTING_WM_CHECK")?,
        };
        Ok(Observer { conn, root, atoms })
    }

    /// Whether the display still answers.
    #[must_use]
    pub fn alive(&self) -> bool {
        self.conn.get_input_focus().ok().and_then(|c| c.reply().ok()).is_some()
    }

    /// The root window's size.
    ///
    /// # Errors
    /// The server refused the request.
    pub fn screen_size(&self) -> io::Result<(u32, u32)> {
        let g = self.conn.get_geometry(self.root).map_err(x_error)?.reply().map_err(x_error)?;
        Ok((u32::from(g.width), u32::from(g.height)))
    }

    /// The top-level windows that belong to an application, the one in front first.
    ///
    /// # Errors
    /// The server refused a request.
    pub fn top_level(&self) -> io::Result<Vec<TopWindow>> {
        let children = self.conn.query_tree(self.root).map_err(x_error)?.reply().map_err(x_error)?.children;
        Ok(children.into_iter().rev().filter_map(|frame| self.describe(frame)).filter(|w| !w.app_id.is_empty()).collect())
    }

    /// One window as it is now, by its client ID; `None` when it is gone or no longer viewable.
    ///
    /// # Errors
    /// The server refused a request.
    pub fn window(&self, id: u32) -> io::Result<Option<TopWindow>> {
        Ok(self.top_of(id).and_then(|frame| self.describe(frame)).filter(|w| w.id == id))
    }

    /// The top-level window that covers `(x, y)`, menus and other unmanaged windows included.
    ///
    /// # Errors
    /// The server refused a request.
    pub fn window_at(&self, x: i32, y: i32) -> io::Result<Option<TopWindow>> {
        let children = self.conn.query_tree(self.root).map_err(x_error)?.reply().map_err(x_error)?.children;
        for frame in children.into_iter().rev() {
            if let Some(w) = self.describe(frame)
                && w.outer.contains(x, y)
            {
                return Ok(Some(w));
            }
        }
        Ok(None)
    }

    /// The window that keys go to now: the focused window's top level, or the window under the
    /// pointer when the focus follows it.
    ///
    /// # Errors
    /// The server refused a request.
    pub fn focused(&self) -> io::Result<Option<TopWindow>> {
        let focus = self.conn.get_input_focus().map_err(x_error)?.reply().map_err(x_error)?.focus;
        if focus == u32::from(InputFocus::POINTER_ROOT) || focus == self.root {
            let p = self.conn.query_pointer(self.root).map_err(x_error)?.reply().map_err(x_error)?;
            return self.window_at(i32::from(p.root_x), i32::from(p.root_y));
        }
        if focus == x11rb::NONE {
            return Ok(None);
        }
        Ok(self.top_of(focus).and_then(|frame| self.describe(frame)))
    }

    /// Brings a window to the front and gives it the keyboard: through the window manager
    /// (`_NET_ACTIVE_WINDOW`) when there is one, else directly. Returns whether it then has focus.
    ///
    /// # Errors
    /// The server refused a request.
    pub fn focus(&self, id: u32) -> io::Result<bool> {
        let Some(window) = self.window(id)? else { return Ok(false) };
        if self.has_window_manager() {
            let data = [2, x11rb::CURRENT_TIME, 0, 0, 0]; // 2: a pager, which managers obey
            let event = xproto::ClientMessageEvent::new(32, window.id, self.atoms.net_active_window, data);
            let mask = xproto::EventMask::SUBSTRUCTURE_REDIRECT | xproto::EventMask::SUBSTRUCTURE_NOTIFY;
            self.conn.send_event(false, self.root, mask, event).map_err(x_error)?;
        } else {
            let above = xproto::ConfigureWindowAux::new().stack_mode(xproto::StackMode::ABOVE);
            self.conn.configure_window(window.frame, &above).map_err(x_error)?;
            self.conn.set_input_focus(InputFocus::PARENT, window.id, x11rb::CURRENT_TIME).map_err(x_error)?;
        }
        self.conn.flush().map_err(x_error)?;
        // A manager acts on its own time: wait (bounded) for the focus to arrive.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            if self.focused()?.is_some_and(|w| w.id == id) {
                return Ok(true);
            }
            if std::time::Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(10)); // a poll interval inside a deadline loop
        }
    }

    fn has_window_manager(&self) -> bool {
        let check = self.window_property(self.root, self.atoms.net_supporting_wm_check, AtomEnum::WINDOW.into());
        check.ok().flatten().and_then(|v| v.first().copied()).is_some_and(|w| w != 0)
    }

    /// The monitors; one covering the screen when `RandR` reports none. When none is marked
    /// primary, the first is reported as primary (as X clients treat it).
    ///
    /// # Errors
    /// The server refused a request.
    pub fn monitors(&self) -> io::Result<Vec<Monitor>> {
        let reported = self.conn.randr_get_monitors(self.root, true).ok().and_then(|c| c.reply().ok());
        let mut monitors: Vec<Monitor> = reported
            .map_or_else(Vec::new, |r| r.monitors)
            .into_iter()
            .map(|m| {
                let name = self.atom_name(m.name).unwrap_or_else(|| format!("monitor-{}", m.name));
                let rect = Rect { x: i32::from(m.x), y: i32::from(m.y), width: u32::from(m.width), height: u32::from(m.height) };
                Monitor { name, primary: m.primary, rect }
            })
            .collect();
        if monitors.is_empty() {
            let (width, height) = self.screen_size()?;
            monitors.push(Monitor { name: "screen".into(), primary: true, rect: Rect { x: 0, y: 0, width, height } });
        }
        if !monitors.iter().any(|m| m.primary)
            && let Some(first) = monitors.first_mut()
        {
            first.primary = true;
        }
        Ok(monitors)
    }

    fn atom_name(&self, atom: u32) -> Option<String> {
        let reply = self.conn.get_atom_name(atom).ok()?.reply().ok()?;
        Some(String::from_utf8_lossy(&reply.name).into_owned())
    }

    /// The root's child that holds `window` (itself, if it is one); `None` when it is gone.
    fn top_of(&self, window: u32) -> Option<u32> {
        let mut w = window;
        for _ in 0..64 {
            let tree = self.conn.query_tree(w).ok()?.reply().ok()?;
            if tree.parent == self.root {
                return Some(w);
            }
            if tree.parent == x11rb::NONE {
                return None;
            }
            w = tree.parent;
        }
        None
    }

    /// A root child as a [`TopWindow`], if it is viewable. Errors about a window that went away
    /// meanwhile read as `None`.
    fn describe(&self, frame: u32) -> Option<TopWindow> {
        let attrs = self.conn.get_window_attributes(frame).ok()?.reply().ok()?;
        if attrs.map_state != MapState::VIEWABLE || attrs.class == WindowClass::INPUT_ONLY {
            return None;
        }
        let g = self.conn.get_geometry(frame).ok()?.reply().ok()?;
        let border = i32::from(g.border_width);
        let outer = Rect {
            x: i32::from(g.x),
            y: i32::from(g.y),
            width: u32::from(g.width) + 2 * u32::from(g.border_width),
            height: u32::from(g.height) + 2 * u32::from(g.border_width),
        };
        let client = self.client_of(frame).unwrap_or(frame);
        let rect = if client == frame {
            Rect { x: outer.x + border, y: outer.y + border, width: u32::from(g.width), height: u32::from(g.height) }
        } else {
            let cg = self.conn.get_geometry(client).ok()?.reply().ok()?;
            let at = self.conn.translate_coordinates(client, self.root, 0, 0).ok()?.reply().ok()?;
            Rect { x: i32::from(at.dst_x), y: i32::from(at.dst_y), width: u32::from(cg.width), height: u32::from(cg.height) }
        };
        let pid =
            self.window_property(client, self.atoms.net_wm_pid, AtomEnum::CARDINAL.into()).ok().flatten().and_then(|v| v.first().copied());
        let class = self.wm_class(client);
        let app_id = pid.and_then(exe_name).or(class).unwrap_or_default();
        let title = self.title(client);
        Some(TopWindow { id: client, frame, pid, app_id, title, rect, outer })
    }

    /// The window with `WM_STATE` at or under `frame` (two levels down at most).
    fn client_of(&self, frame: u32) -> Option<u32> {
        if self.has_property(frame, self.atoms.wm_state) {
            return Some(frame);
        }
        let mut level = vec![frame];
        for _ in 0..2 {
            let mut next = Vec::new();
            for w in level {
                let children = self.conn.query_tree(w).ok()?.reply().ok()?.children;
                if let Some(c) = children.iter().copied().find(|c| self.has_property(*c, self.atoms.wm_state)) {
                    return Some(c);
                }
                next.extend(children);
            }
            level = next;
        }
        None
    }

    fn has_property(&self, window: u32, atom: u32) -> bool {
        let reply = self.conn.get_property(false, window, atom, AtomEnum::ANY, 0, 0).ok().and_then(|c| c.reply().ok());
        reply.is_some_and(|r| r.type_ != x11rb::NONE)
    }

    fn window_property(&self, window: u32, atom: u32, kind: u32) -> io::Result<Option<Vec<u32>>> {
        let reply = self.conn.get_property(false, window, atom, kind, 0, 16).map_err(x_error)?.reply().map_err(x_error)?;
        Ok(reply.value32().map(Iterator::collect))
    }

    fn text_property(&self, window: u32, atom: u32, kind: u32) -> Option<String> {
        let reply = self.conn.get_property(false, window, atom, kind, 0, 1024).ok()?.reply().ok()?;
        (reply.type_ != x11rb::NONE).then(|| String::from_utf8_lossy(&reply.value).into_owned())
    }

    fn title(&self, window: u32) -> String {
        self.text_property(window, self.atoms.net_wm_name, self.atoms.utf8_string)
            .filter(|t| !t.is_empty())
            .or_else(|| self.text_property(window, AtomEnum::WM_NAME.into(), AtomEnum::ANY.into()))
            .unwrap_or_default()
    }

    /// `WM_CLASS`'s class (its second string).
    fn wm_class(&self, window: u32) -> Option<String> {
        let raw = self.text_property(window, AtomEnum::WM_CLASS.into(), AtomEnum::STRING.into())?;
        let mut parts = raw.split('\0');
        let instance = parts.next().unwrap_or_default();
        let class = parts.next().filter(|c| !c.is_empty()).unwrap_or(instance);
        (!class.is_empty()).then(|| class.to_owned())
    }
}

/// The file name of a local process's executable.
fn exe_name(pid: u32) -> Option<String> {
    let path = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    Some(path.file_name()?.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rect_contains_its_inside_only() {
        let r = Rect { x: -10, y: 5, width: 20, height: 10 };
        assert!(r.contains(-10, 5) && r.contains(9, 14));
        assert!(!r.contains(10, 5) && !r.contains(0, 15) && !r.contains(-11, 5));
    }
}
