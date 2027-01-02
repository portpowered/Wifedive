# Using the `portos` command line

`portos` is one binary. It is the background daemon, the administration CLI, an embedded app-server for other programs, and a local MCP server for AI coding tools. This guide covers all four.

> **Status (M1–M2 development builds).** Everything here works in development builds. Not available yet: the Windows system service (a per-user logon task works now; see [running as a daemon or service](run-as-daemon.md)), signed installers and archives, built-in Port OS release keys, the native computer-use backend on macOS and on Linux under Wayland (on Windows and on Linux under X11 it controls real windows, without an accessibility tree yet), and the managed Python runtime (M6; Python plugins run with the system Python for development). Commands for those features return a clear error.

## Install

Until signed packages exist, build from source (see [CONTRIBUTING.md](../../CONTRIBUTING.md)):

```sh
cargo build --workspace --release
# binaries: target/release/portos and target/release/portos-computer-use-worker
```

To make the standalone archive that releases will publish, run `python scripts/package.py` after the build; the [archive install guide](install-cli-archive.md) installs it. It writes `dist/portos-<version>-<platform>.zip` on Windows, or `.tar.gz` elsewhere, and records its checksum in `dist/SHA256SUMS`; `python scripts/package.py --verify dist` checks every archive there against that file. The archive holds `portos` and, under `plugins/`, the bundled plugins, ready for `portos plugin install --from`: `computer-use`, and on Windows and macOS the [RTC receiver](rtc-receiver.md) (`rtc-receiver`). The Windows archive also bundles wifedive. A plugin installed from that `plugins` folder loads without `allow_unsigned` when the `portos` beside the folder runs it: it is [bundled](#plugin-signatures) with the binary. Unsigned plugins are allowed by default for now.

The build also produces `portos-computer-use-helper`. Until the user-session helper ships, it serves a backend on stdio (`--backend fake`, or `--backend native` on Windows and Linux, optionally registering a login session with the broker via `--session`) and is used by tests. The daemon's computer-use worker does not need it: it runs the backend itself.

## The tray launcher (`portos-tray`)

On Windows and macOS, `portos-tray` sits in the notification area (the menu bar on macOS) and is how most people start Port OS (on Windows, Port OS Wifedive). The Windows installer (`portos-wifedive-<version>-windows-x64.msi`, per user, no administrator rights) puts it in the Start menu as **Port OS Wifedive** (an older **Port OS** shortcut is replaced by an upgrade) and starts it at sign-in. It runs the `portos` beside it, for the default home or `--home <dir>`.

When it starts, it makes sure Port OS is running the way the service would: it starts `portos daemon` (on Windows `portosw.exe`, with no console window; its output goes to `logs/daemon.log` in the home) if none is running, then runs `portos agent setup` if there is no droid. Clicking the icon opens [the droid](agent-avatar.md) (`show-avatar`). Its menu has **Open droid**, **Choose agent…** (setup is there too), **Droid settings…** (including the display a Wifedive call may see and act on: change the grant there, or set it to Off to take it back), **Usage…**, **Call timings…**, **Start at sign-in** and **Quit**. Quit closes the tray and the droid's window (it waits at most 2 seconds for the daemon to close it) and leaves the daemon running; `portos stop` stops it.

The Windows MSI and archive include the Wifedive release. On first startup, the tray installs it and creates the `wifedive` instance. This is when it can select the Wifedive voice for a droid whose voice has never been chosen. Setup preserves `direct_speech`, `direct_screen` and `codex_service_tier`. Wifedive handles its own voice and screen sharing, so those settings have no effect on a Wifedive call. Resetting the voice with `portos agent settings set voice=` counts as a choice. If the droid needs credentials, its Codex setup step shows a device code. Use the ChatGPT account that has Skydive access. If you cancel or the code expires, select **Check again** for a new code. Setup never copies credentials.

The droid refuses a repeated Codex client tool request with the same thread, turn and call IDs.
It remembers up to 4,096 requests per thread. At that limit it refuses further client tools until a new thread starts.
If a tool result is lost, check what happened before asking the droid to act again.

Ending a [direct GPT-Live call](agent-avatar.md) clears pending speech and retires its Codex thread. A lost reply to a direct request is [`OUTCOME_UNKNOWN`](../reference/errors.md#codex_lost) (exit 6). The droid keeps the `CODEX_LOST` warning visible across a Codex restart. Check whether the agent acted before repeating the request. On Windows, a new observation with different JPEG dimensions makes the old coordinates stale ([`STALE_OBSERVATION`](../reference/errors.md#stale_observation), exit 7). Observe again before sending input.

On upgrade, the tray moves a bundled instance to the package's new plugin version and keeps its settings. For an older install without a bundle receipt, it verifies the installed files against the release history embedded in the CLI. Development pins stay as set. A changed Wifedive bundle needs a new version. The tray waits for the pinned version to be `ready` and applies it on retry if the old version is still running. It shows a [setup error](../reference/errors.md#wifedive_setup_failed) if provisioning or apply fails.

**Your screen** waits for the tray to save your choice. **Refuse** sets `display = "off"` and continues to **Usage statistics**. Setup skips practice and ends with “Choose a screen in Settings to start a call”. Use **Screen…** in the tray menu to grant access later.

If the daemon loses its reply while creating a droid, the tray shows an unconfirmed setup result. `portos-tray --check` exits 6. `portos instances create` also exits 6 when the daemon loses its reply after dispatch. Check `portos instances list` before retrying. [Instance creation errors](../reference/errors.md#instance_create_unconfirmed)

While Port OS starts, the window shows it step by step, under its header (the Port OS logo and the window's title, nothing else): **Starting Port OS Wifedive** (the daemon), **Setting up your agent** (the droid) and **Ready**, with no heading or second logo; a screen reader hears the step it is at, or that the start failed and the error card's title. It shows on the first start, when you open the droid before Port OS is up (the droid then opens once it is), and by itself when the start fails: which step failed and an error card with a title, one paragraph that says what happened and what to do in plain words (for example **Port OS Wifedive couldn't find the droid's plugin that comes with it. Reinstall Port OS Wifedive, then try again.**), and at the bottom the [error code](../reference/errors.md#tray-launcher), small, and **Details**, which shows the original message, on the left and **Try again** on the right, which runs the start again. Every error the tray's windows show (Choose agent..., the Codex step, Droid settings) is such a card. A droid that the daemon could not start counts as a failure ([`DROID_NOT_STARTED`](../reference/errors.md#droid_not_started)).

With Port OS Wifedive the start is one line, **Starting Port OS Wifedive**, with no step list and no sign-in to Port OS; the window then goes straight to the setup steps (or closes, when they are done). A failed start still shows its error card. The rest of this paragraph is for a setup without Wifedive. In **Setup** the stepper has one more step after **Starting Port OS Wifedive**: **Sign in to Port OS**, which links this computer to your Port OS account ([Port OS Cloud](#commands)). It is required: setup goes on to your agent only once the computer is linked (the droid is set up meanwhile), and there is no way to skip it; Choose agent… and opening the droid do not ask. **Sign in** becomes available after the tray has read the current link status. It then asks the daemon to start the link (`portos cloud link --no-wait`) and opens the sign-in page it returns, with the code already in it, in your browser: you only approve this computer there, and the window goes on by itself once the daemon has the link (it checks once a second). The daemon reports that sign-in is pending until it stores the approved link. The tray opens only the daemon's `https://` address, never one from the page. Under **Open the sign-in page again**, the code and the plain address are there, small, with **Copy**, to sign in on another device. A computer that is already linked has the step done. A sign-in that fails is an error card with **Try again** alone: [`CLOUD_UNREACHABLE`](../reference/errors.md#cloud_unreachable) (no network), [`LINK_EXPIRED`](../reference/errors.md#link_expired) (not approved in time), [`LINK_DENIED`](../reference/errors.md#link_denied) (declined on the website), [`CLOUD_REJECTED`](../reference/errors.md#cloud_rejected), or [`SIGN_IN_FAILED`](../reference/errors.md#sign_in_failed) when the tray could not ask the daemon. Linked counts as signed in, whatever the connection to the device gateway is. Closing the setup window before signing in does not count as done: it opens again at the next start. The command line and the daemon still work without signing in.

**Checking Wifedive setup…** appears until setup knows which steps this computer needs. The camera step is used when the current state confirms there is no Wifedive instance.

**Setup** is a window (520 × 720 at first; it can be made bigger or maximized, with its content centred) with four steps under its title and progress bar: your agent (below); Codex, which says only **You've already logged in! Using Codex.** when Codex is installed and signed in, and otherwise what is wrong and how to fix it (the sign-in code and page, **Check again**); **Grant permissions to camera**, a switch for the droid's `camera` setting, off until you turn it on (the microphone needs no switch: your system asks the first time the droid listens); and **Done!**, with **Finish**, which closes the window. With a `wifedive` instance (see `portos instances list`) the camera step gives way to three: **Microphone and speaker** lists the microphones (or Windows' default one), shows the live level, and **Play a test sound** plays a short tone and says whether the microphone heard it (speakers that leak into the microphone: use headphones); the microphone picked is the instance's `microphone` setting. A blocked or missing microphone shows **Couldn't use the microphone** ([`MICROPHONE_UNAVAILABLE`](../reference/errors.md#microphone_unavailable)) with **Open settings** (Windows' microphone privacy settings) and **Try again**, and the step looks again when the window comes back to the front. **Your screen** shows each display, the primary one chosen (in this version a call can use only that one), and what the agent can and cannot reach; **Next** waits until you tick **I understand that it can click and type anywhere on this display**, then waits for the instance's `display` setting to be saved before advancing ([`DISPLAY_NOT_CONFIRMED`](../reference/errors.md#display_not_confirmed) without the tick). **Usage statistics** says what wifedive would send; **Continue** keeps it on, **Turn off** turns it off ([below](#usage-statistics)), and **See exactly what is sent** opens that section. With a display grant, **Try it** opens the sleeping droid. Click it or press **Talk** and say *Circle the clock on my screen.* This starts a real call. Practice waits for a new pen or highlighter stroke in the current call or a later call. Existing ink and fully transparent strokes do not count. If the call ends without ink, setup says “Didn't see any ink. Try again?” Press **Talk** for another call or **Finish** to close setup. A setting that is not saved shows [`WIFEDIVE_NOT_SAVED`](../reference/errors.md#wifedive_not_saved). It opens by itself until you finish or close it once after signing in; afterwards it is in the menu. It writes `state/tray-setup-done` in the home when you do.

**Choose agent…** (also the first setup step) is a carousel of the agents the droid can be: Claudia, a 2D character and the default, Vita, Shibu and Shino, three VRM characters, all installed with Port OS, and the droid's own face. Each fills the page live, as the droid will draw it, one slide at a time: swipe or drag, use the arrow keys or the dots under it, or the arrows at its sides. When an agent comes into view, its first line pops up in a speech bubble under its face and plays in its voice (a play button shows where the window may not play sound by itself); the × closes it and stops the voice. Each stands in its own pose while it is shown (Vita with her arms crossed, Shibu with a peace sign, Shino with her hands behind her back, Claudia listening), breathing and blinking, and goes back to it after a gesture; with reduced motion the pose holds still. Clicking the agent (or Enter on it) says its next line, with a gesture. A VRM character's thin dark outline shows only while the pointer or the keyboard focus is on it; its white rim never shows here. A screen reader hears each agent's name, place and description, and each line. The agent shown is drawn first (Claudia shows her [poster](../reference/character-pack.md#poster), a still of her as she is drawn, until her live drawing takes its place); its neighbours are made ready while you look at it, so moving to them is instant. Choosing one sets the droid's `character` to that agent's [character pack](../reference/character-pack.md) (`agents/<id>` beside the tray) or its `vrm` to its model (`agents/<id>/model.vrm`), removing the other (the droid's face removes both), and its [`voice_name`](../reference/config.md#agent-plugin-settings-config), keeps the rest of its settings, restarts it and brings it forward. The characters are in the MSI and the Windows and macOS archives (not the macOS `.pkg`, which has no tray); their licences are in `agents/NOTICE.md`. A build from source has none, so only the droid's face can be chosen there ([`AGENT_NOT_INSTALLED`](../reference/errors.md#agent_not_installed)). The samples are built into the tray and play offline; choosing an agent sends nothing anywhere.

**Droid settings…** is a window for how the droid talks and thinks. Each setting is a row of one height, its name on the left and its control on the right; a short description sits under its row in small, light text. Buttons, menus, fields and switches share one border, radius and background (tokens at the top of `settings.html`), and a switch that is on is near-black, not yellow. The first, **Talk to**, offers Skydive, GPT Live, GPT Realtime, [Grok Voice](agent-avatar.md#grok-voice) and Off. With Skydive the GPT Live rows below are hidden and the Skydive sections show, each under its own heading: **Screen and microphone** (the screen, the microphone, the administrator-prompt wait), **Data / History** (**Record calls on this computer**, the data folder's path with an **Open folder** button, **Call timings** (the [Call timings window](#recording-a-wifedive-call)), **Forget history**, **Delete my data**), **Ease of use** (the call shortcut) and **Analytics** (usage statistics and **See what is sent**). The call shortcut is a key-capture control: click it (or press Enter or Space on it), press the combination you want (modifiers plus one key; Escape cancels), and it is saved; **Off** clears it. A combination Wifedive refuses is not kept, and the reason shows under the control. Then **Character** (the droid's character, with a button that opens Choose agent…), **Voice** (a menu of every voice the droid's Codex lists, Japanese and Korean ones too, and ▶ for a sample of the voices the agents use), **Model** and **Reasoning effort** for Codex, **What Codex is told already** (opens to show it, read-only), the camera and call-sound switches, and **End a conversation after this many seconds of quiet** (a number with − and +). **Voice agent instructions** (for the live voice) and **Delegate agent instructions** (for Codex, which the droid hands its tasks to) are text fields, each with a character count and a **Prompting guide ↗** link: OpenAI's [Realtime prompting guide](https://developers.openai.com/cookbook/examples/realtime_prompting_guide) and [Codex prompting guide](https://developers.openai.com/cookbook/examples/gpt-5/codex_prompting_guide), which open in your browser. Where a setting needs explaining, an ⓘ beside its name explains it on hover or keyboard focus (Escape hides it). The quiet time is put in its range, 5 to 3600 seconds, when you leave the field or save; empty is the default, 30. Save is on once something changed; a field that is wrong is marked where it is and nothing is saved. It reads and saves them with `portos agent settings`, so the droid restarts with them: they apply from your next call. Under **Cancel** and **Save**, one quiet line says which build is running: `Port OS Wifedive 0.8.2 · 3b84efb · built 2026-12-19 08:24` (the build time in local time; `+dirty` after the commit when tracked files had uncommitted changes; `unknown` without git), the same stamp as `portos --version`. The window can be resized and maximized; its content stays at most 640 px wide, centred. See [the droid's settings](agent-avatar.md#5-settings).

**Start at sign-in** writes, or removes, the value `PortOS` under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` on Windows, or `~/Library/LaunchAgents/com.portoperatingsystem.portos-tray.plist` on macOS. Only this user's sign-in is affected. The tray is the only program that writes it: the MSI has the tray turn it on after a first install and off before an uninstall, and an upgrade or repair leaves it as you set it.

Only one tray runs per home (it holds `state/tray.lock` in the home). Starting it again opens the droid in the running one instead (with `--setup`, its setup window; with `--choose-agent`, Choose agent; with `--settings`, Droid settings; with `--usage`, plan usage; with `--tasks`, Tasks and notes; with `--screen`, Droid settings at its display setting). The droid's "Choose a screen" card (Wifedive CX B6) has a **Screen…** button that does the same. The droid's window has Choose agent, Settings, Usage and (Wifedive) Tasks and notes in its **⋯** menu: it runs the `portos-tray` beside `portos` with the home in `PORTOS_HOME` (see [the droid's window](agent-avatar.md#2-talk-to-it)).

| Option | What it does |
|---|---|
| `--home <dir>` | Use this home instead of the default. |
| `--setup` | Open the setup window. |
| `--choose-agent` | Open Choose agent (the setup window's agents). |
| `--settings` | Open the Droid settings window. |
| `--grok` | Show the configured Grok droid or open settings if Grok needs to be set up. Starts no call. |
| `--usage` | Show the local Grok Voice estimate on a Grok-only profile or open ChatGPT plan usage. |
| `--tasks` | Open the Tasks and notes window (Wifedive). |
| `--screen` | Open the Droid settings window at its display setting (the **Choose a screen** card's **Screen…** button). |
| `--status` | Print `{"running": true\|false, "startAtSignIn": true\|false\|null}` and exit 0: whether a tray runs for the home, and whether Port OS starts at sign-in (`null` on Linux). The droid's window menu asks it. |
| `--quit` | Ask the tray to quit and wait up to 10 seconds. The tray drops waiting Wifedive setup changes and uses one two-second deadline to terminate and confirm exit of any active setup command, including bundled provisioning. It leaves the droid's window open. Exit code 0 confirms exit or means no tray was running. Exit code 6 means the tray could not confirm cleanup or exit ([`WIFEDIVE_SETUP_OUTCOME_UNKNOWN`](../reference/errors.md#wifedive_setup_outcome_unknown)). Exit code 1 means the quit client could not start. |
| `--start-at-sign-in on\|off` | Turn start at sign-in on or off, as the menu item does, and exit: 0 when done, 1 if it could not be written, 2 on Linux. A running tray's menu shows the change. The installer runs it, as does the droid window's menu. |
| `--analytics off` | Turn Wifedive's [usage statistics](#usage-statistics) off, the install and update pings included, and exit: 0 when done, 1 if it could not be written. The installer runs it for `ANALYTICS=0`; they stay off until turned on in Settings or with `portos wifedive analytics on`. |
| `--check [--show]` | Do the tray's start without the tray, print the result as JSON and exit: 0 when the daemon and the droid are up, 1 otherwise, with the [error](../reference/errors.md#tray-launcher) in `error`. `--show` also opens the droid. For scripts and tests; it works on Linux too. |

Other exit codes: 2 for a usage error, or for running the tray on Linux, where it is not supported.

## The home directory

Everything `portos` knows lives in one home directory:

| Path | Contents |
|---|---|
| `config/portos.toml` | Runtime settings (daemon, plugins, desktop, MCP policy) |
| `config/instances.d/<id>.toml` | One file per plugin instance |
| `config/policies.d/` | Reserved for access policies |
| `plugins/<id>/<version>/` | Installed plugin releases |
| `instances/<id>/data/` | Each instance's private data |
| `private/`, `state/` | Installation identity (`state/installation.json`) and runtime state (including the lock file) |
| `cache/` | Disposable files |
| `layout.toml` | Optional: moves `config/` and `cache/` elsewhere (below) |

The home is chosen in this order: `--home <DIR>`, then the `PORTOS_HOME` environment variable, then the per-user default (`%LOCALAPPDATA%\PortOS` on Windows, `~/Library/Application Support/PortOS` on macOS, `~/.local/share/portos` on Linux).

A `layout.toml` in the home puts the configuration and the cache somewhere else, such as `/etc/portos` and `/var/cache/portos` for the Debian package. Both keys are optional and must be absolute paths; everything else stays in the home:

```toml
config_dir = "/etc/portos"
cache_dir = "/var/cache/portos"
```

`portos init` creates them, and every command uses them. If `layout.toml` cannot be read, has another key or a relative path, every command exits with code 3 and names the file.

Only one runtime can own a home at a time. A second daemon for the same home exits with code 5.

The installation identity is part of every route ID. If `state/installation.json` is damaged, every command exits with code 1 and `portos doctor` reports it; Port OS never replaces it on its own. Restore the file from a backup, or delete it to create a new identity, which changes every route ID.

## Quickstart: from nothing to a controllable device

```sh test
portos init                      # writes config/portos.toml and creates instances.d/
```

Install a plugin from a directory that contains `plugin.toml` and its executable under `bin/`:

```sh test
portos plugin install --from ./computer-use
```

The runtime only loads plugins signed by a key you trust, and the plugins bundled with your installation (see [Plugin signatures](#plugin-signatures)). For a plugin you built yourself, as here, either sign it or opt in to unsigned plugins in `config/portos.toml`:

```toml file=config/portos.toml
[plugins]
allow_unsigned = true
```

Create an instance, for example `config/instances.d/computer.toml`:

```toml file=config/instances.d/computer.toml
schema_version = 1

[instance]
id = "computer"
plugin = "computer-use"
version = "0.1.0"

[config]
backend = "fake"
allowed_apps = ["fixture-app"]
```

Then check it and use it:

```sh test
portos config validate           # -> Configuration is valid (1 instance).
portos config plan               # -> start    computer
portos devices list
portos devices show computer
portos devices control computer computer-use start-session
```

To control Philips Hue lights, follow [the Hue guide](philips-hue.md): install the `philips-hue` plugin, pair with the bridge, and run `portos devices control "Living room" power turn-off`. For a Chromecast or another Google Cast device, follow [the Google Cast guide](google-cast.md): there is nothing to pair. The same goes for [Sonos players](sonos.md) and [Rokus](roku.md). The [AirPlay](airplay.md) plugin only reports what it finds, and so does the [IPP printer](ipp-printer.md) plugin unless you let it print.

## Daemon or one-shot

You do not need a daemon to run commands. Each command first looks for a daemon for the home:

- **A daemon is running:** the command talks to it over local IPC (a Unix socket, or a named pipe on Windows). This is fast, and device state stays warm between commands.
- **No daemon:** the command starts a temporary runtime, starts only the instances it needs, runs, and shuts everything down again. It prints a hint on stderr. Pass `--no-ephemeral` to fail with exit code 4 instead; this is useful in scripts that expect a daemon.

Run the daemon in a terminal:

```sh
portos daemon                    # Ctrl-C (or SIGTERM) stops it
portos stop                      # stops it from another terminal
```

While it runs, the daemon watches `config/` and applies valid changes within about a second. If the configuration becomes invalid, it keeps running what it had and logs the problem. `portos config apply` applies changes immediately.

`portos daemon --service` is for the OS service manager. On Windows it requires the installer (M4). To start the daemon at login without an installer, use `portos service install`; see [running as a daemon or service](run-as-daemon.md).

## Commands

The full `--help` text of every command is in the [CLI reference](../reference/cli.md); every configuration key is in the [configuration reference](../reference/config.md); every error type and reason is in the [error reference](../reference/errors.md).

| Command | What it does |
|---|---|
| `portos init` | Creates the home layout and a default `portos.toml`. Safe to repeat. |
| `portos agent setup [--from <DIR>] [--codex <FILE>] [--copy-codex-auth] [--force]` | Sets up [the droid](agent-avatar.md), the voice agent with an avatar: installs the bundled `agent` plugin release (from `plugins/agent` beside `portos`, or `../lib/portos/plugins/agent`; `--from` names another), creates the `agent` instance with `portos_path` set to this `portos` (and `codex_path` with `--codex`), then runs `portos agent doctor`. An installed release of the same version is replaced when its files differ from the bundled one (left by an earlier build), or with `--force`. `--copy-codex-auth` copies your Codex sign-in (`~/.codex/auth.json`) into the droid's own Codex home instead of signing it in with a code. Exit code 69 when Codex is missing. The droid talks with GPT-Live (`voice = "live"`); its [voices](agent-avatar.md#2-talk-to-it) also include `realtime`, `off` and `wifedive`, with which its window never keeps the keyboard, and Talk starts a call of the `wifedive` plugin (through `portos wifedive`'s messages, run with `portos_path`). |
| `portos agent setup --grok-default` | Create a Grok droid with the wake word off, `unattended=false` and the automatic Grok delegate. Reinstalling preserves existing voice choices. Exit 69 until the selected credential is present. |
| `portos agent grok-ask [TASK]` | Send one task directly to Grok without calling or changing the voice. Reads stdin if TASK is omitted. Task limit 65,536 UTF-8 bytes. `--json` returns `answer`. Uses the configured Grok credential, agent model and local tools. The task can act on your computer within its grants. `--no-ephemeral` requires a live daemon for local tools. |
| `portos agent computer-access [--app ID ... \| --off]` | Report the native application grant. Repeat `--app` to **replace** the list of permitted application IDs, up to 64. The first grant scopes local MCP desktop access to one computer-use instance. Wifedive updates its own unmodified [bundled copy](agent-avatar.md#grok-voice) on startup without changing your grants. `--off` closes desktop access for all local MCP clients. A running daemon also ends their computer-use sessions and stops remaining actions. If it cannot confirm a stop, it returns `OUTCOME_UNKNOWN` (exit 6). Check the [session and held input](../how-it-works/computer-use.md#sessions) before continuing. If a standalone task holds the profile, stop it with Ctrl-C before changing access. This leaves cloud and remote-control settings alone. With a daemon, `--json` shows applied `mcpEnabled`, `mcpInstance`, `allowedApps` and `ready` from the running configuration, plus `savedMcpEnabled` from disk. Without one, readiness is unknown. On macOS, [Droid settings](agent-avatar.md#grok-voice) can open the privacy panels for missing grants. |
| `portos agent doctor --grok` | Check the local Grok credential and agent plugin for this profile without launching Codex. No speech or inference request. A missing requirement exits 69. |
| `portos agent grok-login` | With an xAI client configured, shows a short-lived device code and verification link in the terminal. Approve it in the browser to use your X or Grok account. Checks voice access, stores a private refreshable grant and selects Grok. Cancelling before approval leaves the previous provider in place. |
| `portos agent grok-logout` | Remove the Grok account credential from this profile. End your current call first. The saved provider and any separate API key stay in place. |
| `portos agent doctor` | For Grok, checks plugin trust and the selected credential offline. A missing credential exits 69. For other voices, checks that Codex is found and runs, and where it came from (`Codex: <path> <version> (bundled with Port OS|codex_path|from PATH)`; `--json`: `codex.source` is `bundled`, `configured` or `path`, and `bundled_codex` is the Codex version this Port OS ships beside the agent worker), with `voice = "realtime"` whether that voice works with it (`Realtime: works`, `refused by this Codex (...)` or `unknown until a realtime call is tried`, from the droid's last call) and whether `codex-code-mode-host` (`.exe` on Windows), which the patched Codex needs for code mode and so for the droid's brain tools, is beside that Codex (`Code mode: missing (...)`, with a hint to copy it from the same patched build or set `voice = "live"`; `--json`: `codex.code_mode_host`, only with `realtime`), whether `claude` is on `PATH`, whether the droid is set up, and whether its plugin release may load (`Plugin: agent <version> (<trust>)`, as `portos plugin list` shows it), and says what to do: a Codex from `PATH` while the shipped one is missing, or a shipped one with another version, is advice. Runs only `codex --version`. Exit code 69 when Codex is missing or does not run (run `portos agent setup` from an installed Port OS, or set `codex_path`), or the plugin release is refused (run `portos agent setup` to reinstall the bundled one); a refused realtime call or a missing code mode host is advice and does not change the exit code. |
| `portos agent avatar [--trust] <PATH>` | Uses a VRM model (VRM 0.x or 1.0, at most 48 MiB) or a [character pack](../reference/character-pack.md) (a folder with `character.json`, or the manifest itself) as the droid's character: checks it, copies it into the droid's data directory and sets `vrm` or `character`, removing the other. A pack runs its own script in the droid's window, so it needs `--trust` (exit code 8 without it). An invalid file or pack is exit code 3, a pack of a newer format or a reserved kind exit code 1; no droid yet is exit code 7. |
| `portos agent usage [--json]` | Show the running droid’s ChatGPT plan usage, reset times and credits. The [JSON snapshot](../reference/local-api.md#plan-usage) includes the reported windows and limit warnings. Needs the daemon (exit 4 without it) and a running droid (exit 7 if missing). Wifedive starts a temporary Codex reader for each check. On a cold start, initialization can take up to 20 seconds. If usage is unavailable, choose **Sign in** in the Usage window to check your account. The droid offers a device code when signed out or when Codex rejects your credentials, including when an API key cannot access ChatGPT plan usage. Switching accounts clears the previous plan’s limits. After a service error, retry the command without restarting the droid ([`USAGE_UNAVAILABLE`](../reference/errors.md#usage_unavailable), exit 1). |
| `portos agent settings [show]` | Shows [the droid's settings](agent-avatar.md#5-settings) that people change: `voice`, `voice_name`, [Grok settings](agent-avatar.md#grok-voice) (`grok_*`), `live_instructions`, `codex_instructions`, `model`, `codex_reasoning_effort`, `camera`, `sounds` and `session_idle_seconds`, each with its value or its default. `--json` adds the defaults, the limits, the voices on offer (`voices`, `{live, realtime, grok}`: the ones the droid's Codex lists, or Port OS's built-in ones, with `voicesFrom` `codex` or `fallback`; a list older than 10 minutes is asked of the running droid again, waiting up to 4 seconds; see [the voices offered](agent-avatar.md#5-settings)), the reasoning efforts on offer, the models the droid's Codex lists once it has signed in (`models`, each with its efforts), and what Codex is told before your own instructions (`codexBase`). Grok has a built-in voice list, `grokModels`, `grokEfforts`, `grokKeySet`, `grokAccountAvailable`, `grokAccountSet` and `grokVoiceUsage` (UTC month, completed calls and approximate connected milliseconds). No credential is shown. No droid yet is exit code 7. |
| `portos agent settings set <KEY=VALUE>...` | Switch with `portos agent settings set voice=grok grok_voice=eve` after [setting the xAI key](agent-avatar.md#grok-voice). A runtime switch checks for an active call and the credentials the selected voice and delegate need. Grok checks voice and model metadata when enabling a Grok capability, changing the active Grok credential type or changing the active Grok agent model. These checks do not start a paid voice call. Replacing a key or editing only the speaker or speed skips verification. Use **Verify and store** in [Droid settings](agent-avatar.md#grok-voice) to check a new key. A missing or rejected key exits 1 and an active call exits 7. Changes are all or none, for example `portos agent settings set live_instructions="You are a pirate." codex_reasoning_effort=high camera=on`. An empty value (`model=`) puts the default back. Each is checked first: an unknown key, a wrong value or text over its limit is exit code 2 ([`SETTING_UNKNOWN`](../reference/errors.md#setting_unknown), [`LIVE_INSTRUCTIONS_TOO_LONG`](../reference/errors.md#live_instructions_too_long) and others), and nothing is written. Saved through the local API (`instances/update`), so a running droid restarts with them; a call in progress ends. No droid yet is exit code 7. |
| `portos agent wake-enroll <WAV>...` | Teaches the droid a wake word from recordings of it (three or more work best): writes `wake.json` into the droid's data directory and sets `wake_engine = "template"` and `wake_model`. A recording it cannot use is exit code 3; no droid yet is exit code 7. |
| `portos status` | Runtime, instance and cloud status. |
| `portos config validate` | Checks `portos.toml`, instances and plugins without changing anything. |
| `portos config plan` | Shows what applying the configuration would start, replace or stop. |
| `portos config apply` | Asks the running daemon to apply the configuration now. |
| `portos daemon` | Runs the runtime in the foreground. If a temporary runtime holds the home (`portos mcp` with no daemon, say), the daemon asks it for the home and waits up to a minute; another daemon that answers keeps the home (exit code 5). |
| `portos stop` | Stops the daemon for this home. |
| `portos app-server` | Serves the local API as JSON-RPC on stdio to a parent process. |
| `portos mcp` | Serves devices to an MCP client on stdio. |
| `portos events [--type <TYPE>]... [--count <N>]` | Print the daemon's events as they happen, one per line (a JSON object per line with `--json`): `instance` (status changes), `apply` (an apply finished), `attributes` (a device's attributes changed), `routes` (an instance's device list changed) and `progress` (a plugin reported how a slow command is going). Runs until Ctrl-C or `--count` events; needs a running daemon (exit code 4 without one) and exits 1 if the daemon stops. A `gap` line says events were missed because the output fell behind. |
| `portos logs [--count <N>]` | Print new daemon log lines as they are written (`{seq, text}` JSON objects with `--json`). Earlier lines are in the [log files](#logs). Follows until Ctrl-C or `--count` lines. Needs a running daemon (exit 4 without one) and exits 1 if the daemon stops. A `-- N line(s) missed --` line counts lines dropped when the reader fell behind. `[daemon] log_level` or `PORTOS_LOG` sets the filter. |
| `portos instances list` | Configured instances and their state. |
| `portos instances enable <instance>`, `portos instances disable <instance>` | Set `[instance] enabled` in the instance's file, keeping its comments and layout. A running daemon starts or stops the instance before the command returns; without one, the change takes effect when a daemon or app-server starts. A disabled instance keeps its data. |
| `portos instances create <instance> --plugin <id> --version <version> [--config <JSON>]` | Write `instances/<instance>.toml` for an installed plugin release, with `--config` (a JSON object) as its `[config]`. The file is checked as an apply would check it first, so an invalid one is never written (exit code 3); an ID another instance file already has is exit code 7. A running daemon starts the instance before the command returns. |
| `portos instances update <instance> --config <JSON> [--merge]` | Replace the instance's `[config]`, keeping the comments and layout of the rest of its file. `{}` empties it. With `--merge`, update only the top-level settings named in the JSON object. Port OS validates the result before writing it. A running daemon applies it. If the CLI loses the daemon's reply, check the instance file before retrying. See [`OUTCOME_UNKNOWN`](../reference/errors.md#outcome_unknown). |
| `portos instances update <instance> --set <JSON> [--remove <key> ...]` | Set only the keys given in the JSON object and remove any named keys in one validated edit. You can use `--remove` on its own. A running daemon applies the patch. |
| `portos instances delete <instance>` | Remove the instance's file; a running daemon stops the instance. Its secrets and saved state are kept, so an instance created again with the same ID finds them. |
| `portos instances restart <instance>` | Stop the instance's worker and start a new one with the applied configuration. It also starts a `manual` instance, or one that stopped restarting after crashing too often. Needs a running daemon (exit code 4 without one); a disabled instance is refused with [`INSTANCE_DISABLED`](../reference/errors.md#instance_disabled) (exit code 7). If the daemon disconnects or times out after dispatch, the restart may have happened (`OUTCOME_UNKNOWN`, exit 6). Check `portos instances list` before retrying. |
| `portos devices list [--query Q] [--interface I]` | Devices (routes). `--query` matches a name or ID substring; `--interface` filters, e.g. `power`. |
| `portos devices show <TARGET>` | A device's current attributes. |
| `portos --no-ephemeral --json devices control wifedive wifedive get-tasks` | Reads a [page of saved tasks](../reference/local-api.md#wifedive-tasks-and-notes) from this computer during or after a call. Look under `response.body.tasks`. Each encrypted note appears as `{"available":false}`. If `response.body.cursor` is present, pass it in the next request body as `{"cursor":"…"}`. A stale or invalid cursor exits 2. The droid fetches all pages automatically. An absent snapshot gives an empty list. An unreadable snapshot exits 1 with [`SKYDIVE_STORE_UNREADABLE`](../reference/errors.md#skydive_store_unreadable). |
| `portos devices control <TARGET> <CAPABILITY> <MESSAGE> [--body JSON \| --body-file PATH] [--timeout-ms N]` | Sends a capability message, e.g. `portos devices control "Living room" power turn-off`. `--body-file` reads the body's JSON from a file (`-`: from standard input, so it is not on the command line, where process listings show it), for bodies too large for a command line, such as a document to print. An unreadable file or invalid JSON exits with code 2. |
| `portos devices commands [<DISPATCH_ID>]` | The daemon's last 256 commands, newest first, or the one with that dispatch ID (`devices control --json` prints it): its device, message, state (`running`, `completed`, `accepted`, `failed` or `outcomeUnknown`), error and the plugin's progress. Needs a running daemon (exit code 4 without one); an unknown ID exits 7. |
| `portos wifedive start [--record] \| stop \| say [--record] <TEXT> \| status` | A Wifedive call on this computer (Windows; the `wifedive` plugin, see [its settings](../reference/config.md#wifedive-plugin-settings-config)): a realtime computer-use call that sees the screen and acts on it. Each command sends one message to the running daemon's `wifedive` route, as `portos devices control wifedive wifedive <MESSAGE>` would, so no window opens; a call lives in the daemon, so they need one (exit code 4 without it). When no wifedive instance is running (none is installed, or it is stopped or disabled: see `portos instances list`) they exit 7. A call signs in with the Codex sign-in the daemon finds (see [`auth_file`](../reference/config.md#wifedive-plugin-settings-config)). One call runs at a time. `start` (`start-call`) starts a call and returns once it is connecting; while one runs, starts or is closing, it exits 7 ([`SKYDIVE_ALREADY_RUNNING`](../reference/errors.md#skydive_already_running)). `say <TEXT>` (`say`, body `{"text": "..."}`) says the text into the call as typed text, starting a call first when none runs and waiting until it opens (at most about 11.5 s, then [`SKYDIVE_NOT_OPEN`](../reference/errors.md#skydive_not_open)); text said into a closing call ends it and goes to the next. Empty text, or more than 8192 bytes, exits 2 and starts nothing ([`TEXT_EMPTY`](../reference/errors.md#text_empty), [`TEXT_TOO_LONG`](../reference/errors.md#text_too_long)). `stop` (`end-call`) ends the call gracefully, waiting up to 2 s for the server to close it, and prints `Call ended.` or `No call was running.`. `status` (`get-status`) shows the call. With `--json` every command prints the call's status as the route answers it: `callState` (`idle`, `connecting`, `open` or `closing`), `reason` (why the last call ended, such as `user_stop` or `connection_lost`. `protocol_error` means the server sent a message this version cannot read, confirmed a different session or history, or requested an unavailable history revision or page. `server` means the server closed the call with an unrecognized reason), `paused`, `busy`, `thinking` (an open call waiting for a response after the server acknowledges typed text or creates a task from microphone speech, for up to 30 seconds. A late acknowledgment for a finished task leaves the current Thinking state alone), and `notice` (`null`, [`SKYDIVE_STORE_UNREADABLE`](../reference/errors.md#skydive_store_unreadable) when the current or last call could not read its saved tasks and started fresh, or [`SKYDIVE_HISTORY_REFUSED`](../reference/errors.md#skydive_history_refused) when the server refused its saved history and it started again without it; `status` prints it as `Notice:`), and for the current or last call `phase` (`connecting`, `awaiting_created`, `open`, `closing` or `closed`), `opened`, `ended`, `timings` (milliseconds from the start of the call to each connect step, `offerBuilt` to `sessionCreated`; `null` for a step not reached), `loop` (`ticks`, `lateTicks`, `missedBoundaries`, and `wokenTicks`: extra ticks the call ran at once for a server message, a finished desktop step or a saved update instead of waiting up to 5 ms for the next one; `tickP50Us`, `tickP99Us` and `tickMaxUs`: how long a tick's work took, in microseconds, at 1 µs resolution below 100 µs, 10 µs below 1 ms and 100 µs below 10 ms; `ticksOver2ms` and `ticksOver5ms`: ticks whose work took longer than 2 ms and than a whole 5 ms tick; `wakeLateP99Us`, `wakeLateMaxUs` and `wakesLateOver1ms`: how late the call's loop woke after the tick it waited for; `timerFallbacks`: waits that fell back from the high-resolution timer to a millisecond wait) and `transport` (`textsSent`, `forwarded`, `ringFull`) and `media` (`captureRestarts`, `encoderRestarts`, and `setup`, what the screen video's encoders took, see [Encoder setup](#encoder-setup)) and `hooks` (`physical`: your own mouse and keyboard events, `injected`: injected events skipped, `motionIgnored`: mouse movements too small to count, see below; `callbackUs`: how long Wifedive's own low-level hook callbacks took, and `lateMs`: how late they started after each event's time stamp, at the system tick's resolution, each as `count`, `p50`, `p90`, `p99` (power-of-two bucket bounds) and the exact `max`). If a queue overflow ends the call, `overflow` gives its `queue` label, `capacity` and `fill` at refusal, in bytes for an arena or entries for a queue. An event exceeding the outbound wire limit reports `outbound_oversized` with the limit and the encoded size in bytes. Transport queue overflows use `reason: connection_lost` and identify the queue as `transport_input`, `transport_backlog`, or `transport_output` (`transport_backlog` counts bytes when its 64 MiB cap is the one passed, and `transport_output` counts bytes when more than 1 MiB of messages waited for a connection that stopped sending). `stop` adds `stopped`, whether a call was running, and `status` adds `settings`, the instance's configured recording setting and numeric tunables, which a call reads when it starts (see [its settings](../reference/config.md#wifedive-plugin-settings-config)). Never a token, an account, a session id or SDP. A call cannot start while the computer is locked, at the sign-in screen or an administrator (UAC) prompt (exit 1, [`SKYDIVE_NOT_INTERACTIVE`](../reference/errors.md#skydive_not_interactive)). The route's attributes (`callState`, `reason`, `paused`, `busy`, `thinking`, `microphone`, `refused`, `inkDrawn`, `notice`) also appear in JSON status. While a call is open the route also publishes `micLevel` (0 to 1, in steps of 0.05, at most about 30 times a second) on `portos events`, for the droid's level bars; it is not in `status`. Watch them with `portos events --type attributes`. `inkDrawn` counts nontransparent pen and highlighter strokes presented in the current or last call, even after clearing. It resets when the next attempt starts. `get-status` also reports `callsStarted`, the total number of calls started by this worker. During an open call, `microphone` is `live`, `lost` (including while reopening), or `absent`. The droid shows **Couldn't use the microphone** while the call continues with text and clears the card when the microphone returns to `live`. `refused` has a numeric `count` and the fixed `reason` `ELEVATED_TARGET`. The count starts at zero each call, and the droid shakes its head once for each elevated step refused. The final count stays visible through `closing` and `idle`. It resets when the next call reaches `connecting` and stays at zero if that attempt fails. Outside an open call the microphone reports `absent`. Attribute events can lag the call by up to about 500 ms, and changes that come and go within that time can arrive as one event; `status` always reads the call as it is. Mouse motion is coalesced, so continuous movement does not fill the queue for key and button edges. A stalled encoder can restart during the same call, keeping the capture source. The receiver holds the last decoded picture until a replacement keyframe with its parameter sets enters the link. If the link refuses the first complete keyframe, the next keyframe can reuse those parameter sets. Your own mouse and keyboard input interrupts the command the agent is running: it stops, releases anything it holds down, and waits until you stop (and for the quiet periods in [its settings](../reference/config.md#wifedive-plugin-settings-config)) before its next desktop command. Mouse movement interrupts only once the cursor is `pointer_deadzone_px` (default 8 logical pixels, scaled by the display's DPI) from where it rested, so a hand resting on the mouse does not; a click, the wheel, a drag or a key always does. The call sees the primary display; when the screen cannot be captured, the call is refused (exit 1, [`SCREEN_CAPTURE_UNAVAILABLE`](../reference/errors.md#screen_capture_unavailable)). An instance whose `display` is `"monitor:<name>"` does not start in this version, with the same reason (see `portos instances list`), so its commands exit 7. When the display changes (resolution, scaling, or the display itself), anything the agent holds down is released, and its next typed text tells it the display changed. Its desktop commands drive the real mouse and keyboard (Windows `SendInput`), and only on the call's display: before each pointer step the worker checks the point is on that display and not on a Port OS window (the droid names its windows and process in `start-call` and `say` as `own_windows` and `own_processes`, and the worker's and the daemon's own processes always count; the last lists the droid sent are kept in `skydive-own.json` in the instance's data directory, so a call started after a worker restart, by `portos wifedive say` for one, still keeps off the droid; a bad list exits 2, [`OWN_WINDOWS_INVALID`](../reference/errors.md#own_windows_invalid)) or a program running as administrator, and before each key step it checks the same of the window that has the keyboard. A step that fails a check sends nothing and is answered `failed` to the agent; the daemon's log names the reason ([`OUTSIDE_GRANT`](../reference/errors.md#outside_grant), [`OWN_WINDOW`](../reference/errors.md#own_window), [`ELEVATED_TARGET`](../reference/errors.md#elevated_target)). An instance whose `display` is `"off"` or not set refuses every call (exit 8, [`DISPLAY_GRANT_REQUIRED`](../reference/errors.md#display_grant_required)): `display` is the display grant, and only setup's "Your screen" step or Droid settings (with the tick "I understand that it can click and type anywhere on this display") or you, by setting it yourself, give it. What setting it grants: your agent will see this display and can click and type anywhere on it. It can't see or use the lock screen, admin prompts, or apps running as administrator. Close apps you don't want it to see, such as your password manager. Anything the agent holds down is let go when the call ends for any reason, when the worker's call threads fail, and at once when the computer locks or goes to sleep, the user signs out or switches user, or the call's display is disconnected (missing at two looks in a row; each of these also ends the call; a disconnected display ends it with [`DISPLAY_GRANT_REQUIRED`](../reference/errors.md#display_grant_required)). Going to sleep lets go of held input before the computer sleeps, then ends the call with reason [`SKYDIVE_SUSPENDED`](../reference/errors.md#skydive_suspended) and no error card on the droid; nothing reconnects when the computer wakes. The next call opens with the last saved snapshot. The worker keeps what it holds in `skydive-held.json` in the instance's data directory, so if the worker is killed while holding a key, the next worker start lets it go before any call; a call does not start when that directory cannot be written (exit 1, [`DATA_DIR_UNWRITABLE`](../reference/errors.md#data_dir_unwritable)). When an administrator (UAC) prompt or another secure desktop comes up, held input is let go and the call pauses (`paused` is `true`; the agent's next desktop command waits until your desktop is back, then is interrupted, since the pointer may have moved, and the call goes on); if it is still up after 30 s (`secure_desktop_wait_ms`) the call ends and that command fails ([`SECURE_DESKTOP`](../reference/errors.md#secure_desktop)). A call keeps the model's tasks, notes and files in `store/state.json` in the instance's data directory. Each accepted update is appended to `store/state.log` and written through to the disk before the server is told it was kept; the log is folded into `state.json` (written to `state.json.tmp`, flushed and swapped in) when the call ends and when the next call opens the store. Ending the call stops capture, audio and the connection and releases held input while queued saves drain. The command waits up to 5 seconds for the writer during cleanup. A writer still finishing a save keeps the store locked until it exits. The saved file and the next call’s session request each have an 8 MiB limit. Wifedive checks both before saving, allowing room for the next history number and screen dimensions. A failed save, including when the store cannot open or an update would exceed either limit, ends the call ([`SKYDIVE_STORE_UNREADABLE`](../reference/errors.md#skydive_store_unreadable)). When an unreadable or oversized snapshot can be kept as `state.json.unreadable-<n>`, the call starts fresh and reports `SKYDIVE_STORE_UNREADABLE` as a successful status `notice`. The next call starts with the saved tasks, files and revision. It uses the same history and advances its number by one. The number is saved once the server accepts the call, and Wifedive serves history at the requested revision from the local store. When the typed conversation fits in the opening request and there are no deferred tasks or files, Wifedive includes the items in the snapshot. For paged archives it sends items newest first. If the server ends a call that offered saved items with `protocol_error` after Wifedive served its history, within 5 s of the call opening (memory updates and a desktop command may come first, as the server sends them before it asks for the history), the call starts again at once and `callState` stays `connecting`: the retry offers the same tasks, files and revision without the items, which are removed from the store. If the server refuses that too, `state.json` is kept as `state.json.refused-<n>` and the call starts fresh, as on a first install. A third refusal ends the call as any server close does (`reason: server`). A call that started again reports [`SKYDIVE_HISTORY_REFUSED`](../reference/errors.md#skydive_history_refused) as its `notice`, and the droid shows the card **Starting without earlier history** once for that call. Wifedive archives each rejected conversation under `store/rejected/` before retrying. The empty `store/history.refused` marker records a refusal. New items are offered on the next call. **Forget history** and **Delete my data** clear the store. While a call that offered saved items may still be refused (until its history has been out for 300 ms, or 1 s after it opened if the server asks for none), `callState` stays `connecting` and `say` waits before it sends the text. Opening history pages skip tasks, files and items already sent in the call request. Pages for a later revision include all tasks and files saved at that revision. A request for an unavailable revision or page ends the call with [`SKYDIVE_PROTOCOL_ERROR`](../reference/errors.md#skydive_protocol_error) (exit 1). A call to a test `endpoint` keeps a stand-in that changes nothing. With several wifedive instances the commands exit 7; use `portos devices control <ROUTE_ID> wifedive <MESSAGE>`. |
| `portos wifedive displays` | Lists the displays a call could see (`get-displays`): each one's name (what `display = "monitor:<name>"` takes), size, whether it is the primary one, and whether a call can use it in this version (the primary display only), with the display the instance grants. `--json` prints `{display, displays: [{id, primary, x, y, width, height, available}]}`. Nothing is captured. Needs the daemon and a running wifedive instance, as `portos wifedive status` does. |
| `portos wifedive forget-history --yes` | [Start the next call fresh](#forget-wifedive-history). Clears the memory store while keeping recordings and the recent call list. |
| `portos wifedive history [--json] [-n N]` | Read up to the last 1,000 call records, newest first, even with the daemon stopped. Use `--instance NAME` for an instance named something other than `wifedive`. `--json` prints an array of complete records. Missing history is empty (exit 0). An unreadable journal exits 1, and an invalid instance name or count exits 2. |
| `portos wifedive timeline <DIR> [--out FILE]` | Read a recording's `index.jsonl` and write one self-contained HTML page (no network) of its timings. The timeline has a lane per direction and message category (server → us and us → server, each split into commands, memory, telemetry and session/control), speech turns, the server's side (each command's decision, from the frame it was based on to ready, and the gap from our previous result to it), memory updates until their acknowledgement, and one lane per command type (`computer.click`) with each action drawn in its stages: receive, wait for input, input and execute, on screen, result sent and visible. Wheel zooms, drag pans, hovering shows ids and durations, and clicking an action or memory update lists every stamp with the time between them. Under it, a waterfall titled "Commands: received → acted → visible" has one row per command in arrival order on the same zoomed axis (a muted bar from the frame the agent decided on to our receiving it, our wait, input and answer, then result sent to visible; a command that never showed ends at its result with a note: unmeasured, superseded or cursor not captured). Below that, "Where the time goes" has two charts, each with an action kind switch (click, move, scroll, key, all: the kinds the recording has), one stacked horizontal bar per statistic (average, p90, p99, max) with the measured whole beside it, a tooltip on each segment and a table (n, avg, median, p90, p95, p99, max) under it. "Response cycle by owner" takes each action whose change reached a sent frame, from receiving the command to the model's next command arriving after that frame: Us (received → last input, plus the changed frame's composition → handed to str0m), App / OS (last input → the change's composition), Network (the `e2e.ice_rtt` round trip measured last before the next command) and Server (agent): next command − frame sent − network, plus any server-requested sleep the action waited out before it was selected (`waits.sleep_ns`, the agent's own sleep or wait command, `computer.sleep` or `computer.wait`), which is taken out of Us; the table has a row for how much of the server's part that sleep was. Of the other waits before selection, `in_flight_ns` (an earlier command of ours still running, or our drawings still being presented), `outbox_ns` (our outbox owing answers or full) and `quiet_ns` (our guard waiting for the person's own input to go quiet) are this client's own work or policy and stay in Us. A cycle counts only while the next command is part of the same model turn; the recording has no response ids, so a cycle is left out, and counted per reason under the chart, when the action is not the last command of its batch (`batch_seq`), the next command's request turn differs (`e2e.command_ready` `turn`, where set), user speech overlaps it (`e2e.speech_start` / `speech_end`), or an `e2e.interrupted`, an `e2e.spoken_summary` or a `memory.update` that changes a task falls between the command and the next. A cycle whose server residual comes out negative (the next command arrived before our frame could have reached the server) is left out under its own reason. There is no time cutoff. "Our client time for one action, by stage" splits received → changed frame sent into decode, queued behind earlier command (`waited_for.overlap_ns`), dispatch → button down (from decode to the button-down `SendInput`, less the queue), button-down `SendInput` wait, button down → up, up → change (app/OS), change → capture arrival, encoder wait (send slot, scaling), encode and hand-off / send; for other kinds button down is the main input step (wheel, key) and up the last step. A server-requested sleep is the server's time: it comes out of the queued stage (version 3 rows, when the action queued behind that sleep or wait; older rows, decoded → selected) and then dispatch, and out of the measured whole, and the table lists it as its own row ("server-requested sleep"), not stacked. The tables below the charts still count it where it fell, and the owner chart's `n` counts only the cycles kept while the stage chart's counts every valid action. The change is the action's app-specific change (`e2e.visual_evidence` `first_region_ns`, joined by action, with that picture's own `video.h264` split when it came after the stage row's frame) when it came before the next action's first input and before the next command arrived; otherwise (no evidence row, no app-specific change found, or one only after the next action's input or command, which may be that action's) it is the first new composite after the input. Each chart says how many actions used each basis, and the fallback's count by reason. A change is never taken as later than its picture's arrival from capture: rows before `stages_version` 4 stamped the composition with Windows' present target, about a refresh after it. Each bar stacks the parts' own statistic, so it can differ from the whole. A part with fewer than three samples, or whose fields the recording lacks (input steps and the frame split need `stages_version` 3), shows as not recorded rather than 0. Version 1 and 2 rows still give the queue (decoded → selected), dispatch (selected → first input) and button down → up (first → last input; the button-down `SendInput` wait stays not recorded), and the frame as one combined capture → sent stage from `frame_captured` (on version 2 the composition → `frame_captured` part shows as change → capture arrival). Those stamps could be taken after the capture, so an action with a negative stage is counted as invalid under the chart and left out of both charts. Then two sections of tables (count, avg, median, p90, p95, p99 and max), each followed by a histogram per command type marked at avg, median, p90 and p95. "Client (our time)": ack / result latency (receive → our answer sent, and memory update → acknowledgement), wait for input (receive → first input), and visible latency per command type, from command received (the end-to-end target is under 33 ms) and from `input_first`, where the composition time of the first changed frame after the input, or for ink the overlay's presented stamp, is the visible time; types with no visible evidence are listed in one line. "Agent (server / model time)": the frame the agent decided on to its command arriving, its decision, the gap after our last result, our visible change to the next command, and each type's cycle with our share of it. When the recording has them, "Video pacing and network" under the client tables gives composition → send per send reason (first sends of a picture only), each frame's capture → send, capture → encoder, encode and encoded → send, the ICE round trips, and how many predicted inputs landed on the expected picture. The page goes to `timeline.html` in the recording directory unless `--out` says otherwise; the path is printed. `--json` prints `{path, actions, acks, legacy, duration_ms, build, breakdowns}`: `duration_ms` is the recording's length, `build` the build that made it (the first `signalling` row's `data.client`, `null` for older recordings), and `breakdowns` the two charts' numbers as `{owner: [...], client: [...]}`, one entry per kind present: `{kind, actions, parts, server_sleep, whole, basis, excluded, invalid}`. Each part is `{key, name, n, avg, p50, p90, p99, max}` in milliseconds, with `n` the samples and the statistics `null` under three samples. Owner keys are `us`, `app_os`, `network` and `server`; stage keys are `decode`, `queued`, `dispatch`, `button_down_wait`, `down_up`, `up_change`, `change_arrival`, `encoder_wait`, `encode`, `send` and, for older recordings only, `capture_sent_combined`. `server_sleep` is the server-requested sleep (in `server` for the owner chart; taken out of the stages and `whole` for the client chart). `basis` counts the change basis (`app_specific`, `any_composite`, and the fallback's `no_record`, `none_found`, `after_next`), `excluded` lists the cycles left out as `{reason, n}`, and `invalid` counts the actions with out-of-order older frame stamps. No daemon needed. An unreadable recording ([`WIFEDIVE_RECORDING_UNREADABLE`](../reference/errors.md#wifedive_recording_unreadable)) or page ([`WIFEDIVE_TIMELINE_UNWRITABLE`](../reference/errors.md#wifedive_timeline_unwritable)) exits 1. |
| `portos wifedive analytics [status \| on \| off \| record <EVENT>]` | Shows or changes the usage statistics choice, the wifedive instance's `analytics` setting, and shows what was sent (see [Usage statistics](#usage-statistics)). `status` (the default) reads the instance's files and needs no daemon; `on` and `off` save the setting through the local API (`instances/update`), which restarts the instance, so a call in progress ends; `off` also deletes the stored client id first. `--json` prints `{analytics, enabled, offBy, sender, clientId, sent}`: the stored choice, whether the choice and the opt-outs allow statistics, what turned them off (`DO_NOT_TRACK` or `WIFEDIVE_NO_ANALYTICS` in this shell or the daemon's environment, or `ANALYTICS=0` from the installer, else `null`), whether the worker's build has a sender at all (`false` for a build from source, which then says *This build has no usage statistics sender: nothing is sent.*; `null` before the instance has started), the stored client id (`null` when there is none), and the last 100 events exactly as sent, oldest first, each `{time, client_id, delivered, event}` (`client_id` is `null` for an install or update ping). `record <EVENT>` sends one event, a JSON object such as `{"event":"wd_feature","name":"screen"}`, to the worker (the tray uses it; it needs the daemon) and prints `{recorded}`; with an opt-out set in this shell it sends nothing and prints `{recorded: false, offBy}`. An event the table does not declare exits 2 ([`ANALYTICS_EVENT_INVALID`](../reference/errors.md#analytics_event_invalid)). No wifedive instance is exit code 7. |
| `portos plugin list` | Installed plugin releases, with their signature and trust (see [plugin signatures](#plugin-signatures)). |
| `portos plugin install --from <DIR> [--force]` | Installs a release; `--force` replaces the same version. |
| `portos plugin remove <id> <version>` | Removes an installed release. Refused (exit code 7) while any instance file names it, even one not applied yet or not valid; remove those instances or move them to another version first. A file it cannot read is exit code 3. The last known good configuration may still name the release until the next apply. |
| `portos plugin keygen --out <FILE>` | Creates a signing key and prints its public key. |
| `portos plugin sign --key <FILE> <DIR>` | Signs a release directory (writes `plugin.sig`). |
| `portos doctor` | Checks the installation without changing it: configuration (including plugin trust and the Python opt-in), the installation identity, every secret an enabled instance needs, unreadable plugin releases, whether a daemon runs, and the Port OS Cloud link: the `[device_client]` addresses, a stored link that cannot be read (`fail`), and a link that Port OS Cloud cannot use because the device client is turned off or no instance is shared (`warn`). It makes no network connection. Prints `ok`, `warn` or `fail` per check, never secret values; exits 1 if any check fails. |
| `portos secrets set <INSTANCE> <NAME>` | Stores a secret a plugin asks for (e.g. a Hue application key), read from stdin; never printed. The plugin's manifest must list the name in `permissions.secrets`; the instance reads it when it next starts. |
| `portos cloud status \| link \| unlink` | Port OS Cloud connection. `link` prints a code and a web address on stderr; open the address in any browser, sign in and enter the code. When you run it at a terminal on a desktop, it also opens the page in your default browser; `--no-browser` turns that off, and it never happens over SSH without a display or when stderr is redirected. The command waits for your approval, stores the link and prints the link state. `--no-wait` hands the link to the running daemon instead (the setup window's **Sign in**): it prints the daemon's answer at once (`state: "linking"`, `userCode`, `verificationUri`, `verificationUriComplete` and `expiresAt`), never opens a browser, and the daemon waits for your approval; `status` shows `linking`, then the link, or why it failed (`lastLinkError`). It needs a running daemon (exit code 4 without one). It works without a desktop, for example over SSH. If this computer is already linked it fails with exit code 7; run `unlink` first. `status` shows the stored link, without tokens, and when a daemon runs, its `connection` to the device gateway (`online`, `connecting`, `offline`, `disabled`, `refused` or `revoked`). Its `state` is `unlinked`, `linked-online` while a daemon's connection is online, or else `linked-offline`. `unlink` revokes the link at Port OS Cloud, then removes it and the events waiting for it. When Port OS Cloud cannot be reached, the link is still removed here and `revokedAtServer` is `false`; remove the computer on the Port OS website too. Local devices are never affected. The token service is set by `[device_client] auth_url` and `api_url`, the device gateway by `gateway_url`. |
| `portos cloud token --export` | Print this computer's Port OS access token alone, on one line, and nothing else (also with `--json`), to inject into something that must not hold the refresh token, such as the Skydive container on a VM (put it in a file read-only; never an argument or environment value). `--export` is required, so a token is never printed by accident. The token is refreshed first when it has under 10 minutes left (if Port OS Cloud cannot be reached and the stored token still has a minute, that one is printed). It needs no daemon, never prints the refresh token and fails with exit code 7 when the computer is not linked. The run that receives the token never refreshes it: when it expires, its calls fail as not signed in and the run ends with that exit code. |
| `portos cloud publish <instance>`, `portos cloud unpublish <instance>` | Share an instance's devices with Port OS Cloud, or stop sharing them, by setting `[cloud] publish` in its instance file. Comments and layout in the file are kept. A running daemon applies the change before the command returns. Remote commands also need `[device_client] enabled = true`. While a daemon or app-server is connected, a shared instance's device state is sent to Port OS Cloud on connect and on every change. |
| `portos service install`, `portos service uninstall` | Run `portos daemon` for this home as a per-user service, so it starts again after a crash and when you log in: a systemd user unit (`~/.config/systemd/user/portos.service`) on Linux, a LaunchAgent (`~/Library/LaunchAgents/com.portoperatingsystem.portos.plist`) on macOS, and a Task Scheduler logon task (`PortOS\daemon`, defined in `<home>\service\portos-task.xml`) on Windows that runs the daemon through `portosw.exe` without a console window. `--dry-run` prints the definition and the `systemctl`/`launchctl`/`schtasks` commands without changing anything. Stop a daemon you started in a terminal first (`install` fails with exit code 5 while one runs). On Linux, `loginctl enable-linger` keeps the user service running when you are logged out. `uninstall` stops the service and removes the definition; the home is kept. A Windows system service that runs without a login comes with the installer (M4). |
| `portos update [--from <dir> \| --url <url>]` | Update an archive install from a signed release: a directory holding `release.json`, its signature `release.json.sig` and the archives, or a release channel serving the same files (`--url`, or `[update] url` in `portos.toml`). From a channel, `release.json` and its signature are downloaded and verified first; only then is this platform's archive downloaded, beside the binary, and checked against its signed hash. The download is removed afterwards. The signature must verify against a key built into this binary; then the metadata must not have expired, must name a version no older than this one, and this platform's archive must match its signed SHA-256. Only then is the archive unpacked beside the binary and the binary swapped in; the previous one stays as `portos.old` (`portos.exe.old` on Windows), so `portos update --rollback` can put it back. A per-user service from `portos service install` is restarted; a daemon started in a terminal keeps the old version until you restart it. `--dry-run` verifies and says what would change; from a channel it verifies only the signed metadata and downloads no archive. The archive updater replaces `plugins/`, `wifedive`, `WIFEDIVE.md`, the tray on Windows and macOS, and any platform helper (`portosw.exe` on Windows or `portos-mac-backend` on Mac) together. Restart a running tray to load the updated menus. The updater keeps previous copies with an `.old` suffix. If any replacement fails, the updater restores the original files. Plugins already installed in the home are not changed: reinstall them with `portos plugin install --from <folder>/plugins/computer-use` to use the new version. Until then a home copy whose files differ from the new bundle is no longer [bundled](#plugin-signatures), and loads only with `allow_unsigned`. `--json` lists what was replaced besides the binary in `replaced`. Development builds have no release key and refuse to update unless `PORTOS_UPDATE_TEST_PUBLIC_KEY` names a test key. An install from the MSI, the macOS package, the Debian package or Homebrew is refused with exit code 8 (`UPDATE_MANAGED_INSTALL`): update it the way it was installed. |
| `portos update check [--url <url>]` | Download the channel's signed `release.json`, verify it like `portos update`, and say whether it is newer than this version. Changes nothing and downloads no archive. With `--json`: `{running, latest, updateAvailable, archive, channel, testTrust, managedBy}`; `managedBy` names the installer that owns this binary (`msi`, `pkg`, `deb`, `homebrew`), or is null for an archive install. An older release on the channel is reported, not refused. |
| `portos update --rollback` | Put back the binary the last update replaced (`portos.old`, or `portos.exe.old`) and keep this one in its place as `.old`, so running the restored binary's `--rollback` undoes it. The previous binary is the one this install ran before, so it is not verified again. The saved plugins, Wifedive CLI, guide, tray and platform helper are exchanged the same way (`replaced` in `--json`). Restarts a registered per-user service like an update. Exit code 7 when there is no previous binary, 8 for an installer's install. `--dry-run` says what it would do. |

`portos wifedive status` summarizes local latency for the current or last call. The JSON
`latency.stages` object has a sample count, `p50_us`, `p90_us`, `p95_us`, `p99_us`, and `max_us` (the
exact largest value) for each measured stage; a `calls.jsonl` entry written before `p90_us` and `p99_us`
were added reads them as 0. The human `status` lines show p50 / p90 / p99 / max, and the call-end log
line `skydive latency stages` gives the same four with the count for every stage measured.
`frame_capture_to_send` (every frame, from its capture mark to str0m accepting it), `frame_encode`
(every frame, encoder submission to output) and `frame_encoded_to_send` (every frame, encoder output to
str0m) cover all frames, not only the first frame after an action; `frame_arrival` (composition to the
pipeline taking the picture from capture) and `frame_arrived_to_encoder` (taken from capture to the
encoder submission: the wait for the send slot, plus scaling) cover every frame that carries a new
picture. After an action, `input_to_capture` (its last input to the composition of the first new picture
sent, whatever changed in it: the cursor or the avatar window count, so it can be shorter than the
app's own response) is the app's and Windows' part, and `frame_age_at_send` (that composition to str0m)
is ours. The app-specific change is in the recording's `e2e.visual_evidence` rows (`first_region_ns`,
next to `first_frame_ns` for any new composite). The worker refreshes the live snapshot about once a second. The
`latency.slowest` list ranks up to ten actions by time from transport receipt to the later of
the result write and visual feedback write, or by observed elapsed time for incomplete actions.
Each entry has a command kind, tick count, input step count, and `timings_us`. Missing samples
are omitted. The data contains no text, coordinates, identities, or screen images.

Wire timing uses the RTC receipt, decode and admission stamps. The scheduler orders messages
using the pump's forwarding stamp. Core timing distinguishes outbox backpressure, waiting on
an in-flight action, the input quiet period, and waiting on a `computer.sleep` command.
Executor timing separates native input, requested and observed pacing, and held-input work.
Annotation commands are answered on the tick after they are handed to the overlay, without
waiting for it to draw them. `overlay_present` measures from that hand-off to the overlay
presenting the drawing.
For a command that completes in the core, `decision_to_result` measures from the decision to
the result queue. Use `end_to_end` and `visual_end_to_end` for totals.

Result and video timing end when str0m accepts the write. Visual feedback uses the first
successfully written fresh frame captured after input. Inspect tracks the time a still was
selected separately from its source image timestamp. For an inspect, `capture_to_encoder`
starts when the lane selects the still. `frame_age_at_send` uses the original
capture time even when the lane reuses the image.
A `computer.inspect` succeeds only after str0m accepts that request’s H.264 keyframe with
SPS and PPS and the server then sends `computer.inspect.started`. Its timestamp must fall between
the command’s capture time and the current time, allowing 1 ms for rounding at either end.
Ordinary frame telemetry cannot complete the command. Capture retries an unusable still once,
even across encoder restarts, then resumes live video. If the write or a fresh start is missing
after 3 seconds, the model receives `failed` with `inspection_timeout`. The call stays open.
`inspect_settle` counts from the successful write to the tick that settles the still, at least
350 ms later. `latency.last_inspect_size` shows the last written still’s width and height in pixels.
The same pair appears as `inspect_size` on its slow-action entry, the `inspect_frame` trace event
and the recorded video’s `capture_mark` in `index.jsonl`.

Screen video is paced by when Windows composed each picture, not by a fixed timer. A changed
picture goes out once 1/`video_max_fps` has passed since the last frame; otherwise the newest
picture waits for that point. No two frames are closer than that (30 fps by default; the stream's
H.264 level is chosen for `video_max_fps`). With nothing changing, a frame still goes out every
1/`video_base_fps`, aligned just after a composite. For `video_hold_steady_ms` (default 100 ms)
after any injected input, steady frames are held, so the input's change finds the slot free and
goes out the moment it arrives once 1/`video_max_fps` has passed since the last frame; a held
steady frame goes out just after the first composite once the hold ends. With
`video_hold_early_changes` (default on), a change that cannot show a pending click or key press yet,
such as the pointer the server's move just before a click draws, is held too (at most
`video_hold_steady_ms`), so the click's result finds the slot free. With
`video_after_action_ms` set (default 0, off), the first picture composed within that long of an
input goes out without waiting for its change reading. `change_to_send` and `steady_to_send` measure from a sent frame's composition
time to str0m accepting it, split by why it went out (`after_action` frames count as changes,
`keyframe` frames as steady). Visual
feedback counts from the composition time of the first changed frame, not when the lane picked
it up. After a click or key press, a steady frame may wait one display refresh so it lands on the
picture expected to show the input (`video_predict_refreshes`). `latency.video` counts frames by
reason (`change_frames`, `steady_frames`, `postponed_frames`), predictions that landed on the
expected picture (`predictions_hit`, `predictions_missed`; any new composite resolves a prediction,
not only the app's change), and the receiver's video reports:
`nacks`, `plis`, `firs`, `packets_lost`, and `loss_per_mille`. A recording adds one
`e2e.prediction` row per predicted input, an `e2e.ice_rtt` row about once a second, an
`e2e.remote_candidate` row naming the selected remote address when it changes, and on each
`video.h264` row where its time went. `send_reason` and `postponed` say why it went out:
`change` (a changed picture, sent as it arrived or at the first slot the gap allowed),
`after_action` (an input's first picture, sent without waiting for its change reading),
`steady` (the steady cadence, a still screen or only the avatar), or `keyframe` (a steady slot that
carried a forced IDR, such as the receiver's PLI); absent for an inspect still. Older recordings
know only `change` and `steady`. `composed_mono_ns` is the picture's composition time
on the `capture_mark.mono_ns` clock: the vsync one display refresh before the present target Windows
stamps the picture with, never after the pipeline took it from capture (older recordings, whose
`e2e.action_stages` rows are `stages_version` 3 or lower, have the present target itself, about 12 ms after that at 60 Hz, so their
`composed_to_arrived_us` is negative). `composition_to_send_us` is written minus composed, signed,
and only on the first frame that carries a picture: a frame that re-sends an earlier picture is
marked `repeat: true` and has none, since its difference would be the picture's age. Several
consecutive `seq` with nearly the same `dt_ns` and falling `composition_to_send_us` are a send
backlog, each frame a new picture. `capture_to_send_us` (from the capture mark, never negative),
`capture_to_encoder_us` (for an inspect, from its selection), `encode_us` (submission to output),
`encoder_work_us` (accepted to output, when Media Foundation reports acceptance) and
`encoded_to_send_us` split the rest. On the first frame that carries a picture,
`composed_to_arrived_us` (composition to the pipeline taking it from capture, signed) and
`arrived_to_encoder_us` (taken from capture to the encoder submission) split `capture_to_encoder_us`
further; `arrived_to_encoder_us` is the send-slot wait (plus scaling). `portos wifedive timeline`
shows composition → send per `send_reason`, these splits for new pictures, and the send-slot wait
per `send_reason`, in a "Video pacing and network" table.

The character's own avatar window is captured and sent like any other window, but its redraws
are not counted as the screen changing. About four times a second the worker looks up where the
avatar's visible window is (the process the character names in `own_processes`), and the change
detector leaves out the tiles it covers, with a one-sample margin. A picture with no changed tile
outside the avatar's (only the avatar redrew, or the rest moved by less than a tile's threshold:
scaling and dithering noise, the cursor) goes out at the next steady slot as `send_reason`
`steady`, not `change`, and it neither ends a prediction (`video_predict_refreshes`) nor counts as
an action's visible effect. A picture waits for its change reading at most 2 ms after it arrived,
also when it arrives after the gap, so while the avatar is shown a frame can come up to 2 ms past
its steady slot; one sent before its reading arrives still counts as a change. An input's first
picture (within `video_after_action_ms`) does not wait: it goes out as it arrives, as
`after_action`, even when only the avatar redrew in it, and then takes the slot for 1/`video_max_fps`. While the avatar is hidden, minimized
or not found, nothing is left out. A recording's `e2e.frame_sample` rows give the number of
tiles left out as `masked`.

Capture recovery stalls start at the first due frame without fresh output accepted by
the transport queue. An immediately due inspect uses the start of its capture turn as its due
time. A reused or dropped frame leaves the stall running. The next accepted fresh frame or lane
shutdown ends it.

The status labels the estimates in `latency.estimates`. The ICE RTT estimate is sampled from
STUN on the selected ICE path carrying the data channel. Opus jitter comes from RTP/RTCP.
Speech estimates start at the last voiced microphone sample and use transport receipt order for
the first server event and ready command. They include network time. Encoder queue time ends
when the successful Media Foundation submission starts. The time from submission to output is
an encoder-work estimate that includes buffering inside Media Foundation.

**Response latency.** For each voice or typed request, status groups actions by kind.
The three rows measure the request to the first actionable command batch, each command’s
ready batch to its first visible effect, and the request to that effect. Voice starts at
the estimated end of the last voiced 10 ms window (RMS at least 0.015), confirmed after
240 ms of silence. Typed timing starts when the RTC thread successfully writes the text.
Receipts, previews, spoken summaries and controls such as stop do not start the
decision timer. Inspect can start it even though inspect has no visual response.
When requests overlap, the collector uses acceptance or spoken-task receipts to
identify the unanswered request. If several batches arrive in one tick, it checks
unclear matches again in admission order, using each original receipt time.
It reports `ambiguous_turn` if the match remains unclear.

The decision time includes network travel. Visible time uses the first qualifying fresh
source capture after accepted input, before encoding. Scroll starts at the first accepted
wheel step. Click starts at the button press. An explicit `computer.release` counts
accepted key or button releases toward input timing. Automatic cleanup is excluded.
Desktop pixel attribution is an estimate.
The detector looks for a change of at least 24 luma levels in four of 32 samples in the
click tile or across at least three tiles spanning multiple rows for scrolling. It ignores
recently moving tiles and excludes ordinary changes for 100 ms after local ink or review
effects. While the test scene is armed, only the exact response marker transition counts.
The tiles under the character's avatar window are left out (see video pacing above).
The detector reads the whole display reduced to 64 × 32 luma samples, one per 30 × 34 pixels
on a 1920 × 1080 display, so it cannot see small UI changes: a button's hover or pressed state, a
checkbox, a caret or a few characters of text rarely move four samples by 24 levels. Most clicks
therefore show no app-specific change (`e2e.visual_evidence` with no `first_region_ns`), and
their visible time is the first new composite after the input, whatever changed in it.

For later actions, add the command offset between the first and current ready batches
to the first two intervals to explain the total. Read the overall percentile directly.
Each group shows measured and eligible counts. Check exclusions and dropped observations
before comparing calls. An interruption preserves completed outcomes even when the
result arrives later in the same tick. Only captures before the interruption can
supply evidence, even if the GPU reports them later. The collector still waits for
speech-end confirmation and pending action results until the 30-second observation
window expires or the call ends. This preserves decision timing for interrupted voice
commands. If two successful actions could explain the same change, both report
`ambiguous_change` and omit visual timings. A change after a later click or scroll that could
explain the same pixels, or a response marker after any later click or scroll, belongs to the
later action: an earlier action with no change before that input reports `superseded`. A fresh baseline between a capture gap and input
restores visual timing. If a missing observation could have shown the first change,
the visual intervals are unavailable (`dropped`).
The optional JSON object `latency.e2e` also gives decision-to-input and
input-to-visible times. The
[offline replay recipe](../development/TESTING.md#wifedive-response-latency) verifies
the saved outcomes using the same measurements. These local observations never enter
the call protocol. The client warning threshold still excludes server reasoning time.

By default, an action that exceeds 250 ms can produce one local daemon warning, even if its
result write or visual feedback is still outstanding. The warning names the stage still
pending and includes completed executor timings when available, including while the core
waits for result queue space. The result-to-str0m stage starts after the transport queue accepts
the result. A qualifying frame write clears the visual wait even while the completion trace is
pending. The worker emits at most one warning per second per call and counts suppressed warnings.
`latency.dropped_observations` counts dropped diagnostic observations, and `latency.omitted_actions`
counts lost correlations.
Set `slow_action_threshold_ms` under the instance's `config` to a whole number from 0 to
600000. Set it to `0` to turn off the warnings.

### Hosted droid visits

The [headless droid runner](../../docker/droid-runner/README.md) can use
`GROK_VOICE` for audio or `GROK_AGENT` for a visit with camera access.
The service supplies the credentials and device permissions for a visit.
Signing into the local tray does not grant the runner access. If the host
sends `SIGTERM`, all shutdown steps share the deadline set by the first
signal. The runner stops the device and reserves time for its final report.

### Call performance

`portos wifedive status --json` also gives `perf` for the current or last call: how much the agent
did and how fast it reacted, counted from the same rows as `latency.e2e`.

- `elapsedMs`: time since the call started, as far as the latency thread has seen.
- `clicks` and `actions`: clicks, and desktop actions of any kind, whose input landed.
- `clicksPerMin` and `actionsPerMin`: the same over the last 60 seconds.
- `reactionMs`: the median reaction over the last 20 actions that have one, or `null` until one
  does, as `{median, agent, us, samples}` in milliseconds. A reaction runs from the newest visible
  change before the agent's command reached us to the input that command landed. `us` is ours, from
  the command received to the input landed, and `agent` the rest: the frame reaching the agent, its
  decision and the command reaching us. An action with no visible change since the last one has no
  reaction.
- `call`: the whole call. `clicksPerSec` (two decimals) and `clicksPerMin` are clicks over the
  call's elapsed time, `null` before the first action. `reactionMs` is the mean over every reaction,
  as `{mean, agent, us, samples}`.
- `windows`: the sizes used, `{rateSeconds: 60, reactionActions: 20}`.

With **Show performance stats** on (the instance's
[`performance_stats`](../reference/config.md#wifedive-plugin-settings-config)), the route also
publishes `perf` on `portos events --type attributes` about once a second while a call is open, and
the droid shows the whole-call figures on a card under the character. The card is part of the
droid's window, which screen capture leaves out (`WDA_EXCLUDEFROMCAPTURE`), so the agent never sees
it.

### Encoder setup

`portos wifedive status --json` gives `media.setup` for the current or last call: what the screen
video's pipeline asked of Windows and what took effect. Each `calls.jsonl` record has the same
object, and the daemon's log names it once when a call builds or rebuilds its encoder, and again
when the call ends.

- `context` and `inspect`: the live video's encoder and the inspect stills' encoder, each as
  `name` (the Media Foundation encoder, such as `NVIDIA H.264 Encoder MFT` or
  `Microsoft H.264 software encoder`), `hardware`, `accepted` and `refused` (the encoder settings it
  took and turned down: `rate_control_cbr`, `mean_bitrate`, `low_latency`, `gop_size`,
  `no_b_frames`, `quality_vs_speed`; a refused one keeps the encoder's default), `mmcssEvents` (its
  output is handled on Windows's "Games" multimedia work queue) and `mmcssThreads` (the encoder's
  own threads joined that class). `null` before the call has built its pipeline, or for a call to a
  test `endpoint`.
- `gpuPriority`: the GPU priority asked for the device that captures, scales and encodes
  ([`video_gpu_priority`](../reference/config.md#wifedive-plugin-settings-config)), as `asked`,
  `effective` (what the device reports afterwards, or `null`) and `refused`.
- `capture`: how the display is captured, as `asked`
  ([`video_capture`](../reference/config.md#wifedive-plugin-settings-config): `duplication` or
  `graphics_capture`), `used` and `fallback`: `null`, or why Desktop Duplication could not start and
  the call uses Graphics Capture instead: the step that failed and, for a Windows call, its
  `HRESULT` (such as `the duplicated display is rotated`,
  `the display is not on the capture device's adapter`,
  `duplicate the display (access denied), HRESULT 0x80070005` or `no picture from display capture`).
  During a call, Desktop Duplication that Windows suspends (an administrator prompt or
  a display mode change) is made again once Windows allows it; any other failure that lasts more
  than about 3 seconds restarts the screen capture, which finds the display again and tries Desktop
  Duplication first.
- `thread`: the media lane's thread, `aboveNormal` (raised above normal priority) and
  `unthrottled` (opted out of Windows's power throttling, EcoQoS).

The speed setting is
[`encoder_quality_vs_speed`](../reference/config.md#wifedive-plugin-settings-config) (default
`0`, the fastest encode). The [encode bench](../development/TESTING.md#encode-bench) measures these
settings on this computer's encoder without a call.

A `<TARGET>` may be a route ID, `instance/native-id`, a native ID, or an exact display name. If a name matches more than one device, the command fails with exit code 7 and lists the candidates.

A `<MESSAGE>` may carry a version, e.g. `turn-off@1.0`.

Global options work with every command:

| Option | Meaning |
|---|---|
| `--home <DIR>` | Use this home instead of the default. |
| `--no-ephemeral` | Fail instead of starting a temporary runtime. |
| `--json` | Print machine-readable JSON on stdout. |

`portos -V` prints the version (`portos 0.8.2`); `portos --version` adds the build it came from:
`portos 0.8.2 (3b84efb+dirty, built 2026-12-19 08:24 UTC)`, the short commit (`+dirty` when tracked
files had uncommitted changes, `unknown` for a build without git, such as one from a source tarball)
and the build time in UTC (`SOURCE_DATE_EPOCH` when that was set). Scripts that want the version
alone read `-V`, as the packaging scripts do. A build records the stamp again when the commit changes
or the crate's own files change, and on every build when `PORTOS_BUILD_ID` is set, as the release
workflow sets it.

Wifedive accepts zero-padded F-key names such as `fn+f00000000000000001`. Ink points use the same
format whether the server sends commas and coordinates literally or as JSON escapes. A malformed
point in a ready ink command fails that command as `invalid_command`.

### Wifedive Spotlight

During a Windows call, the agent can use Spotlight (`spotlight` or `cmd+space`) to find an app.
A small search box on the shared display shows its query. The agent can type, paste text or use
Backspace there. These edits go only to the box. Wifedive does not use Windows Search.

On Enter, Wifedive looks for a window on the granted display. It compares the process name and
window title without regard to case, preferring a prefix over a match elsewhere. The most recently
observed foreground window wins a tie. This order is approximate. Wifedive samples the foreground
every 250 ms and again on Enter, so it can miss brief activations. Windows without a recorded
activation keep their front-to-back order.

Wifedive checks that a matching window is restored and in front. It refuses Port OS and elevated
windows. Only when no window matches does the computer-use engine look up an installed app by name.
If the search, focus or launch fails, the box shows **No results** for one second and Enter reports
`failed` with code `execution_failed` to the agent. The log records the error type and reason without
the query or title. If the outcome is unknown, check the screen before trying again.

Escape, your own input, a pointer command, another hotkey or ten seconds of inactivity cancels the
query. A new command batch also cancels it unless it starts with `text` or `press`.

### Wifedive annotations

During a Windows Wifedive call, the agent's ink appears on a click-through overlay over the granted
display. The overlay keeps your current app in focus and is visible in the model's screen capture.
Ink drawn in about the same place is one drawing: the lines of a note, the strokes of a handwritten
word, an underline and the text it underlines. Ink within one and a half lines of a drawing joins it
(a line is a label's height or a stroke's smaller side, at least a default label's and at most four),
ink further away starts a new drawing, and ink that reaches two drawings joins them into one. A label
written over an earlier label (their overlap covers at least half of the smaller one) replaces it, as
on a whiteboard; strokes on text, such as an underline, a strike-through, a circle or a highlight,
keep it, and a label written over a stroke keeps the stroke.
A label writes itself in from left to right, line by line, in at most about 0.7 s, and its background
is a rounded box that grows with the text. With **Show animations in Windows** off (Settings,
Accessibility, Visual effects) labels appear at once.
Hover over a drawing (its strokes, labels or pasted images, within their box) to show a small round **×**
at the drawing's top-right corner. Clicking it removes that whole drawing and leaves the app underneath
alone; the rest of the overlay stays click-through. Where drawings overlap, the one whose ink is under
the pointer wins, else the smaller one. Strokes are drawn as smooth curves through the agent's points
(sharp turns stay corners), and a line drawn in several commands, such as `bg down` and its `move`s
or a held pen, is one even colour where the commands meet. The end of the call, however it ends,
clears all ink. A signed first coordinate such as `+5,-2`
moves from that tool's previous point. A pen or eraser held with `hold` joins subsequent strokes
until `lift`, even with absolute coordinates. The agent can use `@speed` to animate strokes.
Points outside the picture are skipped and counted.

With `bg on`, each new label keeps the active background color until the label is erased or closed.
`bg off` leaves existing labels unchanged. Copy and cut require a selection. Paste requires a previous
copy or cut. Missing either prerequisite returns `execution_failed` and the call continues.
Clearing annotations removes the ink, angle pointer, selection and overlay clipboard.

When the server sends a review, the overlay shows **About to: <action>**, **Press Tab to go ahead now**,
a countdown bar and a mark at the requested point. The review is visible in the screen capture.
Press **Tab** alone to continue now, or wait for the countdown to finish. A press applies only to
the card you see. If a replacement is pending, wait for it to appear and press Tab again.
**Windows also sends Tab to the foreground app**, so keyboard focus may move. Other keys, modified
Tab, clicks and mouse movement interrupt the current batch. For example, if automation is holding
Shift, pressing Tab counts as Shift+Tab and cannot continue the review. Clearing annotations leaves
the review up.

Wifedive advertises `["confirm","hangup"]`. A review sends no clicks or keystrokes. It closes
with `output.review` set to `continued` for Tab or `elapsed` for expiry. A replacement review or
`computer.confirm.cancel` closes the old review with `interrupted` and `review_cancelled`, without
output. The cancel command succeeds even when no card is open.

Every call ending removes ink, review cards and the Spotlight box before capture stops.
Ink clears when capture detects a display change. New drawings require a valid transform for the
granted display. A drawing that is still being presented when its display changes fails. Locking
the computer or putting it to sleep rejects pending drawings and removes the ink before requesting
the call to end. If rendering stalls, the watch destroys the window through its own message loop.
After Windows confirms destruction, call cleanup stops capture and publishes the final call status
even if the presenter is still blocked. If Windows cannot confirm destruction, the worker exits
to remove the window. The host reports [`SKYDIVE_OVERLAY_TEARDOWN_FAILED`](../reference/errors.md#skydive_overlay_teardown_failed)
while that worker is unavailable (exit 1). A command that may already have reached the worker
keeps the same reason and exits 6 (`OUTCOME_UNKNOWN`). The host reports this reason as soon as it
reads the worker's exit status, even if the daemon is still writing call history. The daemon waits
for that write to finish before restarting the worker.
Windows must be able to open the overlay before the call starts (exit 1, [`OVERLAY_UNAVAILABLE`](../reference/errors.md#overlay_unavailable)).
If Windows cannot present an annotation during a call, the agent receives `execution_failed`.

### Recording a Wifedive call

Run `portos wifedive start --record` to record one call. Use `portos wifedive say --record "…"` to
record a call started by that command. Set `record = true` in the Wifedive instance configuration
(**Record calls on this computer** in Droid settings) to record every new call. A new install starts
with it off, and so does an instance without the setting; an existing instance keeps what it has.

`portos wifedive status` shows the recording path and `portos wifedive stop` prints it after the
files are finalized. Recordings stay on this computer in
`<instance data dir>/recordings/<UTC timestamp>/` and include screen video, microphone audio,
server audio, typed text and any spoken transcripts exchanged on the call. Protocol tokens,
headers and session, account, device and history identifiers are redacted, including in encoded
wire payloads and reconstructed history and memory. Unsupported or malformed encoded payloads
retain metadata. The first row (`signalling`) says which build made the recording: `data.client`
is `{version, sha, dirty, built_unix, built_utc}`, the stamp `portos --version` shows (older recordings
have none). Media is recorded after the transport accepts the write. The recording stops at
2 GiB or on a file error and the call continues. Status reports the reason and any entries dropped
because the recording queue filled.

Recording and the trace stay off the call's path: the call's threads only hand each packet to a
bounded queue, sharing the frame and samples being sent rather than copying them, and drop and count
an entry rather than wait when the queue is full. A writer thread does the rest. It writes the files
in batches, about once a second and when the call ends, so while a call is recording its files can
be up to a second behind. A write error drops the batch being written and stops the recording at
the previous batch.

To see where time went in a recorded call, choose **Call timings…** in the tray menu (or **Call
timings** under Data / History in Droid settings), or run `portos wifedive timeline <recording dir>`
and open the `timeline.html` it prints. The Call timings window lists the recorded calls, newest
first, with when each started (local time), its length, its number of actions and the build that
recorded it (`unknown` for older recordings); a call still being recorded says so and is not read.
For the selected call it shows, per action kind, the response cycle by owner (Us, App / OS, Network,
Server (agent), with how much of the server's part was server-requested sleep) and our own time by
stage, each as a thin stacked bar of averages with a legend and a table of n, avg, p50, p90, p99
and max. **Open full timeline** opens that call's timeline page in the browser. Every number comes
from `portos wifedive timeline --json --out <page>`, which the tray runs off its event loop, one
recording at a time, the selected one first, and stops after a minute. Nothing is written beside a
recording: the page and the numbers go to the tray's cache folder (`tray-timings` under the home's
cache folder, one folder per recording), kept while the recording's `index.jsonl` keeps its size
and time, so they are reused after a restart. A recording's cached files go when the recording is
gone, and **Delete my data** removes them all. A call whose timings could not be worked out shows a
short message and its reason (such as `WIFEDIVE_RECORDING_UNREADABLE`), never a path, with
**Try again**. The window shows numbers and field names only, never what was said or shown; see
[Timing rows](../development/TESTING.md#timing-rows) for the rows it draws.

For a diagnostic trace, set `trace = true`. It keeps the last 10 files under the instance's
`traces/` directory with protocol event types, redacted correlations, statuses, sizes and timings.
It excludes conversation text and media.

#### Record a piano call and a barge-in call

Use your Windows dev home and follow [Record a live call](../development/TESTING.md#record-a-live-call)
to install the worker and start the daemon. Open the Golden Piano fixture and put the browser in
full-screen mode at 100% browser zoom on your granted display.
In a second Windows PowerShell 5.1 window, start the piano call and send the prompt used by the piano
golden. Keep the piano focused while the agent plays. Once it finishes, stop the call.

```powershell
$H = Join-Path $env:USERPROFILE 'wifedive-dev-home'
Start-Process -FilePath (Resolve-Path .\crates\portos-skydive\tests\fixtures\piano.html).Path
.\target\debug\portos.exe --home $H wifedive start --record
.\target\debug\portos.exe --home $H wifedive say 'Play a short tune on the piano, for example C E G C, using the letter keys or clicking the piano keys.'
.\target\debug\portos.exe --home $H wifedive status
$null = Read-Host 'Press Enter after the tune finishes'
.\target\debug\portos.exe --home $H wifedive stop
```

For the barge-in call, leave the piano open. Send the request, then move the mouse while the
agent is holding a piano key. Stop once the agent has been interrupted and released the key.

```powershell
.\target\debug\portos.exe --home $H wifedive start --record
.\target\debug\portos.exe --home $H wifedive say 'Play a slow tune on the piano with the letter keys. Hold each key down for about a second before releasing it.'
$null = Read-Host 'Move the mouse during a held piano key, then press Enter after it releases'
.\target\debug\portos.exe --home $H wifedive status
.\target\debug\portos.exe --home $H wifedive stop
```

Each stop prints the finalized folder under `<instance data dir>/recordings/<UTC timestamp>/`.
Copy the two folders into a private directory outside the checkout. Name them `piano` and
`barge-in`, or add suffixes such as `piano-2` and `barge-in-2` for additional runs.

```powershell
$replay = Join-Path $env:LOCALAPPDATA 'PortOS\recording-replay'
New-Item -ItemType Directory -Path $replay -Force | Out-Null
Copy-Item -LiteralPath '<piano path printed by stop>' -Destination (Join-Path $replay 'piano') -Recurse
Copy-Item -LiteralPath '<barge-in path printed by stop>' -Destination (Join-Path $replay 'barge-in') -Recurse
$env:PORTOS_SKYDIVE_REPLAY_DIR = $replay
cargo build --workspace; if ($?) { cargo test -p portos-skydive --all-features --test recording replay_local_recordings }
Remove-Item Env:PORTOS_SKYDIVE_REPLAY_DIR
```

The replay uses a fake desktop and media fixtures. Piano uses the golden's prompt, notes, error
and latency checks, from the [private goldens](../development/TESTING.md#skydive-goldens); without
them the piano replay runs but its checks are not scored. Replay maps clicks to piano keys using the recorded display bounds and DPI.
Make a fresh piano recording if the index predates display geometry. Barge-in
uses the recorded `user_input` result's time to replay a fake mouse
move, then checks that the executor reports an interrupt and releases held input during the call.
Keep owner recordings outside version control. A test-scene recording requires an explicit
`--strip-mic` export before it can be committed. This checkout has no such exporter, so keep
test-scene recordings local too.

### Wifedive keyboard shortcut

Enable the shortcut in Droid settings or set [`hotkey = "ctrl+alt+w"`](../reference/config.md#wifedive-plugin-settings-config) in the Wifedive instance. The shortcut is off by default. Wifedive reserves plain **Tab** for reviews. Choosing it as the call shortcut returns [`HOTKEY_INVALID`](../reference/errors.md#hotkey_invalid) and leaves the settings unchanged. Use another chord such as `shift+f9`, or enter `off` or an empty string to disable it. `true` selects Ctrl+Alt+W and `false` disables the shortcut.

While the Windows droid window is open with `voice = "wifedive"`, the shortcut presses **Talk** or **End call**. `portos --json wifedive status` reports the saved choice in `settings.hotkey` and the Windows result in `hotkeyRegistration` once the droid reports it. The result is `registered`, `taken`, or `native_failure`. A refusal includes a typed `hotkeyError` with the Windows error code. Droid Settings refreshes activation while the saved shortcut is enabled and the Settings window is open.

### Forget Wifedive history

End the call and choose **Droid settings → Screen and microphone → Forget history** beside **Record calls**. Confirm to erase the saved tasks, notes and conversation history, including older and unreadable store copies. The next call starts with an empty store and a new history ID. Recordings, traces, reports, logs, the recent call list shown by `portos wifedive history`, statistics, settings and the display grant stay in place. This cannot recall data already sent.

With the daemon running, use `portos wifedive forget-history --yes`. Add `--json` for the list of removed categories in `removed`. Without `--yes` the command exits 2 with [`SKYDIVE_DELETE_CONFIRM_REQUIRED`](../reference/errors.md#skydive_delete_confirm_required). During a call it exits 1 with [`SKYDIVE_BUSY`](../reference/errors.md#skydive_busy). Exit 6 means the outcome is uncertain. Check the store before trying again.

Wifedive keeps its saved history as the server's updates leave it, and offers it unchanged at the start of each call. Cleanup follows the reference client and runs inside each server update: it drops `observation`, `image_header` and `system_prompt` items, items whose `expires_at` has passed, and user and assistant text older than 30 days, but never an item a file cites. Tasks are never removed. [`task_retention_days` and `done_tasks_max`](../reference/config.md#wifedive-plugin-settings-config) are still accepted so saved settings stay valid, but they no longer do anything.

### Delete local Wifedive data

End the call, then open **Droid settings → Screen and microphone → Delete my data**. Review the warning and confirm. The result lists the data removed from this computer. Cancel leaves everything in place.

Deletion clears saved tasks, notes and history (including previous and unreadable copies), traces, reports, **all recordings including screen, audio and text**, call and crash history, and the **See what is sent** event list. It removes the instance's log entries from the daemon and app-server logs, including rotated files, interrupted writes and the droid's Wifedive call diagnostics. Other droid logs stay in place. Queued statistics are discarded. An existing statistics ID is replaced with a new random ID when statistics are allowed and removed when they are off. This does not recall anything already sent.

From Droid settings, the tray also removes its Call timings cache (the timeline pages and numbers it worked out from the recordings).

The display grant, other settings, held-input ledger, protected window list and shared ChatGPT sign-in stay in place.

Run `portos wifedive delete-data --yes` only after reviewing what will be deleted. The command requires a running daemon. Without `--yes` it refuses with [`SKYDIVE_DELETE_CONFIRM_REQUIRED`](../reference/errors.md#skydive_delete_confirm_required) and exit 2. With `--yes` it deletes immediately. Use `portos --json wifedive delete-data --yes` for the list in `removed`. Direct [local API](../reference/local-api.md) calls require `{"confirm":true}` in the body. During a call, [`SKYDIVE_BUSY`](../reference/errors.md#skydive_busy) exits 1 with “End the call first”. If deletion cannot be confirmed, exit 6 means some data may already be gone. Check before retrying. [Deletion errors](../reference/errors.md#skydive_delete_incomplete)

### Usage statistics

Setup saves usage statistics choices in the order it accepts them. When you reopen Setup, the window reads the current choice after any accepted saves finish. If the settings queue is full, Setup shows **Wifedive setup is busy** and you can try again. Quitting the tray cancels its active settings command and drops waiting changes. If you quit during a save, reopen Setup to check whether it took effect.

Wifedive's usage statistics are anonymous counts that help fix what goes wrong: which setup steps were finished, how long sessions lasted, error codes, and which kinds of tools were used. Never your screen, voice, text or notes. They are on unless you turn them off: in the setup window, in Settings, with `portos wifedive analytics off`, or by setting `DO_NOT_TRACK=1` or `WIFEDIVE_NO_ANALYTICS=1` (for the daemon, and for `portos wifedive` commands run in that shell), which turn them off whatever the setting says. An administrator can install with them off: `msiexec /i portos-wifedive.msi ANALYTICS=0` (until they are turned on in Settings or with `portos wifedive analytics on`). Only our release builds send them; a build from source has no sender and no address to send to, and `portos wifedive analytics` and Settings say so.

The wifedive worker sends them to Google Analytics 4 (`https://www.google-analytics.com/mp/collect`, the Measurement Protocol, with `non_personalized_ads` on every request), from its own thread: at most 64 events waiting, at most one request a minute of at most 25 events, and one as it stops, which must be sent within a second of the stop (the HTTP client's start included) or is not sent at all, and is not tried again. That one request carries at most 25 events for one client id: what else waits then (more events, or an install or update ping, which always goes alone) is dropped. Any other failed request is tried once more, then dropped. A redirect is never followed. Nothing is sent from the moment a call is asked for until it ends: a request under way then is given up at once, its connection closed, and, since it may have reached Google, counts as a failed try (it is tried once more after the call, at the pace). Turning statistics off, or stopping, gives up a request under way the same way, and statistics never delay or fail anything else. The instance stopping during a call ends that call's statistics with `reason` `user`. Usage events go with a random client id made the first time (`analytics-id.json` in the instance's data directory), deleted when you turn statistics off and made afresh if you turn them on again. The install and update pings each go with a new random id that is not kept, so they cannot be linked to each other or to you. Every event carries `app_version`, `os_build` (Windows' build number, such as `26100`), `arch` and `channel` (`release` or `prerelease`). Times and counts are sent as buckets, never exact: times as `none` (it did not happen), `<1s`, `1-3s`, `3-10s`, `10-30s`, `30-60s`, `1-3m`, `3-10m`, `10-30m` or `30m+`; counts as `0`, `1`, `2-5`, `6-10`, `11-25`, `26-50`, `51-100` or `101+`.

| Event | When | Parameters |
|---|---|---|
| `wd_install` | the tray's first start after a fresh install, or, when the wifedive instance was not ready then, once it is (the tray tries again every 2 seconds for half an hour, then at its next start) | none |
| `wd_update` | the tray's first start after an update | `from_version` (`major.minor.patch`) |
| `wd_setup_step` | a setup step finished or left (steps 4 to 7 of the setup window; each once on a computer, however often setup is opened) | `step` (1 to 7), `outcome` (`done`, `skipped`, `failed`, `quit`), `error_code` |
| `wd_setup_complete` | the first call that opened (the practice call) ended | `duration_bucket` |
| `wd_session_start` | a call opened and is listening | `trigger` (`click`, `wake_word` or `cli` in this version; `talk` and `hotkey` are not sent yet: a Talk press is sent as `click`), `input` (`voice`; `text` for a call `say` started) |
| `wd_session_end` | the call ended | `reason` (`user`, `hangup`, `server`, `error`), `error_code`, `duration_bucket`, `commands_bucket`, `interrupts_bucket` (times your own mouse or keyboard interrupted the agent), `talk_to_listening_bucket`, `first_audio_bucket` |
| `wd_tools` | with `wd_session_end` | one count bucket for each kind of tool: `pointer`, `keyboard`, `text`, `scroll`, `drag`, `ink`, `inspect`, `review`, `spotlight`, `sleep`, `memory` |
| `wd_error` | an error card's reason (a call that could not start, or ended with one) | `error_code` only |
| `wd_feature` | a menu item was used | `name` (`screen` or `tasks_and_notes`). Opening Tasks and notes counts once. Further pages and HTTP `HEAD` requests do not count. No task or note content is sent. |

An `error_code` is one of the typed reasons in the [error reference](../reference/errors.md), or `OTHER`. The parameters are a closed set: there is nowhere to put a window title, an app name, what you typed or said, a file name, your account, a session id or a token, and none is sent. `portos wifedive analytics` shows the stored client id and the last 100 events exactly as sent (they are kept in `analytics-sent.jsonl` in the instance's data directory), and so does Settings' **See what is sent**.

### Try wifedive from a build

To try the same single MSI used for releases, run this from the repository root in Windows PowerShell 5.1 or PowerShell 7. Install Python and WiX 4 or later, and run `git lfs pull` to get the bundled characters first.

```powershell
cargo build --workspace; if ($?) { powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\wifedive-dev.ps1 -Msi }
```

The script packages the debug build, the pinned Codex and the bundled Wifedive worker in an unsigned MSI under `target\wifedive-dev-msi` (or under `CARGO_TARGET_DIR`). The release packager fetches and verifies Codex from GitHub when it is missing from the cache. The script installs per user without elevation and opens tray setup. This uses the normal Port OS installation and home and may replace a same-version or older installation. A fresh home allows unsigned plugins by default. Finish setup and grant a display in **Your screen**. Then click the droid or **Talk**. To remove the installation, run the uninstall command printed by the script, substituting your MSI path in this example. Uninstall keeps the Port OS home.

```powershell
msiexec.exe /x "C:\path\to\portos-wifedive-0.7.0-windows-x64.msi"
```

A rebuilt Wifedive worker needs a new plugin version if the same version is already installed with different files.

To use a separate development home after building, run `powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\wifedive-dev.ps1` without `-Msi`. The script stages the built plugins, enables unsigned plugins in that home, creates the `agent` and `wifedive` instances and sets the droid to `voice = "wifedive"`.

The trust edit accepts quoted and escaped TOML keys and preserves the rest of `portos.toml`, including comments and Windows line endings. It validates the updated home and restores the original file if validation fails. A concurrent trust edit in the same home waits for validation and any rollback to finish.

The default home is `$env:USERPROFILE\wifedive-dev-home`. Pass `-Home <dir>` to use a new or empty directory, `-Profile release` after a release build, or `-NoLaunch` to skip the tray. The script rejects the default Port OS home and `PORTOS_HOME`, along with any directory that contains or sits inside either home. Rerun the script to pick up rebuilt plugins. If a running worker is using a release you rebuilt, quit the tray and run `portos --home <dev home> stop` before rerunning. To start over, quit the tray and stop the daemon, then pass `-Reset`. It deletes and recreates a home the script marked, including its local settings and sign-in data.

Source builds use Codex from `PATH` unless the droid has a configured `codex_path`. A fresh development home starts without a display grant. From the tray setup window, finish setup and grant the display in **Your screen**. Then click the droid or **Talk**, or run `portos --home <dev home> wifedive say "..."` with the built `portos`.

## Exit codes

| Code | Meaning | What to do |
|---|---|---|
| 0 | Success | |
| 1 | Failure | Read the message on stderr. |
| 2 | Usage error or invalid parameters | Check the command with `--help`. |
| 3 | Configuration is invalid | Run `portos config validate`; each issue names its file. |
| 4 | `--no-ephemeral` was given and no daemon is running | Start `portos daemon`. |
| 5 | Another runtime owns the home (or a daemon is already running) | Use the running daemon, or stop it first. |
| 6 | The command was sent but its outcome is unknown | The device may have acted. Check its state before retrying. |
| 7 | No device matched the target, or the name matched several, or the device's state conflicts with the command (`CONFLICT`, such as pausing with nothing playing); or `portos cloud link` on a computer that is already linked; or `portos update` found no release, or no archive for this platform (on a channel: HTTP 404) | Use `portos devices list` and pass a route ID; to link again, run `portos cloud unlink` first. |
| 8 | Policy refused the command, `portos update` refused a release it could not verify or an install an installer owns, or a Wifedive call was refused because this account can't use Skydive | See [Policy](#policy), the `UPDATE_*` reasons in the [error reference](../reference/errors.md#updates) and [`SKYDIVE_NO_ACCESS`](../reference/errors.md#skydive_no_access). |
| 69 | A Grok profile lacks its selected credential or a required program is missing: `portos agent setup` or `portos agent doctor` did not find a Codex that runs | Run `portos agent setup` from an installed Port OS (its agent plugin ships Codex), or pass `--codex <FILE>`, then run `portos agent setup` again. See [the droid](agent-avatar.md). |

The local API, `portos app-server` and plugins return the underlying typed error. The [error reference](../reference/errors.md) explains each `data.type` and `data.reason`, and what to do about it.

Code 6 matters for anything with side effects. It means the worker stopped or the request timed out after the message was delivered. Retrying blindly could act twice.

For programs that run `portos`: with `PORTOS_ERROR_FORMAT=json` in its environment, a failure also prints one JSON line on stderr after the `error: ...` line, which is unchanged: `{"error": {"code": ..., "type": ..., "reason": ..., "status": ..., "message": ...}, "exit": N}`, with the typed error's `data.type`, `data.reason` and `data.status` where it has them (a field it does not have is left out). Match on `reason`, not on the words. The droid runs `portos wifedive` this way to choose the card it shows. Without the variable, nothing changes.

## Policy

Commands from the CLI run with **local** permissions. Two settings in `portos.toml` gate the computer-use plugin:

```toml
[desktop]
enabled = true
remote_control = false        # allow Port OS Cloud to control this computer (M3)

[mcp]
allow_computer_use = false    # offer computer use to local MCP clients
```

MCP clients are refused computer use (exit code 8, or an MCP tool error) until `allow_computer_use = true`. The computer-use plugin also has its own allowlist. With an empty `allowed_apps`, every session is refused with `CONSENT_REQUIRED`; `allowed_apps = ["*"]` allows every application. See [the computer-use contract](../computer-use-contract.md) for the full rules.

The plugin's `computer-use` messages are:
- **Sessions:** `start-session` and `end-session`.
- **Windows:** `list-windows` (every allowed window, the one in front first), `focus-window` (`windowId`) and `observe` (`windowId`, or the allowed window in front). `observe` answers with an `observation`: the picture, its size, the window and an `observationId`.
- **Opening:** `open` starts an installed application by the name a person would use (`app`, such as `chrome`, `notepad` or, on Windows, a Start menu app such as `Settings`), a web page in the default browser (`url`, `http://` or `https://` only), or a page in a named browser (both). The application it finds, the default browser included, must be allowed; otherwise it is refused with [`TARGET_NOT_ALLOWED`](../reference/errors.md#target_not_allowed), and one that is not installed with [`UNKNOWN_APPLICATION`](../reference/errors.md#unknown_application) (exit code 7). It never takes a path, a command line or another kind of link. The droid uses it for "open Chrome" and "open YouTube in Chrome".
- **Input:** `perform-actions` does a list of up to 50 mouse and keyboard `actions`, in order, in the window of an `observationId`: `MOVE`, `CLICK`, `BUTTON_DOWN`, `BUTTON_UP`, `DRAG`, `SCROLL`, `KEY_PRESS`, `KEY_DOWN`, `KEY_UP`, `TYPE_TEXT` and `WAIT`. See [the actions](../how-it-works/computer-use.md#the-actions).
- **Stopping:** `stop-actions` ends the list that is running, and `end-session` the whole session. Neither waits behind the list it stops. The person's own mouse or keyboard ends a list too.

For example, click into a field, type and press Enter, and get the window back once it stops changing:

```sh
portos devices control computer computer-use perform-actions --body '{
  "sessionId": "s1a2b3c", "observationId": "o1", "observeAfter": {},
  "actions": [
    {"type": "CLICK", "position": {"x": 320, "y": 48}},
    {"type": "TYPE_TEXT", "text": "hello"},
    {"type": "KEY_PRESS", "key": "Enter"}
  ]
}'
```

A mistake in any action refuses the whole list before anything is sent ([`ACTION_INVALID`](../reference/errors.md#action_invalid), exit code 2). Once the list starts, the answer says how far it got: `outcome` is `COMPLETED`, `STOPPED` or `UNKNOWN`, with `completedActions` and a `stopReason` (exit code 0 in each case, so read `outcome`). Positions are pixels in the observed picture. Input from all sessions on a computer is applied one list at a time, in the order it arrives. A backend that cannot do an operation does not list it in `supported-operations`, and refuses it with `UNSUPPORTED_OPERATION`. The messages of earlier development builds (`click`, `drag`, `type-text` and the others) are refused the same way.

## Plugin signatures

A plugin release may carry a `plugin.sig` file: an Ed25519 signature over the SHA-256 of every other file in the release. The runtime loads a plugin only if:

- its signature is valid and made by a key in `[plugins] trusted_keys`, or
- it is bundled with the running `portos`: its files are the same as the copy of that plugin (in `plugins` beside it, or `../lib/portos/plugins`), every file with the same SHA-256 and no file added or missing. Anything that could change those files could change `portos` itself, so they are trusted like the binary. Matching the plugin's id is not enough, or
- `[plugins] allow_unsigned = true`, which also admits unsigned plugins and plugins signed by other keys. This temporary default applies when the setting is absent. Set it to `false` to require a trusted signature for plugins outside the bundle.

A development build (`cargo build`) has no bundled plugins. If an upgrade changes the files under the same plugin version, reinstall the plugin from the bundle to restore bundled trust. The tray refreshes its wifedive release and the droid's release at startup, before it starts the daemon. `portos agent setup` also refreshes the droid's release.

A signature that does not match the files is always refused: a file was changed, added or removed after signing. `portos plugin list` shows each release's signature as `trusted`, `untrusted` or `unsigned`, and in the `TRUST` column (`trust` in `--json`) why it may load: `trusted-key`, `bundled`, `allow-unsigned`, or `refused`. `portos plugin install` and `portos agent doctor` report the same.

The release is checked again each time a worker starts, including a restart after a crash. If its files changed since the configuration was applied, the instance stays stopped as `degraded` with the reason in `portos status`; reinstall the plugin and run `portos config apply`. Workers already running are not stopped.

To keep starts fast, `portos` and the tray remember each release's file digests in `cache/plugin-statements` under the home, beside each file's size and modification time. A release whose files all keep their size and modification time is not hashed again. Any added, removed, resized or rewritten file is hashed afresh. A change that keeps both size and modification time goes unnoticed until the cache is cleared; delete that folder to force a full check.

To sign plugins you build:

```sh
portos plugin keygen --out ~/portos-signing.key     # prints ed25519:...; keep the key file secret
portos plugin sign --key ~/portos-signing.key ./my-plugin
```

Then add the printed public key on each computer that should load your plugins:

```toml
[plugins]
trusted_keys = ["ed25519:..."]
```

Sign last: any change to the directory afterwards, including rebuilding the executable, invalidates the signature. Official Port OS release keys are not built in yet; until they are, trust is only what you list.

## Use from an AI coding tool (`portos mcp`)

`portos mcp` speaks the Model Context Protocol on stdio. It offers three tools: `endpoint_query`, `endpoint_show` and `control`. It uses the daemon when one is running; otherwise it owns a temporary runtime for the length of the session. Images returned by devices, such as computer-use observations, are sent as MCP image content.

Codex (`~/.codex/config.toml`):

```toml
[mcp_servers.portos]
command = "portos"
args = ["mcp"]
```

Claude Code:

```sh
claude mcp add portos -- portos mcp
```

Any client that takes a JSON server list:

```json
{ "mcpServers": { "portos": { "command": "portos", "args": ["mcp"] } } }
```

Add `"--home", "<DIR>"` to the arguments to use a home other than the default.

Codex asks you before it calls `control`, the one tool that is not read-only. `codex exec` has no one to ask, so the call fails ("requires approval"); to let Codex control devices without asking, approve the tool in advance:

```toml
[mcp_servers.portos.tools.control]
approval_mode = "approve"
```

How a session behaves:

- **Versions.** `portos mcp` speaks MCP `2025-06-18`, `2025-03-26` and `2024-11-05`. It answers `initialize` with the version the client asks for when it is one of these, and with `2025-06-18` otherwise. stdout carries only MCP messages; logs go to stderr.
- **Errors.** A failed `endpoint_query`, `endpoint_show` or `control` is a tool result with `isError: true` and `structuredContent` `{error, code, message, data}`, where `error` is the `data.type` from the [error reference](../reference/errors.md), so the model can read it. `OUTCOME_UNKNOWN` means the device may have acted: read its state before trying again. A call with a missing argument or an unknown tool is a JSON-RPC error (-32602), and an unknown method -32601.
- **The daemon.** When the daemon the session uses stops, each call fails with [`DAEMON_STOPPED`](../reference/errors.md#daemon_stopped) and sends nothing; when a daemon runs again, the next call uses it. A command that was running when it stopped is `OUTCOME_UNKNOWN`.
- **Several clients.** With a daemon running, any number of MCP clients share it. Without one, the first `portos mcp` owns the home for its session, and a second one for the same home exits with code 5 after about 5 seconds; run `portos daemon` (or the tray, or `portos service install`) when more than one tool uses Port OS.
- **Hanging up.** When the client closes the session, `portos mcp` answers what it is still running, then exits; without a daemon its workers stop with it.

## Embed in another program (`portos app-server`)

A host application can run Port OS as a child process and talk to it over stdio:

```sh
portos app-server --listen stdio://
```

The protocol is newline-delimited JSON-RPC 2.0, one message per line, with a 1 MiB maximum frame. Send `initialize` first. The response carries `protocolVersion`, `serverInfo` and `installationId`. Send `shutdown` to stop the runtime cleanly; closing stdin also stops it, once every request already sent has been answered. The app-server owns its home, so do not run a daemon for the same home at the same time.

Every method, with its params and result, is in the [local API reference](../reference/local-api.md).

`origin` may be `"local"` (the default) or `"mcp"`. Use `"mcp"` when you forward requests from an AI assistant, so the MCP policy applies. A client can never claim the cloud origin.

`--listen unix://<path>` (Linux and macOS) or `--listen pipe://<name>` (Windows) serves the same API on a socket or named pipe instead, until a client sends `shutdown` or stdin closes; see [embedding Port OS](embed-app-server.md#listen-on-a-socket-or-pipe).

The daemon serves the same methods over its IPC endpoint, which is what the one-shot commands use.

Errors use JSON-RPC error objects. Port OS codes carry their name in `data.type`; computer-use errors add a finer `data.reason` such as `STALE_OBSERVATION`.

| Code | `data.type` | Exit code |
|---|---|---|
| -32602 | (invalid params) | 2 |
| -32001 | `UNAVAILABLE` | 1 |
| -32002 | `OVERLOADED` | 1 |
| -32003 | `DENIED` | 8 |
| -32004 | `TIMEOUT` | 1 |
| -32005 | `INCOMPATIBLE_PROTOCOL` | 1 |
| -32006 | `OUTCOME_UNKNOWN` | 6 |
| -32007 | `NOT_FOUND` | 7 |
| -32008 | `INVALID_CONFIG` | 3 |
| -32009 | `UNSUPPORTED` | 1 |
| -32010 | `CONFLICT` | 7 |

## Logs

The daemon writes to stderr and `<home>/logs/daemon.log` whether it is started in a terminal, by the tray or as a service. The app-server uses `<home>/logs/app-server.log` and stderr, leaving stdout for JSON-RPC. Each log rotates at 10 MiB and keeps three files. For the daemon these are `daemon.log`, `daemon.1.log` and `daemon.2.log`. Set `[daemon] log_level` in `portos.toml` or override it with `PORTOS_LOG`. If the log directory or file cannot be opened, startup emits one typed `LOG_UNWRITABLE` warning on stderr and continues serving. Later write or rotation failures report the same warning on stderr.

In Windows PowerShell 5.1, set the variable and then start the daemon.

```powershell
$env:PORTOS_LOG = 'debug'
portos daemon
```

On Bash, use `PORTOS_LOG=debug portos daemon`. A target filter such as `portos_runtime=trace` works in either shell.

Set a plugin worker's own filter with `RUST_LOG`. The daemon and app-server forward bounded worker stderr lines at `info` with an `instance` field. The host redacts credentials it supplied through `secret/get`, recognized credential fields in worker configuration, and values in the worker's configured environment, including base64 and URL-encoded forms. The Wifedive worker keeps its WebRTC stack (`str0m`, `is`, `dimpl`, `sctp_proto`) at `info` or quieter to keep ICE credentials out of diagnostics.

### Wifedive call history

If a call ends with [`connection_lost`](../reference/errors.md#skydive_connection_lost), check
what the last action did before starting another call. Wifedive does not automatically
reconnect. A new call continues from the last saved snapshot and advances the history number.

`portos wifedive history --json -n 10` reads `<home>/instances/wifedive/data/calls.jsonl`. The worker appends one JSON line per ended call or failed start attempt and keeps the last 1,000 lines. A record has `startedAt` and `endedAt` in UTC, `durationMs`, the same `reason` as call status for an ended call, and `opened`. It also has connect `timings`, `loop` counters and tick timings (the same fields as in `status`), `media.setup` (the [encoder setup](#encoder-setup)), `transport` counters, `commands` by result (`succeeded`, `failed`, `skipped`, `interrupted`) and an `error` with its type and reason when applicable. Call summaries contain only times, labels and counts.

An unexpected worker exit, including during startup, creates a `worker_crashed` record with `exitCode` when the OS provides it and `signal` when the process was terminated by a Unix signal. If the worker exits with an error during graceful shutdown, the daemon records the crash as soon as it observes the exit, even while queued messages are still draining. For an interrupted call, the record uses the latest saved checkpoint for start time, whether the call opened, connection timings and counters. Fields with no surviving measurement are `null`.

## The `wifedive` command line

Start with the [Wifedive quickstart](wifedive-quickstart.md) for installation,
a simulated Ring, a live camera, Notes and Mac window control. The release
archive includes the same instructions in `WIFEDIVE.md`.

A new interactive desktop tray offers **Continue with Grok** before ChatGPT
sign-in. Leave **Use Grok for background tasks** checked for app controls.
Clear it to verify voice alone. On a Grok-only profile the tray's **Usage…**
shows the local voice estimate. The `portos agent usage` command checks a
ChatGPT plan.

With the full desktop install, `wifedive grok` opens setup for a new profile,
shows the droid for a configured Grok profile, or opens the droid's settings. `--settings` goes straight to settings and `--login`
starts Grok account authorization from the terminal. `--status [--json]` checks
local Grok readiness. `--ask [TASK] [--json]` delegates one task to Grok,
even if a different voice is selected. Both forward the corresponding
`portos agent` exit code. Use `--home PATH` to select a profile. The local
Mac app built with `--grok` defaults to `~/.portos-grok` when `PORTOS_HOME`
is unset. For other `portos` commands on that install, use the
[bundled executable and the same home](agent-avatar.md#grok-voice).
Typed tasks respect the droid's local app grants.
Press Ctrl-C to stop a typed task. The CLI asks the computer-use worker to end
its sessions and release any held keys or buttons before exiting.
In a Grok call, ask the droid to cancel the task or use **Stop** to hang up.
If your keyboard or mouse interrupts a computer action, check the result
and give a fresh instruction before resuming. Grok cannot restart the action
from a follow-up to the interrupted request.
A completed action can still have taken effect. Check the device or app before
asking the droid to repeat it.
The Skydive application and display sessions below have separate controls.

On macOS, startup checks the installed droid against the bundled copy.
Wifedive can update an unchanged copy recorded by the same installation.
If it cannot verify the installed copy, it leaves it alone. To replace it
with the bundled version, quit Wifedive, stop that profile's daemon and run
the profile-specific `agent setup` command in the error message.

`wifedive` (crate `skydive-cli`) is the standalone command line: the model plays a toy grid game through the [Skydive library](skydive-library.md), and the command checks this computer's desktop capture and runs live desktop checks (`wifedive test`). It builds on Windows, Linux and macOS; each OS's desktop add-on comes with it where one exists (Windows: `skydive-windows`, capture only; Linux: `skydive-linux`, X11 capture and guarded input). The robot has its own command line, `skydive-roborock` (see [the library guide](skydive-library.md#example-a-robot-panel)).

```text
wifedive run --grid                                  # the model plays the grid game (every OS)
wifedive run --grid --no-agent                       # a scripted walker plays it: no model, no sign-in
wifedive run --desktop --no-agent                    # one capture of the screen (Windows, Linux X11), reported; no input is sent
wifedive run --desktop --display-grant primary       # the model drives one monitor, guarded (Linux X11)
wifedive run --grid --session practice               # save the agent's session
wifedive run --race --seconds 60 --report race.json  # the click race: the model's reaction time, measured
wifedive stream --endpoint-id ID --to ADDRESS        # a Ring camera as HLS on this network, for a Chromecast
wifedive check                                       # what this computer can run; writes nothing
wifedive test [--input] [--takeover]                 # live checks of this desktop, one line each
wifedive sessions [show NAME | rm NAME [--yes]]      # saved sessions
```

- **`run --grid`** draws a 320×240 grid in-process: a blue square, moved by the arrow keys (or W, A, S, D, or a click towards a cell), walks to a red door, which moves on when it is reached. `--no-agent` stops after three doors, or at `--seconds`, and prints `grid: N steps, N doors reached, N pictures drawn`.
- **`run --race`** measures how fast the model reacts. It draws a ruled 16×16 board, 512×512 by default (`--size WxH` sets another), with one blue square. The model is told to click the square each time it moves; each hit moves it to another cell, at once. A reaction is the time from the first picture of a new square to the click on it, measured where the board is drawn, so it is the whole round trip: the picture's capture, encoding and sending, the network, the model and the click coming back. The run prints `race: N hits, M misses · reaction p10/p50/p90/mean`. `--report FILE` writes it all as JSON: the reactions, the call's timing (agent, network, frames, actions) and every stage the engine timed, with its p50, p90, p99 and maximum. The squares come in the same order every run, so runs compare. It needs the model: `--no-agent` is refused.
- **`--fps N`** sends the pictures at N frames a second, 5 to 120, in place of 30, for measuring how the frame rate changes the model's reaction. More frames cost more upload. With every `run` mode that sends pictures; a race's `--report` records it.
- **`--effort minimal|low|medium|high|xhigh`** asks the server for that reasoning effort (`session.computer.reasoning_effort`) in place of the recorded app's `xhigh`. With every `run` mode.
- **`run --desktop --no-agent`** captures the whole screen once (every monitor, scaled to at most 1920×1080), says what the model would be sent, and sends no input. On Linux it captures the X11 display it finds: `DISPLAY` (with `XAUTHORITY`) if set, otherwise the active local X11 login of the same user (systemd-logind), so a run from an SSH shell or a user service binds to the person's desktop. That can be an Xorg desktop, Xwayland in a Wayland session that sets `DISPLAY`, or Xvfb.
- **`run --desktop` with the model on Linux (X11)** needs `--display-grant primary` or `--display-grant monitor:<name>` (the monitor names `wifedive check` lists). Without it, the run exits 2 (`DENIED` / [`DISPLAY_GRANT_REQUIRED`](../reference/errors.md#display_grant_required)) before anything is opened or written. The model then sees the whole screen and drives the real mouse and keyboard through XTEST, with these guards in front of every step:
  - every point, and the window that keys go to, must be on the granted monitor and must not be one of `wifedive`'s own windows. Otherwise the step is refused (`OUTSIDE_GRANT`, `OWN_WINDOW`, or `NO_TARGET` when no window has the keyboard focus) and nothing is sent;
  - when you use your own keyboard or mouse (any input that did not come from XTEST; the pointer must move more than 8 pixels to count), held keys and buttons are let go and the model's steps are refused ([`USER_ACTIVE`](../reference/errors.md#user_active)) until you have been still for 1.5 seconds;
  - if the granted monitor is disconnected, the grant ends and every later step is refused;
  - when the run stops (Ctrl-C, `--seconds`, the call ending), the input is revoked and anything still held is let go.

  `--display-grant` is refused (exit 2) with `--grid` or `--no-agent`.
- **On Windows, `run --desktop` with the model is refused for now**: exit 2, `UNSUPPORTED` / [`DESKTOP_POLICY_MISSING`](../reference/errors.md#desktop_policy_missing). It would let the model click and type anywhere with the real mouse and keyboard, and nothing checks permission or activity in front of that yet. For desktop control with those checks, use Wifedive (`portos wifedive`).
- **On macOS**, `run --desktop` exits 4 with "desktop control is not available on macOS yet" (`UNSUPPORTED` / [`PLATFORM_UNSUPPORTED`](../reference/errors.md#platform_unsupported)).
- **On Linux under pure Wayland** (no `DISPLAY`), `run --desktop` exits 4 with "desktop capture on Wayland is not supported yet; run under Xorg/Xwayland or set DISPLAY" (`UNSUPPORTED` / `PLATFORM_UNSUPPORTED`); Wayland capture through the desktop portal and PipeWire is not built yet. With no display at all it exits 1 (`UNAVAILABLE` / [`SCREEN_CAPTURE_UNAVAILABLE`](../reference/errors.md#screen_capture_unavailable)). From a service or an SSH shell with no `DISPLAY`, while this user has no active local X11 login, it also exits 1 (`UNAVAILABLE` / [`NO_INTERACTIVE_SESSION`](../reference/errors.md#no_interactive_session)). These refusals come before anything is opened or written.
- **Sign-in:** a call signs in with Codex's `auth.json` (`$CODEX_HOME`, then `~/.codex`), or the file `--codex-auth` names. `--instructions TEXT` (or `@FILE`) says what the model should do.
- **Sessions** are the same as `skydive-roborock`'s ([Saved sessions](skydive-library.md#saved-sessions)): `--session NAME`, `--new`, `--fresh`, `--store DIR` or `SKYDIVE_STORE`. Without `--session` (or `--new`) nothing is written. A run's `moves` in `runs.jsonl` counts the grid's steps.
- **`check`** says what it covers: the grid game, desktop control on this OS (on Linux, the X11 display it would bind to and its monitors, or why there is none), and the session store (where, and how many sessions). It does not check the ChatGPT sign-in (present, not expired) or STUN reachability yet. It exits 0.
- **`test`** runs this desktop's live checks and prints one line each (`✓` passed, `✗` failed, `·` skipped, with the flag that runs it), then the totals. It writes nothing and needs no sign-in. By default it only reads: the displays (Linux: the X11 session it binds to, as `run --desktop` does, its monitors and windows) and `--seconds` (default 3) of whole-screen captures, with the median and 95th-percentile time per picture. On Windows it also installs the low-level mouse and keyboard hooks. Opt in to more:
  - `--input` sends real input. On Windows: a pointer move of 3 points and back and F24 (a key no normal keyboard has), which the hooks must see as injected and never as yours; then the pointer goes to the corners and middle of every display, must land on the exact pixel, and is put back. On Linux: 3 pointer moves of 3 pixels through the guarded XTEST input on the primary monitor, which must land and must not be taken for yours. Keep your hands off the mouse and keyboard while it runs.
  - `--takeover` (implies `--input`) asks you to press a key or move the mouse within `--wait` seconds (default 15). On Windows the input epoch that ends a running step must move; on Linux the guard must count it and refuse the next step with `USER_ACTIVE`.

  macOS checks Screen Recording (it never asks for it), the displays and a capture of the main display; there is no input there yet. The run exits 0 when nothing failed, and 1 (`UNAVAILABLE` / [`SELF_TEST_FAILED`](../reference/errors.md#self_test_failed)) when a check failed.
- Stop a run with Ctrl-C, `SIGTERM` or `--seconds`.

### Wifedive on this Mac

On macOS 14 or later with Rust and the Xcode command line tools, run
`scripts/install_wifedive_mac.sh` from the checkout. It builds the release CLI
with `viewer,mac-computer`, compiles the Swift helper, verifies a local ad hoc
signature and installs `~/Applications/Wifedive.app`. It links only
`wifedive` in `~/.local/bin`. It removes its own old alias on upgrade. Set `WIFEDIVE_APPLICATIONS` or `WIFEDIVE_BIN` to
choose other directories. Keep the executables together inside the app.
Double-clicking opens a local Notes board in session `workspace`. Close the
window or press Escape to stop. This is a per-user development build. The
Windows `portos wifedive` daemon commands remain separate.

```sh
open "$HOME/Applications/Wifedive.app"
wifedive run --application ring-camera --endpoint-id "$RING_ID" --session-id front-door --view --timings
wifedive run --application roborock --simulate --session-id demo --view --no-agent
wifedive run --application lights --endpoint-id "$LIGHT_ID" --session-id lamp --view --no-agent
wifedive run --application notes --session-id front-door --view --no-agent
wifedive sessions show front-door
```

Use Port OS MCP endpoint query or `port endpoint list --json` to find a
device ID. Supply the full endpoint ID or its `me/ep/...` form. The CLI uses
the linked desktop account. If unlinked it reads a token in memory from
`port auth token --json` for the default Port OS service. The CLI needs
`port` on PATH for that fallback. No token goes into the session.
Live cameras use STUN and WebRTC. Ring opens a shared subscription and
holds it until disconnect. Roborock starts remote control and reads the
endpoint's motion limits. Both accept real commands. Use `--simulate`
in place of an ID for a local device fixture. Ring shows a moving red square
and two fixed landmarks. Roborock uses the robot simulator. Neither fixture
captures live audio.

#### Ring motion, cues and tracking

```sh
wifedive run --application ring --simulate --session-id demo --no-agent --macro hello
wifedive run --application ring --simulate --session-id demo --no-agent --define-macro glance=left,pause,home,pop
wifedive run --application ring --simulate --session-id demo --no-agent --macro glance --record
wifedive run --application ring --simulate --session-id demo --no-agent --follow red --seconds 8 --return-home
```

Replace `--simulate` with `--endpoint-id "$RING_ID"` to use a real camera.
**A live Ring run can move the head and play audio in the room.** With a
negotiated speaker it plays Chirp once at startup and Pop on graceful exit,
including a short `--no-agent` run. The camera microphone can pick up the
speaker. A forced exit or broken stream can prevent the farewell.
On an explicit shared-speaker conflict the client requests a receive-only
session. Check speaker status under the macro library before sending sound.

**Drive.** The Ring agent waits up to 20 seconds for a fresh picture before
taking control. Tap an arrow key or a blue direction in Auto for one step.
A sustained press starts a fixed-speed pan after 320 ms locally or 150 ms
for agent input. Release to stop. **Sweep L 2s** and **Sweep R 2s** each send
one bounded pan. The Auto button cycles the pointer through Step, Hold and
Auto. Hold starts immediately. Arrow keys always use tap or hold.
As long as the direction stays down, the client
requests another two-second move after each successful receipt. There may
be a short pause between moves. The hold ends on release, zero travel,
stale video, loss of control or after eight moves. Release and press again
to start another sweep.
Leaving the button, losing focus or changing tabs cancels a hold. **STOP**
clears the queue and cancels audio. A discrete step already sent can finish.
A timed turn has its own limit at the provider even if Stop cannot get through.
A camera receipt can take several seconds after release. Sound-only buttons
still work during this wait. New movements wait for the previous receipt.
In an interactive session, a motion or speaker error stops the current
sequence. A lost receipt blocks further turns. Check the view and use
**Set origin** before moving again. There is no automatic retry. Scripted
macros and tracking report the failure and stop.

**Home** estimates the initial position from acknowledged displacements.
**Set origin** makes the current view Home. Reopening establishes a new origin.
`--return-home` requests a return on normal exit, which can extend a run.
Video delay, motor drift, travel limits and another viewer moving the same
head can affect the result. No image matching or absolute positioning is implied.

**Write a macro.** Use **New** below the drive buttons. Pick Moves, Sound or
Combo, click the fields to type and use Backspace to correct them. Combo runs
both tracks together. The sound delay is in milliseconds. Gain is 1–100%.
**Preview** checks the draft and plays its audio locally on Mac. **Try Ring**
runs the draft on the selected camera. **Save** writes without running it.
Click **Edit**, then an entry, to change it or copy a built-in. Click the same
button again to confirm replacement, deletion or discarding a changed draft.
For quicker removal, click **Delete** directly above the library. Click the
same entry twice to confirm. A device macro is removed for every session
using that device. A built-in is hidden in the current session and can
still be referenced. **Restore** shows all hidden presets. **Done** leaves
delete mode. Reassign any dependent cue or edit any caller first.
Pin up to eight favorites. Use All, Moves, Sound or Combo and the page arrows.
The red toolbar recording captures media. **Rec** in the macro library instead
collects actions into an editable draft. Click **Done** to finish it.

**Direct commands.** Click MOVE and press Enter or Go. Type
`glance=left,pause,home,pop` to save, then `glance` to run. NOTES accepts the
Roborock sound syntax, including rests, glides, tempo and seeded droid effects.
Try `droid curious 0.8 #1`. Saved sounds allow 64 events and 10 seconds.
Choose **Init** or **End**, then select a device or built-in sound lasting
at most one second. **Local** previews it. **On/Off** mutes each announcement
independently for that device in this store. Simulated runs never announce.

| Input | Result |
|---|---|
| `up down left right` | Four individual steps. Spaces and commas both work. |
| `L0.3 R0.3 U0.2 D0.2` | Continuous turns of 0.1–2 seconds each |
| `W0.5`, `pause`, `home`, `stop` | Wait, short pause, return, or cancel remaining actions |
| `nod`, `shake`, `scan`, `tilt`, `look-up`, `look-down`, `hello`, `ok` | Original presets |
| `@glance` | Invoke a saved macro. Cycles, missing references and excessive expansion are rejected. |
| `pop`, `chirp`, `happy`, `sad`, `curious`, `alarm` | Play a sound over the camera speaker |

Quote definitions containing spaces or pipes. The fields in order are moves,
sound, delay in ms and gain percent. The last two are optional. Leave moves
empty for a sound-only macro. For example, using the local fixture,

```sh
wifedive run --application ring --simulate --session-id demo --no-agent \
  --define-macro 'wink=R0.2 L0.2|pop|80|50' --macro wink
```

Names use 1–20 lowercase letters, digits or hyphens. The library allows
200 entries including presets, 16 expanded actions and 30 seconds of estimated
motion and sound. Real dispatch latency can extend playback. Session macros
and pins live in `memories/board.json`. Device macros and cue settings live
under `.ring/` in the session store, keyed by endpoint UUID. They survive
deletion of an individual session. A session entry takes precedence on name
collisions. Device macros cannot depend on session entries. No active gesture
or open recording is automatically replayed on restart.

`--follow red|green|blue|teal` needs `--seconds` or `--view`. Aim at a single
distinct colored object. The controller samples fresh frames locally, waits
for persistent displacement from center, then takes one step and waits for
the motor. It stops after 12 tracking steps or a reported travel limit.
Clutter, occlusion and matching colors can mislead it. Use **Stop** for
manual control. Ring turns at a fixed rate. See the [100 CLI checks and live device results](../development/ring-cli.md).

#### Agent and media settings

`--effort minimal|low|medium|high|xhigh` (aliases `--thinking` and `--reasoning-effort`) requests
the effort in the Skydive connection. The default is what the Me tab saved
in the session, or else `xhigh`. This request
does not guarantee the service's internal compute budget. Use `--timings`
to compare outcomes on the same task, scene and network.

By default the Skydive model receives the application panel and can act
on it, including recording or operating the selected device. Use
`--instructions TEXT` to give it a task. Add `--view` for a local window.
`--no-agent` omits the model. It still connects to a real device if you
supply its ID. Without a window or duration, a local run only checks the
initial panel. Bound a run with `--seconds N` or stop it with Ctrl-C.
Live camera audio continues on other tabs and goes to the model throughout
an agent call. This path never opens the Mac microphone.

The bottom tabs and Tab key switch between the selected device and local
applications. Start directly with `--application midi`, `clicker`, `notes` or `me`
to use only local tools. `piano` is still taken as another name for `midi`.

The MIDI tab is the one a droid has: 16 pads in two banks, eight patterns of
16 steps, encoders, and two octaves of keys, which `A W S E D F T G Y H U J K`
play too. Click a pad, then the steps it plays at, then **PLAY**. With **REC**
on, the keys go into the pattern. **SOUND** puts another sound on a pad: drums,
and the sound macros of the session and its camera, with the tunes that were
recorded on the piano this tab replaces. Pads that move a droid are grey here:
play moves from the Ring tab. The pads and patterns are kept in the session, in
`memories/midi.json`. A damaged file is set aside beside it.

From Ring or Roborock, the sound defaults to the live camera speaker when
available. Select **Local**, **Ring** or **Roborock**, or **Both**. On the
camera alone a pattern plays on and pads repeat with **REPEAT** and **HOLD**.
This computer plays through `afplay` on Mac, a file at a time, which cannot
keep a beat: with **Local** and **Both** a pattern plays once, up to 10 s, and
pads do not repeat. On Linux and Windows **Local** only writes the files. The
music ends with **Stop audio**, when another tab is opened, when the output changes
or the camera's speaker breaks off, when the window loses the focus or the pointer leaves
it with the button down, and after five minutes without a click or a key.
Application frames come from the selected 960 × 640 panel. The optional
viewer consumes a copy on the Mac UI thread. No desktop capture or native input
grant is used. Native computer control uses the separate `computer-use` command.
With `--timings`, announcement records include elapsed time and the cumulative
Opus packets accepted by the local RTC writer. Only a listener can confirm
what was audible in the room.
Clicker counts up or down and resets. In Notes, type plain ASCII text,
use Draw to sketch, or use Prev, Next and Insert image to pin a saved
picture. Drag any picture in Text mode. **+ Page** adds a page after the
current one. Use the page arrows to navigate. Each page has its own text,
drawing and image positions. Full pages continue on a new page. **Erase**
removes the top stroke, picture or text line you click. **Clear** empties
the current page and **Delete page** removes it, each after a second click.
One empty page always remains. **Undo** restores the last edit before you
navigate away or close. Original images remain in the shared library.

**Me** shows what the agent is told, and changes it from the next start of
the session on: its name, standing instructions, how it behaves and how hard
it thinks. **Next session** is what is saved, **This session** what it runs
with. Click where to type, type, and click **Save** twice: the first click
says what will change. How the panel works, and the rule to stop when a
person says stop, are not changed there. The agent is told to change
something only when a person clearly asks. The texts are saved in
`memories/me.json`. `--instructions` takes the place of the built-in texts
for one run, and `--effort` that of the saved effort. The name, the standing
instructions and a behavior of its own are still added.

Use `--session-id NAME` (alias of `--session`) or `--new`. Reuse the same
name to reopen the board, counter, pictures, clips and agent store. Supply
the device ID again to reconnect. Each RTC connection has its own temporary
ID. By default Mac data lives in
`~/Library/Application Support/Skydive/sessions/NAME`. Choose a different
root with `--store PATH`. Local files are unencrypted.

- **Save image** or `--snapshot` saves a panel PNG under `memories/`.
  The initial camera snapshot waits for video. The board and media index
  are in `memories/board.json`.
- **Record** or `--record` starts a clip. **Stop rec** or a clean shutdown
  finalizes it. Each clip contains up to five panel PNGs per second,
  incoming 48 kHz mono signed 16-bit little-endian PCM in `audio.s16le` and
  a timestamped `timeline.jsonl`. The run log links the latest clip.
  Long recordings need disk space. For QuickTime playback, install FFmpeg
  and run `python3 scripts/export_wifedive_clip.py "$CLIP" movie.mp4`
  with the clip folder shown by `wifedive sessions show NAME`. The exporter
  reads local PNGs and PCM, accounts for the initial audio delay, and
  refuses to overwrite the destination.
- **`--record-voice`** saves incoming Ring or Roborock camera audio, including
  background sound and other voices, as `memories/voice-<id>.wav` and enables
  timings. This records the 48 kHz mono input before network transmission,
  including while you use another tab. It does not open the Mac microphone
  or confirm which packets reached the service. **CAM + VOICE REC** stays
  visible until the run ends. **Stop rec** controls the separate panel clip.
  Allow about 346 MB per hour. The WAV is unencrypted. It stays local until
  you remove it or delete the session. Only record with permission.
  To arm just the next live camera run with an agent, create an empty
  `memories/record-voice-next` in that session. The first audio packet
  consumes this file. Delete it to cancel or use `--no-record-voice` to skip
  one run. Other sessions and simulated runs stay unchanged.
- **`--timings`** appends elapsed times, local render and action durations,
  network round-trip time, reaction and model estimates and final transport
  statistics to `memories/timings.jsonl`. Each run starts with a wall-clock
  anchor. Version 2 records agent and local pointer coordinates, direction
  keys, press and release durations, pan requests and receipts, camera
  freshness, microphone levels, outgoing packet counts and errors. Treat
  coordinates as sensitive. For a voice recording, match WAV
  `sample_offset / 48000` seconds with `received_ms` in the same run.
  Use these anchors across gaps in incoming audio. The model estimate subtracts
  network time from the observed agent response. It includes other remote
  delays. The server supplies no exact inference clock. Unavailable samples
  are null. The log excludes pictures, audio, typed content and tokens.
- The next run sends the saved conversation with the opening snapshot
  when it fits and there are no deferred records. Large histories, deferred
  records and older item formats use history pages. Only saved content
  can be recalled. Use Save image or Notes for visual details you need later.
  A server refusal can still interrupt paged history. Before retrying
  with tasks and files, Wifedive archives the rejected state under
  `store/rejected/`. Future runs offer new items. `--fresh` clears active
  conversation items and these recovery copies and keeps the board and
  media. `wifedive sessions rm NAME` removes the whole session.

### Window-scoped Mac computer use

Run `wifedive computer-use --app-id com.apple.TextEdit` with one
`--app-id` per permitted bundle. Speak newline-delimited JSON-RPC over
stdin and stdout, keeping the process open. For example, send these lines
one at a time and substitute the returned session and window IDs.

```jsonl
{"jsonrpc":"2.0","id":1,"method":"status","params":{}}
{"jsonrpc":"2.0","id":2,"method":"start-session","params":{}}
{"jsonrpc":"2.0","id":3,"method":"list-windows","params":{"sessionId":"SESSION"}}
{"jsonrpc":"2.0","id":4,"method":"focus-window","params":{"sessionId":"SESSION","windowId":"WINDOW"}}
```

On Mac, focus the requested window before sending input. A background window
can still be observed. If an app has several windows, bring the one you
want to the top of that app first.

Send `observe` with that session and window. Use the resulting
`observationId` and `sessionId` with `perform-actions`
([the actions](../how-it-works/computer-use.md#the-actions)). Messages are
answered in order, except `stop-actions` and `end-session`, which reach a
list that is still running. Each action takes about a tenth of a second or
more here. Coordinates are capture pixels. Reobserve after a window change.
End with `end-session`. This interface uses the computer-use plugin engine
and targets the front window of an allowed app. macOS must grant screen
recording and accessibility to the invoking application. Check `status`
for both permissions. The signed helper uses ScreenCaptureKit for the
selected window. Using your keyboard, mouse or tablet stops a running
list with `USER_ACTIVE`. The helper checks hardware event times so its own
typing and clicks do not interrupt the list. Whole-desktop model control
remains disabled.
Run [the opt-in smoke test](../../scripts/test_mac_computer.py) with
`python3 scripts/test_mac_computer.py` in an unlocked interactive session
to capture, type and click in a disposable AppKit window.

### `wifedive` exit codes

| Code | Meaning | `data.type` / `data.reason` |
|---|---|---|
| 0 | Success | |
| 1 | Failure: read the message on stderr | e.g. `UNAVAILABLE` / `SCREEN_CAPTURE_UNAVAILABLE`, `NO_INTERACTIVE_SESSION`, `STORE_UNWRITABLE`, `SELF_TEST_FAILED` |
| 2 | Usage error, a bad session name, no such session, `run --desktop` with the model on Windows, or on Linux without a usable `--display-grant` | `INVALID_PARAMS` / `SESSION_INVALID`, `NOT_FOUND` / `SESSION_NOT_FOUND`, `INVALID_CONFIG` / `SESSION_NEWER`, `UNSUPPORTED` / `DESKTOP_POLICY_MISSING`, `DENIED` / `DISPLAY_GRANT_REQUIRED` |
| 3 | Not signed in, or the server refused the sign-in | `DENIED` / `NOT_SIGNED_IN` (the Skydive reason in `data.cause`) |
| 4 | Not available on this OS or display (`run --desktop` on macOS, or on Linux under pure Wayland) | `UNSUPPORTED` / `PLATFORM_UNSUPPORTED` |
| 5 | The session is in use by another run | `CONFLICT` / `SESSION_IN_USE` |
| 6 | A request may have reached the server and no usable answer came | `OUTCOME_UNKNOWN` |

With `SKYDIVE_ERROR_FORMAT=json` in its environment, a failure also prints one JSON line on stderr after the `wifedive: ...` line: `{"error": {"code": ..., "type": ..., "reason": ..., "message": ...}, "exit": N}`. Match on `reason`, not on the words. Each reason is in the [error reference](../reference/errors.md#the-wifedive-command-line).
