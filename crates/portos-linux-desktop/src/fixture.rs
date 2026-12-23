//! Test fixtures (feature `test-util`): a private Xvfb server a test starts itself, and a way to
//! press a key "as the person" on it. Tests never touch the desktop they run in.

use std::io::{self, BufRead as _, BufReader};
use std::process::{Child, Command, Stdio};

use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xtest::ConnectionExt as _;

use crate::session::X11Session;

/// A private Xvfb server (`Xvfb -displayfd`), killed and reaped on drop.
pub struct Xvfb {
    child: Child,
    session: X11Session,
}

impl Xvfb {
    /// Starts one at `width`×`height`, 24-bit; `None` (and why, on standard error) when there is
    /// no `Xvfb` on this machine.
    #[must_use]
    pub fn start(width: u32, height: u32) -> Option<Xvfb> {
        match Self::try_start(width, height) {
            Ok(x) => Some(x),
            Err(e) => {
                eprintln!("skipped: no private Xvfb ({e}); install the xvfb package to run this test");
                None
            }
        }
    }

    fn try_start(width: u32, height: u32) -> io::Result<Xvfb> {
        let mut child = Command::new("Xvfb")
            .args(["-displayfd", "1", "-nolisten", "tcp", "-noreset", "-screen", "0", &format!("{width}x{height}x24")])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut line = String::new();
        let read = child.stdout.take().map(|out| BufReader::new(out).read_line(&mut line));
        let number = line.trim().parse::<u32>();
        if let (Some(Ok(_)), Ok(n)) = (read, number) {
            return Ok(Xvfb { child, session: X11Session::given(format!(":{n}")) });
        }
        let _ = child.kill();
        let _ = child.wait();
        Err(io::Error::other("Xvfb did not report its display"))
    }

    /// The display, to give to the code under test.
    #[must_use]
    pub fn session(&self) -> &X11Session {
        &self.session
    }

    /// Runs `program` with `args` on this display (a window manager, `xterm`), or `None` when it is
    /// not installed. The child is the caller's to kill.
    #[must_use]
    pub fn spawn(&self, program: &str, args: &[&str]) -> Option<Child> {
        Command::new(program)
            .args(args)
            .env("DISPLAY", &self.session.display)
            .env_remove("XAUTHORITY")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()
    }
}

impl Drop for Xvfb {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Presses and releases `keycode` as if on a physical keyboard: an `XInput` 1 device event sent
/// through XTEST as the display's first keyboard that is not an XTEST device, so `XInput2` reports
/// it from that device.
///
/// # Errors
/// The display has no such keyboard or refused the request.
pub fn press_as_person(session: &X11Session, keycode: u8) -> io::Result<()> {
    let x = |e: &dyn std::fmt::Display| io::Error::other(format!("X11: {e}"));
    let (conn, screen) = crate::conn::connect(session)?;
    let root = conn.setup().roots.get(screen).map(|s| s.root).ok_or_else(|| x(&"no screen"))?;
    let devices = conn.xinput_xi_query_device(xinput::Device::ALL).map_err(|e| x(&e))?.reply().map_err(|e| x(&e))?;
    let keyboard = devices
        .infos
        .iter()
        .find(|d| d.type_ == xinput::DeviceType::SLAVE_KEYBOARD && !crate::activity::is_xtest(&String::from_utf8_lossy(&d.name)))
        .and_then(|d| u8::try_from(d.deviceid).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "the display has no physical keyboard device"))?;
    let base = conn.extension_information("XInputExtension").map_err(|e| x(&e))?.ok_or_else(|| x(&"no XInputExtension"))?.first_event;
    // XInput 1's DeviceKeyPress and DeviceKeyRelease are its first events plus 1 and 2.
    for kind in [base + 1, base + 2] {
        conn.xtest_fake_input(kind, keycode, x11rb::CURRENT_TIME, root, 0, 0, keyboard).map_err(|e| x(&e))?.check().map_err(|e| x(&e))?;
    }
    Ok(())
}
