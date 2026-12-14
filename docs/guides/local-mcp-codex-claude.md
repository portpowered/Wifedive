# Use Port OS from Codex or Claude Code

`portos mcp` is a local [Model Context Protocol](https://modelcontextprotocol.io) server. An AI coding tool on this computer starts it and can then find and control your devices. Nothing goes through Port OS Cloud: the tool talks to `portos` on stdio, and `portos` talks to your plugins.

Desktop control (computer use) is off for MCP clients until you turn it on, below.

## Add it to your tool

Codex reads its servers from `~/.codex/config.toml`:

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

If `portos` is not on the `PATH` the tool sees, give its full path as the command. To use a home other than [the default](cli.md#the-home-directory), add `"--home", "<DIR>"` to the arguments.

## What the tool can do

The server offers three tools:

| Tool | What it does |
|---|---|
| `endpoint_query` | Lists devices and services (routes) with their capability interfaces, availability and last known attributes. Filters by a name or ID substring and by an interface such as `power`. Read-only. |
| `endpoint_show` | Reads the current attributes of one route from its plugin. Read-only. |
| `control` | Sends one capability message, such as `power/turn-off`, to one route. |

A target is a route ID from `endpoint_query`, `instance/native-id`, a native ID or an exact display name. `control` never retries a command. An `OUTCOME_UNKNOWN` error means the device may or may not have acted, so the tool should read its state with `endpoint_show` before trying again.

Images a device returns, such as a computer-use observation, reach the tool as MCP image content.

## Daemon or not

When a daemon is running for the home, `portos mcp` sends everything to it, so the tool sees the same devices and state as your other programs. Without one, `portos mcp` starts a temporary runtime for the length of the session and stops it, with its plugin workers, when the tool closes the connection. If the daemon starts while such a session is open (at login, or from the tray), the session hands Port OS's home over to it: it lets its calls finish, stops its runtime, and sends everything to the daemon from then on. Run [the daemon or the service](run-as-daemon.md) if you use the tool often: plugins then start once, not per session.

## Allow desktop control

MCP clients are refused the computer-use plugin until you allow it in `config/portos.toml`:

```toml
[mcp]
allow_computer_use = true
```

Apply it with `portos config apply`, or let a running daemon pick it up. The computer-use plugin's own rules still apply: only the applications in its allowlist can be observed or controlled, and every session needs consent. See the [policy section of the CLI guide](cli.md#policy) and the [computer-use contract](../computer-use-contract.md).

On Windows, with the `native` backend, this controls the real windows of the programs in `allowed_apps`. On macOS and Linux only the deterministic `fake` backend exists so far, so there it controls a simulated desktop.

A program that forwards an assistant's requests to the [local API](../reference/local-api.md) itself, instead of using `portos mcp`, marks them with `"origin": "mcp"` so this same policy applies.

## When it does not work

- **The tool lists no Port OS tools.** Run `portos mcp` in a terminal: it should wait for input without printing anything on stdout. If it exits, the error is on stderr. Check that the tool starts the same `portos` you do.
- **No devices.** Run `portos devices list` for the same home. If that is empty too, see the [quickstart](cli.md#quickstart-from-nothing-to-a-controllable-device).
- **Desktop control is refused.** The error names `allow_computer_use`; see above. A `CONSENT_REQUIRED` error comes from the plugin's allowlist; see the [error reference](../reference/errors.md).
- For anything else, start with `portos doctor` and the [troubleshooting guide](troubleshooting.md).
