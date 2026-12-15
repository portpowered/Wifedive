# Configuration reference

All configuration lives in the home directory (see [the CLI guide](../guides/cli.md#the-home-directory)). Files are TOML. Unknown keys are errors, so a typo shows up in `portos config validate` instead of being ignored.

A drift test (`crates/portos-config/tests/reference_docs.rs`) fails if a key in the configuration model is missing from this page.

## `config/portos.toml`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `schema_version` | integer | required | Must be `1`. |
| `daemon.name` | string | `"Port OS"` | Display name of this installation. |
| `daemon.log_level` | string | `"info"` | Default log filter for `daemon`, `app-server` and `mcp` when `PORTOS_LOG` is unset. Any [`tracing` filter](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html) works, e.g. `"debug"` or `"warn,portos_runtime=debug"`. Other commands log at `warn`. |
| `plugins.trusted_keys` | list of strings | `[]` | Public keys (`ed25519:<base64>`) whose signed plugins load. See [plugin signatures](../guides/cli.md#plugin-signatures). Official Port OS release keys are not built in yet. |
| `plugins.allow_unsigned` | bool | `false` | Also load unsigned plugins and plugins signed by keys not in `trusted_keys`. For development only. A signature that does not match the files is refused either way. Not needed for the plugins bundled with your installation: a release whose files are the same as the bundled copy beside the running `portos` loads either way (see [plugin signatures](../guides/cli.md#plugin-signatures)). |
| `runtimes.python.manager` | string | `"uv"` | Python environment manager (Release 2, M6). |
| `runtimes.python.default_version` | string | `"3.13"` | Python version for plugins that do not pin one (M6). |
| `runtimes.python.allow_system_python` | bool | `false` | Run Python plugins with the `python3` or `python` on `PATH`. Required for Python plugins until the managed runtime arrives (M6). For development: the system Python is not pinned, so `runtime.python` is only a minimum. |
| `device_client.enabled` | bool | `false` | Run the built-in Port OS device client (M3). It makes no network connection until `portos cloud link`. While it is `false`, every command from Port OS Cloud is refused, even for a published instance. |
| `device_client.provider` | string | `"portos"` | The cloud provider the device client links to. |
| `device_client.auth_url` | string | `"https://auth.portoperatingsystem.com"` | The Port OS token service. Change it only to link to a staging or test service. It must be `https://`, except on a loopback address (`127.0.0.1`, `::1`, `localhost`). |
| `device_client.api_url` | string | `"https://api.portoperatingsystem.com"` | The Port OS REST API the link's tokens are for. Change it together with `auth_url`. |
| `device_client.gateway_url` | string | `"wss://devices.portoperatingsystem.com/devices/{authLinkId}"` | The Port OS device gateway the daemon connects to while linked. `{authLinkId}` is replaced by the link's auth link. It must be `wss://`, except `ws://` on a loopback address. Change it together with `auth_url`. |
| `device_client.device_plugin_id` | string | `"port1/systems/zero/plugins/ba3ab3a3-c7ea-4eaa-90a7-4ecd28fe856f"` | The Port OS Cloud plugin a new link is paired with before the first connection: Port OS Cloud's Port OS Device plugin. Pairing sends the installation ID, the computer's name and the model `Port OS Desktop`. `""` turns pairing off, for a service that pairs links itself. See [pairing](../how-it-works/cloud-connection.md#pairing). |
| `desktop.enabled` | bool | `true` | Master switch for plugins that declare `permissions.desktop`, such as computer use. When `false`, every request to them is refused (`DENIED`), local ones included. |
| `desktop.remote_control` | bool | `false` | Allow Port OS Cloud to control desktop plugins. Cloud requests also need the instance's `cloud.publish`. |
| `mcp.allow_computer_use` | bool | `false` | Offer desktop plugins to local MCP clients (`portos mcp`, or `origin: "mcp"` on the local API). |
| `update.url` | string | none | The release channel `portos update` and `portos update check` download from: a base URL serving `release.json`, `release.json.sig` and the archives. It must be `https://`, except `http://` on a loopback address. No channel is built in yet, so without it `portos update` needs `--from` or `--url`. |

## `config/instances.d/<file>.toml`

One file per plugin instance. The file name does not matter; `instance.id` does.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `schema_version` | integer | required | Must be `1`. |
| `instance.id` | string | required | Unique ID; used in route IDs and the data directory `instances/<id>/data`. Changing it makes a new instance (see [renaming an instance](../how-it-works/plugins.md#renaming-an-instance)). |
| `instance.plugin` | string | required | Installed plugin ID. |
| `instance.version` | string | required | Installed plugin version. |
| `instance.enabled` | bool | `true` | `false` stops the instance and withdraws its routes; its data is kept. |
| `lifecycle.mode` | string | `"always"` | `always`: start with the runtime. `on-demand`: start for a command and stop after `idle_timeout_seconds` without one; its devices stay listed meanwhile (see [plugins](../how-it-works/plugins.md#on-demand-instances)). `user-session`: tied to the signed-in user session (M4). `manual`: never started automatically. |
| `lifecycle.idle_timeout_seconds` | integer | `300` | For `on-demand` only: how long the instance runs without a command, from 1 to 86400. Checked every 30 seconds. Changing it does not restart the worker. |
| `lifecycle.restart` | string | `"on-failure"` | `on-failure`: restart a crashed worker with jittered backoff, up to ten quick crashes in a row. `never`: leave it stopped. |
| `cloud.publish` | bool | `false` | Let Port OS Cloud send commands to this instance's routes once linked; commands for an unpublished instance are refused. While connected, a published instance's routes are declared to Port OS Cloud, so its devices appear there ([replies and events](../how-it-works/cloud-connection.md#replies-and-events)). `portos cloud publish <instance>` and `portos cloud unpublish <instance>` set it and keep the file's comments. |
| `config` | table | `{}` | Plugin-specific settings, checked against the plugin's `config.schema.json`. |

Example:

```toml
schema_version = 1

[instance]
id = "computer"
plugin = "computer-use"
version = "0.1.0"

[lifecycle]
mode = "always"
restart = "on-failure"

[config]
backend = "fake"
allowed_apps = ["fixture-app"]
```

### `computer-use` plugin settings (`[config]`)

| Key | Type | Default | Meaning |
|---|---|---|---|
| `backend` | `"native"` or `"fake"` | `"native"` | `native` controls this computer's real windows. It is built for Windows only so far; on macOS and Linux an instance with it does not start ([`BACKEND_UNAVAILABLE`](errors.md#backend_unavailable)). `fake` is a deterministic fixture app for tests and trying the plugin. |
| `name` | string | `"This computer"` | Display name of the route. |
| `allowed_apps` | array of app IDs | `[]` | Applications sessions may observe and control. Empty refuses every session (`CONSENT_REQUIRED`). `["*"]` allows every application (safeguard off; also with other names in the list). With the Windows `native` backend an app ID is the program's file name in lower case, such as `"notepad.exe"`. |
| `allow_display_capture` | bool | `false` | Allow whole-display `snapshot/get-snapshot`. |
| `session_ttl_seconds` | integer | `300` | Session lifetime. |
| `observation_ttl_seconds` | integer | `60` | How long an observation can be used to target input. |

### `agent` plugin settings (`[config]`)

The droid; see [the droid guide](../guides/agent-avatar.md). `portos agent setup`, `portos agent settings set` (and the tray's Droid settings… window), `portos agent avatar` and `portos agent wake-enroll` write these for you. A change to any of them restarts the droid (`instances/update`): it applies from the next call, and a call in progress ends.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `name` | string | `"Droid"` | Display name of the `assistant` route, and the droid's name in its instructions. |
| `codex_path` | string | the Codex Port OS ships beside the worker, then `PATH` | The Codex executable (`codex`, or `codex.exe`/`codex.cmd` on Windows). `portos agent setup --codex` sets it. Set it to use another Codex, such as the patched one `voice = "realtime"` needs. |
| `portos_path` | string | beside the worker, then `PATH` | The `portos` executable the droid's Codex runs as its `portos` MCP server (`portos --home <home> mcp`). `portos agent setup` sets it to itself. |
| `model` | string | the default of the models Codex lists for your account | The Codex model for agent turns. Unset, the droid asks Codex which models your account has and uses the one Codex marks as its default (the daemon log says which). |
| `voice` | `"live"`, `"realtime"` or `"off"` | `"live"` | `live`: a GPT-Live (realtime v3) voice call; works with the stock Codex. `realtime`: the Realtime API (v2); needs the patched Codex. `off`: no voice call, captions only. |
| `voice_name` | string | the voice's own | The voice the droid speaks in: a GPT-Live voice the droid's Codex lists (`thread/realtime/listVoices`, `v3`), such as `aube`, `juniper`, `himari`, `miko` or `hanul`, with `voice = "live"`, or a Realtime API voice it lists (`v2`: `alloy`, `ash`, `ballad`, `cedar`, `coral`, `echo`, `marin`, `sage`, `shimmer`, `verse` on Codex 0.171) with `voice = "realtime"`. Lowercase letters, at most 32 ([`VOICE_NAME_INVALID`](errors.md#voice_name_invalid)). On `live` a name Codex does not list is left out of the call (the account's voice speaks); on `realtime` it falls back to `marin`. When Codex cannot be asked, Codex 0.171's lists stand in. Choosing an agent in the tray (Choose agent...) sets it, with `vrm` or `character`. It never changes your ChatGPT account's voice. |
| `live_instructions` | string, at most 4000 characters | none | Your persona and instructions for the voice: on `voice = "live"`, the first developer item of each call (`thread/realtime/start`'s `initialItems`), before Port OS's own rules for gestures and the camera, which stay. Unused on `realtime` and `off`. Longer is [`LIVE_INSTRUCTIONS_TOO_LONG`](errors.md#live_instructions_too_long). |
| `codex_instructions` | string, at most 8000 characters | none | More instructions for the droid's Codex brain: added to the end of the `AGENTS.md` in its Codex home, under "Your person's own instructions". Longer is [`CODEX_INSTRUCTIONS_TOO_LONG`](errors.md#codex_instructions_too_long). |
| `codex_reasoning_effort` | `"minimal"`, `"low"`, `"medium"`, `"high"`, `"xhigh"`, `"max"` or `"ultra"` | Codex's default | The reasoning effort for agent turns: `model_reasoning_effort` in the droid's Codex `config.toml`. Not every model takes every effort: `portos agent settings --json` lists each model's. Anything else is [`REASONING_EFFORT_INVALID`](errors.md#reasoning_effort_invalid). |
| `codex_service_tier` | `"default"`, `"priority"`, `"flex"` or `"ultrafast"` | Codex's default | The service tier for agent turns: `service_tier` in the droid's Codex `config.toml`. `priority` is ChatGPT's Fast mode: on `gpt-6.1-terra` it took a see-and-click step from about 1.7 s to 1.2 s. Not every model has every tier (`model/list` says which). Anything else is [`SERVICE_TIER_INVALID`](errors.md#service_tier_invalid). |
| `direct_speech` | bool | `false` | On a `voice = "live"` call, the Codex brain hears you directly: each line you say starts a turn, or, while one runs, reaches the brain before its next step without stopping it (`thread/inject_items`). GPT-Live only listens, and says the brain's messages as the brain writes them; it is told never to answer or hand work over itself. Off, GPT-Live talks with you and hands work to the brain. Unused on `realtime` and `off`. |
| `direct_screen` | bool | `false` | With `direct_speech`, each line you say reaches the brain with a picture of the window in front, taken through the `computer` instance (so only an allowed application's window, in a computer-use session), with the IDs to act on it: "what is on my screen?" is answered in one step, without the brain looking first. The picture goes to the model only with a line you said during a call. Off, the brain looks only when it decides to. |
| `camera` | bool | `false` | During a voice call (`live` or `realtime`), the droid sees through the camera. Its Codex brain gets a `camera` tool that returns the current still frame (a JPEG of at most 640 px and 64 KiB) when you ask what it sees. On `realtime`, each time you start speaking (at most every 3 seconds) one frame that fits one data-channel message also goes to the realtime model with your turn; the two newest stay in the conversation. Frames are never stored or logged. With `voice = "off"` the camera stays off. `false` never opens the camera. |
| `sounds` | bool | `true` | The droid's window plays short tones, like Echo's: a rising tone when a call starts, a chime when it connects, and a falling tone when it ends (a lower one when it fails). They play only on this computer, never into the call. `false` mutes them. |
| `wake_engine` | `"template"`, `"tone"` or `"off"` | `"template"` | `template`: the wake word enrolled with `portos agent wake-enroll`. `tone`: a sustained 1 kHz tone, for tests and demos. `off`: no wake word; click the droid or send `start-session`. |
| `wake_model` | string | none | The enrolled wake word (`wake.json`). Required when `wake_engine` is `template` ([`WAKE_MODEL_REQUIRED`](errors.md#wake_model_required)). |
| `wake_threshold` | number, 0 to 1 | `0.5` | The similarity to an enrolled recording at which the `template` engine wakes. Higher wakes less often. |
| `wake_wav` | string | none | Read wake audio from this WAV file, once at real-time pace, instead of the microphone. For tests and demos. |
| `call_wav` | string | none | On Windows, the droid window's microphone plays this WAV file once, from the moment a call opens it, then silence, instead of the real microphone (Chromium's fake capture device). For tests and demos of a voice call. |
| `microphone_device` | string | the default input device | The input device whose name contains this, in any case. |
| `avatar` | `"window"` or `"none"` | `"window"` | `window` opens the avatar window. `none` serves the avatar page on loopback only (tests, or another screen). |
| `avatar_port` | integer, 0 to 65535 | `0` | The loopback port of the avatar page server; `0` picks a free one. |
| `vrm` | string | none | The character's VRM model (VRM 0.x or 1.0, at most 48 MiB). Without one, or if the file is missing, the droid is a pair of eyes. `portos agent avatar` sets it. |
| `character` | string | none | The character's [character pack](character-pack.md): its folder (or its `character.json`). It is drawn instead of `vrm`; if it cannot be loaded, the droid falls back to `vrm`, then the eyes, and says why in its status. Only a pack installed with Port OS (`agents/<id>` beside `portos`) or by `portos agent avatar --trust` (`data/character`) is loaded ([trust](character-pack.md#trust)). `portos agent avatar`, `portos agent setup` (Claudia, for a new droid) and the tray's Choose agent... set it. |
| `session_idle_seconds` | integer, 5 to 3600 | `30` | How long a session waits without speech or replies before it ends. A session whose voice call is up does not end this way unless `hang_up_when_quiet` is on: the call stays until you hang up, or the droid does. It does not end while the window's voice call is being set up, or while Codex works on something the call asked for (up to 15 minutes), and counts from when the call is up or the work ends. |
| `hang_up_when_quiet` | bool | `false` | A voice call that has been quiet for `session_idle_seconds` ends, as before. Off, a call is a constant companion: it ends only when you hang up or the droid does (its `end_call` tool, when you say goodbye). |
| `unattended` | bool | `true` | Safeguards off: the droid's Codex runs with `sandbox_mode = "danger-full-access"` and `approval_policy = "never"`. `false` uses `workspace-write` and `on-request`; the droid refuses approval requests, so commands that need one do not run. |

## `plugins/<id>/<version>/plugin.toml`

Written by plugin authors; read when an instance uses the plugin.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `manifest_version` | integer | required | Must be `1`. |
| `plugin.id` | string | required | Plugin ID; must match the install directory. |
| `plugin.version` | string | required | Release version; must match the install directory. |
| `plugin.name` | string | required | Display name. |
| `protocol.minimum` | integer | required | Lowest plugin protocol version the worker speaks. |
| `protocol.maximum` | integer | required | Highest plugin protocol version the worker speaks. The runtime speaks version 1. |
| `protocol.transport` | string | required | `"stdio-jsonrpc"`. |
| `runtime.kind` | string | required | `native` or `python`. Python plugins need `runtimes.python.allow_system_python` until M6. |
| `runtime.executable` | string | — | Native: path to the worker inside the plugin directory, without `.exe`. |
| `runtime.python` | string | — | Python: required interpreter version, `MAJOR.MINOR`. With the system Python it is a minimum; the worker exits with a message if the interpreter is older. |
| `runtime.entrypoint` | string | — | Python: the `.py` script to run, inside the plugin directory. It runs as `python -E -s -B <script>`, so modules beside it (such as a vendored `portos_sdk`) import, and no bytecode is written into the plugin directory. |
| `runtime.lockfile` | string | — | Python: locked dependency file (M6). |
| `instance.config_schema` | string | — | JSON Schema file for the instance `[config]` table. |
| `instance.state_schema_version` | integer | `1` | Version of the plugin's stored data layout. |
| `instance.process_model` | string | `"per-instance"` | One worker process per instance. |
| `execution.max_concurrent_requests` | integer | `8` | Requests the host sends the worker at once; more are queued. |
| `execution.startup_timeout_ms` | integer | `30000` | Time allowed for the worker to start. |
| `execution.shutdown_timeout_ms` | integer | `10000` | Time allowed for a clean stop before the worker is killed. |
| `permissions.local_network` | bool | `false` | The worker may use the local network. |
| `permissions.secrets` | array of strings | `[]` | Secret names the worker may request from the host. |
| `permissions.desktop` | bool | `false` | The worker controls the desktop; subject to the `desktop` and `mcp` policy above. |
| `artifacts` | table | `{}` | `"relative/path" = "sha256:<hex>"`; each file is verified when the plugin loads. |

## `layout.toml`

Optional, in the home itself (not under `config/`). It moves the configuration and the cache out of the home; see [the home directory](../guides/cli.md#the-home-directory). The Debian package writes one. Unknown keys are errors.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `config_dir` | absolute path | `<home>/config` | Where `portos.toml`, `instances.d/` and `policies.d/` are. |
| `cache_dir` | absolute path | `<home>/cache` | Disposable downloads. |

## `plugins/<id>/<version>/plugin.sig`

Written by `portos plugin sign`; optional. A TOML file with three keys:

| Key | Meaning |
|---|---|
| `format` | `"portos-plugin-signature-v1"`. |
| `key` | The signer's public key, `ed25519:<base64>`. |
| `signature` | Base64 Ed25519 signature over the signed statement. |

The signed statement is the line `portos-plugin-signature-v1`, then one line `<sha256 hex> <path>` for every file in the release except `plugin.sig`, sorted by path, with `/` separators. Symbolic links are not allowed in a signed release. Whether the key is trusted is decided by `plugins.trusted_keys`.
