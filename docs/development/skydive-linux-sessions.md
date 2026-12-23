# Skydive on Linux: desktop sessions

Section 5 of the [platform plan](../skydive-platform-plan.md#5-bring-full-wifedive-to-linux) asks for a
session resolver and a qualification matrix. Nothing is implemented; `skydive run --desktop` refuses on
Linux today.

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
