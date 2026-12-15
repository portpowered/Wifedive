# Using the `portos` command line

`portos` is one binary. It is the background daemon, the administration CLI, an embedded app-server for other programs, and a local MCP server for AI coding tools. This guide covers all four.

> **Status (M1–M2 development builds).** Everything here works in development builds. Not available yet: the Windows system service (a per-user logon task works now; see [running as a daemon or service](run-as-daemon.md)), signed installers and archives, built-in Port OS release keys, the native computer-use backend on macOS and Linux (on Windows it controls real windows, without an accessibility tree yet), and the managed Python runtime (M6; Python plugins run with the system Python for development). Commands for those features return a clear error.

## Install

Until signed packages exist, build from source (see [CONTRIBUTING.md](../../CONTRIBUTING.md)):

```sh
cargo build --workspace --release
# binaries: target/release/portos and target/release/portos-computer-use-worker
```

To make the standalone archive that releases will publish, run `python scripts/package.py` after the build; the [archive install guide](install-cli-archive.md) installs it. It writes `dist/portos-<version>-<platform>.zip` on Windows, or `.tar.gz` elsewhere, and records its checksum in `dist/SHA256SUMS`; `python scripts/package.py --verify dist` checks every archive there against that file. The archive holds `portos` and, under `plugins/`, the bundled plugins, ready for `portos plugin install --from`: `computer-use`, and on Windows and macOS the [RTC receiver](rtc-receiver.md) (`rtc-receiver`). It is unsigned, but a plugin installed from that `plugins` folder loads without `allow_unsigned` when the `portos` beside the folder runs it: it is [bundled](#plugin-signatures) with the binary. Plugins you build yourself need `allow_unsigned = true`, as below.

The build also produces `portos-computer-use-helper`. Until the user-session helper ships, it serves a backend on stdio (`--backend fake`, or `--backend native` on Windows, optionally registering a login session with the broker via `--session`) and is used by tests. The daemon's computer-use worker does not need it: it runs the backend itself.

## The tray launcher (`portos-tray`)

On Windows and macOS, `portos-tray` sits in the notification area (the menu bar on macOS) and is how most people start Port OS. The Windows installer (`portos-<version>-windows-x64.msi`, per user, no administrator rights) puts it in the Start menu as **Port OS** and starts it at sign-in. It runs the `portos` beside it, for the default home or `--home <dir>`.

When it starts, it makes sure Port OS is running the way the service would: it starts `portos daemon` (on Windows `portosw.exe`, with no console window; its output goes to `logs/daemon.log` in the home) if none is running, then runs `portos agent setup` if there is no droid. Clicking the icon opens [the droid](agent-avatar.md) (`show-avatar`). Its menu has **Open droid**, **Choose agent…**, **Droid settings…**, **Setup…**, **Start at sign-in** and **Quit**. Quit closes the tray and the droid's window (it waits at most 2 seconds for the daemon to close it) and leaves the daemon running; `portos stop` stops it.

While Port OS starts, the window shows it step by step, under its header (the Port OS logo and the window's title, nothing else): **Starting Port OS** (the daemon), **Setting up your agent** (the droid) and **Ready**, with no heading or second logo; a screen reader hears the step it is at, or that the start failed and the error card's title. It shows on the first start, when you open the droid before Port OS is up (the droid then opens once it is), and by itself when the start fails: which step failed and an error card with a title, one paragraph that says what happened and what to do in plain words (for example **Port OS couldn't find the droid's plugin that comes with it. Reinstall Port OS, then try again.**), and at the bottom the [error code](../reference/errors.md#tray-launcher), small, and **Details**, which shows the original message, on the left and **Try again** on the right, which runs the start again. Every error the tray's windows show (Choose agent..., the Codex step, Droid settings) is such a card. A droid that the daemon could not start counts as a failure ([`DROID_NOT_STARTED`](../reference/errors.md#droid_not_started)).

In **Setup** the stepper has one more step after **Starting Port OS**: **Sign in to Port OS**, which links this computer to your Port OS account ([Port OS Cloud](#commands)). It is required: setup goes on to your agent only once the computer is linked (the droid is set up meanwhile), and there is no way to skip it; Choose agent… and opening the droid do not ask. **Sign in** asks the daemon to start the link (`portos cloud link --no-wait`) and opens the sign-in page it returns, with the code already in it, in your browser: you only approve this computer there, and the window goes on by itself once the daemon has the link (it checks once a second). The tray opens only the daemon's `https://` address, never one from the page. Under **Open the sign-in page again**, the code and the plain address are there, small, with **Copy**, to sign in on another device. A computer that is already linked has the step done. A sign-in that fails is an error card with **Try again** alone: [`CLOUD_UNREACHABLE`](../reference/errors.md#cloud_unreachable) (no network), [`LINK_EXPIRED`](../reference/errors.md#link_expired) (not approved in time), [`LINK_DENIED`](../reference/errors.md#link_denied) (declined on the website), [`CLOUD_REJECTED`](../reference/errors.md#cloud_rejected), or [`SIGN_IN_FAILED`](../reference/errors.md#sign_in_failed) when the tray could not ask the daemon. Linked counts as signed in, whatever the connection to the device gateway is. Closing the setup window before signing in does not count as done: it opens again at the next start. The command line and the daemon still work without signing in.

**Setup** is a window (520 × 720 at first; it can be made bigger or maximized, with its content centred) with four steps under its title and progress bar: your agent (below); Codex, which says only **You've already logged in! Using Codex.** when Codex is installed and signed in, and otherwise what is wrong and how to fix it (the sign-in code and page, **Check again**); **Grant permissions to camera**, a switch for the droid's `camera` setting, off until you turn it on (the microphone needs no switch: your system asks the first time the droid listens); and **Done!**, with **Finish**, which closes the window. It opens by itself until you finish or close it once after signing in; afterwards it is in the menu. It writes `state/tray-setup-done` in the home when you do.

**Choose agent…** (also the first setup step) is a carousel of the agents the droid can be: Claudia, a 2D character and the default, Vita, Shibu and Shino, three VRM characters, all installed with Port OS, and the droid's own face. Each fills the page live, as the droid will draw it, one slide at a time: swipe or drag, use the arrow keys or the dots under it, or the arrows at its sides. When an agent comes into view, its first line pops up in a speech bubble under its face and plays in its voice (a play button shows where the window may not play sound by itself); the × closes it and stops the voice. Each stands in its own pose while it is shown (Vita with her arms crossed, Shibu with a peace sign, Shino with her hands behind her back, Claudia listening), breathing and blinking, and goes back to it after a gesture; with reduced motion the pose holds still. Clicking the agent (or Enter on it) says its next line, with a gesture. A VRM character's thin dark outline shows only while the pointer or the keyboard focus is on it; its white rim never shows here. A screen reader hears each agent's name, place and description, and each line. The agent shown is drawn first (Claudia shows her [poster](../reference/character-pack.md#poster), a still of her as she is drawn, until her live drawing takes its place); its neighbours are made ready while you look at it, so moving to them is instant. Choosing one sets the droid's `character` to that agent's [character pack](../reference/character-pack.md) (`agents/<id>` beside the tray) or its `vrm` to its model (`agents/<id>/model.vrm`), removing the other (the droid's face removes both), and its [`voice_name`](../reference/config.md#agent-plugin-settings-config), keeps the rest of its settings, restarts it and brings it forward. The characters are in the MSI and the Windows and macOS archives (not the macOS `.pkg`, which has no tray); their licences are in `agents/NOTICE.md`. A build from source has none, so only the droid's face can be chosen there ([`AGENT_NOT_INSTALLED`](../reference/errors.md#agent_not_installed)). The samples are built into the tray and play offline; choosing an agent sends nothing anywhere.

**Droid settings…** is a window for how the droid talks and thinks. Each setting is a row of one height, its name on the left and its control on the right: **Character** (the droid's character, with a button that opens Choose agent…), **Voice** (a menu of every voice the droid's Codex lists, Japanese and Korean ones too, and ▶ for a sample of the voices the agents use), **Model** and **Reasoning effort** for Codex, **What Codex is told already** (opens to show it, read-only), the camera and call-sound switches, and **End a conversation after this many seconds of quiet** (a number with − and +). **Voice agent instructions** (for the live voice) and **Delegate agent instructions** (for Codex, which the droid hands its tasks to) are text fields, each with a character count and a **Prompting guide ↗** link: OpenAI's [Realtime prompting guide](https://developers.openai.com/cookbook/examples/realtime_prompting_guide) and [Codex prompting guide](https://developers.openai.com/cookbook/examples/gpt-5/codex_prompting_guide), which open in your browser. Where a setting needs explaining, an ⓘ beside its name explains it on hover or keyboard focus (Escape hides it). The quiet time is put in its range, 5 to 3600 seconds, when you leave the field or save; empty is the default, 30. Save is on once something changed; a field that is wrong is marked where it is and nothing is saved. It reads and saves them with `portos agent settings`, so the droid restarts with them: they apply from your next call. The window can be resized and maximized; its content stays at most 640 px wide, centred. See [the droid's settings](agent-avatar.md#5-settings).

**Start at sign-in** writes, or removes, the value `PortOS` under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` on Windows, or `~/Library/LaunchAgents/com.portoperatingsystem.portos-tray.plist` on macOS. Only this user's sign-in is affected. The tray is the only program that writes it: the MSI has the tray turn it on after a first install and off before an uninstall, and an upgrade or repair leaves it as you set it.

Only one tray runs per home (it holds `state/tray.lock` in the home). Starting it again opens the droid in the running one instead (with `--setup`, its setup window; with `--choose-agent`, Choose agent; with `--settings`, Droid settings). The droid's window has these in its **⋯** menu: it runs the `portos-tray` beside `portos` with the home in `PORTOS_HOME` (see [the droid's window](agent-avatar.md#2-talk-to-it)).

| Option | What it does |
|---|---|
| `--home <dir>` | Use this home instead of the default. |
| `--setup` | Open the setup window. |
| `--choose-agent` | Open Choose agent (the setup window's agents). |
| `--settings` | Open the Droid settings window. |
| `--status` | Print `{"running": true\|false, "startAtSignIn": true\|false\|null}` and exit 0: whether a tray runs for the home, and whether Port OS starts at sign-in (`null` on Linux). The droid's window menu asks it. |
| `--quit` | Ask the running tray to quit, and wait for it. Exit code 0 when it has (or none was running), 1 if it did not quit within 10 seconds. A tray asked this way quits at once, without closing the droid's window (the installer runs this before it changes files, then stops the daemon). |
| `--start-at-sign-in on\|off` | Turn start at sign-in on or off, as the menu item does, and exit: 0 when done, 1 if it could not be written, 2 on Linux. A running tray's menu shows the change. The installer runs it, as does the droid window's menu. |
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
| `portos agent setup [--from <DIR>] [--codex <FILE>] [--copy-codex-auth] [--force]` | Sets up [the droid](agent-avatar.md), the voice agent with an avatar: installs the bundled `agent` plugin release (from `plugins/agent` beside `portos`, or `../lib/portos/plugins/agent`; `--from` names another), creates the `agent` instance with `portos_path` set to this `portos` (and `codex_path` with `--codex`), then runs `portos agent doctor`. An installed release of the same version is replaced when its files differ from the bundled one (left by an earlier build), or with `--force`. `--copy-codex-auth` copies your Codex sign-in (`~/.codex/auth.json`) into the droid's own Codex home instead of signing it in with a code. Exit code 69 when Codex is missing. |
| `portos agent doctor` | Checks that Codex is found and runs, and where it came from (`Codex: <path> <version> (bundled with Port OS|codex_path|from PATH)`; `--json`: `codex.source` is `bundled`, `configured` or `path`, and `bundled_codex` is the Codex version this Port OS ships beside the agent worker), with `voice = "realtime"` whether that voice works with it (`Realtime: works`, `refused by this Codex (...)` or `unknown until a realtime call is tried`, from the droid's last call) and whether `codex-code-mode-host` (`.exe` on Windows), which the patched Codex needs for code mode and so for the droid's brain tools, is beside that Codex (`Code mode: missing (...)`, with a hint to copy it from the same patched build or set `voice = "live"`; `--json`: `codex.code_mode_host`, only with `realtime`), whether `claude` is on `PATH`, whether the droid is set up, and whether its plugin release may load (`Plugin: agent <version> (<trust>)`, as `portos plugin list` shows it), and says what to do: a Codex from `PATH` while the shipped one is missing, or a shipped one with another version, is advice. Runs only `codex --version`. Exit code 69 when Codex is missing or does not run (run `portos agent setup` from an installed Port OS, or set `codex_path`), or the plugin release is refused (run `portos agent setup` to reinstall the bundled one); a refused realtime call or a missing code mode host is advice and does not change the exit code. |
| `portos agent avatar [--trust] <PATH>` | Uses a VRM model (VRM 0.x or 1.0, at most 48 MiB) or a [character pack](../reference/character-pack.md) (a folder with `character.json`, or the manifest itself) as the droid's character: checks it, copies it into the droid's data directory and sets `vrm` or `character`, removing the other. A pack runs its own script in the droid's window, so it needs `--trust` (exit code 8 without it). An invalid file or pack is exit code 3, a pack of a newer format or a reserved kind exit code 1; no droid yet is exit code 7. |
| `portos agent settings [show]` | Shows [the droid's settings](agent-avatar.md#5-settings) that people change: `voice_name`, `live_instructions`, `codex_instructions`, `model`, `codex_reasoning_effort`, `camera`, `sounds` and `session_idle_seconds`, each with its value or its default. `--json` adds the defaults, the limits, the voices on offer (`voices`, `{live, realtime}`: the ones the droid's Codex lists, or Port OS's built-in ones, with `voicesFrom` `codex` or `fallback`; a list older than 10 minutes is asked of the running droid again, waiting up to 4 seconds; see [the voices offered](agent-avatar.md#5-settings)), the reasoning efforts on offer, the models the droid's Codex lists once it has signed in (`models`, each with its efforts), and what Codex is told before your own instructions (`codexBase`). No droid yet is exit code 7. |
| `portos agent settings set <KEY=VALUE>...` | Changes them, all or none: `portos agent settings set live_instructions="You are a pirate." codex_reasoning_effort=high camera=on`. An empty value (`model=`) puts the default back. Each is checked first: an unknown key, a wrong value or text over its limit is exit code 2 ([`SETTING_UNKNOWN`](../reference/errors.md#setting_unknown), [`LIVE_INSTRUCTIONS_TOO_LONG`](../reference/errors.md#live_instructions_too_long) and others), and nothing is written. Saved through the local API (`instances/update`), so a running droid restarts with them; a call in progress ends. No droid yet is exit code 7. |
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
| `portos logs [--count <N>]` | Print the daemon's log lines as it writes them, without colour codes (a `{seq, text}` JSON object per line with `--json`). Only lines written from now on: nothing is stored. Runs until Ctrl-C or `--count` lines; needs a running daemon (exit code 4 without one) and exits 1 if the daemon stops. A `-- N line(s) missed --` line says lines were dropped because the output fell behind. Which lines are written is set by `[daemon] log_level` or `PORTOS_LOG`. |
| `portos instances list` | Configured instances and their state. |
| `portos instances enable <instance>`, `portos instances disable <instance>` | Set `[instance] enabled` in the instance's file, keeping its comments and layout. A running daemon starts or stops the instance before the command returns; without one, the change takes effect when a daemon or app-server starts. A disabled instance keeps its data. |
| `portos instances create <instance> --plugin <id> --version <version> [--config <JSON>]` | Write `instances/<instance>.toml` for an installed plugin release, with `--config` (a JSON object) as its `[config]`. The file is checked as an apply would check it first, so an invalid one is never written (exit code 3); an ID another instance file already has is exit code 7. A running daemon starts the instance before the command returns. |
| `portos instances update <instance> --config <JSON>` | Replace the instance's `[config]`, keeping the comments and layout of the rest of its file; checked first like `create`. `{}` empties it. A running daemon applies it. |
| `portos instances delete <instance>` | Remove the instance's file; a running daemon stops the instance. Its secrets and saved state are kept, so an instance created again with the same ID finds them. |
| `portos instances restart <instance>` | Stop the instance's worker and start a new one with the applied configuration. It also starts a `manual` instance, or one that stopped restarting after crashing too often. Needs a running daemon (exit code 4 without one); a disabled instance is refused with [`INSTANCE_DISABLED`](../reference/errors.md#instance_disabled) (exit code 7). |
| `portos devices list [--query Q] [--interface I]` | Devices (routes). `--query` matches a name or ID substring; `--interface` filters, e.g. `power`. |
| `portos devices show <TARGET>` | A device's current attributes. |
| `portos devices control <TARGET> <CAPABILITY> <MESSAGE> [--body JSON \| --body-file PATH] [--timeout-ms N]` | Sends a capability message, e.g. `portos devices control "Living room" power turn-off`. `--body-file` reads the body's JSON from a file, for bodies too large for a command line, such as a document to print. An unreadable file or invalid JSON exits with code 2. |
| `portos devices commands [<DISPATCH_ID>]` | The daemon's last 256 commands, newest first, or the one with that dispatch ID (`devices control --json` prints it): its device, message, state (`running`, `completed`, `accepted`, `failed` or `outcomeUnknown`), error and the plugin's progress. Needs a running daemon (exit code 4 without one); an unknown ID exits 7. |
| `portos plugin list` | Installed plugin releases, with their signature and trust (see [plugin signatures](#plugin-signatures)). |
| `portos plugin install --from <DIR> [--force]` | Installs a release; `--force` replaces the same version. |
| `portos plugin remove <id> <version>` | Removes an installed release. Refused (exit code 7) while any instance file names it, even one not applied yet or not valid; remove those instances or move them to another version first. A file it cannot read is exit code 3. The last known good configuration may still name the release until the next apply. |
| `portos plugin keygen --out <FILE>` | Creates a signing key and prints its public key. |
| `portos plugin sign --key <FILE> <DIR>` | Signs a release directory (writes `plugin.sig`). |
| `portos doctor` | Checks the installation without changing it: configuration (including plugin trust and the Python opt-in), the installation identity, every secret an enabled instance needs, unreadable plugin releases, whether a daemon runs, and the Port OS Cloud link: the `[device_client]` addresses, a stored link that cannot be read (`fail`), and a link that Port OS Cloud cannot use because the device client is turned off or no instance is shared (`warn`). It makes no network connection. Prints `ok`, `warn` or `fail` per check, never secret values; exits 1 if any check fails. |
| `portos secrets set <INSTANCE> <NAME>` | Stores a secret a plugin asks for (e.g. a Hue application key), read from stdin; never printed. The plugin's manifest must list the name in `permissions.secrets`; the instance reads it when it next starts. |
| `portos cloud status \| link \| unlink` | Port OS Cloud connection. `link` prints a code and a web address on stderr; open the address in any browser, sign in and enter the code. When you run it at a terminal on a desktop, it also opens the page in your default browser; `--no-browser` turns that off, and it never happens over SSH without a display or when stderr is redirected. The command waits for your approval, stores the link and prints the link state. `--no-wait` hands the link to the running daemon instead (the setup window's **Sign in**): it prints the daemon's answer at once (`state: "linking"`, `userCode`, `verificationUri`, `verificationUriComplete` and `expiresAt`), never opens a browser, and the daemon waits for your approval; `status` shows `linking`, then the link, or why it failed (`lastLinkError`). It needs a running daemon (exit code 4 without one). It works without a desktop, for example over SSH. If this computer is already linked it fails with exit code 7; run `unlink` first. `status` shows the stored link, without tokens, and when a daemon runs, its `connection` to the device gateway (`online`, `connecting`, `offline`, `disabled`, `refused` or `revoked`). Its `state` is `unlinked`, `linked-online` while a daemon's connection is online, or else `linked-offline`. `unlink` revokes the link at Port OS Cloud, then removes it and the events waiting for it. When Port OS Cloud cannot be reached, the link is still removed here and `revokedAtServer` is `false`; remove the computer on the Port OS website too. Local devices are never affected. The token service is set by `[device_client] auth_url` and `api_url`, the device gateway by `gateway_url`. |
| `portos cloud publish <instance>`, `portos cloud unpublish <instance>` | Share an instance's devices with Port OS Cloud, or stop sharing them, by setting `[cloud] publish` in its instance file. Comments and layout in the file are kept. A running daemon applies the change before the command returns. Remote commands also need `[device_client] enabled = true`. While a daemon or app-server is connected, a shared instance's device state is sent to Port OS Cloud on connect and on every change. |
| `portos service install`, `portos service uninstall` | Run `portos daemon` for this home as a per-user service, so it starts again after a crash and when you log in: a systemd user unit (`~/.config/systemd/user/portos.service`) on Linux, a LaunchAgent (`~/Library/LaunchAgents/com.portoperatingsystem.portos.plist`) on macOS, and a Task Scheduler logon task (`PortOS\daemon`, defined in `<home>\service\portos-task.xml`) on Windows that runs the daemon through `portosw.exe` without a console window. `--dry-run` prints the definition and the `systemctl`/`launchctl`/`schtasks` commands without changing anything. Stop a daemon you started in a terminal first (`install` fails with exit code 5 while one runs). On Linux, `loginctl enable-linger` keeps the user service running when you are logged out. `uninstall` stops the service and removes the definition; the home is kept. A Windows system service that runs without a login comes with the installer (M4). |
| `portos update [--from <dir> \| --url <url>]` | Update an archive install from a signed release: a directory holding `release.json`, its signature `release.json.sig` and the archives, or a release channel serving the same files (`--url`, or `[update] url` in `portos.toml`). From a channel, `release.json` and its signature are downloaded and verified first; only then is this platform's archive downloaded, beside the binary, and checked against its signed hash. The download is removed afterwards. The signature must verify against a key built into this binary; then the metadata must not have expired, must name a version no older than this one, and this platform's archive must match its signed SHA-256. Only then is the archive unpacked beside the binary and the binary swapped in; the previous one stays as `portos.old` (`portos.exe.old` on Windows), so `portos update --rollback` can put it back. A per-user service from `portos service install` is restarted; a daemon started in a terminal keeps the old version until you restart it. `--dry-run` verifies and says what would change; from a channel it verifies only the signed metadata and downloads no archive. The archive's `plugins` folder beside the binary, and `portosw.exe` on Windows, are replaced with it, each previous one kept as `plugins.old` and `portosw.exe.old`; if any of them cannot be replaced, nothing changes. Plugins already installed in the home are not changed: reinstall them with `portos plugin install --from <folder>/plugins/computer-use` to use the new version. Until then a home copy whose files differ from the new bundle is no longer [bundled](#plugin-signatures), and loads only with `allow_unsigned`. `--json` lists what was replaced besides the binary in `replaced`. Development builds have no release key and refuse to update unless `PORTOS_UPDATE_TEST_PUBLIC_KEY` names a test key. An install from the MSI, the macOS package, the Debian package or Homebrew is refused with exit code 8 (`UPDATE_MANAGED_INSTALL`): update it the way it was installed. |
| `portos update check [--url <url>]` | Download the channel's signed `release.json`, verify it like `portos update`, and say whether it is newer than this version. Changes nothing and downloads no archive. With `--json`: `{running, latest, updateAvailable, archive, channel, testTrust, managedBy}`; `managedBy` names the installer that owns this binary (`msi`, `pkg`, `deb`, `homebrew`), or is null for an archive install. An older release on the channel is reported, not refused. |
| `portos update --rollback` | Put back the binary the last update replaced (`portos.old`, or `portos.exe.old`) and keep this one in its place as `.old`, so running the restored binary's `--rollback` undoes it. The previous binary is the one this install ran before, so it is not verified again. `plugins.old` and `portosw.exe.old`, when the update kept them, are exchanged the same way (`replaced` in `--json`). Restarts a registered per-user service like an update. Exit code 7 when there is no previous binary, 8 for an installer's install. `--dry-run` says what it would do. |

A `<TARGET>` may be a route ID, `instance/native-id`, a native ID, or an exact display name. If a name matches more than one device, the command fails with exit code 7 and lists the candidates.

A `<MESSAGE>` may carry a version, e.g. `turn-off@1.0`.

Global options work with every command:

| Option | Meaning |
|---|---|
| `--home <DIR>` | Use this home instead of the default. |
| `--no-ephemeral` | Fail instead of starting a temporary runtime. |
| `--json` | Print machine-readable JSON on stdout. |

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
| 8 | Policy refused the command, or `portos update` refused a release it could not verify or an install an installer owns | See [Policy](#policy) and the `UPDATE_*` reasons in the [error reference](../reference/errors.md#updates). |
| 69 | A required program is missing: `portos agent setup` or `portos agent doctor` did not find a Codex that runs | Run `portos agent setup` from an installed Port OS (its agent plugin ships Codex), or pass `--codex <FILE>`, then run `portos agent setup` again. See [the droid](agent-avatar.md). |

The local API, `portos app-server` and plugins return the underlying typed error. The [error reference](../reference/errors.md) explains each `data.type` and `data.reason`, and what to do about it.

Code 6 matters for anything with side effects. It means the worker stopped or the request timed out after the message was delivered. Retrying blindly could act twice.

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
- **Targets:** `list-applications`, `list-windows`, `observe`, `launch-application` and `focus-window`. Launching takes an allowed app ID, never a path or arguments.
- **Opening:** `open` starts an installed application by the name a person would use (`app`, such as `chrome`, `notepad` or, on Windows, a Start menu app such as `Settings`), a web page in the default browser (`url`, `http://` or `https://` only), or a page in a named browser (both). The application it finds, the default browser included, must be allowed; otherwise it is refused with [`TARGET_NOT_ALLOWED`](../reference/errors.md#target_not_allowed), and one that is not installed with [`UNKNOWN_APPLICATION`](../reference/errors.md#unknown_application) (exit code 7). It never takes a path, a command line or another kind of link. The droid uses it for "open Chrome" and "open YouTube in Chrome".
- **Input:** `click` (left, right or middle, `clickCount` 1–3), `move-pointer`, `drag` (a `path` of 2–64 positions), `scroll` (`deltaX`/`deltaY` in lines, up to 100; positive is right and down), `press-key`, `type-text`, `perform-element-action` (an action the element lists) and `set-element-value`.
- **Waiting:** `wait` (`durationMs` up to 10000). It fails if the session ends meanwhile. The plugin holds no lock while waiting, but the runtime runs messages to one route one at a time, so other messages to the computer wait until it ends.

Every input message needs the `observationId` of a recent `observe` of the same window, and positions are pixels in that capture; its `target` may be left out. `focus-window` takes `target: {appId}` alone for the application's first window, and `"observe"` as inputs do. `observe` with no `target` captures the allowed window in front, and `list-windows` with no `appId` lists every allowed window, the one in front first. Add `"observe": true` to an input message to get the window back once it stops changing, as `observation` in the result (see [observe, act, observe](../how-it-works/computer-use.md#observe-act-observe)). Input from all sessions on a computer is applied one message at a time, in the order it arrives. A backend that cannot do an operation does not list it in `supported-operations`, and refuses it with `UNSUPPORTED_OPERATION`.

## Plugin signatures

A plugin release may carry a `plugin.sig` file: an Ed25519 signature over the SHA-256 of every other file in the release. The runtime loads a plugin only if:

- its signature is valid and made by a key in `[plugins] trusted_keys`, or
- it is bundled with the running `portos`: its files are the same as the copy of that plugin (in `plugins` beside it, or `../lib/portos/plugins`), every file with the same SHA-256 and no file added or missing. Anything that could change those files could change `portos` itself, so they are trusted like the binary. Matching the plugin's id is not enough, or
- `[plugins] allow_unsigned = true` (development only), which also admits unsigned plugins and plugins signed by other keys.

So the plugins that come with the MSI, the macOS and Debian packages and the archive load without `allow_unsigned`, and third-party plugins still need a trusted signature. A development build (`cargo build`) has no bundled plugins. After an upgrade brings new files under the same version, the copy in your home no longer matches and is refused until you install it again from the bundle (`portos agent setup` does this for the droid, and the tray runs it when it starts).

A signature that does not match the files is always refused: a file was changed, added or removed after signing. `portos plugin list` shows each release's signature as `trusted`, `untrusted` or `unsigned`, and in the `TRUST` column (`trust` in `--json`) why it may load: `trusted-key`, `bundled`, `allow-unsigned`, or `refused`. `portos plugin install` and `portos agent doctor` report the same.

The release is checked again each time a worker starts, including a restart after a crash. If its files changed since the configuration was applied, the instance stays stopped as `degraded` with the reason in `portos status`; reinstall the plugin and run `portos config apply`. Workers already running are not stopped.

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

Logs go to stderr, so stdout stays clean for `--json`, the app-server and MCP. Set the filter with `PORTOS_LOG`, for example `PORTOS_LOG=debug portos daemon` or `PORTOS_LOG=portos_runtime=trace`.
