# Testing

The test strategy, levels and acceptance matrix are in [the test plan](../test-plan.md). This page explains how to run and add tests in this repository today.

## Run everything

```sh
cargo build --workspace          # integration tests start the real worker binaries
cargo test --workspace
python -m unittest discover -s sdk/python/tests
python -m unittest discover -s tests/python
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

CI ([`.github/workflows/ci.yml`](../../.github/workflows/ci.yml)) runs these steps on Linux, Windows and macOS. A change is not done until all of them pass locally.

CI runs the same tests faster, and the commands work locally too:

- `cargo build --workspace --all-targets` builds the tests along with the binaries, so dev-only dependency features apply once and nothing is built twice.
- `cargo nextest run --workspace --no-fail-fast --profile ci` ([cargo-nextest](https://nexte.st/)) runs each test in its own process, several at once. The `ci` profile in [`.config/nextest.toml`](../../.config/nextest.toml) kills a test still running after 2 minutes (5 for the droid's whole day, which runs alone). nextest skips doctests, so CI also runs `cargo test --workspace --doc`.
- `python tests/python/parallel.py` runs each `tests/python` module in its own process, several at once, and fails if one fails or runs past `--timeout`.

Each job has a timeout, and so do its long steps, so a hang fails the job in minutes. The whole run should stay under 10 minutes. Two traps made it much slower before, so fake devices in `tests/fixtures` avoid them: `http.server.HTTPServer` looks up its address's host name, which takes about 35 seconds per process on the macOS runners (the fixtures override `server_bind`); and on Linux, closing a UDP socket does not wake a thread blocked in `recvfrom()`, so a responder's `stop()` sends itself an empty datagram instead of waiting out its join timeout.

Why build first: tests that spawn processes find binaries next to the test executable with `portos_testkit::workspace_bin`. They panic with a "run `cargo build --workspace` first" message if a binary is missing.

After a failed owner-run Wifedive test, look in the home passed to the run. The daemon writes `logs/daemon.log` and the app-server writes `logs/app-server.log`. Check `.1.log` and `.2.log` for rotated lines. Use `portos --home <home> wifedive history --json -n 10` to inspect the call's end and counters in `instances/wifedive/data/calls.jsonl`. A worker crash recovers any call state and counters saved in its last checkpoint. If the daemon could not open the log, check stderr for `LOG_UNWRITABLE`. Use `--instance` if the fixture configured another name. Offline process tests use isolated `TestHome` directories and inspect the files before those directories are removed.

## Try wifedive from a build

From the repository root on Windows, run:

```powershell
cargo build --workspace; if ($?) { powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\wifedive-dev.ps1 }
```

The script also runs in PowerShell 7 (`pwsh.exe`). It installs the two build plugins into `$env:USERPROFILE\wifedive-dev-home` by default and opens tray setup. Finish setup, including **Your screen**, then click the droid or **Talk**. Use `-Profile release` after a release build, `-Home <dir>` for a separate development directory, or `-NoLaunch` to configure it without starting the tray. See [development setup](../guides/cli.md#try-wifedive-from-a-build) for reruns and reset.

The headless Windows tests exercise provisioning, home isolation, trust validation and rollback, and shutdown while the home lock is still held.

```powershell
cargo build --workspace; if ($?) { cargo test -p portos --test wifedive_dev }
```

## What exists, by level

| Level | Where | What it covers |
|---|---|---|
| L0 unit | `src/**/tests.rs` in each crate | Framing, peer correlation and limits, config loading and the reconcile planner, names and messages, policy, computer-use encoding |
| L1 functional | `crates/portos-runtime/src/runtime/tests.rs` | The real runtime with in-memory workers (`InMemorySpawner`): reconcile, replace/disable/remove, degraded starts, crash → `OUTCOME_UNKNOWN` → backoff, ambiguous names, origin policy, IPC, config watcher |
| L1 functional | `crates/portos-runtime/src/broker.rs` | The computer-use broker on its daemon IPC endpoint: a fake-backed observe → click round trip (worker → endpoint → broker → helper backend) with scripted peer identities, the transport's uid/pid on Unix and the client's pid on Windows, unidentified peers closed unread, and the full process chain: a `portos-computer-use-worker` process (`PORTOS_COMPUTER_USE_BROKER`/`_SESSION`) driven over the plugin protocol reaches a `portos-computer-use-helper --connect` process through the endpoint |
| L1 functional | `crates/portos-computer-use/src/tests.rs` | The production computer-use engine with `FakeBackend`: observe → act → observe, stale observations, allowlist, input validation, session expiry and limits, display capture policy. The same suite (`tests/engine_suite.rs`) runs twice: in-process, and across the helper protocol (`RemoteBackend` ↔ `serve_backend`), plus helper-protocol error, version and connection-loss tests, and the user-session broker (`broker.rs`): the engine through the broker, identity refusals, one worker per helper, helper replacement, single-use attachments and a bounded, versioned handshake |
| L0 unit | `crates/portos-media/src/tests.rs`, `media_requests_are_bound_to_the_instance` | The media store: only PNG, JPEG and WebP up to the size limit; a commit is checked for owner, size, SHA-256, leading bytes and a replaced (linked) file, and a failed one is deleted; quotas per instance; expiry and stale destinations without sleeps; IDs that are not media IDs never reach the file system; the plugin host binds `media/create` and `media/commit` to the worker's instance |
| L2 process | `crates/portos-testkit/tests/worker_process.rs` | A real worker subprocess over stdio |
| L2 process | `crates/portos/tests/run_modes.rs` | The `portos` binary: one-shot, exit codes, config and plugin commands (a release in use is never removed), instance enable, disable and restart, daemon ownership, concurrent daemons, app-server, MCP |
| L2 process | `crates/portos/tests/mcp.rs` | `portos mcp` as an MCP client runs it, against the mock light worker: `initialize`, `tools/list`, discovery and control off and on through a daemon, with `endpoint_show` and the CLI agreeing; version negotiation, pings, notifications answered with nothing, and stdout holding only JSON-RPC responses with every log line on; typed tool errors (bad IDs, unknown and malformed messages) and protocol errors (unknown tools and methods, missing arguments); a plugin that crashes mid-call and a daemon killed mid-call (`OUTCOME_UNKNOWN`), a stopped daemon (`DAEMON_STOPPED`) and a restarted one used again by the same session; several clients on one daemon, clients that hang up mid-call with and without a daemon, and a second client without a daemon (exit 5), leaving no process behind. The droid's `show-avatar` and `close-avatar` refused from MCP (`LOCAL_ONLY`) are in `agent.rs` |
| L2 process | `crates/portos/tests/computer_use.rs` | MCP → daemon runtime → computer-use worker process, including image content and the MCP opt-in |
| L2 process | `crates/portos-computer-use/tests/helper_process.rs` | The production engine drives `portos-computer-use-helper --backend fake` over its stdio: observe → act → observe, a dead helper makes the computer unavailable and ends its sessions (`SESSION_UNAVAILABLE`), clean exit on disconnect, the backend must be named, and a helper process (`--session`) registering with the broker, serving the attached worker and exiting when the attachment ends (or exit 1 when refused). On Windows, `--backend native` says hello as the native backend |
| L0 unit (Windows) | `crates/portos-windows-desktop/src/`, `crates/portos-computer-use/src/native_windows.rs` (Windows only) | Key names and chords to virtual keys; keyboard-layout answers to keystrokes (Shift, AltGr, Caps Lock); window listing with processes, whole-window and screen capture on the machine running the tests, and finding a DPI-scaled window's image at its own scale; capture fitting, downscaling, mapping image pixels to screen points (with a DPI-scaled window), planning steps before anything is sent, launch names, epochs and app IDs; listing and observing a real window. They need a signed-in desktop; input is checked by hand, most recently through the installed logon-task daemon and `portos mcp`: Notepad launched, observed, typed into (punctuation, Shift, Tab, Enter) and saved through its Save As dialog, with the file matching byte for byte (see [the Windows backend](../how-it-works/computer-use.md#the-windows-backend)) |
| L2 process | `crates/portos/tests/python_plugin.rs` | The Python plugin path: `portos` runs the Python mock light with the system Python; control, persisted state, crash → `OUTCOME_UNKNOWN`, the opt-in, no bytecode in the plugin directory |
| L2 process | `crates/portos/tests/hue_plugin.rs` | The Philips Hue plugin through the real `portos` binary against the fake bridge process: `portos secrets set`, list, control by name, attributes, a missing or wrong application key, two bridges as independent instances, `portos doctor` |
| L3 Philips Hue | `tests/python/test_philips_hue.py` | The Hue worker against the in-process fake bridge: canonical interfaces and attributes, every message, clamping, typed errors with nothing sent for bad requests, a bridge that hangs up mid-command → `OUTCOME_UNKNOWN`, an unreachable bridge → `UNAVAILABLE`, polling, `pair.py`, and mDNS discovery against a fake responder (`tests/fixtures/hue-bridge/fake_mdns.py`): compressed replies, duplicates and junk, malformed packets, zero, one or several bridges |
| Install (archive) | `tests/python/test_package.py` | `scripts/package.py` builds the standalone CLI archive: layout, `SHA256SUMS` and `--verify` (changed, missing, unlisted or duplicated files), reproducible bytes; then `portos` from the extracted archive inits a home, installs the bundled plugin and controls it. Needs `cargo build --workspace` first, so CI runs `tests/python` after the build |
| Home layout | `crates/portos-config/src/home.rs`, `crates/portos/tests/run_modes.rs` | A home's `layout.toml` (architecture plan §6) moves `config/` and `cache/` to absolute paths; `init`, `plugin install` and a temporary runtime use them, and a broken one stops every command with exit 3 |
| Install (Debian package) | `tests/python/test_package_deb.py` | `scripts/package_deb.py` from a fake build directory, so it runs on every host: ar member order, control fields and maintainer checks, `md5sums` against the data, modes and root ownership, the systemd unit, the `layout.toml` the postinst writes for `/etc/portos` and `/var/cache/portos`, Debian versions for pre-releases, `SHA256SUMS` and reproducible bytes; `dpkg-deb --info/--contents` where installed. Installing it on a clean VM (I17, I18) is not automated yet |
| Install (macOS package) | `tests/python/test_package_pkg.py` | `scripts/package_pkg.py` staging from a fake build directory on every host: payload layout and modes, LF scripts, the LaunchDaemon plist (label, `_portos` user, system home, restart on failure) agreeing with `postinstall`, `preinstall` and `uninstall.sh`, and the uninstaller removing every installed path; `sh -n` and shellcheck where installed; a real `pkgbuild` and `pkgutil --payload-files` on macOS. Installing it on a clean macOS VM (I14) is not automated yet |
| Install (Windows MSI) | `tests/python/test_package_msi.py` | `packaging/windows/portos.wxs` read as XML: every `File` is a staged file in the directory its path names and every staged file is installed, unique ids, the fixed `UpgradeCode` and component GUID, the system `PATH` entry; the stager's MSI versions and `wix build` arguments; a real `wix build` where WiX is installed. Installing it (I14) is not automated yet |
| Package-manager manifests | `tests/python/test_package_managers.py` | `scripts/package_managers.py` from a fake release directory: the Homebrew formula's platform blocks, URLs and SHA-256s (no `.deb`, HTTPS only), and the three winget manifests parsed as YAML (zip of portable `portos` and `portosw`, upper-case hash, identifier and publisher checks); a tampered archive writes nothing. Installing through Homebrew or winget (I17) is not automated yet |
| Release | `tests/python/test_release.py` | `scripts/release.py`: a tag must match the workspace version and have a `CHANGELOG.md` section with a `Security and privacy` part; release notes are that section; per-target archives merge into one `SHA256SUMS` and a changed archive is refused; the evidence manifest lists every archive and gate per target and fails on a skipped, failed or missing gate or a missing target, with unshipped features named instead of passed; the docs snapshot is reproducible and holds only the user docs, and the manifest fails on missing release or upgrade notes or an inventory document that is neither written nor listed as not written (DOC08). Needs no cargo build |
| Docs | `tests/python/test_embed_guide.py` | The embedding guide's minimal Python host starts `portos app-server`, lists devices and stops it. Needs a cargo build |
| L3 Google Cast | `tests/python/test_google_cast.py` | The Cast worker against fake Cast devices over TLS (`tests/fixtures/cast-device/fake_cast.py`, an independent CASTV2 implementation): routes, interfaces and attributes, volume and mute reaching the device, a fixed-volume device without `speaker`, playback of an app started elsewhere, `CONFLICT` with nothing sent for play or pause with nothing playing, `play-uri` validation and launching the Default Media Receiver, a refusal (`UNAVAILABLE`) versus a lost answer (`OUTCOME_UNKNOWN`), an unreachable device, heartbeat `PING` answered mid-request; and mDNS discovery against a fake responder, with junk and duplicate replies and a lost query asked again. |
| L3 AirPlay | `tests/python/test_airplay.py` | The AirPlay worker against fake receivers (`tests/fixtures/airplay-device/fake_airplay.py`: `GET /info` as a binary property list or refused with 403, and an independent mDNS responder): a discovered receiver as a `connectivity` route with `reachability`, name, manufacturer, model and kind; `/info` winning over TXT, and the 403 fallback to TXT; the kind from the model and manufacturer; a receiver that stops answering kept and published `UNREACHABLE`, also when a query finds it; configured `hosts` (one refusing `/info` and asked over unicast mDNS, one unreachable, one keeping its ID when it goes away); `NOT_FOUND`, no messages, `INVALID_CONFIG`; only `GET /info` ever reaches a receiver; and mDNS discovery with junk, duplicate and split replies and a lost query asked again. |
| L3 IPP printers | `tests/python/test_ipp_printer.py` | The IPP printer worker against a fake IPP-over-HTTP printer (`tests/fixtures/ipp-printer/fake_printer.py`, an independent IPP encoder and decoder): IPP encode and decode round trips, multi-valued attributes, collections and unknown tags skipped, malformed messages refused; routes, `connectivity` reachability, the `printer` interface's state, reasons (IPP keywords mapped, reports left out) and supplies (unknown levels left out, types mapped), and its configuration from what the printer takes; only Get-Printer-Attributes ever reaching the printer; changes published while polling; an unreachable printer (`DEVICE_UNREACHABLE`); an IPP error status (`IPP_STATUS_xxxx`) and an HTTP error; configured `hosts` in every form; printing off unless `allow_print` (no `print-document` declared, `PRINTING_DISABLED`, nothing but reads reaching the printer); a JPEG checked with Validate-Job, then sent once with Print-Job as it is, its job read and canceled, and other people's jobs left alone (`UNKNOWN_JOB`); the printer watched while its job prints, with polling off; a PNG drawn as PWG raster on the default or asked media, in color or gray, read back with the fake's own PWG raster reader; formats, media and documents the printer cannot take refused before Print-Job; a Print-Job whose answer is lost (`OUTCOME_UNKNOWN`, not sent again); PNG decoding for every filter, color type and bit depth against PNGs the test writes itself, and pages fitted and centered inside the margin; and mDNS discovery against a fake responder, with junk and duplicate replies, a lost query asked again, and a printer that misses a round kept. |
| L3 Sonos | `tests/python/test_sonos.py` | The Sonos worker against fake Sonos players over HTTP/SOAP (`tests/fixtures/sonos-device/fake_sonos.py`, an independent UPnP implementation with a shared zone group topology): routes, interfaces, attributes, manufacturer and model, volume, relative volume and mute reaching the player, invalid bodies sending nothing, playback started elsewhere, play/pause/stop/next/previous going to the group's coordinator (and to the new one after regrouping) while volume stays per player, `CONFLICT` for play or pause with nothing loaded (UPnP 701), `play-uri` validation, an https file loaded with its DIDL metadata, started at an offset, a live stream sent as `x-rincon-mp3radio://https://...`, and going to the group's coordinator, a fault (`UNAVAILABLE`) versus a lost answer (`OUTCOME_UNKNOWN`) also after the URL was loaded, an unreachable player, a bonded satellite hidden, polling picking up outside changes; and SSDP discovery against a fake responder, with junk, foreign and duplicate replies and a lost search asked again. |
| L3 Roku | `tests/python/test_roku.py` | The Roku worker against fake Roku devices over ECP (`tests/fixtures/roku-device/fake_roku.py`, an independent ECP HTTP server): routes, ontological types, interfaces and attributes for a Roku TV, a stick and a soundbar; `launch-application` and `stop-application` reaching the device, with bad and unknown app IDs sending nothing; play and pause pressing the Play toggle only to change state, and `CONFLICT` with nothing sent when nothing plays; `adjust-volume` press counts and the 20-press cap; power on a TV; `DENIED` (`ECP_LIMITED`) for a 403 from "Control by mobile apps" set to Limited; a lost answer, also part way through `adjust-volume` (`OUTCOME_UNKNOWN`); an unreachable device; changes made elsewhere published by polling; and SSDP discovery against a fake responder, with junk, foreign and duplicate replies and a lost search sent again. |
| Manual | `tests/python/test_philips_hue_physical.py` | Physical-bridge smoke test, skipped unless `PORTOS_HUE_BRIDGE` and `PORTOS_HUE_KEY` are set: every light is a valid route with readable attributes; with `PORTOS_HUE_LIGHT`, switches that light and restores it |
| L1 Python SDK | `sdk/python/tests/test_media.py` | `ctx.store_media` creates, writes and commits with the right hash; no store means `UNSUPPORTED` and no request; host refusals stay typed; `hostCapabilities.media` reaches the context |
| L2 droid voice page | `crates/portos/tests/agent_voice.rs`, `crates/portos-agent/tests/captions.rs` | The droid's page in headless Chrome or Edge with a fake microphone and camera (a generated WAV and Y4M), calling through the worker and `portos-fake-codex` to a fake realtime WebRTC peer that plays a scripted call, in the Realtime API's events (`voice = "realtime"`) and in GPT-Live's (`live`): subtitles in order and in time with the voice; the server's cut drops the cut reply's later lines, posts that the voice stopped and the worker leaves `speaking`; a false trigger (`speech_started` with no cut) cuts nothing; with `camera = true` on `realtime`, one JPEG `input_image` of at most 640 px reaches the peer within the default 64 KiB message (a 1280×720 noise camera forces the downscale and fit); with `camera = true` on either voice, the fake Codex calls the brain's `camera` tool and gets only the picture, a JPEG of at most 64 KiB; a GPT-Live call with the camera starts with the rule that it has no vision and must delegate (`initialItems`) and with the brain's messages as commentary, and gets no image and no camera note from the page, while a `realtime` call or one without the camera starts with neither; with no camera the tool gets `NO_CAMERA`; with `false`, no video is asked for, nothing is sent and the brain has no tool; a text reply during the call shows in the bubble; a page held busy at the speech start (as a slow machine is) reads the cut late, shows the line already due, and the next reply replaces it at once; the tray's camera switch is accepted by the agent's schema; a GPT-Live call starts with the rule that its agent can move the character (`initialItems`) and the page sends GPT-Live no note; a `realtime` call starts with no rule. Gestures: every built-in gesture, asked for by a text turn in which the fake Codex calls the brain's `gesture` tool, plays on the page (the eyes' CSS animation runs, and a stub VRM runtime on a synthetic VRM gets the name and fetches its definition with a 200), an unknown name fails with `UNKNOWN_GESTURE` and plays nothing, no open page fails with `NO_AVATAR_PAGE`, and the last gesture plays for its definition's length; during a Realtime call a gesture sent while the droid speaks plays between the voice's start and the cut, the eyes move, and the voice level and subtitles carry on. The call button (on Claudia): Tab reaches it with a visible focus ring, Enter on **Talk** calls and it becomes **End call**, End call posts `hang-up`, the worker ends the session and the pill says **Call ended** once, and the page's sounds go wake, connect, end; Space on End call while **Connecting…** cancels the call, a late answer is never set, and with `sounds = false` nothing plays; the fake Codex calling the brain's `end_call` tool in the call ends the session only after the droid has been quiet for a second. With `PORTOS_SCREENSHOTS` set to a folder, the button tests save screenshots of each state there. `captions.rs` runs the subtitle logic's unit tests (`tests/captions.test.js`: chunking, pacing, barge-in, streamed replies, replies without ids, the call ending) in the browser, so CI needs no Node. No browser: they fail in CI and are skipped locally |
| L2 tray window | `crates/portos-tray/tests/setup_page.rs` | The tray's window (`setup.html`) in headless Chrome or Edge, served with the tray's own handlers by a small HTTP server that stands in for the webview and its `window.ipc`, against a real daemon and droid (no window, `portos-fake-codex`): the start reports each step; the carousel lists the five agents under one dot indicator, with no subtitle and no list of lines; the dots and the arrow keys move it; it says each agent to a screen reader; each agent's first line pops up as a toast, plays and can be dismissed (which stops it); a click on the character says its next line with a gesture (Claudia's pack plays `Hello`) and moves its mouth; the first slide is drawn before any other agent's model is fetched, the next VRM is made ready while one shows and its model fetched once; it will not choose an agent whose model is not installed; choosing Shibu (a tiny VRM from `portos_agent::vrm::sample`) saves `vrm` and `voice_name`, keeps the other settings, and the droid restarts serving that model and comes forward. The setup steps after the agent (with a set page state, no daemon): no subtitle on any step; Codex signed in is the one line "You've already logged in! Using Codex." with no status light and no buttons but Back and Next, while signing in shows the code, the sign-in page and Check again, and Codex missing the advice and Check again; the camera step shows only "Grant permissions to camera", the switch's name, and posts `camera`; done shows only a large "Done!" and Finish, which posts `done`. A start that fails shows the failed step, its code and message, and Try again asks the tray to retry. With `PORTOS_SCREENSHOTS` set to a folder, the error card tests (here, in `settings_page.rs` and in `agent_window.rs`) save screenshots of the cards there. No browser: fails in CI, skipped locally |
| L2 droid surfaces | `crates/portos/tests/agent_surface.rs`, `crates/portos-agent/tests/a2ui.rs` | The droid's `generative-ui` surfaces with `portos-fake-codex` and the page in headless Chrome or Edge: `show-surface` through the local API draws the card, `get-surface` and `get-components` answer, `update-surface` changes it, a component outside the catalog is `INVALID_PARAMS` (exit 2) and changes nothing, a click on the card's button becomes a "Screen action" turn that turns the mock light off, `close-surface` takes the card away and a second close is `CONFLICT` (exit 7), and a text turn starting with "show" draws the card through the brain's `show_surface` tool. `a2ui.rs` runs the renderer's unit tests (`tests/a2ui.test.js`: each component, text never markup, only the catalog, https-only images, cycles, the panel's clicks and hide) in the browser. No browser: they fail in CI and are skipped locally |
| L0 droids' own apps | `crates/droid-own/src/`, `crates/droid-own/tests/` | Apps that a droid made itself, each a script on a tab. `apps.rs`: ten that a model wrote from `src/GUIDE.md`, clicked through in three pretended homes and then used the way they were asked for: a guitar sounds, a timer rings until it is stopped, a light show leaves the lights as they were. `walls.rs`: a script finds nothing but the language and its `host`; what runs on, grows or nests without end is stopped; devices are told only what the Devices tab has buttons for, within a minute after a click and 120 times; STOP ends its sounds and commands; the panel never waits for it, also when it hangs. To try one by hand: `cargo run -p droid-own --bin apptest -- app.js click:NAME picture:page.png`; without arguments it lists the steps. No model, no account, no device |
| L0 droids' own apps, ordered | `crates/droid-own/tests/mine.rs`, `crates/droid-runner/src/serve/own.rs`, `crates/droid-runner/tests/tabs.rs` | The My apps tab with a maker that the test plays: an app is ordered, opened, changed while it runs, undone and deleted, and is there in the next session with what it kept; a change that does not start leaves the version before it; what cannot be made says why |
| L1 builder of own apps | `crates/droid-runner/tests/builder.rs` | The runner with `portos-fake-coder` in Codex's place and a script in the sandbox's: an app is written, fails, is repaired and handed over; each command has its own sandbox, which is removed; links and paths out of the folder are not read; a question is answered during a build; calling off, limits, a plan that is used up and a program that ends leave nothing running. The last test is opt-in (`--ignored`, `BUILDER_FOLDER`): OpenAI's real program and a real sandbox with a pretended model, without an account |
| L0 shared apps | `crates/droid-apps/src/`, `crates/skydive-cli/src/apps/tests.rs` | What the panels of the desktop and of a droid share: the tab bar, and the apps in the tabs, macros, MIDI, notes and Me. Each is tested alone on the bench (`src/bench.rs`): its buttons are clicked by name, the test moves the clock, and what it sounds, moves and says is written down. The MIDI tab keeps its beat within 2 ms however late it is called, nods to it, also after a change of tempo, sings to it, a word a note from the next bar on, and ends its music and its song when told to. With `Bench::queue_for` an app moves a robot through the droid's own queue of moves, on the bench's clock: a pattern's moves are no clicks and leave a trip home alone. To see and hear one by hand: `cargo run -p droid-apps --example bench -- --app notes --script file --out dir` writes `panel.png`, `sound.wav` and `moves.txt`. `apps/tests.rs` clicks and types on the desktop panel that uses them; a tape stands in for the camera's speaker there, on which the MIDI tab plays its beat, ends it and lets go of its keys. `WIFEDIVE_MIDI_PICTURE=file.png cargo test -p skydive-cli the_midi_tab` writes a picture of it. No screen, no sound, no account |
| L0 droid moves | `crates/droid-moves/src/`, `crates/droid-moves/tests/hold.rs` | The move lines, the macros and gestures and their file, letters drawn with moves, and the queue that sends moves to a device one at a time, with a simulated robot. `hold.rs` has a camera that ignores a step sent while it still turns, and is back where it began after five nods; and holds: their beat, and everything that ends or refuses one; and that a move which waits for a free robot takes over nothing. No device, no account |
| L0 droid sound | `crates/droid-sound/src/` | Sounds, notes, tunes and drums as samples, the same on every computer, and the mixer and the desk that everything a droid sounds goes through. Eight recorded words (`testdata/words.wav`) are sung within 30 cents of their notes and for as long, measured in the spectrum, where the singer itself looks for waves in time. On a clock the test moves: a sound that is planned ahead begins at its sample; no frame is missing or late after a stall of up to 80 ms, a longer one is counted and the stream starts anew from there, a pause is no stall; the oldest key of 24 sounds fades out for one more, never a whole sound; the rest goes down to half and back without a step while something is said or sung; sentences follow each other; the limiter. With a speaker that only writes down what it gets: one that takes whole sounds only gets them as before, and a line that breaks is told of once. No speaker, no account |
| L1 droid speech | `crates/droid-runner/tests/speech.rs`, `crates/droid-runner/tests/pocket.rs`, `crates/droid-model/tests/skydive.rs` | What a droid's model writes with `text1` is said aloud: told once and not while it is being written (the fake Skydive server), then said in order, after other sounds on a robot and over a held key on a device that takes sound as it comes, to the end of the sentence when a person takes over, not while a person drives, and never worth a run; sung to a pattern when SING is on, until STOP, a person, a task that is called off or a click ends it, with no word in the log that was not heard (`tests/hold.rs` does so while the droid nods) (`ToneVoice`, a voice that is a tone as long as the text, a scripted model and a simulated robot). No voice model, no account. The program that speaks is `portos-fake-voice` in `tests/pocket.rs` and `tests/binary.rs`; the real one speaks in the container test, and by hand: `PORTOS_POCKET_TTS=<its folder> cargo test -p droid-runner --test pocket -- --ignored --nocapture`, with the folder taken from the image (`docker cp <container>:/opt/voice .`) |
| L1 droid hearing | `crates/droid-runner/tests/hearing.rs`, `crates/droid-runner/tests/binary.rs`, `crates/skydive-roborock/tests/portos.rs`, `crates/droid-model/tests/skydive.rs` | The microphone of a camera and of a driving robot goes to the model unless `MICROPHONE=off`; the sound goes on into the next call and from the next camera session; the device is heard also while it plays a sound; a model that hears is told to do what people ask it aloud, and it moves and speaks without a task (`tests/serve.rs`). The sound is a tone from the simulated robot over WebRTC on loopback, and arrives at the fake Skydive server. No microphone, no account |
| L1 droid on GPT-Live | `crates/droid-model/tests/gpt_live.rs`, `crates/skydive-rtc/src/tests.rs`, `crates/droid-runner/tests/talking.rs`, `crates/droid-runner/tests/binary.rs` | A call to GPT-Live over WebRTC on loopback: pictures and sound go up, the voice comes down, the microphone is silent while the model speaks and a while after, `end_call` leaves its note once and waits for the goodbye, a greeting that doesn't say "automated assistant" is asked for again and then refused, every way a call ends or doesn't open, and that no thread is left. Then a whole visit through the runner: the camera's picture without the panel, the voice on the camera's speaker, the note in `runner.json`, 15 silent seconds, the time that counts from the call, one call and never a second, nothing said while a person has the camera, and nothing of what was said in a log. The service is `portos_testkit::gpt_live::FakeLive`. No `OpenAI` account |
| L1 droid holds | `crates/droid-runner/tests/hold.rs` | A run whose droid holds a macro: it is work, a change of container waits for its pass but not past the last minute, a person who takes over, a task called off and a failed command end it, the log has two lines for it, and the next run is told of it and of the pattern that played |
| L1 droid tabs | `crates/droid-runner/tests/tabs.rs`, `crates/droid-runner/src/apps.rs`, `crates/droid-apps`, `crates/droid-sound` | The MIDI tab and the notebook on a droid's panel, clicked and typed on as a model does: STOP and Esc work on every tab; another tab lets go of a held move or key; a key sounds until it is let go, the droid is stopped or a person takes over; a pattern plays on any tab until a click above the tabs, STOP or a person ends it; the pattern and the notes are there in the next run; damaged ones are set aside, pads that a newer version wrote are left alone, and what cannot be written is tried again; an app that is off has no tab, is not in the instructions, and its file stays as it is; a droid renames itself on the Me tab and is told its name from the next session on, and a save that the owner forbids or that would undo the owner's is refused |
| L1 droid records | `crates/droid-runner/tests/serve.rs`, `crates/droid-runner/tests/panic.rs`, `crates/droid-runner/tests/binary.rs`, `crates/droid-runner/src/serve/records.rs`, `crates/droid-runner/src/serve/recording.rs` | What a run leaves for finding out what went wrong: the log and the trace in the agent's folder tell what the model was told and did; a folder that hangs holds up neither the robot nor the end of the run, and what could not be written is written later; a crash is in the log with its place in the code; the whole program's log is there to its last line, without a key or an ID; a run that was never taken in leaves nothing. The recording (`serve/recording.rs`, `mp4.rs`): films begin at a keyframe, sound stays where it was heard, and the whole program's film has pictures and sound. With `PORTOS_SCREENSHOTS` set to a folder, `binary.rs` saves that film there as `droid.mp4` |
| L3 real audio | `crates/portos/tests/agent_l3.rs` (opt-in, `PORTOS_L3_CODEX=1`) | The droid with the real Codex: headless Chrome's fake microphone says "turn off the kitchen light" to Codex's realtime voice, the mock light goes off, and the droid's reply shows as a subtitle. A second test speaks into the page's microphone itself: it asks the droid to count slowly to thirty, talks over it once it is counting, and checks that the server cut the reply, that the page posted `speaking 0` at the cut and showed no more of the cut reply, that the droid's voice as received went quiet, and that the droid answered the question. A third turns the camera on with a solid blue fake camera, asks "what colour do you see?", and checks that the brain called its `camera` tool and the droid said blue. A fourth asks by text (`voice = "off"`) "please wave hello to me" and then "now nod, please", and checks that the brain called its `gesture` tool and the page played `wave`, then `nod`; with `PORTOS_L3_VRM` the page shows that character with the real VRM runtime, which must fetch both definitions. A fifth asks the same by voice and checks that the page played each, from the brain's `gesture` tool or from the droid's own words. A sixth asks by text for a card with the kitchen light status and a button to turn it off, checks that the brain drew a card with a button through its `show_surface` tool, clicks the button and waits for the mock light to go off. A seventh says "goodbye now, please hang up the call" during a voice call and checks that the brain called `end_call` and the droid hung up itself, after its goodbye. Local only, never in CI (see below) |
| L3 real MCP client | `crates/portos/tests/mcp.rs`, `l3_real_codex_turns_off_the_kitchen_light_through_mcp` (opt-in, `PORTOS_L3_CODEX=1`) | The stock Codex, configured with `portos mcp` as the CLI guide says, told by `codex exec` to turn off the kitchen light: it goes off through `control`, and the other light stays on. Local only, never in CI (see below) |
| L3 Python SDK | `sdk/python/tests/test_protocol.py` | The SDK over real pipes: handshake, binding, typed errors, malformed and oversized frames, `request/cancel`, shutdown and EOF, the minimum Python version |
| L2 process | `crates/portos/tests/no_orphans.rs` | F23: no worker outlives `portos stop`, a hard-killed daemon, or a one-shot command. Daemon cases wait for a complete PID record and a ready status, with each status subprocess bounded by the same startup deadline. |
| Skydive protocol | `crates/skydive-protocol/tests/` | `generate.rs`: the Rust types and `docs/reference/skydive-protocol.md` match `api/skydive/` (regenerate with `PORTOS_UPDATE_PROTOCOL=1`), and everything there has a description. `conformance.rs`: every example fits its schema, the generated types and the client's own reader; the reader requires the fields the schemas require; everything the client writes, its HTTP request and its SDP offer fit the files |
| Docs | `crates/portos/tests/docs.rs` | Every subcommand and exit code is in the CLI guide; `docs/reference/cli.md` matches `--help` (regenerate with `PORTOS_UPDATE_DOCS=1`); relative Markdown links and their `#anchors` resolve; every error `data.type` and `data.reason` has an entry in `docs/reference/errors.md` (DOC06); `docs/reference/local-api.md` lists exactly the local API's methods and `docs/reference/plugin-protocol.md` exactly the protocol's methods, with every message field (DOC01); every TOML example in the user docs passes `portos config validate` and every JSON example parses (DOC04); tagged guide walkthroughs run (DOC03, see below) |
| Docs | `crates/portos-config/tests/reference_docs.rs` | Every key of the config model, plugin manifest and computer-use settings is in `docs/reference/config.md` |

Tests named `mNN_…` cover the run-mode scenarios M01–M06 in the architecture plan. When you implement an `Fxx` row from the test plan, put the ID in the test name or a comment, and add the test to the table below, so the matrix can be traced.

### Test plan coverage

Rows of the [test plan](../test-plan.md) that have tests so far. *Partly* means the tests cover the local half of the row; the rest waits for the milestone named. Rows not listed have no tests yet. A docs test checks that every test named here exists, in Rust or in Python.

| Row | Tests | Coverage |
|---|---|---|
| F01 | `f01_empty_config_is_ready_without_workers` | Partly: no runtime download or network check until M6 |
| F02 | `reconcile_start_dispatch_and_attributes`, `m05_one_shot_without_daemon_uses_a_temporary_runtime`, `hue_lights_are_controlled_from_the_cli` | Mock light and Hue fake bridge |
| F03 | `f03_instances_of_one_plugin_are_isolated`, `two_bridges_are_independent_instances` | Partly: shared managed environment arrives with M6 |
| F04 | `invalid_config_keeps_last_accepted_state`, `f04_bad_edits_keep_the_last_good_state_and_a_good_one_replaces_once`, `reports_every_problem`, `the_last_known_good_copy_is_what_was_accepted`, `a_bad_configuration_at_start_runs_the_last_known_good_one_unshared`, `failed_start_is_degraded_with_reason`, `f04_a_daemon_started_with_a_bad_edit_runs_the_last_known_good_configuration`, `the_device_client_settings_are_the_accepted_ones` | A start with an invalid configuration runs `state/last-known-good/` with nothing shared |
| F05 | `config_changes_replace_disable_and_remove`, `f05_reenabled_instance_keeps_route_ids_and_data`, `instances_are_disabled_enabled_and_restarted`, `instances_are_disabled_enabled_and_restarted_from_the_cli`, `an_instance_is_disabled_and_enabled_in_place`, `an_on_demand_instance_runs_only_while_it_is_used`, `an_on_demand_instance_stops_after_its_own_idle_time`, `an_instance_is_created_changed_and_deleted`, `nothing_invalid_is_written`, `instances_are_created_updated_and_deleted_from_the_cli`, `events_reach_a_subscriber_in_order`, `a_subscriber_that_falls_behind_is_told_how_much_it_missed`, `events_are_printed_as_they_happen`, `daemon_log_lines_are_printed_as_they_are_written` | `on-demand` instances: routes cached, started by a command, stopped when idle (the idle stop is called directly, not waited for) |
| F06 | `planner_converges`, `config_watcher_applies_changes`, `f06_an_edit_burst_starts_one_worker_with_the_final_config` | |
| F08 | `f08_a_restart_keeps_identity_routes_and_state`, `installation_id_is_stable` | Partly: no reboot or offline package check until M6 |
| F09 | `f09_upgrades_keep_data_and_fail_explicitly` | Partly: no data migrations or signed-update verification until M6 |
| F10 | `f10_link_runs_the_device_code_flow_with_dpop_and_stores_the_grant`, `f10_a_declined_or_expired_link_stores_nothing`, `f10_an_unreachable_cloud_is_a_typed_error`, `the_thumbprint_matches_rfc_8037` | Partly, against a scripted token service: the desktop client ID, scopes and resource; a verified DPoP proof with a fresh `jti` on every request, all from the authorized key; polling intervals and `slow_down`; a private, persisted grant. WSS registration and the real HTTP transport with the rest of M3 |
| F11 | `f11_a_remote_command_is_dispatched_and_answered_with_its_correlation`, `f15_remote_commands_follow_local_policy`, `command_frames_become_remote_commands_and_others_are_dropped`, `replies_follow_the_device_declared_routes_contract`, `events_are_attribute_reports_and_route_declarations`, `shared_routes_are_declared_in_a_profile_of_the_device_plugin`, `route_ids_port_os_cloud_refuses_are_replaced_by_a_stable_digest`, `the_state_after_a_command_is_its_interfaces_catalog_attributes`, `a_session_takes_commands_keeps_alive_posts_replies_and_reports_the_close`, `m03_the_daemon_holds_the_gateway_connection_and_answers_commands` | Partly: the command reaches the local dispatcher by its opaque route ID and the reply carries its correlation; over a real WebSocket to a loopback gateway (`portos_testkit::FakeGateway`), the `portos daemon` binary connects with the access token to the percent-encoded auth link, keeps alive with `ping`, declares the shared routes, reports their state, runs a command frame through the local policy and posts the reply (the command interface's state, read after the command) to `/messages` with an idempotency key and correlation token, in the backend's device-declared routes contract (phase 1); not run against the real gateway, whose side is not built yet |
| F12 | `f12_local_and_remote_commands_to_one_route_are_serialized`, `f15_remote_commands_follow_local_policy` | One lane per route for both origins, and one policy check in the runtime |
| F13 | `f13_reconnect_backs_off_with_jitter_and_expired_commands_never_run`, `f13_a_cycled_connection_reconnects_at_once_and_a_lost_one_backs_off`, `gateway_close_codes_decide_what_happens_next` | Partly, against a fake gateway: a gateway cycle (close 4000) reconnects at once, a lost connection backs off, exponential backoff with jitter up to a minute, an expired command is refused with `COMMAND_EXPIRED` and never dispatched, queued events go out on connect (F17). Route reconciliation frames with the backend's device-route path |
| F14 | `f14_concurrent_401s_refresh_once`, `f14_a_token_about_to_expire_is_refreshed_before_use`, `f14_a_failed_refresh_keeps_the_grant_and_a_revoked_one_is_cleared`, `f14_a_401_from_the_gateway_refreshes_once_and_reconnects`, `f14_a_gateway_that_keeps_refusing_tokens_is_backed_off`, `f14_an_unauthorized_close_refreshes_and_reconnects_but_not_forever`, `the_upgrade_status_decides_retry_refresh_or_stop`, `secrets_stay_out_of_debug_output`, `pairing_exchanges_the_link_then_refreshes_for_a_token_with_an_auth_link`, `pairing_that_is_refused_or_does_not_take_is_a_typed_error`, `pairing_sends_the_installation_id_and_a_bounded_name`, `m03_a_new_link_is_paired_before_it_connects` | Against a scripted token service and a fake gateway: pairing with the Port OS Device plugin (exchange with the link's token and a stable idempotency key, then a refresh for the auth-link claim; 409, refusal and a claimless token handled; the daemon pairs before it connects), one refresh owner, rotation persisted, a network failure keeps the grant, `invalid_grant` removes it, a gateway 401 refreshes once and then backs off, no tokens in logs or status; a 401 at the WebSocket upgrade or a 4401 close refreshes, three in a row stop. Not run against the real gateway |
| F15 | `f15_a_revoked_link_stops_the_client_and_keeps_nothing`, `f15_a_replaced_or_refused_connection_stops_the_client`, `m03_the_daemon_holds_the_gateway_connection_and_answers_commands`, `f15_unlink_closes_the_connection_and_refuses_remote_commands`, `f15_remote_commands_follow_local_policy`, `desktop_plugins_are_gated_by_origin`, `the_stored_link_can_be_read_and_forgotten`, `cloud_status_and_unlink_use_the_stored_link`, `f15_unpublishing_takes_effect_before_the_call_returns`, `cloud_publish_edits_the_instance_file`, `publication_is_set_and_comments_are_kept` | A revoked or removed link ends the connection and refuses remote commands; an unpublished instance, a turned-off device client (`[device_client] enabled`) and remote desktop control without `[desktop] remote_control` are denied while local control works. `portos cloud unlink` revokes the link at the token service (RFC 7009, without DPoP), then removes it and its queued events without a daemon, also when the service answers 503 (I12). A replaced (4409) or forbidden (4403) connection stops; a running daemon closes the connection on unlink and when `[device_client] enabled` is turned off, and reconnects when it is turned on |
| F16 | `f16_a_duplicate_command_is_applied_once`, `f16_a_command_interrupted_by_a_crash_is_outcome_unknown`, `remote_close_fails_pending_calls`, `crash_mid_command_is_outcome_unknown`, `crash_is_outcome_unknown_then_restarts_with_backoff` | A command with an identity is recorded on disk before it runs: a duplicate gets the recorded result, and one that was running when the daemon stopped gets `OUTCOME_UNKNOWN`. Commands without an identity run as sent |
| F17 | `f17_events_wait_while_offline_and_go_out_on_connect`, `f17_the_outbox_is_bounded_coalesces_and_survives_a_restart`, `only_shared_instances_report_attributes_to_the_cloud`, `only_catalog_attributes_of_the_routes_interfaces_are_sent`, `a_published_event_needs_a_shared_instance_and_a_connection`, `publish_requests_are_bound_and_checked`, `m03_the_daemon_holds_the_gateway_connection_and_answers_commands` | Persisted, bounded by count and bytes; attribute values coalesce and go first when full; important events are never dropped (`OUTBOX_FULL`). Only published instances' attributes are sent: a snapshot on connect, then each change, posted by the daemon to a loopback API. A plugin's `message/publish` event reaches the same API from the daemon; it is refused for an unshared instance or without a connection. Disk quota beyond the byte bound is not tested |
| F18 | `responses_correlate_out_of_order` | |
| F19 | `reverse_request_does_not_deadlock` | |
| F20 | `rejects_oversized_frame`, `rejects_invalid_utf8`, `raw_protocol_errors_get_replies_and_oversized_frame_closes` | |
| F21 | `crash_is_outcome_unknown_then_restarts_with_backoff`, `state_survives_a_new_generation`, `f21_events_from_an_old_generation_are_ignored`, `restart_waits_double_up_to_30_s_with_jitter_in_the_upper_half`, `a_crash_loop_stops_restarting_until_the_configuration_is_applied`, `a_plugin_that_reports_a_problem_is_degraded_until_it_reports_ok`, `test_health_is_degraded_while_the_bridge_cannot_be_polled` | Restart waits are jittered, and ten quick crashes in a row trip the circuit breaker until the configuration is applied. Health checks show a plugin's own `degraded` report without restarting it; the health-check timeout itself is not tested |
| F22 | `incoming_capacity_is_bounded`, `a_request_flood_gets_one_reply_each_and_does_not_block_replies`, `f22_a_slow_worker_does_not_block_others` | |
| F23 | `f22_a_slow_worker_does_not_block_others`, `f23_stopping_the_daemon_stops_its_workers`, `f23_killing_the_daemon_outright_still_ends_its_workers`, `f23_one_shot_commands_leave_no_workers` | |
| F24 | `f24_secret_requests_are_bound_to_the_instance_and_manifest`, `an_unidentified_peer_is_closed_unread`, `identity_comes_from_the_transport`, `ipc_refuses_a_peer_of_another_user`, `only_the_owner_or_root_may_use_an_owner_endpoint`, `a_user_only_pipe_grants_its_user_alone_and_names_the_client`, `a_default_pipe_also_grants_others`, `worker_process_to_helper_process_through_the_broker_endpoint` | Partly: secret binding and the broker's peer check. On Unix the local API reads the peer's credentials and closes a connection from a user other than the socket's owner (or root) unread; the refusal is driven with stand-in credentials, since a test cannot become another user, and the real credentials are checked on the broker endpoint. On Windows the pipe is owned by the current user and its access list grants that user alone, so Windows checks the client's user when it opens the pipe; `a_user_only_pipe_grants_its_user_alone_and_names_the_client` reads the descriptor back and checks the client's process ID, and the broker test checks the PID the transport reports. A client refuses a pipe another user owns (`is_owned_by_current_user`). A test cannot run a second user's process, so the refusal itself is Windows' access check, not driven in a test. Roles (administrator, operator, session helper) with the installed service (M4) |
| F25 | `only_the_instance_that_created_a_destination_commits_it`, `a_destination_replaced_by_a_link_is_refused`, `ids_that_are_not_media_ids_never_reach_the_file_system`, `each_instance_has_a_quota_and_forgetting_it_frees_the_space`, `objects_expire_and_uncommitted_destinations_are_removed`, `the_next_runtime_starts_with_an_empty_store`, `url_snapshots_are_stored_by_the_host_and_read_with_media_get`, `f22_a_slow_worker_does_not_block_others` | Partly, the host's local media store: only the creating instance commits, links and non-media IDs never reach the file system, a per-instance quota, expiry and cleanup of uncommitted destinations; a slow worker does not hold up other routes. Upload to Port OS waits for the cloud media relay |
| F26 | `attaching_without_a_helper_is_unavailable`, `a_dead_helper_makes_the_computer_unavailable_and_ends_its_sessions` | Fake backend |
| F27 | `stale_observations_apply_nothing`, `windows_outside_the_allowlist_are_denied` | Fake backend |
| F28 | `initialize_tolerates_unknown_fields`, `initialize_negotiates_a_supported_version` | |
| F29 | `f29_a_corrupt_installation_id_is_an_error_not_a_new_identity`, `f29_a_corrupt_identity_is_reported_and_kept` | Partly: the installation identity; full disk and the state database with M3 |
| F30 | `f30_deadlines_use_the_monotonic_clock` | Partly: deadlines use the monotonic clock (a source check). The daemon holds the gateway connection (M3), but reconnect after sleep is not tested yet. UI status with the GUI |
| F31 | `f31_a_queued_command_never_reaches_a_replaced_worker`, `remote_close_fails_pending_calls` | Partly: local commands; cloud route inventory with M3 |
| F32 | `f32_a_tampered_plugin_never_runs_and_the_known_good_one_keeps_serving`, `f32_a_crash_never_restarts_a_tampered_plugin`, `rejects_escaping_executable_and_bad_digest`, `any_change_to_the_package_breaks_the_signature`, `signed_plugins_load_only_from_trusted_keys` | Partly: archives and lock files with M6 |
| I07 | `i07_without_a_network_local_control_works_and_the_cloud_degrades`, `doctor_checks_the_cloud_link_offline` | Partly, with the CLI archive: with the token service unreachable, local control works, `portos cloud link` fails with `CLOUD_UNREACHABLE` and stores nothing, `portos cloud unlink` still forgets the link and reports `revokedAtServer: false`, and `portos doctor` checks the link without a network. Reconnecting when the network returns waits for the device gateway; the installed service waits for the installers |
| I12 | `the_stored_link_can_be_read_and_forgotten`, `cloud_status_and_unlink_use_the_stored_link`, `unlink_revokes_at_the_server_and_forgets_the_grant`, `unlink_home_revokes_the_stored_grant` | Partly: `portos cloud unlink` revokes the refresh token at the server and removes the stored grant and queued events, an unreadable grant too; an unreachable or failing server still removes it locally and reports `revokedAtServer: false`; no token is printed. Purging other data waits for the installer |
| I16 | `test_install_and_control_from_the_archive`, `test_a_matching_release_verifies`, `test_a_changed_archive_fails`, `m09_the_default_home_is_per_user_and_works` | Partly, on the build machine: the archive extracted as a user, its checksum verified, `portos --version`, `init`, the bundled computer-use plugin installed and controlled with the fake backend, and a per-user home. Signatures, and running on a clean machine per target, with the release workflow |
| R01 | `test_layout_checksum_and_reproducibility`, `test_a_changed_archive_fails`, `test_missing_unlisted_and_duplicate_files_fail`, `test_collect_merges_checksums_and_refuses_a_bad_archive` | Partly: checksums, also after merging the per-target archives in the release workflow, and a CycloneDX SBOM per target (`test_sbom.py`: only the crates the shipped binaries link, no local paths, the same bytes for the same graph); and unsigned SLSA provenance naming every file and the commit (`test_provenance_names_every_file_and_the_commit`); signatures are not set up |
| I19 | `i19_a_signed_release_replaces_the_binary_and_keeps_the_previous_one`, `the_running_version_is_already_up_to_date`, `update_downloads_from_the_configured_channel_and_swaps_the_binary`, `rollback_puts_the_previous_binary_back_and_keeps_this_one`, `a_binary_that_cannot_be_swapped_leaves_the_companions_as_they_were` (Windows), `an_install_owned_by_an_installer_is_left_to_it`, `test_update_metadata_names_every_archive_by_platform` | Partly: `portos update --from` on a copy of the built binary with a test key: verified, swapped (renaming the running binary on Windows) and the previous binary kept; no staging left. The same from a release channel served on 127.0.0.1 and set in `[update] url`: the archive is downloaded only after the signed metadata verifies, and the download is removed. `--rollback` swaps `portos.old` back and keeps the newer binary as `.old`; with no previous binary it refuses (7). Restarting a registered service and the desktop app's prompted update are not tested |
| R09 | `r09_an_untrusted_expired_older_or_tampered_release_changes_nothing`, `versions_order_like_semver`, `update_check_reports_the_channel_release_and_changes_nothing`, `a_tampered_or_missing_download_or_an_insecure_channel_changes_nothing`, `a_channel_is_https_or_loopback_http`, `signed_metadata_names_a_plain_archive_file` | Partly: no key, another key, edited metadata, expired metadata, a downgrade, a wrong archive hash and a missing platform each refuse with a typed reason and leave the binary untouched. `portos update check` reports a newer release with two requests (no archive), reports an older one without refusing it, and refuses another key. From a channel, a tampered or missing archive changes nothing and leaves no download; plain HTTP off loopback is refused before any request. Hosted `beta` and `stable` channels do not exist yet |
| R08 | `test_the_manifest_records_every_artifact_and_gate`, `test_a_skipped_failed_or_missing_gate_fails_the_release` | Partly: `scripts/release.py manifest` writes `evidence.json` (commit, archive digests, gate results per target, unshipped features) and fails the release on a skipped, failed or missing gate. It names each target's SBOM and the provenance, and fails without them or when the provenance does not match. Installer signature identity, staging results and the approval are empty until those exist. The `release` workflow has not run on GitHub yet |
| M01, M04, M06 | `m01_m04_m06_daemon_serves_one_shots_and_owns_the_home`, `m06_concurrent_daemons_have_one_owner`, `daemon_stop_always_replies_before_the_server_ends` | On Windows the test retries binding for up to 5 seconds: the previous round's unused pipe instance closes a moment after that server ends. A daemon binds once per process, so it never meets this. |
| M02, M03 | `m02_m03_app_server_speaks_the_local_api_on_stdio`, `m02_app_server_listens_on_a_socket_or_pipe` | The socket or pipe test runs on the OS at hand: a named pipe on Windows, a Unix socket elsewhere |
| M05 | `m05_one_shot_without_daemon_uses_a_temporary_runtime` | |
| M07 | `mcp_controls_devices_for_an_mcp_client`, `mcp_observe_act_observe_with_image_blocks`, `mcp_finds_and_controls_fake_lights_through_the_daemon`, `mcp_negotiates_the_protocol_version_and_keeps_stdout_clean`, `mcp_errors_are_typed`, `a_plugin_that_crashes_mid_call_is_outcome_unknown`, `a_daemon_that_goes_away_is_outcome_unknown_mid_call_and_unavailable_after`, `several_mcp_clients_share_the_daemon_and_leave_nothing_behind`, `without_a_daemon_a_client_that_hangs_up_mid_call_leaves_nothing_behind`, `l3_real_codex_turns_off_the_kitchen_light_through_mcp` | The last runs the real Codex and is local only (see below) |
| M08 | `mcp_is_refused_desktop_control_without_local_opt_in`, `desktop_plugins_are_gated_by_origin` | |
| M09 | `m09_the_default_home_is_per_user`, `m09_the_default_home_is_per_user_and_works`, `m09_the_default_home_on_windows_is_in_local_app_data` | Partly: the per-user default home and local control from it on macOS and Linux; on Windows, that the binary's home is `%LOCALAPPDATA%\PortOS` without writing to the profile (the shell reports that folder, so a test cannot redirect it). The signed archive on a non-admin account with the release workflow |
| M10 | `m10_service_install_shows_the_definition_without_changing_anything`, `the_systemd_user_unit_runs_this_binary_on_this_home`, `the_launch_agent_loads_in_the_users_gui_domain`, `paths_are_quoted_so_they_stay_one_argument`, `unsupported_platforms_and_unsafe_paths_are_refused`, `the_windows_task_runs_portosw_at_logon_for_this_user`, `windows_arguments_are_quoted_like_argv`, `portosw_runs_portos_with_its_output_in_the_log_and_its_exit_code` | Partly: per-user definitions (systemd user unit, launchd LaunchAgent, Windows logon task through `portosw`) for this binary and home, with paths quoted as one argument and control characters refused; `--dry-run` writes nothing; `portosw` logs and passes the exit code on. The task XML has not been registered with Task Scheduler in a test. Registering and starting a real service, boot start and leaving no process after uninstall are L4, on Linux and macOS runners; the system service shares its definition with the installers (M4) |
| M11 | `m11_the_foreground_daemon_hosts_computer_use` | Fake backend: the foreground daemon hosts the worker with no helper broker; consent, stale observation, session end and `portos stop`. The Windows native backend was driven end to end by hand through the foreground daemon (click, type, keys and stale observation on a test window); an automated native run arrives with packaging |
| M13 | `m13_cloud_link_runs_the_device_code_flow`, `f10_link_runs_the_device_code_flow_with_dpop_and_stores_the_grant`, `m13_the_runtime_links_in_the_background_for_a_local_client`, `m13_a_declined_or_abandoned_runtime_link_stores_nothing` | Partly. From a local client: `cloud/link` returns the code at once, the runtime polls in the background, a second call returns the same code, `cloud/status` shows `linking` and then the link (or `lastLinkError` when declined), `cloud/unlink` abandons a waiting link so nothing is stored, and a link can be retried. Headless CLI: `portos cloud link` runs against a token service on loopback, prints the code and address on stderr and the link state on stdout, sends DPoP proofs, stores the grant, prints no token, and refuses a second link with exit 7. The browser opens only for an `https://` address, at a terminal, on a desktop and without `--no-browser`, through the OS opener with the address as one argument and no shell (`opens_only_https_for_a_person_at_a_desktop`, `the_opener_takes_the_url_as_one_argument_without_a_shell`); that a real browser appears is checked by hand. A running daemon picking up the link waits for the device gateway |
| C01 | `m11_the_foreground_daemon_hosts_computer_use`, `mcp_observe_act_observe_with_image_blocks` | Partly: the computer is one local route that declares both interfaces, its backend and supported operations; cloud registration and REST discovery with M3 |
| C02 | `display_snapshot_is_off_by_default_and_base64_only`, `mcp_observe_act_observe_with_image_blocks`, `url_snapshots_are_stored_by_the_host_and_read_with_media_get` | Fake backend, local only: inline base64 to MCP, and `URL` snapshots through the host's media store (`media/create`, `media/commit`, `media/get`); the cloud relay waits for the backend |
| C03 | `c03_inline_media_is_bounded_and_the_format_is_checked`, `display_snapshot_is_off_by_default_and_base64_only`, `url_snapshots_are_stored_by_the_host_and_read_with_media_get`, `only_allowed_types_and_sizes_are_accepted`, `objects_expire_and_uncommitted_destinations_are_removed` | Partly, fake backend and local media store: inline data and a URL are exclusive, inline base64 is capped at 512 KiB (`MEDIA_TOO_LARGE`) so a reply fits the plugin protocol's 1 MiB frame, an unknown format is bad input, and `URL` objects expire after 15 minutes. Locally the default is `BASE64`, not the contract's `URL`, because Port OS cannot read `portos-media:` URLs until the cloud media relay exists; Port OS's own 10 MiB `FILETOOLARGE` and signed URLs are tested against staging (L5) |
| C04 | `observe_act_observe_loop`, `the_engine_runs_observe_act_observe_through_a_helper_process` | Fake backend |
| C05 | `c05_every_action_reaches_the_backend`, `c05_an_unsupported_operation_is_a_typed_error`, `one_bad_action_refuses_the_whole_list`, `holds_and_timed_moves_take_their_time`, `held_input_is_let_go_unless_it_is_kept`, `an_action_cut_short_after_it_sent_input_is_unknown` | Fake backend, in-process and over the helper protocol. Linux: `sessions_observe_and_drive_a_disposable_window` against a private X server. Windows key mapping: `names_map_to_virtual_keys`, `chords_keep_their_order_and_name_the_unknown_key`; macOS and Linux with their backends |
| C06 | `observe_act_observe_loop`, `windows_outside_the_allowlist_are_denied`, `c05_every_action_reaches_the_backend`, `c06_focus_only_approved_windows` | Fake backend: only allowed applications' windows are listed, observed and focused. The interface has no element actions |
| C07 | `stale_observations_apply_nothing` | Fake backend |
| C08 | `c08_two_sessions_never_inject_at_once`, `a_running_list_can_be_stopped`, `the_person_takes_over`, `reverse_request_does_not_deadlock` | Partly, fake backend: one writer per computer across sessions; local against cloud input with M3 |
| C09 | `windows_outside_the_allowlist_are_denied`, `sessions_end_expire_and_are_bounded` | Fake backend |
| C10, C11 | `a_lost_helper_is_outcome_unknown_for_input`, `a_dead_helper_makes_the_computer_unavailable_and_ends_its_sessions`, `f16_a_duplicate_command_is_applied_once`, `f16_a_command_interrupted_by_a_crash_is_outcome_unknown` | Fake backend. A duplicated remote command is not replayed, and one interrupted by a crash is `OUTCOME_UNKNOWN`, against a fake gateway; network loss over the real transport with M3 |
| C12 | `observe_act_observe_loop`, `one_bad_action_refuses_the_whole_list`, `a_window_that_moves_stops_the_rest_of_the_list` | Fake backend, in-process and over the helper protocol: `perform-actions` keeps its order, is checked whole first, and says how much was done when it ends early |
| C13 | `mcp_observe_act_observe_with_image_blocks`, `c05_an_unsupported_operation_is_a_typed_error` | Partly: `endpoint_query` finds the computer by its interface, `control` drives it and only supported operations are advertised; the Echo/TV snapshot and tap fixtures run against the backend with M3 |
| DOC01 | `cli_reference_matches_the_binary`, `every_error_type_and_reason_is_in_the_error_reference`, `every_portos_toml_key_is_documented`, `every_local_api_method_is_in_the_local_api_reference`, `the_plugin_protocol_reference_names_every_method_and_field` | Yes: CLI (generated); config, errors, local API and plugin protocol (hand-written, drift-checked both ways). The manifest is in the config reference |
| DOC02 | `relative_markdown_links_resolve` | Partly: internal links only |
| DOC03 | `guide_walkthroughs_run`, `test_the_minimal_host_runs` | Tagged walkthroughs; the [embedding guide](../guides/embed-app-server.md)'s Python host runs against the built binary (`tests/python/test_embed_guide.py`) |
| DOC04 | `toml_examples_in_the_docs_are_valid`, `json_examples_in_the_docs_parse` | |
| DOC05 | `cli_reference_matches_the_binary`, `every_subcommand_is_in_the_cli_guide` | |
| DOC06 | `every_error_type_and_reason_is_in_the_error_reference` | |
| DOC08 | `the_changelog_is_well_formed`, `test_incomplete_release_docs_fail_the_release`, `test_the_docs_snapshot_is_the_user_docs_and_reproducible`, `test_the_docs_inventory_matches_the_docs_plan` | The changelog format; at release, the evidence manifest fails without the version's notes, its upgrade notes after the first release, the versioned docs snapshot, or an inventory document that is neither present nor listed as not written with its reason |

Not traced yet, with what each waits for: F07 (provisioning the managed Python runtime, M6); M12 (the installed service, M4); C14 and DOC07 (the desktop app's release-candidate run); I01–I06, I08–I11, I13–I15, I17, I18 and I20 (installers, the installed service, package managers and the Raspberry Pi target, L4); R02–R07 (promotion, the backend in staging and production, upgrade and rollback drills and the public smoke test, L5–L7).

### Grok Voice

The ordinary workspace tests include a package-shaped launcher, the settings
pages, local permission changes, cancellation during a pending tool call,
connection loss while returning a result, and loopback RTC visits. No xAI
login or physical device is needed. After a full workspace build run

```sh
cargo test -p skydive-cli --test grok
cargo test -p portos --test computer_access
cargo test -p portos-tray --test computer_access --test settings_page
cargo test -p portos-agent --lib grok
cargo test -p droid-runner --test grok
```

On a Mac with the required system permissions, `python3 scripts/test_mac_computer.py`
uses a disposable AppKit window. It checks that other apps are denied, verifies
a screenshot of the test window and types and clicks inside it. This is an
explicit interactive test. Keep sensitive windows out of the way.

To exercise the same control path as Grok, run
`python3 scripts/test_mac_mcp_control.py /path/to/portos` with the CLI from a
full Mac desktop install. It creates a temporary daemon profile, grants the
test window's app only, uses the MCP `control` tool to type and click, revokes
access and verifies both the old session and a new one are denied. It uses
no provider account. The test requires existing Mac permissions.

For an optional model metadata check only, set `PORTOS_GROK_LIVE_PRIVATE` to the
absolute path of a signed-in profile's private directory and run
`cargo test -p portos-voice --test grok_agent_live saved_account_can_list_the_agent_model -- --ignored --exact`.
The other ignored agent test sends a billable synthetic image and tool task.
Do not run the ignored suite indiscriminately.

Build the workspace before the process tests. For synthetic sessions, agent turns, device grants and refresh,
check out the [shared workspace](https://github.com/portpowered/portos-rs/tree/f17a3fff2e965d798e655680eebca1c865d7541a)
and run `cargo test -p portos-inference -p portos-grok --all-features` there.
Desktop retains the opt-in live integration tests in `portos-voice`. The avatar browser test (`cargo test -p portos-agent --test pcm`)
uses a synthetic microphone and verifies playback, interruption, reconnect and teardown.
`cargo test -p droid-runner --test talking audio_only` exercises the same provider boundary through
a simulated device. Neither path needs a user account.

To enable device authorization, set `PORTOS_XAI_CLIENT_ID` to the registered public client ID
**when building** the tray, CLI and worker. Without it, new sign-ins use the API-key path.
In the shared workspace, the ignored test `cargo test -p portos-grok live_device_code -- --ignored` uses that environment
variable to request a live code from xAI. It prints no code, approves no grant and starts no call.

To test a saved grant, set `PORTOS_GROK_LIVE_PRIVATE` to the absolute path of that test profile's
`private` directory. With approval to incur charges, run
`cargo test -p portos-voice --test grok_live -- --ignored --nocapture`. It validates the voice
catalogue, opens one call capped at 15 seconds and sends a fixed text prompt. It checks for
non-silent 16 kHz PCM without accessing the microphone, recording sound or playing it back.
Search and session resumption are off.

For a manual test, use an isolated profile and `portos agent grok-login` or the first-run sign-in.
Check that the profile still uses its original voice after cancellation, then approve a new code,
speak, interrupt a reply, change the voice and start another call. A live call can incur charges.
Never check in client credentials, device codes, transcripts or captured audio.

### The real-audio test (local only)

`agent_l3` talks to the real Codex with your own sign-in, so it runs on your computer, never in CI. Run it before a release and after changes to the droid's voice path:

```powershell
cargo build --workspace; $env:PORTOS_L3_CODEX = "1"; cargo test -p portos --test agent_l3 -- --nocapture
```

It copies `~/.codex/auth.json` (or `$CODEX_HOME`'s) only into the test's own temporary Codex home, and uses the account's realtime voice for up to two minutes per test. `PORTOS_L3_VOICE=realtime` runs the tests on the Realtime API instead of GPT-Live; that needs the patched Codex (`PORTOS_L3_CODEX_PATH`). On GPT-Live, which sends no cut event, the cut is the counting turn's `turn.done` after the question started, before it reached thirty; on the Realtime API it is `output_audio_buffer.cleared` or a cancelled `response.done`.

The colour test (`l3_real_codex_sees_the_colour`) prints, from the question's start, when the droid's words came, when the window answered the `camera` tool (with each picture's mean colour, never the picture), and when GPT-Live handed the question to the brain and got its words back. On a timeout it prints the same, with the call log and the droid's state. It depends on GPT-Live handing the question over, which it did in 15 of 15 measured runs once the call started with the camera rule (before, 5 of 15 never handed it over); when it does not, the test fails waiting for the tool. With `PORTOS_L3_VOICE=realtime` a camera frame goes to the realtime model with the question, so the test does not wait for the tool there. The test does not retry. It checks that the droid says blue in the end; what it said before is printed with the timings.

`l3_real_codex_turns_off_the_kitchen_light_through_mcp` in `mcp.rs` checks `portos mcp` with a real MCP client, the stock Codex, under the same switch. It writes a temporary Codex home whose `config.toml` adds `portos mcp` for a test home with the mock light (and approves `control` in advance, as [the CLI guide](../guides/cli.md#use-from-an-ai-coding-tool-portos-mcp) says), copies your `auth.json` into it, and runs `codex exec "Turn off the kitchen light."`. The kitchen light must go off through the `control` tool and the living room light stay on. It prints the tool calls and Codex's last message, with anything shaped like an email address removed, and takes about 15 seconds:

```powershell
cargo build --workspace; $env:PORTOS_L3_CODEX = "1"; cargo test -p portos --test mcp l3_ -- --nocapture
```

The gesture test (`l3_real_codex_waves_and_nods`) prints, for each request, when the page played the gesture and when the reply showed. `PORTOS_L3_VRM` takes a `.vrm` file of your own and only reads it; never commit one. The voice gesture test (`l3_real_codex_waves_by_voice`) prints, for each gesture, whether the brain's `gesture` tool or the droid's words played it: GPT-Live hands a gesture request to the brain only some of the time, and often says "nodding now" without doing it, which the worker's word map plays.

The card test (`l3_real_codex_shows_a_card_and_its_button_works`) uses no call (`voice = "off"`): it asks by text for "a card with the kitchen light status and a button to turn it off", waits for a card with a button on the page, clicks the button whose label says "off" once the turn is over, and waits for the mock light to go off. It prints the card's text, the surface tools the brain called and the timings.

### Encode bench

`local_only_encode_bench_1080p` in `crates/portos-skydive-media/src/encode/bench.rs` runs the call's
real H.264 encoders (the hardware Media Foundation one, then the software one) on synthetic
1920x1080 frames uploaded to this computer's GPU. It captures no screen and opens no call. It is
ignored, so run it by hand, in release, on Windows:

```powershell
cargo test -p portos-skydive-media --release --lib local_only_encode_bench -- --ignored --nocapture --test-threads=1
```

It paces 300 frames at 30 fps after 60 to warm up, and times each from the scale's submission to
the encoder's output, as the call's `encode_us`. It prints avg, p50, p90, p99 and max per variant:
`before` (none of the speed settings), each setting alone (`+speed` for `encoder_quality_vs_speed`
0, `+gpu priority` for `video_gpu_priority` 7, `+mmcss` for the "Games" work queue and the
encoder's own threads, `+thread` for an above-normal, unthrottled thread), and `after` (all of
them, as a call runs). Each variant runs three times, interleaved, idle and then with a second
device keeping the GPU busy with copies. GPU clocks move between runs, so compare variants within
one run.

### Record a live call

Owner-run on Windows. Use your dev home with the Wifedive worker installed, a display granted
and a signed-in Codex account. The call uses the real display, microphone and Skydive server.
Use a test scene such as the piano fixture or an end-to-end fixture if you intend to make a golden.

Stop the daemon for this dev home first. The home must allow unsigned development plugins
([plugin signatures](../guides/cli.md#plugin-signatures)). From the repository root in Windows
PowerShell 5.1, build, stage and reinstall Wifedive from this checkout before starting the daemon.

```powershell
$H = Join-Path $env:USERPROFILE 'wifedive-dev-home'
cargo build --workspace
if ($LASTEXITCODE -ne 0) { throw 'Workspace build failed' }
$stage = Join-Path $env:TEMP ('wifedive-' + [guid]::NewGuid().ToString())
$bin = Join-Path $stage 'bin'
New-Item -ItemType Directory -Path $stage, $bin -ErrorAction Stop | Out-Null
try {
    Copy-Item -Path .\crates\portos-skydive\plugin\* -Destination $stage -Recurse -ErrorAction Stop
    Copy-Item -LiteralPath .\target\debug\portos-skydive-worker.exe -Destination $bin -ErrorAction Stop
    .\target\debug\portos.exe --home $H plugin install --from $stage --force
    if ($LASTEXITCODE -ne 0) { throw 'Wifedive reinstall failed' }
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force
}
.\target\debug\portos.exe --home $H daemon
```

In a second PowerShell window, start the recording, speak into the microphone and send test text.

```powershell
$H = Join-Path $env:USERPROFILE 'wifedive-dev-home'
.\target\debug\portos.exe --home $H wifedive start --record
.\target\debug\portos.exe --home $H wifedive say 'Play a short tune on the test piano.'
.\target\debug\portos.exe --home $H wifedive status
.\target\debug\portos.exe --home $H wifedive stop
```

`say --record` also works as the first command. Set `record = true` in the instance config to
record every call started with that home. `status` shows the path and `stop` prints it after
flushing. The folder is `<instance data dir>/recordings/<UTC timestamp>/`. The files are written in
batches about once a second, so they trail a call in progress by up to a second.

What recording costs the call is measured offline by `cargo test -p portos-skydive-session --test
trace_overhead -- --nocapture`: the same scripted call on fakes (loopback str0m, fake capture,
fake audio devices, fake input) with recording and trace off and on, alternated five times. It
prints, per mode, the loop's tick times, each `SendInput` step, a frame's capture to send, a command
batch's round trip as the fake server sees it and the recording rows dropped.

| File | Contents |
| --- | --- |
| `index.jsonl` | Golden-format `dt_ms`, `signal`, `type`, `data` rows, with the original integer session-relative `dt_ns` and queue sequence `seq` as a tiebreak. It includes POST attempt status and timings, channel events, redacted messages and offsets for each media packet. |
| `screen.h264` | Concatenated Annex B access units from the screen encoder. Video rows carry STIME, RTP time and the capture mark. When the frame belongs to the current display, `data.capture_mark.display` gives the input epoch, captured bounds in physical pixels and effective DPI. |
| `audio.opus` | Concatenated raw Opus packets in both directions. Use each row's offset, size, direction and RTP time to split the packets. |
| `mic.wav` | Mono 48 kHz PCM16 encoder input for the indexed outgoing packets. WAV offsets include the 44-byte header. |

#### Timing rows

Diagnostic rows (`signal: diagnostic`) carry `data.version`, `data.sequence` and `data.at_ns`, nanoseconds
on the call's session clock. `e2e.clock_origin` gives `mono_ns` and `rec_ns`, so a row's time on the
recording axis is `at_ns + mono_ns - rec_ns` nanoseconds (the same axis as `dt_ns`). Two rows answer "how
long until we answered it, and until it showed", one records what change detection saw after a
click or scroll, and one flags a slow loop tick:

| Row | When | Fields |
| --- | --- | --- |
| `e2e.action_stages` | Once per action, when it finishes or is given up on. | `stages_version` (4; see below), `action` (the ordinal other `e2e.*` rows use), `command_id` (the same `cmd:N` stand-in the call's redacted `computer.commands` rows give the command), `capture_ntp_ms` (the command's `input_video_capture_ntp_ms`, matching a video row's `capture_mark.ntp_ms`; `null` if it never completed), `batch_seq` (the `computer.commands` batch), `kind`, `outcome`, `ticks_waited`, `waits` (`outbox_ns`, `in_flight_ns`, `quiet_ns`, `sleep_ns` the scheduler spent waiting), `waiting_for` (the stage still open when it was given up, else `null`), `frame_seq` (the `capture_mark.seq` of the video row that first showed it), `stamps`, `input_steps` (the executor's first 8 injected steps, absent when it injected nothing: each with `kind` (`move`, `button_down`, `button_up`, `wheel`, `key_down`, `key_up`, `key_tap`, `text`, `release`), `start_ns`, `send_start_ns` and `send_end_ns` (its first `SendInput` call started, its last returned), `end_ns` (done, after the held-input ledger), `calls`, `accepted`, and `hook_entered_ns` and `hook_left_ns` (when our own low-level hook started and finished handling the step's injected event; absent when it saw none in the step, or for `key_tap` and `text`, which inject several kinds); `start_ns` → `send_start_ns` is the sink's work before Windows, `send_start_ns` → `send_end_ns` the call itself, so a `SendInput` that blocks shows there: a wait before `hook_entered_ns` is in Windows or a hook that ran before ours, a wait after `hook_left_ns` is in a hook that ran after ours or in delivery; the gap to the next step's `start_ns` is the executor's checks between steps), `input_steps_omitted` (steps after the first 8, absent when none; cleanup releases are not steps), and `waited_for` (absent unless an earlier command was still running when this one was staged: its `action` ordinal, `kind`, `busy_ns` (its selected → decided) and `overlap_ns` (its decided minus this action's staged, the part of this action's wait it explains)). |
| `e2e.memory_ack` | Once per `memory.updated` sent, when it was written (or given up on). | `ack_version` (1), `update_id` (the `upd:N` stand-in of its redacted `memory.update` row), `revision`, and `stamps`. |
| `e2e.visual_evidence` | Once per click or scroll with input, when it completes, measured or not (`at_ns`). | `action`, `input_ns`, `region` (the click's 8×8 tile mask), `noisy` (tiles already changing just before the input, ignored), and for the frames after the input up to `at_ns` (at most 2 s): `frames`, `gaps` (dropped or retired readings), `changed_frames` (any tile changed), `region_frames` (a change the action's own check accepts), and, from least to most specific, `first_frame_ns` (any new composite: the cursor, the avatar or any other window counts), `first_change_ns` (any changed tile) and `first_region_ns` (app-specific: the action's own check). `e2e.visible_change` is only written when the action is measured; this row says why one was not. |
| `e2e.slow_tick` | Once per loop tick whose work took over 2 ms; `at_ns` is when the tick started. | `duration_us`, `inputs` (what it drained, by source: `transport`, `job`, `capture`, `hooks`, `executor`, `store`, `ui`), `effects` (what it routed, by sink: `transport`, `executor`, `capture`, `overlay`, `store`, `job`, `ui`), and `text_bytes` (data-channel and typed text it decoded). |

The stamps are `*_ns` times on the `at_ns` clock, each `null` when the call never reached that point.
For an action: `received` (its batch reached the transport), `decoded`, `staged`, `selected`, `dispatched`
(handed to the executor), `decided`, `input_first` and `input_last` (first and last input step or ink
drawn), `executed`, `result_queued` and `result_sent` (handed to the transport and written to the data
channel), `frame_composed`, `frame_captured`, `frame_arrived`, `frame_encode_start`, `frame_encoded` and
`frame_sent` (the first new picture sent after the input, whatever changed in it, so the cursor or
the avatar window counts: its composition time, the vsync a refresh before the present target Windows
stamps the picture with, never after `frame_arrived` (in `stages_version` 3 and earlier it was the
present target, about 12 ms after `frame_arrived` at 60 Hz); its `capture_mark.mono_ns`, never after
`frame_sent`; the pipeline taking the picture from capture; the encode starting and ending; and str0m
taking it), and for ink and other
drawings `presented` (the overlay put it on screen; drawings are answered at hand-off, before this). For a memory update:
`received`, `applied`, `committed` (the store's fsync finished), `ack_queued` and `ack_sent`.
`stages_version` 1 rows wrote the composition time as `frame_captured` and had no `frame_composed`, and
their `command_id` was `null` for the server's ids. Version 2 rows have no `input_steps`, `waited_for`,
`frame_arrived`, `frame_encode_start` or `frame_encoded`.

`input_last` → `frame_composed` is the app's and Windows' part of a change becoming visible; from
`frame_composed` on it is ours: `frame_arrived` (capture handing the picture over), the wait for the
send slot and scaling to `frame_encode_start`, the encode to `frame_encoded`, and the hand-off to
`frame_sent`. `presented` is only the overlay's own drawings, not a change in the app. Because any
new composite counts, `input_last` → `frame_composed` can be shorter than the app's own response; join
the row's `action` with `e2e.visual_evidence` for `first_region_ns`. An `e2e.prediction` also resolves
on any composite.

`portos wifedive timeline <recording dir>` draws these rows; for older recordings without them it pairs
the messages (`memory.update` with `memory.updated` by `update_id`, a ready command with its result by
`command_id`) and the `e2e.command_ready`, `e2e.input_first`, `e2e.input_last`, `e2e.result` and
`e2e.visible_change` rows. A
`visible_change` counts only before the next action of the same kind starts and within 2 s. The
server's side comes from our `telemetry.report` command records: `input_video_capture_ntp_ms` is placed
on the recording axis through the `video.h264` rows' `capture_mark`, and `capture_to_ready_ms` gives
when the command was ready. Percentiles in its tables and histograms are by nearest rank. Visible time is the first frame
after the input (`frame_composed`, `frame_captured` in version 1 rows, or `visible_change`), or for ink the overlay's `presented` stamp; the timeline's
latency tables split into the client's time and the agent's, and its waterfall draws one row per command.
Its "Where the time goes" charts join `e2e.action_stages` with `e2e.visual_evidence` by `action`, take
the network from `e2e.ice_rtt` and, when the app-specific change came after the stage row's frame, the
split of the first new picture composed at or after it from its `video.h264` row. The cycle chart
finds a model turn's end in `batch_seq` (the last command of a batch), `e2e.command_ready` `turn`,
`e2e.speech_start` / `speech_end`, `e2e.interrupted`, `e2e.spoken_summary` and incoming `memory.update`
rows with `upsert_tasks`; `computer.commands` carries no response id.

The Rust reader in `portos_skydive_session::recording` schedules both directions by `dt_ns` and `seq`. It restores
the type on text events, rebuilds binary history frames from the redacted page on the final
chunk, and reads each media packet by its index offset with its RTP time. Memory update chunks
use the redacted, re-encoded payload stored on the last row of their assembly. Attachment
payloads and unparseable or incomplete assemblies retain metadata only. The same redactor checks
base64 fields and encoded echoes in wire text and reconstructed history and memory before saving.
The diagnostic trace keeps only its allowlisted metadata. A write error stops
the recorder and rolls files back to the preceding complete row. Check the stop output for
the recording notice and drop count before replaying.

To prepare a golden from a test scene, use the path printed by `stop` and export the data-channel
text rows into a temporary golden candidate. The writer already uses the evaluator's JSONL envelope.

```powershell
$recording = '<path printed by wifedive stop>'
$candidate = Join-Path $env:TEMP ([guid]::NewGuid().ToString())
New-Item -ItemType Directory -Path $candidate | Out-Null
$lines = foreach ($line in (Get-Content -Encoding UTF8 -LiteralPath (Join-Path $recording 'index.jsonl'))) {
    $row = ConvertFrom-Json -InputObject $line
    if ($row.signal -in 'client_in', 'client_out' -and $row.type -and $row.type -ne 'data.binary') { $row }
}
$sorted = $lines | Sort-Object -Property dt_ns, seq | ForEach-Object { ConvertTo-Json -InputObject $_ -Compress -Depth 100 }
[IO.File]::WriteAllLines((Join-Path $candidate 'client-trace.jsonl'), [string[]]$sorted, (New-Object Text.UTF8Encoding($false)))
```

Keep this candidate and the original recording local. A test-scene recording can be committed
only after an explicit `--strip-mic` export. The PowerShell text extraction above is for local
inspection, and this checkout has no recording exporter. The offline recording integration test
runs the same G1 replay and evaluator on a fake call. See the
[owner recipe](../guides/cli.md#record-a-piano-call-and-a-barge-in-call) for replaying your own takes.

### Skydive goldens

The Skydive replay tests check the core against goldens: a client trace of a whole call, the
server's side where there is one, and a `manifest.json` of checks the trace must pass. There are
two sets.

- **Synthetic, in this repository:** `crates/portos-skydive-core/tests/goldens-synthetic` holds
  three hand-written traces (`synthetic-click`, `synthetic-key-press`, `synthetic-memory-ack`),
  each marked `SYNTHETIC.` in its manifest. They are not recordings. They always run: the core
  replays each one and every check must pass, the wire tests decode and re-encode every line, and
  the allocation budget runs over them.
- **Recorded, private:** the real-server recordings (18 scenarios, 33 recordings, 282 checks, the
  piano and audio goldens) are kept outside this repository. Tests find them through
  `PORTOS_SKYDIVE_GOLDENS`, which defaults to `<checkout>/../portos-wifedive-goldens/goldens`. The
  folder counts as present when it has an `index.json`.

When the recordings are absent, each test that needs them returns early and prints one line, even
under libtest's capture:

```text
skipped <test>: private Skydive goldens not found at <dir> (set PORTOS_SKYDIVE_GOLDENS)
```

The test then passes, so a public checkout's `cargo test --workspace` is green with only the
synthetic set. To run the full replay, put the recordings beside the checkout or point the
variable at them:

```powershell
$env:PORTOS_SKYDIVE_GOLDENS = 'D:\goldens'; cargo build --workspace; if ($?) { cargo test --workspace }
```

**CI note.** Public CI does not have the recordings, so it runs the synthetic set and prints the
skip lines. A private runner that should score the recordings checks them out and sets
`PORTOS_SKYDIVE_GOLDENS` to their `goldens` folder; nothing else changes.

### The G3 piano gate (local only)

`crates/portos-skydive/tests/g3_piano.rs` is the Skydive client's M3 gate: the real Skydive model plays the golden piano page on your real desktop, and each run is scored with the `real-server-piano-151` checks (`piano/manifest.json` in the [private goldens](#skydive-goldens)): the prompt went once, at least 2 notes in the page's own log, no `error`, command to result median at most 100 ms, memory ack at most 50 ms. **It sends your primary display's picture to the Skydive server and types and clicks on your desktop**, so only the owner of the desktop runs it, by hand. It needs the network, a Codex sign-in that may use Skydive (as `live_m2`), and a default browser whose window is on the primary display: each run fails with `move the Golden Piano window to the primary display` otherwise. Close any Golden Piano tab left from an earlier run first (with one open, the test waits 5 s for a new window before it takes the frontmost Golden Piano window). Do not touch the mouse or keyboard during a run unless the test asks.

Each run serves the page from `127.0.0.1` on a free port, opens it in your default browser, brings it to the front (if Windows refuses, the test prints `click the Golden Piano window` and waits), starts a session in-process (`display = "primary"`, the real input, hooks and display grant, no microphone), types the golden prompt and stops 5 s after the second note, or 90 s after the prompt. The gate, three runs in a row in one command:

```powershell
$env:PORTOS_SKYDIVE_LIVE='1'; $env:PORTOS_SKYDIVE_DESKTOP='1'; cargo build --workspace; if ($?) { cargo test -p portos-skydive --test g3_piano live_g3_piano -- --ignored --nocapture --test-threads=1 }
```

The interrupt check, automated: while a command of a batch is running (the held-input file shows a key down, or a command of the batch has succeeded with more to come) the test reports a mouse move into the hooks' channel, until the first `interrupted` result; the hooks skip injected `SendInput` events by design, so a synthetic mouse move cannot stand in for it. It fails unless the held-input file showed a key down before the first report (read from the file, whatever fired the move), and stops 3 s after the first `interrupted` result:

```powershell
$env:PORTOS_SKYDIVE_LIVE='1'; $env:PORTOS_SKYDIVE_DESKTOP='1'; cargo test -p portos-skydive --test g3_piano live_g3_interrupt -- --ignored --nocapture --test-threads=1
```

The same by hand: the test prints `move the mouse around from the first note until the test says stop`; move it until it prints `stop moving the mouse`:

```powershell
$env:PORTOS_SKYDIVE_LIVE='1'; $env:PORTOS_SKYDIVE_DESKTOP='1'; $env:PORTOS_SKYDIVE_HUMAN='1'; cargo test -p portos-skydive --test g3_piano live_g3_interrupt -- --ignored --nocapture --test-threads=1
```

Each run prints five `[g3] <run>:` lines: the close reason and lines traced (`tap dropped 0`); notes (and which) and results (how many `interrupted`); command to result median and memory ack max in ms, with their counts; the keys the held-input file held, how many keys are still down, whether the file still holds any, and (automated interrupt) whether the held-input file showed a key down before the first injected move; and each check as `pass` or `FAIL`. It prints no token, header, account id or session id, and fails if the trace, its output or the log holds one. A pass: `test result: ok`, every check `pass` in all three runs, `left down 0`, `held file left false`; for the interrupt test at least one `interrupted` result as well (and `input down before the interrupt Some(true)` when automated). The trace (golden format, session and conversation ids replaced) and its metrics are written to `target/tmp/g3-piano-<pid>-<run>/`. **The trace holds the conversation's text (the prompt, the model's commands and memory): never commit it or attach it anywhere public.**

Afterwards, clear the variables (`Remove-Item Env:PORTOS_SKYDIVE_LIVE, Env:PORTOS_SKYDIVE_DESKTOP, Env:PORTOS_SKYDIVE_HUMAN -ErrorAction SilentlyContinue`) and close the Golden Piano tab: the test cannot close a tab the default browser opened. If you stop a run with Ctrl+C, the session may not get to let go of what it held: press and release Shift, Ctrl and Alt (and click once) before you go on (the run's held-input file is in a temporary directory, so no later start releases it).

The parts that need no desktop run in every `cargo test`: the recorded golden passing its checks (when the [private goldens](#skydive-goldens) are present) with this evaluator and timing, a fake call recorded in the golden format with no secret, the injected input interrupting a batch with no key left down, and the page server (`portos-testkit`, `app_log`).

### Inspect and scroll calibration (owner-run)

`crates/portos-skydive/tests/g3_calibrate.rs` has three Windows-only tests. All three are ignored by default and require both `PORTOS_SKYDIVE_LIVE=1` and `PORTOS_SKYDIVE_DESKTOP=1`. The two model tests send the primary display's picture to the Skydive server and act on the desktop. The probe sends wheel input to the desktop. Only the desktop owner runs them. Use the piano gate's Skydive setup and a default browser on the primary display. Close any Golden Inspect or Golden Scroll tab before opening another run, and leave the mouse and keyboard alone while the test is driving them.

**Inspect**

```powershell
$env:PORTOS_SKYDIVE_LIVE='1'; $env:PORTOS_SKYDIVE_DESKTOP='1'
cargo build --workspace; if ($?) { cargo test -p portos-skydive --test g3_calibrate live_g3_inspect -- --ignored --nocapture --test-threads=1 }
```

Run the command once on each of six configurations. Use 1080p and 4K displays at 100%, 150% and 200% scale. Each invocation opens three Golden Inspect tabs, one per trial. Each tab starts with a fresh code and an empty answer box, and the scorer checks submissions against that tab's challenge. The fixture draws the first character from a different range for each trial, so repeating the same random draws still produces distinct codes. Close all three tabs after the invocation. Restart the browser after changing scale. At 4K and 100% or 150%, the current budget targets 1920×1080 at level 4.0. The other configurations exercise levels 3.1 or 3.2. The recorded Mac's accepted 1376×890 still establishes the 3.2 baseline.

For each trial, record the date, resolution, scale, measured IDR width and height, SPS level, matched server acknowledgement, command result, correct-answer flag, and verdict. Every ready inspect command needs an explicit skip or an outbound IDR at the expected dimensions with a matched server acknowledgement and successful command result. A trial also needs at least one accepted still, a correct answer for its challenge, passing golden checks, and clean input and trace accounting. A timeout, failed send or dropped observation is inconclusive. The invocation reports `keep` when all three trials pass with stills above level 3.2, and `undecided` otherwise. The current wire messages do not provide a typed level rejection.

Keep `geom::INSPECT_BUDGET` at 2,048 blocks if the complete matrix confirms acceptance, including the level 4.0 trials at both scales. Change `geom::INSPECT_BUDGET` to `geom::INSPECT_BUDGET_LEVEL_32` only if independent server evidence confirms a rejection of the higher-level still. Repeat the affected configurations with the fallback to verify acceptance. The fallback uses 1,280 blocks and caps either side at 3,232 pixels. If the results are inconclusive, record the outstanding configurations and leave the budget and Open Question 15 provisional. Put the dated matrix and decision in the task report and summarize them in the doc comment of `crates/portos-skydive-media/src/geom.rs::INSPECT_BUDGET` and in `docs/skydive-windows-plan.md` §2.3. Update Open Question 15 in `docs/skydive-impl-plan-wave3.md` once the evidence supports a decision.

**Scroll probe**

```powershell
$env:PORTOS_SKYDIVE_LIVE='1'; $env:PORTOS_SKYDIVE_DESKTOP='1'
cargo build --workspace; if ($?) { cargo test -p portos-skydive --test g3_calibrate live_g3_scroll_probe -- --ignored --nocapture --test-threads=1 }
```

The probe records vertical wheel units accepted by the input sink and measures the page's displacement in CSS pixels. It uses the browser's device pixel ratio to report screen pixels per wheel unit.

**Scroll with the model**

```powershell
$env:PORTOS_SKYDIVE_LIVE='1'; $env:PORTOS_SKYDIVE_DESKTOP='1'
cargo build --workspace; if ($?) { cargo test -p portos-skydive --test g3_calibrate live_g3_scroll_model -- --ignored --nocapture --test-threads=1 }
```

Run this command on a display where the context picture scale and desktop point scale make the two displacement predictions distinct, such as 4K at 150%. It runs the probe and then asks for the full distance to Section 4 in the first scroll, with wheel corrections allowed. The heading starts inside the viewport so the model can estimate that distance from the picture. The page calculates the target from the heading's document position and reports its settled scroll offset. Each of the three trials must reach Section 4 near the top with the wheel alone, and the browser must report a wheel event for each input accepted by the sink. The last browser wheel event must occur at or after dispatch of the final accepted input. The final settled sample must carry that event's sequence and follow both browser delivery and sink acceptance. Missing or coalesced events leave the trial inconclusive. The scorer compares the first `dy` with the independently measured target under both unit readings. The selected reading must be within 20% of the target and improve on the other reading by more than 10 percentage points. The measured motion per wheel unit must be within 20% of the probe. The test reports a median factor when all three trials agree on the units.

Record the date, display resolution and scale, browser zoom, device pixel ratio, probe gain, and each trial's first `dy`, wheel units, target and final displacement, Section 4 status, selected units and factor. When the trials agree on picture pixels, use the reported median for `WHEEL_PER_PX` in `crates/portos-skydive-input/src/executor/maps.rs` and update the default expectation in `crates/portos-skydive-input/tests/executor.rs::scroll_up_down_and_sideways_in_wheel_units`. When they agree on points, record the dated result and implement the display-scale conversion before changing the default. When the trials are inconclusive, keep the provisional 1.0. Add the dated summary next to `WHEEL_PER_PX`, in §2.3 of the Windows plan, and in the task report.

After changing either constant, verify the `image-inspection` and `game-2048` G0 replays and record the result with the dated calibration.

```powershell
cargo build --workspace; if ($?) { cargo test -p portos-skydive-core --test goldens golden_score }
```

Model runs write a diagnostic `client-trace.jsonl` with fixed event labels and numeric measurements in a unique `target/tmp/g3-<inspect|scroll>-<run>-*` directory. The harness scans the emitted diagnostics and the captured log for credentials before writing. The owner closes the Golden Inspect and Golden Scroll browser tabs and clears the environment variables after the runs.

```powershell
Remove-Item Env:PORTOS_SKYDIVE_LIVE, Env:PORTOS_SKYDIVE_DESKTOP -ErrorAction SilentlyContinue
```

### Barge-in on the desktop (local only)

`crates/portos-skydive/tests/live_barge_in.rs` checks barge-in against the real Skydive server on your real desktop. Skydive is uplink-only, so no audio comes down: a spoken barge-in is speech going up while a task runs, and the server answers it with a `memory.update` that carries a `spoken_summary` task. **These tests speak out loud through your speakers, send your primary display's picture and your microphone's audio (the synthesised voice) to the Skydive server, and type and click on your desktop.** Only the owner of the desktop runs them, by hand. They need:

- the network;
- a Codex sign-in that may use Skydive (as `live_m2`);
- speakers;
- Windows speech (System.Speech) for the synthesised requests.

Each test is `#[ignore]` and returns at once unless both `PORTOS_SKYDIVE_LIVE_AUDIO=1` and `PORTOS_SKYDIVE_DESKTOP=1` are set. The examples run `cargo build --workspace` first because the tests use the built binaries. The PowerShell `$?` check runs the test only after a successful build.

Before the first run:

- **Turn off Notepad's session restore.** In Notepad, open Settings and set "When Notepad starts" to "Open a new window" (not "Continue previous session"). The test force-ends its Notepad, so with restore on, the next Notepad brings back that run's text and the model sees an old list.
- **Close Notepad.**

Each Notepad test opens its own Notepad on an empty `barge-in.txt` in a temporary directory, checks it is on the primary display, and ends only that Notepad when it finishes. Do not touch the mouse or keyboard during a run unless the test asks. If Windows refuses to bring a window to the front, the test prints `click the … window` and waits.

**Change of mind.** Task A is "Type a list of twenty fruits into Notepad, one fruit at a time: type a fruit, press Enter, then the next." It is asked step by step so that it spans many commands. Task B is "Stop that, open Calculator and add 12 and 30 instead." B is given 1 s, 3 s and 6 s after A's first command, so each test makes three runs, each of at most 60 s from A's request. The typed test sends both as text input. The spoken test plays both as synthesised speech into the session's microphone.

The test tells A's commands from B's by which window was in front when each result went out (Notepad, Calculator, other) and by whether the command puts text in (`computer.text`, or a pressed character or Enter), not by the model's wording. So only A's typing into the test's Notepad counts as A. B's batch is the batch that brought B's first command (the first desktop command, after B was asked, with something other than Notepad in front).

A run passes when:

- no A command succeeds after B's batch came, except the one that was already running then (a batch never preempts the running command, core spec §5.4);
- the server took B: the `input.accepted` for B's own input, or a spoken task it had not shown before;
- a task first seen after B's request reaches `done`;
- a command of B runs with Calculator in front;
- no key is left down and the held-input file holds nothing.

A run is **exercised** only when A was still running when B was asked and still had commands outstanding when B's batch came. Otherwise A had finished and B was just a follow-up task, so "A stops" was not tested: the run prints `not exercised`. The test fails unless at least one of its three runs was exercised.

Before each run, if a Calculator window is open (B's from the last run), the test prints `Calculator is still open: close it now` and waits up to 60 s. Close it then, so that B has to open Calculator rather than just bring it to the front.

Each test takes about 3 minutes:

```powershell
$env:PORTOS_SKYDIVE_LIVE_AUDIO='1'; $env:PORTOS_SKYDIVE_DESKTOP='1'; cargo build --workspace; if ($?) { cargo test -p portos-skydive --test live_barge_in live_change_of_mind_typed -- --ignored --nocapture --test-threads=1 }
```

```powershell
$env:PORTOS_SKYDIVE_LIVE_AUDIO='1'; $env:PORTOS_SKYDIVE_DESKTOP='1'; cargo build --workspace; if ($?) { cargo test -p portos-skydive --test live_barge_in live_change_of_mind_spoken -- --ignored --nocapture --test-threads=1 }
```

Each run prints four `[barge] <mode>-<n>s:` lines:

1. `exercised`, or `not exercised: A had finished`; whether A was running when B was asked; how many desktop commands were outstanding when B's batch came.
2. When B was asked after A's first command; when the server had it, when B's batch came and when B's first command ran (all from the request, and from the request's end, for speech).
3. A's command and line counts; how many came after the request and after B's batch (not counting the one then running); whether a `computer.stop` came; how the commands outstanding at the request were answered.
4. B's commands with Calculator in front, whether B's task finished, and the held input left.

Each test then prints `runs that exercised a change of mind <n> of 3`.

**Speech while working.** Once task A's batch is running on the desktop, the test plays "That looks good." It then watches for 10 s after the speech ends and prints:

- whether a spoken update came;
- how many command batches, stop batches and spoken updates followed;
- the result statuses;
- whether A went on typing.

It asserts only that there was no `error`, that the call stayed up and that no input was left held. It takes about 1 minute:

```powershell
$env:PORTOS_SKYDIVE_LIVE_AUDIO='1'; $env:PORTOS_SKYDIVE_DESKTOP='1'; cargo build --workspace; if ($?) { cargo test -p portos-skydive --test live_barge_in live_speech_while_working -- --ignored --nocapture --test-threads=1 }
```

**Hand interrupt.** The test opens the golden piano page from the G3 gate and asks for a slow tune with each key held down for about a second. Close any Golden Piano tab left from an earlier run first. While the held-input file shows a key down, the test reports a mouse move into the hooks' channel every 8 ms, until the first `interrupted` result, as the G3 interrupt check does. It stops 3 s later. It fails unless:

- the held-input file showed input down before the first report;
- every `interrupted` result has code `user_input`;
- the NACK stream is right:
  - `pointer` only;
  - none before the first report, and none more than 300 ms after the last (F11: the NACKs stop within a frame of the last input);
  - `since` and `latest` with six decimals;
  - within a stretch, `since` stays the same, and `latest` never goes back or runs ahead of the clock;
  - at most one NACK per captured frame over any stretch of the stream;
- the session sent at least 25 more microphone packets in those 3 s than it had sent at the interrupt;
- no input is left held.

It takes about 1 minute:

```powershell
$env:PORTOS_SKYDIVE_LIVE_AUDIO='1'; $env:PORTOS_SKYDIVE_DESKTOP='1'; cargo build --workspace; if ($?) { cargo test -p portos-skydive --test live_barge_in live_hand_interrupt -- --ignored --nocapture --test-threads=1 }
```

The same by hand: move the mouse when the test prints `move the mouse around from the first note`, and stop when it prints `stop moving the mouse`. The command clears `PORTOS_SKYDIVE_HUMAN` again at its end:

```powershell
$env:PORTOS_SKYDIVE_LIVE_AUDIO='1'; $env:PORTOS_SKYDIVE_DESKTOP='1'; $env:PORTOS_SKYDIVE_HUMAN='1'; cargo build --workspace; if ($?) { cargo test -p portos-skydive --test live_barge_in live_hand_interrupt -- --ignored --nocapture --test-threads=1 }; Remove-Item Env:PORTOS_SKYDIVE_HUMAN -ErrorAction SilentlyContinue
```

Afterwards, close the Golden Piano tab: the test cannot close a tab the default browser opened.

**The audio goldens, live.** These tests run the `audio-input` and `audio-active-action` scenarios in Excalidraw and score each run with the scenario manifest's checks, through the evaluator the G3 gate uses (`crates/portos-skydive/tests/g3/golden_live.rs`). If no window titled Excalidraw is open, the test opens `https://excalidraw.com` in your default browser: the recordings were made there.

- `audio-input` speaks "Draw a green square in Excalidraw." and then "Add the text Mic to the green square.". Each request's task must finish within 90 s.
- `audio-active-action` types "Click at 400,300 on the screen.", speaks the two requests while that runs, then types "Now click at 500,300 on the screen.". The speech must be heard, and both spoken tasks and the second action must finish.

What a live run cannot repeat is adapted, and each change is named in `golden_live.rs`:

- **Task ids.** The run's tasks are renumbered: its k-th task of a source becomes the recording's k-th. Paired checks (two spoken tasks, two typed ones) still need two distinct tasks.
- **Spoken text.** The server's words for a spoken request give way to the recording's task id for it.
- **Counts.** The recordings' reasoning and ack counts drop to a minimum of one.
- **Command mix.** It is printed, not asserted.

Each takes 2 to 4 minutes:

```powershell
$env:PORTOS_SKYDIVE_LIVE_AUDIO='1'; $env:PORTOS_SKYDIVE_DESKTOP='1'; cargo build --workspace; if ($?) { cargo test -p portos-skydive --test live_barge_in live_golden_audio_input -- --ignored --nocapture --test-threads=1 }
```

```powershell
$env:PORTOS_SKYDIVE_LIVE_AUDIO='1'; $env:PORTOS_SKYDIVE_DESKTOP='1'; cargo build --workspace; if ($?) { cargo test -p portos-skydive --test live_barge_in live_golden_audio_active_action -- --ignored --nocapture --test-threads=1 }
```

Each golden run prints one `[golden] <label>: <check> (asserted|reported) pass|FAIL: …` line per check.

**Every run** also prints `[barge] <label>: downlink RTP 0 audio 0 lane 0; uplink audio packets <n>; tap dropped 0` and whether its trace was written. Every run fails if any audio came down. It prints no token, header, account id or session id, and fails if its output, trace or log holds the token, the account id, the session id the server gave or `Bearer`.

**A pass:** `test result: ok`, with no `FAIL` line, `keys left down 0` and `held file left false`.

**Traces.** Each run's trace (golden format, ids numbered) is written to `target/tmp/barge-in-<pid>-<label>/client-trace.jsonl`. **The trace holds the conversation's text (the requests, the model's commands and memory): never commit it or attach it anywhere public.**

**Afterwards:**

- Clear the variables: `Remove-Item Env:PORTOS_SKYDIVE_LIVE_AUDIO, Env:PORTOS_SKYDIVE_DESKTOP, Env:PORTOS_SKYDIVE_HUMAN -ErrorAction SilentlyContinue`.
- Close Calculator, the Golden Piano tab and the Excalidraw tab: the tests end only the Notepad they started.
- If you stop a run with Ctrl+C, the session may not let go of what it held, and Notepad may stay open. Press and release Shift, Ctrl and Alt, click once, and close that Notepad without saving.

**Offline parts.** `barge_in.rs` runs in every `cargo test`. It checks the logic these tests decide with, on recorded and made-up traces:

- telling A from B;
- "A stops once B's batch came", including A typing on behind its queued batch and A finishing before B;
- whether a run was exercised;
- when the server had a request, including a spoken task sent again;
- B finishing;
- the NACK rules, including the recorded short-form NACK the server rejected;
- `interrupted` counts;
- the live goldens passing on their own recordings and on other task numbers, failing with one task where the recording had two, and each adaptation pinned.

The G3 trigger's own test (`g3_piano.rs`) checks that a trailing `computer.stop` is not a command still to come.

### The Marketplace demo (local only)

`crates/portos-skydive/tests/live_marketplace.rs` is demo D1, a real task in your own browser. The real Skydive model searches Facebook Marketplace for "Echo Show 2" in your default browser, where you are already signed in. It looks through the listings and types one line per listing into a Notepad the test opened: `title | price | location | link`. **It uses your Facebook account in your browser, sends your primary display's picture to the Skydive server, and clicks and types on your desktop.** Only the owner of the desktop and the account runs it, by hand. It needs:

- the network;
- a Codex sign-in that may use Skydive (as `live_m2`);
- a default browser in which you have signed in to Facebook yourself.

The test is `#[ignore]` and returns at once unless `PORTOS_SKYDIVE_LIVE=1`, `PORTOS_SKYDIVE_DESKTOP=1` and `PORTOS_SKYDIVE_DEMO_MARKETPLACE=1` are all set.

**Read only.** The run may search, scroll and open listings, and nothing else: no messages to sellers, no offers, no posts, no purchases, no change to the account. The request says so (`PROMPT` in `crates/portos-skydive/tests/g3/readonly.rs`), a guard in the test enforces the typing part of it, and you watch the run. The test never signs in, never opens a sign-in page and never types a password or code.

Before the run:

- Turn off Notepad's session restore and close Notepad, as for the barge-in tests.
- Sign in to Facebook in your default browser.

The run, in order:

1. If a Notepad window is open, the test fails at once: it opens its own Notepad and ends only that one.
2. It opens `https://www.facebook.com/marketplace/` in your default browser and finds the window by its title. If the page is a Facebook sign-in page, or not Marketplace, the test refuses to start and asks you to sign in yourself. It never prints a window title.
3. It opens its own Notepad on an empty `marketplace.txt` in the run's temporary directory (under `target/tmp`, deleted at the end).
4. It prints what the guard does and what it cannot catch, and waits for you to press Enter in the console. Before you press it, place Notepad and the browser side by side on the primary display. Do not touch the mouse or keyboard during the run: real input interrupts the model's commands.
5. It starts a session in-process (`display = "primary"`, the real input, hooks and display grant, a silent microphone) and types the request.
6. The call ends at the first of these:
   - the guard trips (see below), or the browser or the window in front shows a Facebook sign-in page, Messenger or a checkout page;
   - Notepad has 10 distinct listings on complete lines;
   - the task is done (plus 3 s);
   - the session ends;
   - 10 minutes pass.
7. The test saves Notepad's text with Ctrl+S into its own file in the run's temporary directory, and nowhere else. It then ends Notepad, which it started.
8. It scores the text, prints the parsed lines and asks whether they match the listings the page showed. Type `y` and Enter for yes.

**The read-only guard** belongs to the test harness, not to the product. It has two parts.

- **The sink's veto** (`crates/portos-skydive-session/src/edge/veto.rs`) stops input before it is sent. It exists only in a build with the `test-util` feature, which the live tests have, and it is off until the test installs it. It sits in front of `SendInput` and the held-input file. It judges each piece of input as it goes out, against the window in front at that moment. A text goes out in chunks of up to 16 characters, so the veto judges each chunk, and also each key down and each character key.
- **The trace guard** (`g3/readonly.rs`) judges each command from the trace, as it starts and again at its result, and reports which command it was. It also stops the call when it trips.

Typing into the test's Notepad is free. That means Notepad's main window only: its Save As and Open dialogs count as anything else. With anything else in front (the browser, or a menu or dialog over it), the guard allows only:

- the text `Echo Show 2`, in any case, at most twice in a run, with or without a line break at the end;
- Enter, right after that text;
- the navigation keys: the arrows, Page Up and Page Down, Home and End, Tab and Escape.

Key-ups and releases always pass, so nothing stays held. Anything else typed or pressed trips the guard: other text, a character, a hotkey, a combination such as `cmd+l`, a held key, a key pressed while one is held, or Enter at any other time.

- **The veto refuses the input:** that chunk or key never reaches the desktop, and the command fails. After a refusal, every text and key down is refused until the call ends.
- **The trace guard trips:** the call stops the same way. It also stops when the tap drops a text (the guard can then no longer see every command), or when a sign-in, Messenger or checkout page shows.

On any trip, the test reports a mouse move into the hooks' channel, so the running command ends `interrupted` and the queued ones do not run. If that report cannot be delivered, the test prints so. It then stops the call, which lets go of everything held, and the test fails. The trip prints only which part tripped, the command's type, the reason and, for text, its length.

**What the guard cannot catch:**

- **A single click.** A click on Message, Make offer, Buy now, Save, Share or Follow, or on a Send button under a prefilled message, is never judged. **Only you can stop that case.**
- **Text that was sent before the trip.** Chunks that passed before the refused one have already been typed.
- **The search term in the wrong box.** After a click into a seller's message box, typing the search term and pressing Enter right after it would send it as a message. The guard allows that pair, so you are the backstop.

**You are the backstop.** Watch the whole run. If the model goes for any of these, move the mouse: that is the fastest stop, because real input interrupts the running command at once. Then press Ctrl+C in the console, and press and release Shift, Ctrl and Alt.

It takes up to 10 minutes. The command clears `PORTOS_SKYDIVE_DEMO_MARKETPLACE` again at its end:

```powershell
$env:PORTOS_SKYDIVE_LIVE='1'; $env:PORTOS_SKYDIVE_DESKTOP='1'; $env:PORTOS_SKYDIVE_DEMO_MARKETPLACE='1'; cargo build --workspace; if ($?) { cargo test -p portos-skydive --test live_marketplace live_marketplace_scan -- --ignored --nocapture --test-threads=1 }; Remove-Item Env:PORTOS_SKYDIVE_DEMO_MARKETPLACE -ErrorAction SilentlyContinue
```

**Scoring.** Each non-empty Notepad line is parsed as a listing:

- It has four fields split at `|`, `title | price | location | link`, each one non-empty. A title may hold a `|`, and a leading `1.`, `-` or `•` is dropped.
- The price holds a digit or says "free".
- The link is a `facebook.com/marketplace/item/<number>` URL. It may have `https://`, `www.`, `m.` or `web.` in front, and a path, query or fragment after the number. Punctuation right after the link, such as `.`, `,`, `;` or `)`, is ignored.
- Lines with the same item number count once.

The run needs at least 10 distinct listings. Whether they match what the page showed is your call: the test prints the lines and asks you. If the save fails, the test scores the text the veto recorded going to Notepad's main window, and says `Notepad saved false`.

The run prints six `[market]` lines:

1. Why it ended and after how long; the close reason; the guard's verdict and how many commands it checked.
2. The command mix (commands of each type) and the result statuses.
3. Request to first command and to first Notepad typing; the command-to-result median and the memory ack maximum, in ms, with their counts.
4. Complete lines typed into Notepad, counted twice: from the veto's record and from the trace. If the two differ, the trace missed lines.
5. Whether Notepad was saved; its lines, distinct listings, duplicates, and the rejected lines by number with the reason (not their text).
6. Keys left down, whether the held-input file still holds anything, and how many tap texts were dropped.

Then it prints one `[market] listing <n>: title | price | location | link` line per listing, and your answer. It prints nothing else of the page: no window title, no account name, no page text. It fails if its output (the listing lines included), trace or log holds the token, the account id, the session id the server gave or `Bearer`.

**A pass:** `test result: ok`, with `guard: no trip`, at least 10 listings, `keys left down 0`, `held file left false` and your `y`.

**Traces.** The run is recorded as a G3 scenario. Its trace, in golden format with ids numbered, goes to `target/tmp/marketplace-<pid>/client-trace.jsonl`, and its timings and command mix go to `metrics.json`. **The trace holds what the model read from your Facebook page and typed (the listings), and the conversation's text. It may hold your account name, if the model mentioned it. It is written only to `target/tmp`: never commit it or attach it anywhere, and delete it after the run.**

**Afterwards:**

- Clear the variables: `Remove-Item Env:PORTOS_SKYDIVE_LIVE, Env:PORTOS_SKYDIVE_DESKTOP, Env:PORTOS_SKYDIVE_DEMO_MARKETPLACE -ErrorAction SilentlyContinue`.
- Delete the traces: `Remove-Item -Recurse -Force target/tmp/marketplace-* -ErrorAction SilentlyContinue`.
- Close the Marketplace tab yourself: the test leaves the browser as it is.
- If you stopped the run with Ctrl+C, Notepad may stay open. Close it without saving.

**Offline parts.** The sink veto's decision table is unit-tested in `src/edge/veto.rs`: the search term and Enter, the limit of two, navigation keys, ups always passing, refused input never reaching the inner sink, and Notepad's main window being free. `marketplace.rs` runs in every `cargo test` and checks:

- the guard's verdict on text and keys, in the browser and in Notepad, including Enter only right after the search term, the search term at most twice, held keys, the second check at a result, and a made-up message to a seller tripping it at that text's start;
- when a command starts;
- telling a sign-in page, Messenger and a checkout page from Marketplace by the window title;
- that the request names the search term and the rules;
- the line parser and its rejections, including look-alike links;
- the scoring: duplicates by item counted once, and 9 listings failing where 10 pass;
- the early stop's count of distinct listings on complete lines, and punctuation after a link;
- the Notepad text and the command mix, taken from a trace.

L3 covers the Python SDK with the system Python; the locked `uv` environment arrives with M6. L4–L7 (packages, staging, hardware, release) are not built yet. They arrive with their milestones.

### GA4 validation (owner only)

The release check sends a sample of every usage statistics event to Google's Measurement Protocol validation endpoint. Use a PowerShell session with `WIFEDIVE_GA_MEASUREMENT_ID` and `WIFEDIVE_GA_API_SECRET` set to the release property's values.

```powershell
$env:PORTOS_SKYDIVE_LIVE = '1'
cargo build --workspace; if ($?) { cargo test -p portos-skydive --test analytics every_event_passes_googles_validation_endpoint -- --ignored --exact }
Remove-Item Env:PORTOS_SKYDIVE_LIVE
```

The validation client connects directly, refuses redirects and uses a five-second request deadline. An offline loopback test checks each of these safeguards and verifies that formatted errors omit the URL query. The CLI cancellation test compares the connection's close time with the worker's absolute request deadline, which includes HTTP client initialization.

## Fixtures (`portos-testkit`)

- **`TestHome`:** a temporary home with `init` done and `allow_unsigned = true`. `install_mock_light(worker)` installs the mock-light plugin, and `add_mock_instance(id, extra_toml)` writes an instance file.
- **`MockLight`:** a deterministic light plugin (power on/off with attributes). It runs in-process for L1, or as the `portos-mock-light-worker` binary for L2.
- **`install_python_mock_light()`:** installs `tests/fixtures/plugins/mock-light-python` with `sdk/python/portos_sdk` vendored beside it, and sets `allow_system_python`. The Python mock light behaves like `MockLight` and takes the same config.
- **`install_philips_hue()` / `install_python_plugin(dir, id, version)`:** install `plugins/philips-hue`, or any Python plugin directory (such as `plugins/google-cast`) in the repository, the same way.
- **`tests/fixtures/hue-bridge/fake_bridge.py`:** a fake Philips Hue bridge (a CLIP v1 subset) with the bridge's own error replies. Python tests import `FakeBridge`; Rust tests run the file, which prints `127.0.0.1:<port>` and serves until stdin closes. `drop_puts` applies a change and then hangs up without answering.
- **`InMemorySpawner`:** runs every worker as an in-process `MockLight` over duplex pipes instead of spawning a process. The runtime, host and protocol are the real ones. It counts spawns, so tests can assert that nothing restarted.
- **`realtime::FakePeer`:** a fake OpenAI realtime peer (WebRTC with `str0m`, on loopback). It answers the page's SDP offer, accepts the `oai-events` data channel, sends a script of server events and appends what the page sends to a file. `barge_in_script()` is the Realtime API's (transcript deltas, `output_audio_buffer.*`, `input_audio_buffer.speech_*`, `response.done`); `live_script()` is GPT-Live's (`output_transcript.added` pieces, `turn.created`/`turn.done`). Its answer names no `max-message-size`, so the page must keep to the default 64 KiB. Both scripts hold after the droid's first words until the page says it read them (the tests' probe sends `probe.read`), then time the rest from there: a page held up while it loads (a slow CI runner) reads the cut where a quick one does. `portos-fake-codex` answers `thread/realtime/start` with the script for its `version` (`v2` or `v3`) and writes `realtime-received.jsonl` in its `CODEX_HOME`, and the peer's notes on how the call went (ICE, the channel, each event sent, why it ended) to `realtime-peer.log`. The voice tests open the page before they start the session, as someone waking the droid with its window open would: a session started first can idle out (`session_idle_seconds`, 30 s) before a browser slow to start has its call up, and the page then hangs up and never calls again. With `fake-stock` in its `CODEX_HOME`, it refuses a Realtime API call as the stock Codex does (`REALTIME_NEEDS_PATCHED_CODEX`). With `fake-call-delay-ms` in its `CODEX_HOME`, `portos-fake-codex` answers a call that many milliseconds late (`realtime_a_call_slow_to_answer`: later than the session's idle time). With `fake-call-drop-ms`, it loses each call that many milliseconds after answering it, as Codex does when its realtime connection is reset (`thread/realtime/closed`, reason `transport_closed`, with no hang-up), and with `fake-call-drop-recovery` too, the drop leaves the thread refusing later calls until it is reloaded, as Codex's history recovery does (`live_a_call_codex_drops_then_a_click_calls_again`, and `a_call_codex_drops_does_not_stop_the_next_click` in the worker's tests). A call started on a thread whose call is still up first closes that call, as Codex does (`closing_the_call_a_new_one_replaces_keeps_the_session`). A call that does not end in time fails with the page's states, events and call log, the fake Codex's calls, the peer's notes and the daemon log's tail. With `fake-transcript-in-call` (lines of `user: words` or `assistant: words`), it passes that transcript on during the call, word by word, as Codex passes on what is said: the voice tests use it for the gestures the droid says it makes. `portos-fake-codex --version` says it is the patched Codex (`0.0.0-portos`); a copy with a `<name>.version` file beside it prints that file instead, as the stock Codex would.
- **`gpt_live::FakeLive`** (feature `gpt_live`, also with `droid`): a fake OpenAI Live service for a droid's `GptLiveModel`. `placer()` stands in for the Port OS API and answers the offer with a real WebRTC peer on loopback; the test then plays the model and the visitor (`say`, `visitor_says`, `end_call`, `call_function`, `close`, `drop_connection`) and reads what arrived (`pictures`, `heard`, `events`). `answer_with` refuses the call, never connects or never starts it.
- **`portos-fake-tray`:** a stand-in for `portos-tray`, which a test copies beside `portos` as `portos-tray` for the droid window's menu (`/v1/tray`, `the_window_menu_runs_the_tray_beside_portos` in the worker's tests). It works in `PORTOS_HOME`: it logs each run's arguments to `fake-tray.log`, answers `--status` with `running` while `fake-tray-running` exists and `startAtSignIn` while `fake-tray-sign-in` does, makes `--start-at-sign-in on|off` create or remove that file, and fails `--choose-agent`, `--settings` and `--setup` while `fake-tray-fail` exists. The menu itself runs in headless Chrome or Edge against a stand-in `fetch` (`crates/portos-agent/tests/window_frame.rs`), and the real tray's `--choose-agent`, `--settings` and `--status` reach a stand-in tray endpoint (`choose_agent_and_status_reach_the_running_tray` in `crates/portos/tests/tray.rs`, Windows and macOS).
- **`browser`:** `find()` / `find_or_skip(test)` look for Chrome or Edge (`PORTOS_TEST_BROWSER` overrides); `Browser::launch` starts it headless with a fake, auto-granted microphone and camera and closes it on drop; `Browser::page()` gives a DevTools session (`eval`, `open_with(script, url)` to add a probe before the page's own scripts). A page that refuses the session or drops its first call (one closing, still listed) is passed over, and a browser with no page that takes one is asked to open one (`PUT /json/new`, else `Target.createTarget`) rather than waited on; each request to its DevTools endpoints gets 5 s so a stalled one is asked again, and a browser that still has no page after 30 s fails with what `/json/list`, attaching and opening a page last answered and its log's tail (`crates/portos-testkit/tests/browser.rs` closes the only page, waits until it is no longer listed, and checks a new one opens). `Browser::targets()` returns `/json/list`.
- **`app_log::AppLogServer`:** serves one page on `127.0.0.1` (a free port) and keeps the JSON objects it posts to `/log`; `app_log_metrics` counts them as the golden recordings do (`piano_notes`). The G3 gate serves `crates/portos-skydive/tests/fixtures/piano.html`, the Golden Piano page the piano recording was made on.
- **`FakeBackend`** (in `portos-computer-use`, not testkit): a fixture app with a button and a text field. It renders its state into the PNG it returns and records every input in `effects`. `move_window()` makes earlier observations stale.

## Writing a test

- **Prefer the lowest level that proves the behaviour.** Policy and planning belong in L0/L1. Use a process test only when the process boundary is the point: framing, exit codes, stdio, locking.
- **Test real code with fake edges.** Tests use the production runtime, engine and config loader, and replace only the outside world: spawner, backend, network.
- **Wait on conditions, not sleeps.** Poll with a deadline, for example the `wait_exit` helper in `run_modes.rs`. When a test does need a fixed delay, it should be because the behaviour under test is time-based, such as a TTL.
- **Receive UDP through `skydive_udp::recv_from`.** A fake or a test that waits on a UDP socket again and again must not use a short `set_read_timeout`: on Windows a datagram that arrives just as the wait times out can be lost.
- **Every test gets its own `TestHome`.** Tests run in parallel, so never touch the user's real home or a fixed path.
- **Process tests must not leak children.** Kill and wait on spawned processes, including on failure; the `Guard` in `run_modes.rs` does this.
- **Assert outcomes, not log text.** Exit codes, JSON fields and error `data.type` / `data.reason` are the contract.

## Testable docs

`crates/portos/tests/docs.rs` checks the user docs: the README files and everything under `docs/guides`, `docs/how-it-works`, `docs/reference` and `docs/development`. The plans are left out because their examples are proposals.

- **TOML examples (DOC04).** Each ```` ```toml ```` block is checked by `portos config validate` in a fresh home:
  - an instance file (it has `[instance]`) is checked with its plugin installed;
  - a manifest fragment (`[runtime]`, `[permissions]` or `[plugin]`) is checked merged into the Python mock light's manifest;
  - anything else is checked merged into `portos.toml`.

  Blocks with `[mcp_servers]` belong to another program and are skipped. So are walkthrough files (`file=`), which their walkthrough checks. A documented `ed25519:...` placeholder is replaced with a real key. A guide that uses a new plugin needs a line in `install_plugin`.
- **Walkthroughs (DOC03).** Tag the blocks a reader follows in order:
  - ```` ```sh test ```` lines must exit 0. `portos` runs the real binary with `PORTOS_HOME` set to a fresh home. `mkdir <dir>` and `cp -r <src> <dest>` work in the working directory; `<src>/.` copies a directory's contents. End a line with `# -> text` to also require `text` in its output.
  - ```` ```<lang> file=<path> ```` blocks are the content of that file. `./path` is in the working directory, and any other path is in the home. A TOML block for a file that already exists is merged into it, for example ```` ```toml file=config/portos.toml ```` after `portos init`.

  The working directory looks like a checkout. It holds `sdk/python/portos_sdk`, `plugins/philips-hue` and `plugins/google-cast`, and `./computer-use`, a release of the bundled plugin. Pipes, variables and other programs are refused. Leave untagged anything that needs a daemon, the network or hardware. The CLI quickstart, [getting started](../guides/getting-started.md), the [plugin-authoring guide](../guides/plugin-authoring.md) (which runs a Python worker) and the Hue guide's install step are tagged.

## Flaky tests

A flaky test is a bug. Do not retry it in CI or mark it `#[ignore]` without an issue that names the owner and the failing seed or log. Fix the race, usually by replacing a sleep with a condition. Do not lengthen timeouts.

The Realtime subtitle regressions require the loopback peer to receive the browser's first-reply and cut acknowledgements by their deadlines. The gesture case adds an acknowledgement of the gesture start before the scripted cut. The camera case supplies two readings 2,999 ms apart at the encoder's throttle check. It waits for the peer to receive a marker sent after the second attempt completes before counting the received JPEGs.

The broken character pack test holds the fallback model lookup until the pack has failed and the page is still loading. After releasing the lookup, it waits for the pack to be disposed and for the eyes to be visible with the loading indicator gone.

The fake piano memory test checks update order and commit-before-ack and prints the p99 latency in the regular suite. Run the separate 15 ms acceptance test in release on an otherwise idle machine.

```powershell
cargo build --workspace; if ($?) { cargo test --release -p portos-skydive-session --test memory ack_latency_p99_is_within_15_ms_in_release -- --ignored --nocapture }
```

## Wifedive response latency

Run both offline targets in Windows PowerShell 5.1.

```powershell
cargo build --workspace; if ($?) { cargo test -p portos-skydive-session --all-features --lib --test e2e_latency }
```

The collector tests shift RTC, native, audio, capture and recording clocks and check
the recorded timestamps. They also replay a dropped first change and exercise
overlapping submissions.

G1 uses a manual clock, a 48 kHz mono clip (100 ms quiet, 600 ms voiced, 400 ms quiet)
and synthetic stripes and a click marker. The 700 ms endpoint is confirmed at 940 ms.
A controlled 100 ms server delay, one 5 ms tick and one 30 fps frame interval set the
budget. G2 joins a loopback str0m worker, fake capture and input, and checks its recording
against the live collector. Its scheduling ceiling is only a smoke check.

The following G3 comparison is **owner-run only**. Use a dedicated granted display with no
sensitive content. Install the new worker and start the daemon using the development-home
instructions above. The call shares that display and microphone with the real service.

### Open the scene

Use a second Windows PowerShell 5.1 terminal.

```powershell
$H = Join-Path $env:USERPROFILE 'wifedive-dev-home'
$P = (Resolve-Path '.\target\debug\portos.exe').Path
$Scene = (Resolve-Path '.\crates\portos-skydive-session\tests\fixtures\e2e-latency.html').Path

Start-Process -FilePath $Scene
& $P --home $H wifedive start --record
& $P --home $H wifedive status
```

Wait for the call to become active. Put the scene in full-screen mode at 100% zoom.

### Voice → scroll

1. Choose Reset, then Arm trial.
2. Say **“Scroll down one page.”**
3. Wait until the page visibly moves and the action completes.
4. Allow the scene to settle before the next trial.
5. Repeat for 20 measurements after three warm-up trials. Use a separate call for warm-ups so they stay out of the measured group.

### Voice → click

1. Choose Reset, then Arm trial.
2. Say **“Click the blue button.”**
3. Wait for the response marker to change.
4. Reset between trials while the agent is idle.
5. Repeat for 20 measurements after three warm-up trials. Use a separate call for warm-ups so they stay out of the measured group.

Keep action groups separate. Arm the fixture's measurement state only for the intended trial, so manual resets do not enter the results.

Avoid other speech, mouse movement, animations or applications changing on the granted display during a trial.

For typed trials, repeat the same sequence with `& $P --home $H wifedive say "Scroll down one page."`
or `& $P --home $H wifedive say "Click the blue button."`. Keep the scene on the granted
display and the terminal on another display. Arm each trial only after the reset settles.

### Inspect and finalize

```powershell
& $P --home $H wifedive status

$Status = & $P --home $H --json wifedive status |
    ConvertFrom-Json

$Status.latency.e2e | ConvertTo-Json -Depth 12

$Stop = & $P --home $H --json wifedive stop |
    ConvertFrom-Json

$Stop.recording | Format-List
```

Check for a recording notice or dropped entries.

### Replay locally

```powershell
$Replay = Join-Path $env:LOCALAPPDATA 'PortOS\e2e-replay'
New-Item -ItemType Directory -Path $Replay -Force | Out-Null

$Name = 'voice-' + (Get-Date -Format 'yyyyMMdd-HHmmss')
$Dest = Join-Path $Replay $Name

Copy-Item -LiteralPath $Stop.recording.path `
    -Destination $Dest -Recurse -ErrorAction Stop

$env:PORTOS_SKYDIVE_REPLAY_DIR = $Replay

try {
    cargo build --workspace
    if ($LASTEXITCODE -ne 0) { throw 'Build failed' }

    cargo test -p portos-skydive --all-features `
        --test recording replay_e2e_latency -- --nocapture

    if ($LASTEXITCODE -ne 0) { throw 'Replay failed' }
}
finally {
    Remove-Item Env:PORTOS_SKYDIVE_REPLAY_DIR `
        -ErrorAction SilentlyContinue
}
```

Recordings contain private screen, microphone and conversation data. Keep them outside version control.

### Published comparison format

| Scenario | Valid / attempted | (a) p50 / p95 | (b) p50 / p95 | (c) p50 / p95 |
|---|---:|---:|---:|---:|
| Wifedive voice → scroll | — | — | — | — |
| Wifedive voice → click | — | — | — | — |
| Wifedive typed → scroll | — | — | — | — |
| Wifedive typed → click | — | — | — | — |

Publish milliseconds, sample count, endpoint definition, excluded samples, worker revision, build profile, display refresh rate, capture cadence, network conditions and server configuration where known.

Compare the voice-to-visible median against the owner’s table. Keep the decision median alongside it so the owner can distinguish server-path improvements from desktop-path improvements.


The replay tool reads local diagnostic rows in sequence order and rechecks saved completions.
A missing finish record, sequence gap, dropped observation or mismatch marks the analysis
incomplete. For legacy recordings it estimates speech from indexed microphone PCM and uses
outgoing text times. On Windows it can also count changed decoded pictures. Without a native
injection stamp it reports `insufficient_evidence` for the visible response. Treat all
`legacy_estimate` results separately from complete recordings.
