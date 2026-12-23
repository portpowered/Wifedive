# Skydive Azure tests

Trials from section 6 of the [platform plan](../skydive-platform-plan.md#6-decide-when-to-use-azure). All
run in West US 2. **Every VM create, resize or delete, and every live robot rung, needs the owner's
go-ahead each time.** Results so far are in the cloud VM guide
([where each rung stands](../guides/skydive-cloud-vm.md#where-each-rung-stands)); this page does not repeat
them.

## Headless robot (AZ)

| Trial | What it shows | Status |
| --- | --- | --- |
| AZ-1 | Minimal image on the VM: `--version`, simulator smoke, `check` with injected tokens, JSON logs, exit codes, size and resources | Passed for rungs 1–3 on a `Standard_D2as_v5`; the distroless image is 66 MB, under the 150 MB target (see the guide) |
| AZ-2 | `join` from the desktop through a real TURN relay: owner audio, panel video, every way to stop | Rung 4 ran through `join` and the relay on the VM (see the guide); a Mac operator and the stop cases are not yet run |
| AZ-3 | Token injection and rotation, renewal with the operator offline, clean stop at expiry, volume ownership, service restarts | Not yet |
| AZ-4 | The live robot: validation ladder rungs 5–7 with redacted evidence | Rung 5 passed with `--stationary` (camera only, see the guide); rungs 6–7 move the robot and need the owner's go-ahead each time |

## Linux desktop (D)

| Trial | What it shows | Status |
| --- | --- | --- |
| D1 | Generic `computer-use` sessions and observations on a graphical VM | Partial pass on Xvfb (see below); a real login with Xorg is not run yet |
| D2 | Wifedive capture, RTC and guarded input | Partial pass on Xvfb, scripted with no model (see below); a real login, a real keyboard and mouse and a live model are not run yet |

### D1 and D2 on Xvfb (2026-12-23)

These runs used the existing `Standard_D2as_v5` (2 vCPU, x86-64, Ubuntu 24.04). The display was a private
1280x800 Xvfb with openbox as the window manager and one disposable `xterm` that writes the line typed into
it to a file. The builds were release builds at the P4 Linux branch. No VM was created or resized.
**Limits:** Xvfb is not a real login (no Xorg, no Xfce, no logind seat). The person's input is a synthetic
non-XTEST device, not hardware. D2 is a **scripted run**: the fake Skydive server on loopback stands in for
the model, so no sign-in or model was involved.

| Run | Result |
| --- | --- |
| D1: `computer-use` engine, native Linux backend, `allowed_apps = ["xterm"]` | Session started. `list-windows` showed only the xterm (median 3.0 ms over 20 calls). `observe` of the xterm gave a 484x316 JPEG in 8.2 ms median, 9.4 ms p95 (30 calls). `click` took 14 ms, `type-text` (5 characters) 35 ms and `press-key` 15 ms, and the xterm received the line. Once the xterm closed, `click` on the old observation was refused with `STALE_OBSERVATION`. The process used 230 ms of CPU in 0.4 s; RSS was 6.5 MB. |
| D2: `skydive run --desktop --display-grant primary` against the fake server, 30 s | Granted monitor `screen` (1280x800). The first frame reached the fake server over WebRTC 200 ms after start. Video ran at 30.0 fps with a 33.3 ms frame interval (median, p95 and max; 899 frames, 15 IDR). The server's move, click, text and Enter reached the xterm 0.4 s after start. CPU was 12% of one core while the call was open (capture, H.264 and RTC); RSS was 65 MB, steady. The run ended on `--seconds` and exited 0. |
| D2: guarded input into the xterm | Typing 6 characters and Enter took 42 ms, and the xterm received them. In 5 takeovers, the person's key let go of a held button within 1.3 ms (median 0.6 ms), and the next step was refused with `USER_ACTIVE` each time. Keys with no application window focused were refused (`OUTSIDE_GRANT`). Revocation let go of a held button in 0.3 ms, and every later step was refused with `DISPLAY_GRANT_REQUIRED`. |
| Capture alone (debug build, `portos-linux-desktop` test) | 1280x720 through MIT-SHM took 0.5 ms a picture, and through `GetImage` 15.8 ms. |

Cost: nothing extra; the VM was already running for the robot trials.

Use separate prebuilt native artifacts, a real user login and the display stack under test. Keep x86-64,
ARM64, Xorg and Wayland results separate. Try a local ARM VM first.

## Cost

| Item | Note |
| --- | --- |
| `Standard_D2as_v5` | About USD 60–70 a month while running. Check West US 2 on-demand prices before each trial and report cost per valid pass. |
| Stopped VM | Deallocating stops compute charges; disks and public addresses still bill. |
| Other sizes | A 1-vCPU size finds the lower bound; a larger one serves the first Wayland comparison. |

Delete trial VMs and their disks when the trial ends, with the owner's go-ahead.
