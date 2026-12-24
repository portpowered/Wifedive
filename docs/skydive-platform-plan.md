# Skydive and Wifedive on macOS and Linux — plan

Status: proposed (2026-12-22), baseline `d2b5f79`. Cloud: **Azure**, Linux VMs in West US 2
(Quincy, Washington), as the [2026-12-20 design](superpowers/specs/2026-12-20-skydive-robot-ux-sessions-and-cloud-design.md#7-deploying-on-the-cloud-vm)
decided. An earlier draft of this plan named GCP; every cloud step below is Azure.
Companion documents: the [Windows plan](skydive-windows-plan.md) (the interactive product's baseline),
the [library guide](guides/skydive-library.md), the [cloud VM guide](guides/skydive-cloud-vm.md), the
[computer-use contract](computer-use-contract.md) and the [test matrix](skydive-test-matrix.md).

Build a separate native CLI and worker pair for each OS and CPU. Keep one `portos wifedive` command
implementation. The CLI sends a request to the running daemon. The daemon dispatches to the installed
`portos-skydive-worker`, which links the session library, computer-use policy and one target adapter. The
CLI takes a runtime dependency on that installed plugin. It needs no Skydive library dependency.

For Linux computer use on Azure, first try a private x86-64 VM in West US 2 running Xfce on Xorg, at the
smallest 2-vCPU burstable size. In the local Xfce sizing experiment, half a CPU was the lowest tested quota
that met every screenshot deadline and sustained the short video target. Try a 1-vCPU size to find the
lower bound, and a larger size for the first Wayland comparison. Check West US 2 on-demand prices before
each trial and report cost per valid pass. No native Linux support or minimum VM size has been verified.

The headless robot already runs on the Mac. The Linux ARM64 Roborock simulator completed 72 of 72 turns
under Docker Desktop with a one-CPU, 256 MiB limit. That excludes the desktop and model. Test the native
Mac viewer next, and the first real camera session locally once the stationary safeguards are in place.

## Where the code stands (2026-12-23)

| Plan item | State |
| --- | --- |
| Cloud provider | Azure, per the 2026-12-20 design (sections 7 and 11, milestone R6). The [cloud VM guide](guides/skydive-cloud-vm.md) is provider-neutral: one Linux VM with Docker and injected short-lived tokens. A `Standard_D2as_v5` VM in West US 2 runs the robot image and a coturn relay; `scripts/skydive-vm.py` injects the tokens, starts and stops the container, joins a run from the owner's desktop and runs the AZ and resource trials (`trial`, redacted output). Ladder rungs 1–7 passed; rungs 6 and 7 drove the real robot from the VM with the owner's go-ahead on 2026-12-23 ([results](guides/skydive-cloud-vm.md#where-each-rung-stands)). |
| Headless robot image (P2) | Built on distroless, 66 MB (AZ-1 target 150 MB), with a size-checked smoke test in CI: [Dockerfile](../docker/skydive-roborock/Dockerfile), [image README](../docker/skydive-roborock/README.md). Release builds per-OS and per-CPU bundles and, on a tag, one image per CPU ([release plan](release-plan.md) section 3a; the jobs have not run on a tag yet). |
| P0 baseline | The Clippy, letters and idle-drop failures are fixed on `main` (from PR 101). Some process tests still time out now and then on CI runners (store, catalog, voice, browser); they pass on a rerun. |
| P1 session split | Steps 2 to 4 are done: `portos-desktop-contract` holds the portable key and screen geometry, Win32 code builds only on Windows (from PR 99), and the engine lives in its own package, `portos-skydive-session`, which names no desktop module. `skydive` and the Wifedive worker (`portos-skydive`) both depend on it, and `skydive`'s graph does not include the worker (`crates/skydive/tests/dependency_rule.rs`). The engine's own OS needs (the loop's timer, thread priority, the atomic file replace) are in `edge::platform`. Step 5 is in code: the Windows desktop package, `skydive-windows`, holds the engine's Windows adapters behind the engine's traits (the capture lane and the avatar's windows, the overlay window, the hooks, the `SendInput` sink and display list, the session watch, the window probe and the system audio edge), and the sound devices are their own package, `skydive-sound` (WASAPI). The engine and the input and audio crates have no Windows desktop edge. The media crate's own capture and encode (DXGI, Windows Graphics Capture, Media Foundation) stay in `portos-skydive-media`, and the engine keeps the display grant's `portos-computer-use` edge until the engine carve. The owner's check on a real Windows desktop is still to run. |
| Linux computer use | X11 (P4): `portos-linux-desktop` holds capture (MIT-SHM, `GetImage` fallback), XTEST, windows, RandR monitors, an XInput2 activity monitor and the session resolver (F13: `DISPLAY`, else the active local X11 login; a service with none gets `NO_INTERACTIVE_SESSION`). `portos-computer-use` has a native Linux backend (D1) and the takeover policy (`USER_ACTIVE`). `skydive-linux` adds guarded input (F12): display grant, target and own-window checks, takeover with held input let go, and revocation. `wifedive run --desktop` with the model uses it on Linux with `--display-grant`. D1 and D2 pass on Xvfb on the Azure VM, scripted with no model ([results](development/skydive-azure-tests.md#d1-and-d2-on-xvfb-2026-12-23)). On a real Xorg login (Xfce, logind seat0, on a short-lived Azure VM) `wifedive test --takeover` passed capture, guarded input and takeover, with a uinput virtual mouse as the person ([results](development/skydive-azure-tests.md#desktop-self-test-wifedive-test)). D1 passed on that real login too. Not yet: physical takeover on hardware (section 5 asks for it before control is enabled), Wayland (portal and PipeWire; pure Wayland is refused with `PLATFORM_UNSUPPORTED`), the user-session daemon and ARM64. **Decided by the owner:** the CLI may drive a Linux desktop through the guarded input before the hardware takeover check; F12 with a real keyboard and mouse is still to run. The CLI's consent is the `--display-grant` flag, with no tray or sharing indicator. |
| macOS computer use | Capture first: `skydive-macos` captures one display with ScreenCaptureKit and checks the Screen Recording grant without prompting. It is built and linted for `aarch64-apple-darwin` but has not run on a Mac; there is no input yet, and `wifedive run --desktop` still refuses macOS. |
| Robot latency | Port OS move-batch is live, and Skydive starts the camera with remote control, keeps remote control alive and stops on hold release (`981fb873`, `d2b5f79d`). Through the VM and the relay the model's reaction was 410–620 ms, of which the network was 25 ms. |
| Stationary camera mode (P5) | `--stationary` opens the robot's camera only: no `remote-control` message, every move and sound refused. Rung 5 used it on the real robot. |
| Remote authorization and stops (P5: AZ-2, AZ-3) | Passed on the VM on 2026-12-23 ([Azure tests](development/skydive-azure-tests.md)). Every way to stop a `join` ends both sides with the documented code, `docker stop` included: the attended container's first process is now `skydive-roborock idle`, which passes the stop to the runs. Tokens are injected per run and never renewed on the VM (the owner's ruling, so no token supervisor): re-running `secrets` replaces them, and a run stops itself 90 s before its Port OS token ends (exit 11, `TOKEN_EXPIRED`). Data-volume files are uid 10001 and the secret mounts read-only; a restart policy brings a crashed run back into its named session. A Mac operator is not yet tried. |
| Resources (R1, R2, R6) | Measured on 60 s simulator runs ([resource tests](development/skydive-resource-tests.md#measured-2026-12-23)): robot container 38 MiB and 11.3 ms CPU per picture delivered through the relay, desktop `join` 27 MiB and 1.2 ms per picture; the same script without `join` took 9.1 CPU s on the VM and 8.2 s on the desktop. Bounds are not stated yet. |

## Implementation order

Extract the shared session library before adding another desktop. Today `skydive` compiles the worker, its
policy dependencies and Windows key types even on Linux ARM64. The proposed SDK takes host frames, input
and audio with one dependency. The desktop worker and the SDK both use the session library. Only a desktop
host selects a native provider. Viewer and physical microphone support are separate operator choices. Use
the same caller on ARM64 and x86-64.

| Change | Packages and interfaces | Proof required to merge |
| --- | --- | --- |
| P0. Record the baseline | Current workspace, Dockerfile and CI | Local commands, resource measurements, per-target results and separate records for existing failures |
| P1. Extract the portable session | Dependency direction, host factories, logical keys, shared buffers and the Windows adapter | F01–F05, F11 and R1–R3. The default customer build excludes all desktop packages. Windows behaviour and the recorded protocol profile are unchanged. |
| P2. Separate deployment roles | Target matrix and feature builds, native `portos` and plugin artifacts, SDK and robot CLI | F06–F09, including F07 (CLI and installed-worker dependencies), and a minimal robot image for AZ-1 |
| P3. Bring up operator devices | Viewer, owner microphone, push-to-talk and relay | Native operator smoke, F06 and AZ-2. The operator does not need control of the local desktop. |
| P4. Bring up native desktops | One capture-only change per OS, then guarded input, user-session installation and optional tray integration | Mac and Linux end-to-end tests, F10, F12, F13 and the Azure desktop trials D1 and D2. Grade generic computer use and Wifedive separately. A failed control gate leaves that environment view-only at most. |
| P5. Validate remote authorization and hardware | Azure test runner, a clean stop at token expiry (tokens are injected per run; no supervisor renews them), stationary camera mode | AZ-3 and AZ-4 with separate, redacted evidence. No dependency on P4. |

Complete P0 on each native target. Implement P1 before adding native input. After P2, the operator, Mac
desktop and Linux desktop work can go ahead independently. Each change includes its positive and failure
cases from the functional test matrix.

### P1 in seven small changes

P1 bundles the session, contract, key types, buffers and Windows adapter. Splitting it lets each step merge
alone with Windows behaviour unchanged. The first five replace P1.

1. **Start from the existing guard.** [`dependency_rule.rs`](../crates/skydive/tests/dependency_rule.rs)
   lists the exceptions to the engine boundary. Each change below removes entries. Get main passing first.
2. **Add the desktop contract** (`portos-desktop-contract`): the portable keys and the input timing types.
   The engine and input packages stop depending on the Win32 package on other OSes. Screen geometry
   has not moved. *(PR 99.)*
3. **Cut the engine's ties in place**: the overlay thread, input hooks, desktop watch, screen change
   markers, tool names, timers and file helpers, the build stamp and the Windows key type. No files move.
4. **Move the engine to its own package** (`portos-skydive-session`): a file move plus imports. `skydive`
   then depends on the session package. *(Done: the worker depends on it too, and keeps the overlay
   window, the perf publisher and the tests that need its own modules. The capture lane's avatar watch
   is the engine's last Windows file.)*
5. **Gather the Windows code**: capture, input, hooks and the overlay window in the Windows desktop
   package; sound devices in their own package. Check on a real Windows desktop. *(In code: the
   Windows desktop package is `skydive-windows`, the add-on the library design already gave the
   Windows edges, and the sound devices are `skydive-sound`. The media crate's Windows capture and
   encode stay where they are, entangled with its portable pipeline; moving them is a separate
   decision. The real-desktop check waits for the owner.)*
6. **Separate the release bundles** (P2): one CLI and worker pair per OS and CPU, plus the headless robot
   image.
7. **Add macOS and Linux, capture first** (P3, P4): one new package each, in parallel. Input comes only
   after the grant and interruption checks pass.

This departs from the [19 December library design](superpowers/specs/2026-12-19-skydive-embeddable-library-design.md),
which moved the engine into `skydive` itself. Its section 4 now says where the engine went.

Memory and CPU are acceptance criteria for every role. Apply R1–R6 from the first adapter change.
Preallocate bounded, session-owned media pools and scratch arenas. Share immutable buffers between
consumers and measure every copy that remains. Keep native surfaces on the GPU where supported. Require a
constrained robot run for P2, operator measurements for P3, native capture measurements for P4 and paired
local and VM runs for P5. Record peak memory, CPU per fresh frame and the smallest tested configuration
that keeps functional results, timing and safe interruption.

### Boundaries to preserve

- Product calls go through `portos wifedive`, the daemon and `portos-skydive-worker`. The plugin engine
  checks policy. OS adapters observe and act. Live input needs the real display grant, activity monitor,
  target checks and a stop control.
- Embedded calls use the existing `skydive` surface, audio and input API. The simulator, operator and cloud
  worker run without permission to read a desktop. The generic CLI desktop diagnostic stays capture-only, except on Linux
  under X11: there the owner decided that `wifedive run --desktop` may drive the desktop through the guarded
  input (display grant, takeover, revocation) before physical takeover is checked on hardware. F12 with a
  real keyboard and mouse is still to run.
- Build evidence distinguishes the process target, host CPU, native or translated execution, and runtime
  capabilities. No architecture-specific public API or host-based release labels. Intel Mac and Windows
  ARM64 support stay unclaimed until verified on matching hardware.

## What each result proves

| Target | Test environment | Evidence needed |
| --- | --- | --- |
| Headless robot worker | Docker Desktop on Apple silicon | Linux ARM64 image starts, drives the simulator, ends cleanly and resumes a named session. No display, microphone or sign-in needed for the offline test. |
| Robot operator | Native macOS, then Linux with a desktop | `--view` shows fresh frames. Owner microphone, push-to-talk and remote `join` pass separate tests. |
| Wifedive desktop | A real Mac and independently qualified Linux sessions, including Wayland and Xfce on Xorg | The owner grants a display, sees and interrupts actions, and can revoke capture and input. Test a disposable app. Report capture and control separately. |
| Linux computer use on Azure | Private graphical VM in West US 2, matching native release, local fixture and loopback peer | D1 exercises `computer-use` sessions and observations. D2 exercises Wifedive capture, RTC and guarded input. Report cost per valid pass for each supported mode. |
| Remote robot worker | One Azure Linux VM in West US 2, in the CPU architecture we deploy | Real network paths, token renewal, relay failure, resource use, shutdown and recovery. |

The macOS and Ubuntu CI jobs both built the workspace and passed the offline robot and grid smokes at the
baseline. Later tests failed, including the macOS idle-drop test and the Linux letters fixture. The Docker
job built an image without running it. The [CI workflow](../.github/workflows/ci.yml) excludes four
Wifedive crates from macOS nextest.

The local Linux ARM64 workspace build and formatting check passed with Rust 1.100.0. All 23
[loopback panel tests](../crates/skydive-roborock/tests/panel_call.rs), 10
[session tests](../crates/skydive-roborock/tests/sessions.rs) and 15 documentation tests passed with Python
3 available. The customer dependency check (F01) correctly flagged all ten current SDK and robot graphs. No
native desktop, Azure or physical robot result has been recorded on the Mac.

The [logging assertion](../crates/portos/tests/logs_disk.rs) passed on rerun. The
[daemon shutdown tests](../crates/portos/tests/mcp.rs) passed with a subprocess reaper in the container. The
full suite then timed out waiting for legacy history chunks in
[the continuation test](../crates/portos-skydive/tests/continuation.rs), also reproducible in isolation.
Clippy reported an unnecessary `Result` in `send_voice` in
[`skydive-roborock.rs`](../crates/skydive-roborock/src/bin/skydive-roborock.rs). Resolve the history and
Clippy failures before treating the baseline as green.

The [library](guides/skydive-library.md) already accepts frames, input callbacks and pushed audio. The
[worker wiring](../crates/portos-skydive/src/deps.rs) still uses Windows-specific desktop services.
Building the CLI or watching a robot panel does not establish desktop support.

## 1. Prove the worker locally

Use the [existing Dockerfile](../docker/skydive-roborock/Dockerfile) and a clean committed tree. On the
M1 Max, Docker reported Linux aarch64, 10 CPUs and about 7.7 GiB of VM memory. A network-disabled container
ran. The smoke needs network access only during the build, to fetch base images and build dependencies.

```sh
set -eu
image="skydive-roborock:local-$(git rev-parse --short HEAD)"
git archive HEAD | docker build --platform linux/arm64 \
  -f docker/skydive-roborock/Dockerfile -t "$image" -
docker image inspect "$image" --format '{{.Os}}/{{.Architecture}} {{.Size}} {{.Config.User}}'
docker image ls "$image"
docker run --rm --network none --read-only --cap-drop ALL \
  --security-opt no-new-privileges "$image" --version
docker run --rm --network none --read-only --cap-drop ALL \
  --security-opt no-new-privileges --cpus 2 --memory 1g "$image" \
  --robot sim --no-agent --seconds 10 --log json
```

- [x] Local Linux ARM64 at `d2b5f79` ran `skydive-roborock 0.8.3` as UID 10001, completed all six demo
  moves and exited 0 with networking disabled.
- [x] Two runs with `--session smoke --store /data/sessions` on one private volume saved two records. A
  concurrent writer during the third run exited 13 without changing the log. SIGTERM ended the holder with
  exit 0 and `user_stop`. A fourth run took the lock again. The test volume was removed.
- [ ] Resolve the [VM guide](guides/skydive-cloud-vm.md) size gate before promotion. Docker reported
  39.6 MB of content and 174 MB of disk use; the latter exceeds its 150 MB target. Repeat on native
  `linux/amd64`, and build for the Azure VM's architecture before transferring an image.
- [ ] Extend the Docker CI job with version and simulator smokes on its native architecture. Reproduce and
  resolve the baseline test and Clippy failures separately. Keep failures visible.
- [ ] For a native Mac build, install the pinned Rust toolchain and build prerequisites and run the
  workspace build before tests. Run `target/debug/wifedive run --grid --no-agent` and
  `target/debug/skydive-roborock --robot sim --no-agent --view --seconds 10`. Check the window is on the
  main thread and that closing this local view leaves its run active.

Exit criterion: both offline paths pass independently. The headless build must keep starting without a
graphical session, microphone, GPU or owner home directory.

## 2. Validate Roborock before porting the desktop

1. Exercise fake Port OS, model, SSH and TURN services through the existing
   [Port OS](../crates/skydive-roborock/tests/portos.rs), [session](../crates/skydive-roborock/tests/sessions.rs)
   and [relay](../crates/skydive-roborock/tests/relay.rs) tests. Cover refused access, expiry, a lost relay
   and a stop during a pending move. Require cleanup with no later movement.
2. With an approved sign-in, run `check` against the selected endpoint, then a model-driven simulator
   session. Compare native and container timing. Keep credentials out of arguments, the build context, logs
   and recordings.
3. Add or verify an explicit camera-only path that skips remote-control startup, keep-alives, sounds and
   movement. Prove zero move and start-session messages in a fake trace before using hardware. The normal
   [robot startup](../crates/skydive-roborock/src/portos.rs) starts control alongside video and can undock
   the robot. `--no-agent` alone does not guarantee a stationary test. Done: `--stationary` (or
   `stationary = true`) opens the camera only, and the
   [Port OS tests](../crates/skydive-roborock/tests/portos.rs) prove a trace of the camera's two messages.
4. With the owner's permission, measure first picture, sustained frame rate and clean disconnect. Target a
   first picture under 20 seconds (measured 8–10 s on Windows on 2026-12-20) and about 10 fps. Compare native
   Mac and Docker UDP connectivity if media fails. Test a relay before blaming the CPU architecture for a
   connectivity failure.
5. With separate approval and supervision, run one bounded movement, stop, dock and check the physical
   result. Test live loss of control in simulation first. An ambiguous command outcome stops automation
   until someone has inspected the robot.

The Port OS agent identity PRD (`portos-monolith/tasks/prd-agent-identities.md`) is a separate dependency for
unattended device authorization. The current [file token source](../crates/portos-cloud/src/token_source.rs)
rereads its file. Test atomic replacement by a supervisor with a mounted directory, including the
one-minute expiry margin. The proposed 24-hour exchange credential and 60-minute access tokens still need an
owner renewal path at the outer deadline. The model sign-in expires independently. Neither is needed for the
offline work.

## 3. Make the Mac a usable operator console

- [ ] Keep [the viewer](../crates/skydive-roborock/src/view.rs) on the main thread. Test Retina scaling,
  resize, focus loss and Ctrl-C. Document that it mirrors the panel and does not take direct driving input.
- [ ] Move physical microphone opening into the optional device package. Keep pushed audio and migrate the
  Windows import at a version boundary. Add Core Audio capture on macOS and a PipeWire source on Linux.
  Reuse resampling, timing, the [owner feed](../crates/skydive-roborock/src/mic.rs) and the mixer. Keep
  physical device code out of the headless image.
- [ ] Enable `--owner-mic` and `join --mic` only where supported. Check permission denial, device change,
  disconnect, muted startup, hold-to-talk and immediate mute on focus loss. Check that `off` never opens a
  device. Expose a distinct capability for output playback.
- [ ] Run `join` against an idle Linux container through a test SSH host and a real TURN relay. Exercise
  owner audio and panel video with the simulator. Test stopping by Ctrl-C, SSH loss, missing media and a
  broken relay. Follow the [join lifecycle](guides/skydive-cloud-vm.md#talk-to-the-run-from-your-desktop)
  and never start two controllers for one robot.

Exit criterion: the Mac can operate the remote simulator without any macOS screen capture or input
permission. The Linux worker stays usable without the Mac for a separately provisioned unattended run.

## 4. Bring full Wifedive to macOS

Implement capture in the signed-in user's session. Use [the computer-use contract](computer-use-contract.md)
and keep authorization in the plugin engine. Backends report observations and perform approved actions.

| Slice | Implementation | Acceptance |
| --- | --- | --- |
| Platform selection | Register the target provider at [worker construction](../crates/portos-skydive/src/deps.rs). Keep native device code below the worker and separate from the SDK. Fake surfaces only in explicit tests. | `wifedive check` tells unsupported, permission denied, no interactive session and ready apart. A live request cannot silently use a fake desktop. |
| Capture only | ScreenCaptureKit with a stable app identity and explicit display selection. Feed frames and timestamps into the existing geometry and scheduling code. Start with the portable encoder, then measure VideoToolbox. | `wifedive run --desktop --no-agent` captures only the chosen test display. Check Retina, mixed scale, rotation, unplug, permission removal and overlay exclusion. |
| Input and interruption | Coordinate mapping, pointer, wheel, keys and text through approved native accessibility and input APIs. Integrate [grant checks](../crates/portos-skydive-session/src/edge/grant.rs), physical interruption, held-input release and session events before enabling live model actions. | A disposable app receives each expected event once. Physical takeover interrupts the sequence. Denial, lock, sleep, display loss and process exit release held input and end access. Resuming needs fresh approval. |
| User controls | Connect visible sharing state, stop, review, microphone and speaker to the worker and tray. Keep the Windows stop and review semantics. | The owner can tell when sharing is active, stop without the model's cooperation and recover from audio loss. No capture or input continues after stop. |
| Distribution | Update [packaging](../scripts/package.py), permission descriptions, helper identity, signing and installation tests. Remove macOS test exclusions as each part passes. | A clean Apple silicon Mac can install, consent, run, revoke, upgrade and uninstall. Advertise capabilities only after installed tests pass. |

Keep the generic CLI's live desktop refusal until the same consent and activity safeguards cover its path.
Compare the worker against the [test matrix](skydive-test-matrix.md), including interruption and
fresh-frame checks. Record capture, encode, network and action latency separately before choosing hardware
acceleration.

## 5. Bring full Wifedive to Linux

1. Implement the Linux session resolver and its qualification matrix. The user-session daemon launches the
   matching worker as a separate process in the interactive user's login. A service without a verified
   interactive binding refuses desktop access. The headless robot build leaves the resolver out entirely.
2. Start in a local Ubuntu Wayland VM. Run GNOME and Plasma separately. Check portal selection, PipeWire
   format, fractional scaling, device grants, interruption and revocation. Test a capture-only compositor
   and a missing backend.
3. Test Xfce on Xorg separately from Xfce on Wayland. Add X11 support behind a dedicated build option and
   consent path. Never fall back to X11 after a portal denial. Missing target, takeover or revocation
   evidence limits that session to viewing at most.
4. Repeat the matrix on native x86-64 and ARM64 Linux. Validate physical takeover on hardware before
   enabling control (the owner's exception: the generic CLI's guarded X11 input, see
   [Boundaries to preserve](#boundaries-to-preserve)). A successful Azure robot session certifies only the headless deployment.

## 6. Decide when to use Azure

All cloud trials run on Azure in West US 2 (Quincy). Creating, resizing or deleting a VM needs the owner's
go-ahead each time; so does any live robot rung.

**Linux desktop.** Start D1 and D2 with separate, prebuilt native artifacts once the Linux backend passes
its local fixture. The generic computer-use route (D1) can go ahead independently of the RTC work (D2). The
graphical VM needs a real user login and the display stack under test. Keep x86-64, ARM64, Xorg and Wayland
results separate. A local ARM VM can exercise the fixture before a paid trial.

**Headless robot.** Run AZ-1 to AZ-4 after the offline image and local media tests pass, or earlier to
isolate a reproducible network failure. One worker per robot and a separate operator machine. The design
sizes this VM at 2 vCPUs, general purpose, not burstable.

| Trial | What it shows |
| --- | --- |
| AZ-1 | The minimal robot image on the VM: `--version`, the simulator smoke, `check` with injected tokens, JSON logs, exit codes, and the size and resource figures (P2) |
| AZ-2 | The operator path: `join` from the desktop to the VM through a real TURN relay, owner audio and panel video, and every way of stopping it (P3) |
| AZ-3 | Remote authorization: token injection and rotation, a clean stop at credential expiry, persistent volume ownership and service restarts (P5). Renewal with the Mac offline is out: tokens are injected for a short time per run |
| AZ-4 | The live robot through the [validation ladder](guides/skydive-cloud-vm.md#4-the-validation-ladder): first picture, move timings against the desktop's, stop and dock, with redacted evidence (P5) |

Test the deployment's actual CPU architecture, outbound HTTPS and UDP, relay reachability, persistent volume
ownership, secret rotation and service exit codes. Check that a disconnected operator ends an attended run.
Check that an unattended simulator survives a token renewal with the Mac offline and stops at credential
expiry. Record the image digest, redacted timing results, renewal and shutdown evidence. Keep native Mac
permissions and routine simulator tests local.

Expect the robot VM to save little per move: a move goes from Skydive to the Port OS API, then through
Roborock's cloud to the robot, and the VM shortens only the first hop and the hop to the model. Measure it
in AZ-4 rather than assume it.

## Companion documents

- [Platform contracts](skydive-platform-contracts.md): the library host API, the robot CLI's config, token
  files and exit codes, the `join` and `answer` lines, and the desktop contract package.
- [Functional tests](development/skydive-platform-tests.md): F01–F13.
- [Resource tests](development/skydive-resource-tests.md): R1–R6.
- [Azure tests](development/skydive-azure-tests.md): AZ-1 to AZ-4, D1 and D2, and cost.
- [macOS reference](development/skydive-macos-reference.md).
- [Linux sessions](development/skydive-linux-sessions.md).

Not yet written: the method-by-method OS comparison and the build and package matrix the draft also named.

## Definition of done

Track results by role, OS, CPU and compositor. For every implementation change, run
`cargo build --workspace` before `cargo test --workspace`, then
`cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all -- --check`. Keep Windows
regression coverage. Update the CLI guide, error references, test matrix, hand tests and release notes with
each user-visible capability. Record deferred hardware checks explicitly.
