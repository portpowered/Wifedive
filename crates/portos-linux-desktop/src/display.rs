//! Which display a desktop capture would use, from the environment alone: built and tested on every
//! OS, and cheap enough to ask before anything is opened.

use std::io;

/// The message for a Wayland session with no X11 display.
pub const WAYLAND: &str = "desktop capture on Wayland is not supported yet; run under Xorg/Xwayland or set DISPLAY";
/// The message when there is no display at all.
pub const NO_DISPLAY: &str = "no X11 display: DISPLAY is not set (desktop capture needs Xorg, Xwayland or Xvfb)";

/// The X11 display to capture (`DISPLAY`), so that an X11 desktop, Xwayland or Xvfb works.
///
/// # Errors
/// - [`io::ErrorKind::Unsupported`]: a Wayland session with no `DISPLAY` (`WAYLAND_DISPLAY` set,
///   or `XDG_SESSION_TYPE=wayland`). Wayland capture (the portal and `PipeWire`) is not built yet.
/// - [`io::ErrorKind::NotFound`]: no display at all.
pub fn x11_display() -> io::Result<String> {
    resolve(|name| std::env::var(name).ok())
}

fn resolve(var: impl Fn(&str) -> Option<String>) -> io::Result<String> {
    let set = |name: &str| var(name).filter(|v| !v.trim().is_empty());
    if let Some(display) = set("DISPLAY") {
        return Ok(display);
    }
    let wayland = set("WAYLAND_DISPLAY").is_some() || set("XDG_SESSION_TYPE").is_some_and(|t| t.eq_ignore_ascii_case("wayland"));
    if wayland {
        Err(io::Error::new(io::ErrorKind::Unsupported, WAYLAND))
    } else {
        Err(io::Error::new(io::ErrorKind::NotFound, NO_DISPLAY))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn with(vars: &[(&str, &str)]) -> io::Result<String> {
        resolve(|name| vars.iter().find(|(n, _)| *n == name).map(|(_, v)| (*v).to_owned()))
    }

    #[test]
    fn display_wins_even_in_a_wayland_session() {
        assert_eq!(with(&[("DISPLAY", ":0")]).ok().as_deref(), Some(":0"));
        assert_eq!(with(&[("DISPLAY", ":1"), ("WAYLAND_DISPLAY", "wayland-0")]).ok().as_deref(), Some(":1"));
    }

    #[test]
    fn pure_wayland_is_unsupported_and_nothing_is_not_found() {
        for vars in [&[("WAYLAND_DISPLAY", "wayland-0")][..], &[("XDG_SESSION_TYPE", "wayland"), ("DISPLAY", "")]] {
            let e = with(vars).unwrap_err();
            assert_eq!((e.kind(), e.to_string()), (io::ErrorKind::Unsupported, WAYLAND.to_owned()));
        }
        let e = with(&[("XDG_SESSION_TYPE", "tty")]).unwrap_err();
        assert_eq!((e.kind(), e.to_string()), (io::ErrorKind::NotFound, NO_DISPLAY.to_owned()));
    }
}
