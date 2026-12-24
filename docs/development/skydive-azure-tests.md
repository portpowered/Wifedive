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
| AZ-2 | `join` from the desktop through a real TURN relay: owner audio, panel video, every way to stop | Rung 4 ran through `join` and the relay on the VM (see the guide). Every stop case passed from the Windows desktop on 2026-12-23 ([below](#az-2-stop-cases)); a Mac operator is not yet run |
| AZ-3 | Token injection and rotation, clean stop at expiry, volume ownership, service restarts | Passed on 2026-12-23 ([below](#az-3)). Renewal with the operator offline is out of scope: the owner's ruling is that tokens are injected for a short time per run, and nothing on the VM renews them |
| AZ-4 | The live robot: validation ladder rungs 5–7 with redacted evidence | Rung 5 passed with `--stationary` (camera only). Rungs 6 and 7 passed on 2026-12-23 with the owner's go-ahead ([below](#az-4)); each run of them needs that go-ahead again |

Run them with `scripts/skydive-vm.py trial <name>` (or `trial all`): each prints what it saw and an
`ok` or `FAIL` line per check, with no address, ID or token. Every trial that drives uses
`--robot sim`; the real robot is opened only `--stationary`.

### AZ-2 stop cases

2026-12-23, image `bb0afe24` (66.3 MB) on the `Standard_D2as_v5`, the Windows desktop's release
`join` through coturn on the VM, the far run `--robot sim --no-agent` with a scripted loop of moves.
Each case ended both sides; the far run's line in the session's `runs.jsonl` gives the end reason.

| Trial | How it stops | Result |
| --- | --- | --- |
| `az2-join-stop` | `join --seconds 15` (the same path as Ctrl-C or closing the window) | `join` 0 after 16.4 s, 457 pictures; the far run saw `join closed the pipe`, carried out 15 of 15 moves, `user_stop` |
| `az2-join-break` | Ctrl-Break sent to `join` 15 s after it connected | `join` 0 after 16.3 s, 457 pictures; the far run 15 of 15 moves, `user_stop` |
| `az2-far-seconds` | the far run's `--seconds 20` | `join` 0 after 21.8 s, 597 pictures; the far run 20 of 20 moves, `user_stop` |
| `az2-relay-lost` | `systemctl stop coturn` 5 s into the call (restarted after) | `join` 1, `RELAY_LOST`, after 17.2 s; the far run stopped itself 10 s later and saved `relay_lost`; coturn active again |
| `az2-container-stop` | `docker stop` on the container 5 s into the call | the container's `idle` exited 0; the far run halted and saved `user_stop`; `join` 0 after 7.6 s |

Fixed on the way: with `sleep` as the container's first process, `docker stop` killed the run at
Docker's timeout (10 s on that container): no halt, no run line, and `join` exited 1 with
`RELAY_REMOTE_FAILED` ("the robot's run ended with exit code 137"), seen on image `fab32cb1`. The
image's entrypoint for an attended container is now `skydive-roborock idle`, which passes the stop
on to the runs. Ctrl-Break used to end `join` (or a run) on Windows at once, without its wind-down; it now stops it like Ctrl-C.

### AZ-3

The same day, image and VM. Camera-only trials open the real robot `--stationary`: it never moves
or plays a sound.

| Trial | What it checks | Result |
| --- | --- | --- |
| `az3-volume` | Read-only root, read-only secret and config mounts, owner of every file | Root read-only; the three secret mounts and `robot.toml` read-only; only `/data` writable. No file in the data volume is owned by anyone but 10001; every secret file is 10001, mode 0400 |
| `az3-rotate` | Re-running `secrets` replaces the token file, between runs | With 31 min left, `secrets` wrote the same token again (Port OS hands out a fresh one only under 10 min) and a 20 s camera-only run started on it and exited 0. After the expiry trial (token 62 s past its end), `secrets` wrote a fresh one with 60 min left, and the next run said `the injected Port OS token lets this run go on for 58 min` and exited 0. A fresh token written mid-run is picked up at the next message and moves the stop (unit test `token::tests`; not run live, since it needs a token under 10 min) |
| `az3-expiry` | A run on an injected token ends cleanly at its end | A camera-only run started with 1,779 s left said it could go on for 28 min, warned `expires in 90 s and no fresh one came` and stopped itself after 1,689 s: exit 11, `TOKEN_EXPIRED`, session saved with `token_expired` |
| `az3-restart` | Docker's restart policy on an unattended run | `--restart on-failure:3`, simulator run in a named session. Its process killed from the host: Docker restarted it once and the run continued the named session. `docker stop`: exit 0, `user_stop` saved, not restarted |

Before this, a stationary run sent Port OS nothing after the camera opened: it outlived its token
and its final `disconnect-session` failed. A moving run failed a keep-alive inside Port OS's 60 s
margin, so its own `stop-session` and `end-session` were refused too. The run now stops 90 s before
the token's end, and refuses to start inside that time.

One `az3-rotate` attempt (the first) ended with an error after 10.8 s; the trial did not yet print
the reason. Two reruns passed, and the trial now prints the exit code and reason.

### AZ-4

2026-12-23, with the owner's go-ahead: the real robot driven from the VM's container (image
`bb0afe24`) through `join` from the Windows desktop and coturn on the VM. Fresh tokens came from
`skydive-vm.py secrets`, and `check` passed first. The robot's bounds now read 100–5000 ms in
steps of 50 ms. Each run's timeline was kept with `--record` in the container's volume; this page
gives the times only.

- **Rung 6** (`--no-agent`, a script):
  - The robot was off the dock and under remote control at 20.2 s.
  - `F0.3 L90 R90` took 5.3 s and the macro `@wiggle` (`L30 R30`, from `--macros`) 1.7 s.
  - Stop ended `F1.5` after 735 ms of its 5 s.
  - Go home sent no stop, and the robot was charging a minute later.
  - The first attempt failed before moving: `start-session` returned `OUTCOME_UNKNOWN` at 24 s
    and the run exited 6. A retry a minute later passed. The Port OS side gave up there, not
    the CLI's 45 s limit.
- **Rung 7** (the model, two 120 s runs of one session):
  - Run 1 moved twice (0.1 m, a 23° turn), pressed Go home and saved the task "Survey near
    dock" as done.
  - In run 2 the server refused the saved history. The call started again with the tasks and
    notes and without the conversation, and the session says so (`the saved conversation was
    dropped; tasks and notes kept`).
  - The model then added and finished a task of its own, but did not go home. `return-to-dock`
    sent afterwards docked the robot.
  - `sessions show` lists both runs and three tasks. The notes are sealed by the server: since
    this run it names the task each one belongs to rather than printing a blank line.

### AZ-5: exploring the house (2026-12-23)

The model tours the house for 4 minutes with `briefs/explore.txt`
(`--instructions @/data/explore.txt --seconds 240 --session ...`), from the robot VM's container. The
status line shows the time left, and the brief says to press GO HOME under a minute.

| Run | Result |
| --- | --- |
| 1 | Every move was refused with HTTP 404 while a Port OS change was going out; `stop-session` worked again a few minutes later. Not a Skydive fault. |
| 2 | 19 moves, all carried out: 5 m forward and 525° of turns in the first 90 s. Then the model marked its "explore and return" task done and took no action for the last 150 s; it never pressed GO HOME, so the robot was sent home by hand. |
| 3 | After the brief said the tour lasts until the last minute and is marked done only after GO HOME: 39 moves, all carried out, 13 m forward and 765° of turns over 160 s. It named three rooms (laundry, bathroom, living area) as tasks with notes, pressed GO HOME at 180 s with a minute left, and the robot docked by itself. Model reaction 3.4 s; the robot took 1.5 s a move. |

## Linux desktop (D)

| Trial | What it shows | Status |
| --- | --- | --- |
| D1 | Generic `computer-use` sessions and observations on a graphical VM | Passed on Xvfb and on a real Xorg login with Xfce ([below](#d1-on-a-real-login-2026-12-23)) |
| D2 | Wifedive capture, RTC and guarded input | Partial pass on Xvfb, scripted with no model (see below). On a real Xorg login (Xfce, logind seat), capture, guarded input and takeover passed through `wifedive test` ([below](#desktop-self-test-wifedive-test)). A hardware keyboard and mouse and a live model are not run yet |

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
| D2: `wifedive run --desktop --display-grant primary` against the fake server, 30 s | Granted monitor `screen` (1280x800). The first frame reached the fake server over WebRTC 200 ms after start. Video ran at 30.0 fps with a 33.3 ms frame interval (median, p95 and max; 899 frames, 15 IDR). The server's move, click, text and Enter reached the xterm 0.4 s after start. CPU was 12% of one core while the call was open (capture, H.264 and RTC); RSS was 65 MB, steady. The run ended on `--seconds` and exited 0. |
| D2: guarded input into the xterm | Typing 6 characters and Enter took 42 ms, and the xterm received them. In 5 takeovers, the person's key let go of a held button within 1.3 ms (median 0.6 ms), and the next step was refused with `USER_ACTIVE` each time. Keys with no application window focused were refused (`OUTSIDE_GRANT`). Revocation let go of a held button in 0.3 ms, and every later step was refused with `DISPLAY_GRANT_REQUIRED`. |
| Capture alone (debug build, `portos-linux-desktop` test) | 1280x720 through MIT-SHM took 0.5 ms a picture, and through `GetImage` 15.8 ms. |

Cost: nothing extra; the VM was already running for the robot trials.

Use separate prebuilt native artifacts, a real user login and the display stack under test. Keep x86-64,
ARM64, Xorg and Wayland results separate. Try a local ARM VM first.

### D1 on a real login (2026-12-23)

The same D1 run as on Xvfb, on a short-lived `Standard_D2as_v5` (Ubuntu 24.04: Xorg with the dummy video
driver at 1920x1080, lightdm auto-logon into Xfce with xfwm4's compositor on). The release test binary ran
from SSH with no `DISPLAY`. The engine bound to the active local login (`:0`, logind session `c1`) through
the session resolver and drove one disposable `xterm` among Xfce's own windows (xfwm4, three panels,
xfdesktop).

| Run | Result |
| --- | --- |
| D1: `computer-use` engine, native Linux backend, `allowed_apps = ["xterm"]` | `list-windows` showed only the xterm (median 8.1 ms over 20 calls). `observe` of the xterm gave a 484x316 JPEG in 9.8 ms median, 13.2 ms p95 (30 calls; a debug build took 106 ms, mostly JPEG encoding). Observing xfwm4 was refused with `TARGET_NOT_ALLOWED`. `click` took 14 ms, `type-text` (5 characters) 36 ms and `press-key` 14 ms, and the xterm received the line. Once it closed, `click` on the old observation was refused with `STALE_OBSERVATION`. RSS was 5.8 MB. |

Cost: about $0.05 (the VM ran about 20 minutes and was deleted).

## Desktop self-test (`wifedive test`)

`wifedive test` runs each OS's live desktop checks and prints one line each; `--input` adds real input
and `--takeover` a person's ([the CLI guide](../guides/cli.md#the-wifedive-command-line)). It ran on
2026-12-23 on the owner's desktop and on two short-lived Azure desktop VMs in West US 2. Both VMs were
`Standard_D2as_v5` in a separate resource group, one after the other (the region's quota is 4 vCPUs and the
robot VM holds 2), and were deleted when done. The Windows binary was a release build with a static C
runtime; on Linux the debug build from the robot VM was used.

| Desktop | Result |
| --- | --- |
| Owner's Windows 11 desktop, one 3840x2160 display at 150 % | `--input`: all checks passed. Capture took 80.6 ms a picture, median (p95 93.3 ms; 480 ms in a debug build). The hooks saw the 2 moves and F24 as 4 injected events and 0 physical. All 5 pointer landings were exact. `--takeover`, later the same day with the owner moving the mouse: all 6 checks passed; the person's mouse movement was seen 0.0 ms after it happened and moved the input epoch, so a running step would stop. The first attempt failed only because no one touched the mouse within 120 s. |
| Azure Windows Server 2022 (Desktop Experience), auto-logon console session, 1024x768 | Run in the logged-in session (an interactive scheduled task), `--input`: all checks passed. Capture took 16.0 ms (p95 31.6 ms). Injected input was seen as 4 injected and 0 physical, and all 5 landings were exact. From SSH (no desktop) capture was refused with "Access is denied" and the pointer could not be read, so the run exited 1 with `SELF_TEST_FAILED`, as it should. `--takeover` not run: there is no person or hardware input on the VM. |
| Azure Ubuntu 24.04: Xorg with the dummy video driver (one 1920x1080 monitor), lightdm auto-logon into Xfce, a logind session on seat0 | Run from SSH with no `DISPLAY`: it bound to the active local login through logind. With `--takeover`, all 6 checks passed. Capture through MIT-SHM took 0.4 ms (p95 0.4 ms). The 3 guarded XTEST moves landed and were not taken for the person's. The "person" was a uinput virtual mouse (a kernel input device that Xorg treats as physical, not XTEST) moving 50 px; the guard counted it and refused the next step with `USER_ACTIVE`. `wifedive check` named display `:0` and monitor `DUMMY0`. |

**Limits:** the Linux "person" is a virtual kernel device; Windows' takeover ran with a real person
only on the owner's desktop. The dummy video driver has no GPU, so its capture time is a lower
bound. macOS is not available on Azure, so its checks (Screen Recording, displays, capture) are not run
yet. No model was involved.

Cost: about $0.15 for both VMs (about 30 minutes of Windows and 25 minutes of Linux).

## Ring camera (R)

The owner's Ring Stick Up Cam (a pan-and-tilt model) through Port OS, camera only. Skydive cannot
reach the Ring's own WebRTC peer: in a single-peer session ICE connected, but DTLS failed, because
the Ring's side uses an RSA certificate and Skydive's DTLS stack (str0m with its Rust crypto) takes
ECDSA only. A shared session (`--camera-session shared`) is answered by Port OS's relay instead,
which Skydive's DTLS accepts. That session lasts only while its message request is held
(`GET /message-requests/{id}/hold`); without the hold the relay sent two short bursts of video
with no keyframe and stopped.

| Rung | Run | Pass condition |
| --- | --- | --- |
| R1 | `--robot portos --endpoint <ring> --stationary --no-agent --camera-session shared`, 10 s | first picture under 20 s, the hold opened, `disconnect-session` and the hold closed at the end |
| R2 | The same for 2 minutes | pictures the whole time, no camera lost |
| R3 | The model with the camera only, 60 s | the call opens and the model gets pictures the whole time; no move or sound goes out |
| R4 | `--pan-tilt`: a script, then the model, pans and tilts the camera | every pan and tilt carried out and seen in the picture; nothing drives |
| R5 | `--pan-tilt`: sounds on the camera's speaker; its microphone to the model | the sound plays on the camera (its own microphone hears it); the model gets the microphone the whole run |

`alarm/ring-alarm` (the siren) is never sent.

### R1 and R2 (2026-12-23, the owner's desktop)

- **R1:** the answer came 2.2 s after the offer and the first picture 2.1 s after the run started
  its camera. In 8 s the recording got 2.1 MB of H.264: 4 keyframes with their SPS and PPS and
  212 other frames. Ending the run sent `disconnect-session`, and Port OS ended the hold with
  `DETACHED`.
- **R2:** 115 s, 27.6 MB of 1920x1080 H.264: 2,771 frames (about 24 a second) with no gap. The
  panel took 1,091 pictures. 116 s of the camera's audio arrived. The run exited 0.
- **R3:** the model for 60 s with instructions that this is a fixed camera: the call opened 4.9 s
  in, 553 pictures went to the model, the camera round trip was 20–36 ms, and the model took no
  action. What it said is not recorded (a stationary run plays no sound and keeps no transcript
  without `--session`). The owner's microphone was on for this run by default; use
  `--owner-mic off` for camera trials.
- **R4:** with `--pan-tilt`, a script panned 45° left, 90° right and 45° left, then pressed STOP:
  all three pans were carried out (2.1, 4.0 and 1.8 s for Port OS to answer), with `step-ptz`
  reporting the angle asked, and the picture changed after each pan. Then the model for 60 s,
  told to look around by panning: it typed L45, R45 and R45, all carried out and each seen in the
  picture, with STOP between them. No `remote-control` message and no sound went out.
  Tilt, added after: a script ran `U20`, `L30`, `R30 D20`. The camera reported 15° each way for
  the tilts (the end of its range from where it was), 30° for the pans, and the picture changed
  after all four. The model, told it could pan and tilt, typed R90, D20 and R45 in 60 s, all
  carried out and seen.
- **R5:** a script pressed the happy and sad sounds. Both went out over the camera's session
  (no `media-player`), and the microphone was shut for 2.4 s while they played. Decoded from the
  recording (which is not gated), the camera's own microphone went from room noise (RMS about
  11) to RMS 2,886 0.4 s after the first sound and about 600 after the second: the sounds played
  on its speaker. In the 60 s model run above, 60 s of the camera's microphone reached the
  model while it panned and tilted. The Roborock's microphone, in a 15 s camera-only run, passed
  13.4 s to the mixer.

## Cost

| Item | Note |
| --- | --- |
| `Standard_D2as_v5` | About USD 60–70 a month while running. Check West US 2 on-demand prices before each trial and report cost per valid pass. |
| Stopped VM | Deallocating stops compute charges; disks and public addresses still bill. |
| Other sizes | A 1-vCPU size finds the lower bound; a larger one serves the first Wayland comparison. |

Delete trial VMs and their disks when the trial ends, with the owner's go-ahead.
