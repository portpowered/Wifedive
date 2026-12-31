# CLI reference

<!-- Generated from `portos --help` by crates/portos/tests/docs.rs. Do not edit.
     Regenerate: PORTOS_UPDATE_DOCS=1 cargo test -p portos --test docs -->

Task-oriented help is in [the CLI guide](../guides/cli.md).

## `portos`

```text
Port OS: control local devices and services, alone or linked to Port OS Cloud.

Usage: portos [OPTIONS] <COMMAND>

Commands:
  init        Create the home directory layout and a default portos.toml
  agent       Set up and check the droid: the voice agent with an avatar (bundled `agent` plugin)
  status      Show runtime, instance and cloud status
  config      Validate, preview or apply configuration
  daemon      Run the runtime in the foreground (Ctrl-C stops it)
  stop        Stop the running daemon for this home
  app-server  Serve the local API as JSON-RPC to a parent process
  mcp         Serve local devices to an MCP client (Codex, Claude Code, ...) on stdio
  instances   List configured plugin instances
  devices     Find, inspect and control devices
  wifedive    Start, end or inspect Wifedive calls on this computer
  plugin      Manage installed plugins
  doctor      Check this installation for problems (offline; never prints secrets)
  events      Print the daemon's events as they happen: instance status, applies, attribute changes
  logs        Print the daemon's log lines as it writes them (only lines from now on)
  secrets     Store credentials that plugins request, such as a Hue application key
  cloud       Port OS Cloud connection
  service     Run the daemon as a per-user service (systemd on Linux, launchd on macOS)
  update      Update this archive install from a signed release (a directory or the release channel)
  help        Print this message or the help of the given subcommand(s)

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
  -V, --version       Print version
```

## `portos init`

```text
Create the home directory layout and a default portos.toml

Usage: portos init [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos agent`

```text
Set up and check the droid: the voice agent with an avatar (bundled `agent` plugin)

Usage: portos agent [OPTIONS] <COMMAND>

Commands:
  usage            Show ChatGPT plan usage, reset times and credits from the running droid
  computer-access  Show computer access or change permissions for local MCP clients, including the droid
  grok-ask         Give a task to the Grok background agent without opening a voice call
  grok-login       Sign in to Grok with an X or Grok account, then select Grok Voice
  grok-logout      Remove the Grok account credential from this profile
  doctor           Check the selected voice runtime and plugin. Exit 69 if a requirement is missing
  setup            Install the bundled agent plugin and add the droid instance (`agent`), then run the doctor
  avatar           Use a VRM model (.vrm) or a character pack (its folder or character.json) as the droid's character
  wake-enroll      Teach the droid a wake word from recordings of it (WAV files, three or more work best)
  settings         Show or change the droid's settings: its voice, its instructions, Codex's model and effort, the camera
  help             Print this message or the help of the given subcommand(s)

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos agent usage`

```text
Show ChatGPT plan usage, reset times and credits from the running droid

Usage: portos agent usage [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos agent computer-access`

```text
Show computer access or change permissions for local MCP clients, including the droid

Usage: portos agent computer-access [OPTIONS]

Options:
      --app <ID>      Replace allowed application IDs and enable computer control for all local MCP clients. Repeat for each app
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --off           Disable computer control for all local MCP clients
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos agent grok-ask`

```text
Give a task to the Grok background agent without opening a voice call

Usage: portos agent grok-ask [OPTIONS] [TASK]

Arguments:
  [TASK]  The task. Omit to read it from standard input

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos agent grok-login`

```text
Sign in to Grok with an X or Grok account, then select Grok Voice

Usage: portos agent grok-login [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos agent grok-logout`

```text
Remove the Grok account credential from this profile

Usage: portos agent grok-logout [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos agent doctor`

```text
Check the selected voice runtime and plugin. Exit 69 if a requirement is missing

Usage: portos agent doctor [OPTIONS]

Options:
      --grok          Check only the Grok credential and plugin, without launching Codex or changing providers
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos agent setup`

```text
Install the bundled agent plugin and add the droid instance (`agent`), then run the doctor

Usage: portos agent setup [OPTIONS]

Options:
      --from <DIR>       The agent plugin release directory (default: the one bundled with this portos)
      --home <DIR>       Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --codex <FILE>     The Codex executable (default: beside the plugin, then `PATH`)
      --no-ephemeral     Fail instead of starting a temporary runtime when no daemon is running
      --copy-codex-auth  Copy your Codex sign-in (~/.codex/auth.json) to the droid instead of signing it in with a code
      --json             Print machine-readable JSON
      --force            Reinstall the plugin release even when that version is installed
      --grok-default     Start a new droid on Grok without launching Codex. Existing settings are preserved
  -h, --help             Print help
```

## `portos agent avatar`

```text
Use a VRM model (.vrm) or a character pack (its folder or character.json) as the droid's character

Usage: portos agent avatar [OPTIONS] <PATH>

Arguments:
  <PATH>  The VRM file (at most 48 MiB) or character pack; it is copied into the droid's data directory

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --trust         Install a "script" character pack, whose code runs in the droid's window. Only for packs you trust
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos agent wake-enroll`

```text
Teach the droid a wake word from recordings of it (WAV files, three or more work best)

Usage: portos agent wake-enroll [OPTIONS] <WAV>...

Arguments:
  <WAV>...

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos agent settings`

```text
Show or change the droid's settings: its voice, its instructions, Codex's model and effort, the camera

Usage: portos agent settings [OPTIONS] [COMMAND]

Commands:
  show  Show the droid's settings and their defaults (the default)
  set   Change settings, each KEY=VALUE; an empty VALUE puts the default back. The droid restarts with them
  help  Print this message or the help of the given subcommand(s)

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos agent settings show`

```text
Show the droid's settings and their defaults (the default)

Usage: portos agent settings show [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos agent settings set`

```text
Change settings, each KEY=VALUE; an empty VALUE puts the default back. The droid restarts with them

Usage: portos agent settings set [OPTIONS] <KEY=VALUE>...

Arguments:
  <KEY=VALUE>...  For example `live_instructions="You are a pirate."`, `codex_reasoning_effort=high` or `camera=on`

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos status`

```text
Show runtime, instance and cloud status

Usage: portos status [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos config`

```text
Validate, preview or apply configuration

Usage: portos config [OPTIONS] <COMMAND>

Commands:
  validate  Check portos.toml, instances and plugins without changing anything
  plan      Show what applying the configuration would start, replace or stop
  apply     Ask the running daemon to apply the configuration now
  help      Print this message or the help of the given subcommand(s)

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos config validate`

```text
Check portos.toml, instances and plugins without changing anything

Usage: portos config validate [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos config plan`

```text
Show what applying the configuration would start, replace or stop

Usage: portos config plan [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos config apply`

```text
Ask the running daemon to apply the configuration now

Usage: portos config apply [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos daemon`

```text
Run the runtime in the foreground (Ctrl-C stops it)

Usage: portos daemon [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --service       Run under the OS service manager
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos stop`

```text
Stop the running daemon for this home

Usage: portos stop [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos app-server`

```text
Serve the local API as JSON-RPC to a parent process

Usage: portos app-server [OPTIONS]

Options:
      --home <DIR>       Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --listen <LISTEN>  Transport: `stdio://`, `unix://<absolute path>` (Linux, macOS) or `pipe://<name>` (Windows). With a socket or pipe, the app-server exits when its stdin closes or a client sends `shutdown` [default: stdio://]
      --no-ephemeral     Fail instead of starting a temporary runtime when no daemon is running
      --json             Print machine-readable JSON
  -h, --help             Print help
```

## `portos mcp`

```text
Serve local devices to an MCP client (Codex, Claude Code, ...) on stdio

Usage: portos mcp [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos instances`

```text
List configured plugin instances

Usage: portos instances [OPTIONS] <COMMAND>

Commands:
  list     List instances and their state
  enable   Set `enabled = true` in an instance's file; a running daemon starts it
  disable  Set `enabled = false` in an instance's file; a running daemon stops it. Its data is kept
  restart  Stop an instance's worker and start a new one (needs a running daemon)
  create   Write a new instance file for an installed plugin release; a running daemon starts it
  update   Replace or patch an instance's `[config]`; a running daemon applies it
  delete   Remove an instance's file; a running daemon stops it. Its secrets and state are kept
  help     Print this message or the help of the given subcommand(s)

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos instances list`

```text
List instances and their state

Usage: portos instances list [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos instances enable`

```text
Set `enabled = true` in an instance's file; a running daemon starts it

Usage: portos instances enable [OPTIONS] <INSTANCE>

Arguments:
  <INSTANCE>

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos instances disable`

```text
Set `enabled = false` in an instance's file; a running daemon stops it. Its data is kept

Usage: portos instances disable [OPTIONS] <INSTANCE>

Arguments:
  <INSTANCE>

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos instances restart`

```text
Stop an instance's worker and start a new one (needs a running daemon)

Usage: portos instances restart [OPTIONS] <INSTANCE>

Arguments:
  <INSTANCE>

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos instances create`

```text
Write a new instance file for an installed plugin release; a running daemon starts it

Usage: portos instances create [OPTIONS] --plugin <PLUGIN> --version <VERSION> <INSTANCE>

Arguments:
  <INSTANCE>

Options:
      --home <DIR>         Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --plugin <PLUGIN>    Plugin ID, e.g. `philips-hue`
      --no-ephemeral       Fail instead of starting a temporary runtime when no daemon is running
      --version <VERSION>  The installed release to use
      --config <CONFIG>    The instance's `[config]` as a JSON object
      --json               Print machine-readable JSON
  -h, --help               Print help
```

## `portos instances update`

```text
Replace or patch an instance's `[config]`; a running daemon applies it

Usage: portos instances update [OPTIONS] <INSTANCE>

Arguments:
  <INSTANCE>

Options:
      --config <CONFIG>  The new `[config]` as a JSON object; `{}` empties it
      --home <DIR>       Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral     Fail instead of starting a temporary runtime when no daemon is running
      --set <SET>        A JSON object containing only the keys to set
      --json             Print machine-readable JSON
      --remove <REMOVE>  A key to remove. May be repeated
      --merge            Change only the top-level config keys in the JSON object
  -h, --help             Print help
```

## `portos instances delete`

```text
Remove an instance's file; a running daemon stops it. Its secrets and state are kept

Usage: portos instances delete [OPTIONS] <INSTANCE>

Arguments:
  <INSTANCE>

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos devices`

```text
Find, inspect and control devices

Usage: portos devices [OPTIONS] <COMMAND>

Commands:
  list      List devices (routes)
  show      Read a device's current attributes
  control   Send a capability message, e.g. `portos devices control "Living room" power turn-off`
  commands  Show the daemon's recent commands and how each went, or one of them
  help      Print this message or the help of the given subcommand(s)

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos devices list`

```text
List devices (routes)

Usage: portos devices list [OPTIONS]

Options:
      --home <DIR>             Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --query <QUERY>          Case-insensitive name or ID substring
      --interface <INTERFACE>  Only devices implementing this interface, e.g. `power`
      --no-ephemeral           Fail instead of starting a temporary runtime when no daemon is running
      --json                   Print machine-readable JSON
  -h, --help                   Print help
```

## `portos devices show`

```text
Read a device's current attributes

Usage: portos devices show [OPTIONS] <TARGET>

Arguments:
  <TARGET>

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos devices control`

```text
Send a capability message, e.g. `portos devices control "Living room" power turn-off`

Usage: portos devices control [OPTIONS] <TARGET> <CAPABILITY> <MESSAGE>

Arguments:
  <TARGET>      Route ID, `instance/native-id`, native ID or exact display name
  <CAPABILITY>  Capability interface, e.g. `power`
  <MESSAGE>     Message name, optionally `@version`, e.g. `turn-off`

Options:
      --body <BODY>              Message body as JSON
      --home <DIR>               Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --body-file <PATH>         Read the message body as JSON from this file (`-`: standard input), for bodies too large for, or too private for, a command line
      --no-ephemeral             Fail instead of starting a temporary runtime when no daemon is running
      --json                     Print machine-readable JSON
      --timeout-ms <TIMEOUT_MS>  Dispatch timeout in milliseconds
  -h, --help                     Print help
```

## `portos devices commands`

```text
Show the daemon's recent commands and how each went, or one of them

Usage: portos devices commands [OPTIONS] [DISPATCH_ID]

Arguments:
  [DISPATCH_ID]  A command's dispatch ID, as `devices control --json` prints it

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos wifedive`

```text
Start, end or inspect Wifedive calls on this computer

Usage: portos wifedive [OPTIONS] <COMMAND>

Commands:
  start           Start a call. Only one runs at a time: a second start exits 7
  stop            End the call (gracefully: it says goodbye to the server first)
  say             Say TEXT in the call, as typed text; starts a call first when none runs
  status          Show the call state, connect timings, queue overflow, video restarts and action latency
  forget-history  Forget saved tasks, notes and conversation history. Keep recordings and the call list
  delete-data     Delete saved Wifedive data on this computer, including all recordings
  history         Show recent calls from disk, newest first. No daemon needed
  displays        List the displays a call could see, and the one the instance grants
  analytics       Show or change the usage statistics choice (no daemon needed for `status`)
  timeline        Draw a recorded call's message, action and memory timings as one HTML page. No daemon needed
  help            Print this message or the help of the given subcommand(s)

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos wifedive start`

```text
Start a call. Only one runs at a time: a second start exits 7

Usage: portos wifedive start [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --record        Save the call locally, including screen, audio and text
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos wifedive stop`

```text
End the call (gracefully: it says goodbye to the server first)

Usage: portos wifedive stop [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos wifedive say`

```text
Say TEXT in the call, as typed text; starts a call first when none runs

Usage: portos wifedive say [OPTIONS] <TEXT>

Arguments:
  <TEXT>  What to say (at most 8192 bytes of UTF-8)

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --record        Save the call locally if this command starts it
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos wifedive status`

```text
Show the call state, connect timings, queue overflow, video restarts and action latency

Usage: portos wifedive status [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos wifedive forget-history`

```text
Forget saved tasks, notes and conversation history. Keep recordings and the call list

Usage: portos wifedive forget-history [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --yes           Confirm that the next call should start fresh
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos wifedive delete-data`

```text
Delete saved Wifedive data on this computer, including all recordings

Usage: portos wifedive delete-data [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --yes           Confirm deletion, including recorded screen, audio and text
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos wifedive history`

```text
Show recent calls from disk, newest first. No daemon needed

Usage: portos wifedive history [OPTIONS]

Options:
      --home <DIR>           Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
  -n <N>                     Maximum number of entries to show (default: all retained entries)
      --instance <INSTANCE>  The Wifedive instance whose history to read [default: wifedive]
      --no-ephemeral         Fail instead of starting a temporary runtime when no daemon is running
      --json                 Print machine-readable JSON
  -h, --help                 Print help
```

## `portos wifedive displays`

```text
List the displays a call could see, and the one the instance grants

Usage: portos wifedive displays [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos wifedive analytics`

```text
Show or change the usage statistics choice (no daemon needed for `status`)

Usage: portos wifedive analytics [OPTIONS] [COMMAND]

Commands:
  status  Show whether usage statistics are on, what turned them off, the stored client id and the last events sent (the default)
  on      Turn usage statistics on (the default)
  off     Turn usage statistics off; the stored client id is deleted
  record  Record one event (the tray's install and update pings, setup steps, error cards and menu items), a JSON object such as `{"event":"wd_feature","name":"screen"}`
  help    Print this message or the help of the given subcommand(s)

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos wifedive analytics status`

```text
Show whether usage statistics are on, what turned them off, the stored client id and the last events sent (the default)

Usage: portos wifedive analytics status [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos wifedive analytics on`

```text
Turn usage statistics on (the default)

Usage: portos wifedive analytics on [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos wifedive analytics off`

```text
Turn usage statistics off; the stored client id is deleted

Usage: portos wifedive analytics off [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos wifedive analytics record`

```text
Record one event (the tray's install and update pings, setup steps, error cards and menu items), a JSON object such as `{"event":"wd_feature","name":"screen"}`

Usage: portos wifedive analytics record [OPTIONS] <EVENT>

Arguments:
  <EVENT>  The event, as JSON

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos wifedive timeline`

```text
Draw a recorded call's message, action and memory timings as one HTML page. No daemon needed

Usage: portos wifedive timeline [OPTIONS] <DIR>

Arguments:
  <DIR>  The recording directory (it holds `index.jsonl`)

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --out <OUT>     Where to write the page (default: `timeline.html` in the recording directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos plugin`

```text
Manage installed plugins

Usage: portos plugin [OPTIONS] <COMMAND>

Commands:
  list     List installed plugin releases
  install  Install a plugin release from a local directory containing plugin.toml
  remove   Remove an installed plugin release no instance file uses
  keygen   Create a plugin signing key; prints the public key for `[plugins] trusted_keys`
  sign     Sign a plugin release directory, writing its plugin.sig
  help     Print this message or the help of the given subcommand(s)

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos plugin list`

```text
List installed plugin releases

Usage: portos plugin list [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos plugin install`

```text
Install a plugin release from a local directory containing plugin.toml

Usage: portos plugin install [OPTIONS] --from <DIR>

Options:
      --from <DIR>
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --force         Replace an installed release with the same version
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos plugin remove`

```text
Remove an installed plugin release no instance file uses

Usage: portos plugin remove [OPTIONS] <ID> <VERSION>

Arguments:
  <ID>       Plugin ID, e.g. `philips-hue`
  <VERSION>  The release's version

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos plugin keygen`

```text
Create a plugin signing key; prints the public key for `[plugins] trusted_keys`

Usage: portos plugin keygen [OPTIONS] --out <FILE>

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --out <FILE>    Where to write the private key. It must not exist
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos plugin sign`

```text
Sign a plugin release directory, writing its plugin.sig

Usage: portos plugin sign [OPTIONS] --key <FILE> <DIR>

Arguments:
  <DIR>  Release directory containing plugin.toml

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --key <FILE>    Private key file from `portos plugin keygen`
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos doctor`

```text
Check this installation for problems (offline; never prints secrets)

Usage: portos doctor [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos events`

```text
Print the daemon's events as they happen: instance status, applies, attribute changes

Usage: portos events [OPTIONS]

Options:
      --home <DIR>     Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --type <TYPE>    Only these types: `instance`, `apply`, `attributes`, `routes`. Repeatable
      --count <COUNT>  Stop after this many events
      --no-ephemeral   Fail instead of starting a temporary runtime when no daemon is running
      --json           Print machine-readable JSON
  -h, --help           Print help
```

## `portos logs`

```text
Print the daemon's log lines as it writes them (only lines from now on)

Usage: portos logs [OPTIONS]

Options:
      --count <COUNT>  Stop after this many lines
      --home <DIR>     Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral   Fail instead of starting a temporary runtime when no daemon is running
      --json           Print machine-readable JSON
  -h, --help           Print help
```

## `portos secrets`

```text
Store credentials that plugins request, such as a Hue application key

Usage: portos secrets [OPTIONS] <COMMAND>

Commands:
  set   Store a secret for an instance, reading the value from stdin
  help  Print this message or the help of the given subcommand(s)

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos secrets set`

```text
Store a secret for an instance, reading the value from stdin.

The plugin's manifest must list the name under `permissions.secrets`. The value is never printed or logged; a running instance reads it the next time it starts.

Usage: portos secrets set [OPTIONS] <INSTANCE> <NAME>

Arguments:
  <INSTANCE>
          Instance ID, e.g. `hue`

  <NAME>
          Secret name, e.g. `application-key`

Options:
      --home <DIR>
          Installation home (default: $`PORTOS_HOME`, then the per-user data directory)

      --no-ephemeral
          Fail instead of starting a temporary runtime when no daemon is running

      --json
          Print machine-readable JSON

  -h, --help
          Print help (see a summary with '-h')
```

## `portos cloud`

```text
Port OS Cloud connection

Usage: portos cloud [OPTIONS] <COMMAND>

Commands:
  status     Show the Port OS Cloud link state
  link       Link this installation to Port OS Cloud (device-code flow)
  unlink     Unlink from Port OS Cloud
  token      Print the link's access token, alone on one line, to inject into something that must not hold the refresh token
  publish    Share an instance's devices with Port OS Cloud (`[cloud] publish = true`)
  unpublish  Stop sharing an instance's devices with Port OS Cloud
  help       Print this message or the help of the given subcommand(s)

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos cloud status`

```text
Show the Port OS Cloud link state

Usage: portos cloud status [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos cloud link`

```text
Link this installation to Port OS Cloud (device-code flow)

Usage: portos cloud link [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-browser    Only print the link address; do not open it in a browser
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --no-wait       Ask the running daemon to start the link and print its code and address at once; the daemon waits for approval
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos cloud unlink`

```text
Unlink from Port OS Cloud

Usage: portos cloud unlink [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos cloud token`

```text
Print the link's access token, alone on one line, to inject into something that must not hold the refresh token

Usage: portos cloud token [OPTIONS] --export

Options:
      --export        Print the access token, refreshing it first when it has under 10 minutes left. Required: a token is never printed by accident
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos cloud publish`

```text
Share an instance's devices with Port OS Cloud (`[cloud] publish = true`)

Usage: portos cloud publish [OPTIONS] <INSTANCE>

Arguments:
  <INSTANCE>  The instance ID, as in `portos instances list`

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos cloud unpublish`

```text
Stop sharing an instance's devices with Port OS Cloud

Usage: portos cloud unpublish [OPTIONS] <INSTANCE>

Arguments:
  <INSTANCE>  The instance ID, as in `portos instances list`

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos service`

```text
Run the daemon as a per-user service (systemd on Linux, launchd on macOS)

Usage: portos service [OPTIONS] <COMMAND>

Commands:
  install    Register and start `portos daemon` for this home as a per-user service
  uninstall  Stop the per-user service and remove its definition. The home is kept
  help       Print this message or the help of the given subcommand(s)

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos service install`

```text
Register and start `portos daemon` for this home as a per-user service

Usage: portos service install [OPTIONS]

Options:
      --dry-run       Print the service definition and commands without changing anything
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos service uninstall`

```text
Stop the per-user service and remove its definition. The home is kept

Usage: portos service uninstall [OPTIONS]

Options:
      --dry-run       Print what would be removed without changing anything
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```

## `portos update`

```text
Update this archive install from a signed release (a directory or the release channel)

Usage: portos update [OPTIONS]
       portos update <COMMAND>

Commands:
  check  Ask the release channel for its signed release and say whether it is newer; changes nothing
  help   Print this message or the help of the given subcommand(s)

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --from <DIR>    A release directory: release.json, release.json.sig and the archives
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
      --url <URL>     The release channel to download from (default: `[update] url` in portos.toml)
      --rollback      Put back the binary the last update replaced (`portos.old`), keeping this one as `portos.old`
      --dry-run       Verify the release and say what would change, without changing anything
  -h, --help          Print help
```

## `portos update check`

```text
Ask the release channel for its signed release and say whether it is newer; changes nothing

Usage: portos update check [OPTIONS]

Options:
      --home <DIR>    Installation home (default: $`PORTOS_HOME`, then the per-user data directory)
      --url <URL>     The release channel (default: `[update] url` in portos.toml)
      --no-ephemeral  Fail instead of starting a temporary runtime when no daemon is running
      --json          Print machine-readable JSON
  -h, --help          Print help
```
