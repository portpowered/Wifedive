# Troubleshooting

This guide helps you find out what is wrong and where to look next. Every error Port OS reports has an entry in the [error reference](../reference/errors.md) that says what it means and what to do; this guide links to those entries rather than repeating them.

## Start with `portos doctor`

```sh
portos doctor
```

`portos doctor` checks the installation without changing it and without using the network:

- the configuration, including plugin trust and the Python opt-in;
- the installation identity;
- every secret an enabled instance needs;
- installed plugin releases that cannot be read;
- whether a daemon is running;
- the Port OS Cloud link: its addresses, a stored link that cannot be read, and a link that Port OS Cloud cannot use.

Each line says `ok`, `warn` or `fail` and names the problem. It never prints secret values. It exits with code 1 if any check fails. `portos doctor --json` gives the same checks as JSON.

Two more commands show the current state:

```sh
portos status                    # the home in use, whether a daemon runs, instances and the cloud link
portos instances list            # each instance's status and its last error
```

## Read the exit code

Every `portos` command exits with a documented code. The [exit code table](cli.md#exit-codes) says what each one means. In short:

| Code | Look at |
|---|---|
| 1 | The message on stderr, and `portos doctor` |
| 2 | The command's `--help` |
| 3 | [The configuration is invalid](#the-configuration-is-invalid) |
| 4 | [No daemon, or the home is busy](#no-daemon-or-the-home-is-busy) |
| 5 | [No daemon, or the home is busy](#no-daemon-or-the-home-is-busy) |
| 6 | [`OUTCOME_UNKNOWN`](../reference/errors.md#outcome_unknown): the device may have acted |
| 7 | [`NOT_FOUND`](../reference/errors.md#not_found) or [`CONFLICT`](../reference/errors.md#conflict) |
| 8 | [`DENIED`](../reference/errors.md#denied); see [computer use is refused](#computer-use-is-refused) and [an update is refused](#an-update-is-refused) |

The message names the error type, and often a reason such as `CONSENT_REQUIRED`. Look up either in the [error reference](../reference/errors.md).

## Find the logs

Logs go to stderr. Where they end up depends on how the daemon runs: a terminal, the journal on Linux, or a `daemon.log` file on macOS and Windows. The table is in [running as a daemon or service](run-as-daemon.md#logs).

To see more, raise the log level, as described in [the CLI guide](cli.md#logs):

```sh
PORTOS_LOG=debug portos daemon
```

The daemon logs at `info` by default; other commands log only warnings. A plugin worker's own stderr output appears in the daemon's log at `info`, under the target `portos::worker`, with the instance ID.

## Common problems

### The configuration is invalid

Commands that need the configuration exit with code 3 ([`INVALID_CONFIG`](../reference/errors.md#invalid_config)). Find the problem:

```sh
portos config validate
```

It names each file and what is wrong with it. Unknown keys are errors, so a typo shows up here; the [configuration reference](../reference/config.md) lists every key.

A running daemon is not stopped by an invalid change. It keeps running the last configuration it accepted, logs the problem, and applies the configuration as soon as it is valid again, within about a second of the fix or at once with `portos config apply`. A daemon that starts with an invalid configuration runs the last one it accepted on this home instead, with nothing shared with Port OS Cloud, and `portos status` says so; with no such copy it starts no instances until you fix it. See [when a bad edit lands](../how-it-works/configuration.md#when-a-bad-edit-lands).

If the home's `layout.toml` cannot be read, has an unknown key or a relative path, every command exits with code 3 and names the file; see [the home directory](cli.md#the-home-directory).

### A plugin keeps restarting

When a plugin worker exits unexpectedly, `portos instances list` shows its instance as `backoff`, with the error `worker exited unexpectedly`, and its devices become unavailable. The runtime starts it again after about a second, then waits about twice as long after each further crash, up to 30 seconds. A worker that ran for more than a minute before it crashed starts the count again. After ten quick crashes in a row it stops trying: the instance shows `degraded` with the error "the worker exited 10 times in a row". Fix the cause, such as the plugin's settings or the device it talks to, then run `portos config apply` to start it again.

A command that was running on the worker when it stopped fails with [`OUTCOME_UNKNOWN`](../reference/errors.md#outcome_unknown): check the device's state before you retry.

To find the cause, read the daemon's log: the worker's own stderr output is there, under `portos::worker`. To stop the restarts while you investigate, set `enabled = false` under `[instance]` in the instance's file, or `restart = "never"` under `[lifecycle]`; see the [configuration reference](../reference/config.md#configinstancesdfiletoml).

An instance shown as `degraded` did not start, stopped and is not restarted, or is running but failed its last health check. The error column says why:

- `the plugin reports a problem: ...` comes from the plugin itself, for example the Hue plugin when it cannot reach the bridge. The plugin keeps running; check the device or the network, and the instance returns to `ready` within about 30 seconds of the plugin recovering;
- `the worker did not answer a health check within 5 seconds`: the worker may be stuck. Run `portos config apply` after fixing the cause, or restart the daemon;

- the plugin may need a secret that is not set: `portos doctor` names each missing secret and the `portos secrets set` command that stores it;
- the plugin's files changed after it was installed: reinstall the plugin, then run `portos config apply`. Port OS never starts a worker from changed files.

### A plugin is refused as unsigned or untrusted

The runtime loads a plugin only if it is signed by a key in `[plugins] trusted_keys`, if its files are the same as the copy bundled with the running `portos`, or if `[plugins] allow_unsigned = true`. Otherwise the configuration is invalid (exit code 3), and the message says the plugin `is unsigned` or `is signed by` a key that is not trusted, `and is not the copy bundled with this portos`. `portos plugin list` shows each release's signature (`trusted`, `untrusted` or `unsigned`) and trust (`trusted-key`, `bundled`, `allow-unsigned` or `refused`).

A bundled plugin (computer use, the RTC receiver, the droid) that is refused is a copy from another build, usually left from before an upgrade: install it again from the `plugins` folder beside `portos` (`portos plugin install --force --from <folder>/plugins/<id>`, or `portos agent setup` for the droid), then run `portos config apply`. For any other plugin, trust the key it was signed with, or, for a plugin you are developing, allow unsigned plugins. Both are described in [plugin signatures](cli.md#plugin-signatures).

A signature that does not match the files is always refused, whatever the settings: a file was changed, added or removed after signing. Reinstall the plugin from its original release.

### No daemon, or the home is busy

You do not need a daemon. Without one, each command starts a temporary runtime, runs and stops again, and prints a hint on stderr; see [daemon or one-shot](cli.md#daemon-or-one-shot). `portos doctor` reports `not running; commands start a temporary runtime`, which is not a problem.

Exit code 4 means the command needs a daemon and none is running. This happens with `--no-ephemeral`, and with `portos config apply`, which applies the configuration in a running daemon. Start one with `portos daemon`, or [as a service](run-as-daemon.md).

Exit code 5 means another runtime owns the home. Only one can at a time:

- A second `portos daemon` for the same home, or `portos service install` while a daemon you started in a terminal runs. Use the running daemon, or stop it with `portos stop` first.
- A `portos mcp` or `portos app-server` session that started its own runtime because no daemon was running. Other commands cannot reach it. Close that session, or start a daemon before the AI tool or app, so the session uses the daemon.
- `portos stop` could not stop the daemon within 30 seconds.

### Port OS Cloud link problems

Run `portos cloud status` and `portos doctor`. Doctor warns when the computer is linked but Port OS Cloud cannot reach anything, because `[device_client] enabled` is off or no instance is shared.

| What you see | Entry |
|---|---|
| This computer is not linked | [`NOT_LINKED`](../reference/errors.md#not_linked) |
| `portos cloud link` refuses because it is already linked (exit code 7) | [`ALREADY_LINKED`](../reference/errors.md#already_linked) |
| The link was declined, or the code expired | [`LINK_DENIED`](../reference/errors.md#link_denied), [`LINK_EXPIRED`](../reference/errors.md#link_expired) |
| Port OS Cloud cannot be reached | [`CLOUD_UNREACHABLE`](../reference/errors.md#cloud_unreachable) |
| Port OS Cloud refused the request | [`CLOUD_REJECTED`](../reference/errors.md#cloud_rejected) |
| The computer was removed from your account | [`GRANT_REVOKED`](../reference/errors.md#grant_revoked) |
| A remote command arrived too late | [`COMMAND_EXPIRED`](../reference/errors.md#command_expired) |

The `connection` field of `portos cloud status` and what each value means are in [connecting to Port OS Cloud](connect-to-port-os.md#when-something-goes-wrong). Local devices keep working whatever the state of the link.

### Computer use is refused

Computer use is refused (exit code 8, [`DENIED`](../reference/errors.md#denied)) before anything happens on the screen when:

- `[desktop] enabled = false` in `portos.toml`, which refuses every request, local ones included;
- an MCP client asks without `[mcp] allow_computer_use = true`;
- Port OS Cloud asks without `[desktop] remote_control = true`.

The computer-use plugin also refuses on its own. The reason says which rule applied:

| Reason | Entry |
|---|---|
| No applications are allowed | [`CONSENT_REQUIRED`](../reference/errors.md#consent_required) |
| The application is not allowed | [`TARGET_NOT_ALLOWED`](../reference/errors.md#target_not_allowed) |
| The operating system has not granted screen capture or input | [`PERMISSION_DENIED`](../reference/errors.md#permission_denied) |
| No desktop session can be reached | [`SESSION_UNAVAILABLE`](../reference/errors.md#session_unavailable) |
| The session ended | [`SESSION_EXPIRED`](../reference/errors.md#session_expired) |
| The screen changed since the last observation | [`STALE_OBSERVATION`](../reference/errors.md#stale_observation) |
| The backend cannot do it | [`UNSUPPORTED_OPERATION`](../reference/errors.md#unsupported_operation) |

The settings are described under [Policy](cli.md#policy). On Windows and on Linux under X11 the `native` backend controls real windows (on Linux it binds to `DISPLAY`, or to the active local X11 login of the same user, and answers [`SESSION_UNAVAILABLE`](../reference/errors.md#session_unavailable) when there is none); on macOS only the `fake` backend for testing exists so far, so an instance with `backend = "native"` does not start there ([`BACKEND_UNAVAILABLE`](../reference/errors.md#backend_unavailable)).

### An update is refused

`portos update` changes nothing when it refuses a release. Each reason has an entry under [Updates](../reference/errors.md#updates) in the error reference. Builds available today have no release key and refuse with [`UPDATE_NO_TRUSTED_KEY`](../reference/errors.md#update_no_trusted_key). An install from an installer or package manager is refused with [`UPDATE_MANAGED_INSTALL`](../reference/errors.md#update_managed_install); upgrade it the way it was installed. See [upgrading Port OS](upgrade.md).

## When you report a problem

Include the output of `portos --version` and `portos doctor --json`. Neither prints secrets. Logs can contain device names and instance IDs, so read them before you share them.
