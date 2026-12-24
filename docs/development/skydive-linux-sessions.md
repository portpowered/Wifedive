# Skydive on Linux: desktop sessions

Section 5 of the [platform plan](../skydive-platform-plan.md#5-bring-full-wifedive-to-linux) asks for a
session resolver and a qualification matrix. The X11 part is built; Wayland is not.

**What exists (X11).** `portos-linux-desktop` resolves the session (F13). It uses `DISPLAY` (and
`XAUTHORITY`) when the process has them. Otherwise it takes the active local X11 login of the same user
from systemd-logind (`/run/systemd/sessions`), with that login's `DISPLAY` and `XAUTHORITY`. A Wayland
session is refused (`PLATFORM_UNSUPPORTED`). A process with logins but no local X11 one (an SSH shell, a
service) is refused with `NO_INTERACTIVE_SESSION`, and a process with no logind state and no `DISPLAY` with
`SCREEN_CAPTURE_UNAVAILABLE`. Capture, the computer-use backend (`backend = "native"`) and `wifedive run
--desktop` use the resolver. Input goes through XTEST only behind the guards: a display grant on RandR
monitors, target and own-window checks, an XInput2 raw-event monitor that treats any non-XTEST device as the
person taking over, and revocation. The X11 build option is `skydive-linux`'s `input` feature. The consent
path is `--display-grant` on the command line; there is no tray consent or sharing indicator on Linux yet.

**Not yet.** Wayland (portal, PipeWire), Xfce on Xorg with a real login, the user-session daemon launching
the worker in the login, ARM64, and physical takeover on real hardware. The plan asks for that last one
before control is enabled. Today it is checked only with a synthetic non-XTEST device on Xvfb.

| Session | Capture | Input | Audio | Role |
| --- | --- | --- | --- | --- |
| X11 / Xorg (Xfce) | X11, behind a dedicated build option and its own consent path | X11, only after the guard checks | PipeWire | First Azure desktop target (D1, D2) |
| Xvfb | X11 on a virtual display | X11 | none needed | Tests and fixtures only |
| Wayland (GNOME, Plasma) | xdg-desktop-portal ScreenCast, frames over PipeWire | RemoteDesktop portal | PipeWire | Qualified per compositor on local Ubuntu VMs |
| Headless robot | none | none | pushed audio only | Needs no session at all |

Rules from the plan:

- The user-session daemon launches the worker as a separate process in the interactive user's login. A
  service with no verified interactive binding refuses desktop access.
- Never fall back to X11 after a portal denial. Test Xfce on Xorg and Xfce on Wayland separately.
- Check portal selection, PipeWire format, fractional scaling, device grants, interruption and revocation,
  including a capture-only compositor and a missing backend.
- Missing target, takeover or revocation evidence limits a session to viewing at most.
- The headless robot build leaves the resolver out entirely. A successful Azure robot session certifies only
  the headless deployment.
- Repeat on native x86-64 and ARM64; validate physical takeover on hardware before enabling control.

Tests: F10, F12 and F13 in the [functional matrix](skydive-platform-tests.md); cloud trials D1 and D2 in
[Azure tests](skydive-azure-tests.md).
