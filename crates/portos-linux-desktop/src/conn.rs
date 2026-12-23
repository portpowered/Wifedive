//! Opening an [`X11Session`]: its display, with its own authority file when the resolver found
//! one (a service bound to a login), else as Xlib does (`XAUTHORITY`, `~/.Xauthority`).

use std::io;

use x11rb::reexports::x11rb_protocol::parse_display::parse_display;
use x11rb::reexports::x11rb_protocol::xauth::Family;
use x11rb::rust_connection::{DefaultStream, RustConnection};

use crate::session::X11Session;
use crate::xauth;

/// The first X display's TCP port.
const X_TCP_PORT: u32 = 6000;

fn refused(display: &str, e: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionRefused, format!("cannot open the X11 display {display}: {e}"))
}

/// The authority file's numbers for x11rb's address families.
fn family_number(f: Family) -> Option<u16> {
    [(Family::LOCAL, xauth::FAMILY_LOCAL), (Family::INTERNET, 0), (Family::INTERNET6, 6), (Family::WILD, xauth::FAMILY_WILD)]
        .into_iter()
        .find_map(|(known, n)| (known == f).then_some(n))
}

/// Connects to the session's display; returns the connection and its default screen.
///
/// # Errors
/// The display name does not parse, or no address of it accepts the connection.
pub fn connect(session: &X11Session) -> io::Result<(RustConnection, usize)> {
    let name = &session.display;
    let parsed = parse_display(Some(name)).map_err(|e| refused(name, e))?;
    // x11rb computes the TCP port 6000 + n without a check and panics past 65535.
    if u32::from(parsed.display) > u32::from(u16::MAX) - X_TCP_PORT {
        return Err(refused(name, "no such display number"));
    }
    let Some(path) = &session.xauthority else {
        return x11rb::connect(Some(name)).map_err(|e| refused(name, e));
    };
    let cookies = xauth::parse(&std::fs::read(path).unwrap_or_default());
    let screen = usize::from(parsed.screen);
    let mut last = None;
    for addr in parsed.connect_instruction() {
        match DefaultStream::connect(&addr) {
            Ok((stream, (family, address))) => {
                let auth = family_number(family).and_then(|f| xauth::find(&cookies, f, &address, parsed.display));
                let (auth_name, auth_data) = auth.unwrap_or_default();
                let conn =
                    RustConnection::connect_to_stream_with_auth_info(stream, screen, auth_name, auth_data).map_err(|e| refused(name, e))?;
                return Ok((conn, screen));
            }
            Err(e) => last = Some(e),
        }
    }
    Err(refused(name, last.map_or_else(|| "no address to connect to".to_owned(), |e| e.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_display_number_past_the_last_port_is_refused_not_a_panic() {
        let e = connect(&X11Session::given(":65530")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::ConnectionRefused);
        assert!(e.to_string().contains("no such display number"), "{e}");
    }
}
