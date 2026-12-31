# Configuration reference

All configuration lives in the home directory (see [the CLI guide](../guides/cli.md#the-home-directory)). Files are TOML. Unknown keys are errors, so a typo shows up in `portos config validate` instead of being ignored.

A drift test (`crates/portos-config/tests/reference_docs.rs`) fails if a key in the configuration model is missing from this page.

## `config/portos.toml`

The [Windows Wifedive development script](../guides/cli.md#try-wifedive-from-a-build) sets `plugins.allow_unsigned = true` in its separate home so locally built releases can load. It preserves the original formatting and line endings outside the edit. The trust edit holds an exclusive lock on the empty `portos.toml.dev-trust.lock` file beside the config through validation and any rollback. It leaves a file that already permits unsigned plugins as it is.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `schema_version` | integer | required | Must be `1`. |
| `daemon.name` | string | `"Port OS"` | Display name of this installation. |
| `daemon.log_level` | string | `"info"` | Default log filter for `daemon`, `app-server` and `mcp` when `PORTOS_LOG` is unset. Any [`tracing` filter](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html) works, e.g. `"debug"` or `"warn,portos_runtime=debug"`. Other commands log at `warn`. |
| `plugins.trusted_keys` | list of strings | `[]` | Public keys (`ed25519:<base64>`) whose signed plugins load. See [plugin signatures](../guides/cli.md#plugin-signatures). Official Port OS release keys are not built in yet. |
| `plugins.allow_unsigned` | bool | `true` | Load unsigned plugins and plugins signed by keys outside `trusted_keys`. By temporary owner decision, this is on by default for now; turn it off to load only signed plugins. Installed releases whose files match the bundle are always trusted. A signature that does not match the files is refused either way. Existing homes keep their written value. See [plugin signatures](../guides/cli.md#plugin-signatures). |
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
| `mcp.computer_use_instance` | instance ID | unset | When MCP computer use is on, restrict desktop commands to this instance of the `computer-use` plugin. Without this key the switch covers every desktop plugin. The first opt-in through `portos agent computer-access --app` sets this key so other desktop plugins, including Wifedive, stay private. The restriction applies to all local MCP clients. It leaves CLI and cloud permissions unchanged. |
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
| `backend` | `"native"` or `"fake"` | `"native"` | `native` controls this computer's real windows. It is built for Windows and for Linux under X11 so far (on Linux: top-level windows, screenshots and XTEST input; no accessibility tree, no launching applications); on macOS an instance with it does not start ([`BACKEND_UNAVAILABLE`](errors.md#backend_unavailable)). `fake` is a deterministic fixture app for tests and trying the plugin. |
| `name` | string | `"This computer"` | Display name of the route. |
| `allowed_apps` | array of app IDs | `[]` | Applications sessions may observe and control. Empty refuses every session (`CONSENT_REQUIRED`). `["*"]` allows every application (safeguard off; also with other names in the list). With the Windows `native` backend an app ID is the program's file name in lower case, such as `"notepad.exe"`. |
| `allow_display_capture` | bool | `false` | Allow whole-display `snapshot/get-snapshot`. |
| `display_grant` | `"off"`, `"primary"` or `"monitor:<name>"` | `"off"` | The monitor a realtime computer-use worker (the droid's Wifedive call) may drive whole, instead of an app allowlist. `"primary"` is the primary monitor when the call starts; `"monitor:<name>"` names one the backend reports (on Windows its device name, such as `"monitor:\\\\.\\DISPLAY2"`). Any other value does not start the instance ([`DISPLAY_INVALID`](errors.md#display_invalid)). Port OS's own windows and windows of programs running as administrator stay off limits, and lock, logoff or turning it off ends the session ([`DISPLAY_GRANT_REQUIRED`](errors.md#display_grant_required), [`OUTSIDE_GRANT`](errors.md#outside_grant), [`OWN_WINDOW`](errors.md#own_window), [`ELEVATED_TARGET`](errors.md#elevated_target)). It changes nothing for app-allowlist sessions. Set it in this file; there is no prompt for it yet. |
| `session_ttl_seconds` | integer | `300` | Session lifetime. |
| `observation_ttl_seconds` | integer | `60` | How long an observation can be used to target input. |

### `wifedive` plugin settings (`[config]`)

The Wifedive plugin (Windows; it speaks the Skydive protocol). Drive its calls with [`portos wifedive`](../guides/cli.md#commands). A call sees the display its `display` setting grants (the primary display in this version; with `display` off or not set, every call is refused): the worker captures and encodes it (a GPU H.264 encoder is needed) and sends it to the server. Its desktop commands drive the real mouse and keyboard on that display only (see [`portos wifedive`](../guides/cli.md#commands)): never Port OS's own windows or a program running as administrator, and any key or button they hold is let go when the call ends, the computer locks, or the worker is restarted after a crash.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `display` | `"off"`, `"primary"` or `"monitor:<name>"` | `"off"` | The display the call sees, whole, and the only one its commands may act on (the same syntax as computer use's `display_grant`): the display grant. Absent or `"off"` grants nothing and refuses every call ([`DISPLAY_GRANT_REQUIRED`](errors.md#display_grant_required)). Setup's "Your screen" step and Droid settings write it only once you tick "I understand that it can click and type anywhere on this display"; setting it yourself here, or with `portos instances update`, is the same choice. What it grants: your agent will see this display and can click and type anywhere on it. It can't see or use the lock screen, admin prompts, or apps running as administrator. Close apps you don't want it to see, such as your password manager. A wrong value is `INVALID_CONFIG` (reason `DISPLAY_INVALID`). In this version only `"primary"` can be captured: an instance with `"monitor:<name>"` does not start ([`SCREEN_CAPTURE_UNAVAILABLE`](errors.md#screen_capture_unavailable)) rather than show another display, unless it calls a test `endpoint`. |
| `auth_file` | path | your own Codex sign-in, `$CODEX_HOME/auth.json` from the daemon's environment or `~/.codex/auth.json`, when that file exists. Otherwise the droid's private Codex home for the tray-provisioned Wifedive instance (the one setup signs in to), else that same own path | Where the worker reads the sign-in when a call starts. An explicit path takes precedence. The daemon or app-server passes the path when it starts the instance. Set `CODEX_HOME` on the daemon if you need to change the default for a manual installation. The worker uses the credentials only with `https://chatgpt.com`. |
| `endpoint` | URL | none | For tests only: a server on this computer to call instead of the real one. Refused unless its host is loopback (`INVALID_CONFIG`, reason `ENDPOINT_NOT_LOOPBACK`). A call to it does not watch your mouse and keyboard, so your input does not interrupt its commands, and it sees a still test picture, not your screen, and its commands go to a stand-in that changes nothing on this computer. |
| `trace` | bool | `false` | Write a redacted diagnostic trace in `<instance data dir>/traces/<UTC timestamp>-<n>.jsonl`. Keeps the last 10 traces. |
| `record` | bool | `false` | Settings' **Record calls on this computer**. A new install starts with recording off (setup writes `record = false`); an existing instance keeps its saved value, and without one a call is not recorded. Save the call locally in `<instance data dir>/recordings/<UTC timestamp>/`, including screen, audio, typed text and transcripts. The recording stops at 2 GiB and the call continues. |
| `microphone` | string, at most 256 characters | `""` | The microphone a call uses, by the name Windows shows for it (the tray's setup window and Settings pick it from a list). Empty: the default communications microphone, followed as Windows switches it. A microphone by that name that is not plugged in when a call starts gives way to the default one. A call to a test `endpoint` opens no microphone. |
| `analytics` | bool | `true` | Whether wifedive sends anonymous usage statistics (the setup window's **Usage statistics** step, Settings, [`portos wifedive analytics`](../guides/cli.md#usage-statistics), which lists what is sent). `DO_NOT_TRACK` or `WIFEDIVE_NO_ANALYTICS` set to anything but `0` in the daemon's environment, or the installer's `ANALYTICS=0`, turns them off whatever this says. Only our release builds send; a build from source has no sender. Turning it off deletes the stored client id (`analytics-id.json` in the instance's data directory). |
| `analytics_endpoint` | URL | none | For tests only: where usage statistics go instead of Google (a fake GA4 Measurement Protocol endpoint, such as the one in `portos-testkit`), as `http://127.0.0.1:<port>`. Refused unless its host is loopback (`INVALID_CONFIG`, reason `ENDPOINT_NOT_LOOPBACK`). Only a build with a sender uses it: a release build, or a test build with the plugin's `test-util` feature, which never sends to Google, even when built with the ids, and without this sends nothing. |
| `pointer_quiet_period_ms` | integer, 0 to 10000 | `0` | After real pointer input ends, desktop commands wait this many milliseconds before they resume. |
| `keyboard_quiet_period_ms` | integer, 0 to 10000 | `0` | The same after real keyboard input. |
| `click_quiet_period_ms` | integer, 0 to 10000 | `0` | The same after a real click. |
| `pointer_deadzone_px` | integer, 0 to 100 | `8` | Mouse movement counts as your input only once the cursor is this many logical pixels (scaled by the display's DPI) from where it rested; smaller jitter and moves with no change are ignored. Clicks, the wheel, drags and keys always count. `0` counts every movement. |
| `hotkey` | string or bool | `"off"` | Shortcut for **Talk** and **End call** while the Windows Wifedive window is open. Use a chord such as `"ctrl+alt+w"`, or `"off"` or `""` to disable. For compatibility, `true` selects Ctrl+Alt+W and `false` disables. |
| `performance_stats` | bool | `false` | Settings' **Show performance stats** (Ease of use). While a call is open, the route publishes the call's `perf` numbers about once a second on `portos events`, and the droid shows them on a small dark card under the character and its input line: clicks a second, clicks a minute, the mean reaction time and its split between the agent and this computer, for the whole call. The card is part of the droid's window, which screen capture leaves out, so the agent never sees it. `perf` is in `portos wifedive status --json` whatever this says (see [the CLI guide](../guides/cli.md#call-performance)). |
| `secure_desktop_wait_ms` | integer, 1000 to 600000 | `30000` | How long an administrator (UAC) prompt or another secure desktop may pause the call before it ends (a screen lock ends the call at once) ([`SECURE_DESKTOP`](errors.md#secure_desktop)). |
| `context_bitrate_kbps` | integer, 100 to 100000 | `2000` | The bitrate of the screen video the call sends, in kilobits a second. Lower it on a slow uplink. |
| `inspect_bitrate_kbps` | integer, 100 to 100000 | `20000` | The bitrate of the full-detail still a model's inspect asks for, in kilobits a second. |
| `video_base_fps` | integer, 1 to 240 | `30` | Screen video frames a second while nothing changes. Frames are timed just after the display shows a new picture (its composition time), so the gap can run up to 2 ms over 1/`video_base_fps` to stay aligned. Must not be higher than `video_max_fps` ([`VIDEO_FPS_ORDER`](errors.md#video_fps_order)). |
| `video_max_fps` | integer, 1 to 240 | `30` | The most screen video frames a second. A change goes out as soon as 1/`video_max_fps` has passed since the last frame; one that comes sooner waits, and the newest picture goes out. Raising it cuts the wait for a change (on a 60 Hz display, about 9 ms at 30, under 1 ms at 60) at the cost of more bandwidth. The encoders' H.264 level is the lowest whose macroblock rate takes the picture at this rate, so a raised rate stays in spec. |
| `video_hold_steady_ms` | integer, 0 to 1000 | `100` | For this long after the executor injects input (a click, a key press, typed text, a move, a wheel notch, a button or key up), no steady frame goes out, so the change the input brings finds the slot free and goes out the moment it arrives, provided 1/`video_max_fps` has passed since the last frame. A held steady frame goes out just after the first composite once the hold ends: at most this and a refresh past its slot, so a click with no visible effect leaves a gap of up to about 150 ms at the defaults. `0` turns this off. |
| `video_hold_early_changes` | boolean | `true` | While a click or key press waits for its result, a change that cannot show it yet (composed before the press, or the pointer the server's move just before a click draws) does not take the 1/`video_max_fps` slot: it is held, the newest replacing older ones, until a picture that can show the press arrives (with the avatar shown, one whose change reading shows more than the avatar), the press's prediction expires, or `video_hold_steady_ms` has passed since the press. The click's result then goes out the moment it arrives. A frame that must be a keyframe carries the held picture, so it can wait as long. Off with `video_hold_steady_ms` `0`. `false` sends such changes as they arrive. |
| `video_after_action_ms` | integer, 0 to 1000 | `0` | The first picture composed after an injected input goes out without waiting for its change reading (up to 2 ms while the avatar is shown) if it arrives within this long of the input. It goes out as `after_action`, counted as a change, even when only the avatar redrew in it. `0`, the default, turns this off: every picture waits for its reading, which is faster while the slot is held after input, since a picture where only the avatar redrew no longer takes the slot. |
| `video_predict_refreshes` | integer, 0 to 8 | `1` | After a click or key press, the composite (counting the one Windows starts at the next refresh as 1) that should first show its effect. When the next steady frame would come one refresh before that picture and the screen has not changed, it waits that one refresh, once per input. `0` turns this off. |
| `encoder_quality_vs_speed` | integer, 0 to 100 | `0` | The H.264 encoder's trade of picture quality for encode time (`CODECAPI_AVEncCommonQualityVsSpeed`): `0` is the fastest encode, `100` the best quality. The default favours speed: every frame reaches the model sooner, at the same bitrate. An encoder that does not take the setting keeps its own default; `portos wifedive status --json` lists it under `media.setup` (see [the CLI guide](../guides/cli.md#encoder-setup)). |
| `video_gpu_priority` | integer, 0 to 7 | `7` | The GPU scheduling priority of the call's capture, scaling and encoding (`IDXGIDevice::SetGPUThreadPriority`), so the screen video's GPU work is scheduled ahead of other programs' normal work. `0` leaves Windows's default. If Windows refuses the value, the call runs at the default and `media.setup.gpuPriority.refused` says so. |
| `video_capture` | string, `"duplication"` or `"graphics_capture"` | `"duplication"` | How the call captures the display. `"duplication"` is DXGI Desktop Duplication: the screen video's pictures are copied with the pointer drawn in, and mouse clicks are not delayed. `"graphics_capture"` is Windows Graphics Capture, which while it runs makes Windows hold each mouse button press until the next display refresh (about 10 ms a click at 60 Hz). When Desktop Duplication cannot start (a rotated display, a desktop picture in a format it can neither copy nor convert, such as 10-bit, a display on another GPU than the one that drives it, or Windows refusing it; a 16-bit float SDR desktop is converted, while an HDR display needs a picture Windows converted within 1 s), the call uses Graphics Capture and `media.setup.capture.fallback` says why. Both leave the droid's windows out of the picture (`WDA_EXCLUDEFROMCAPTURE`). |
| `input_step_ms` | integer, 1 to 100 | `8` | The pause between the steps of a drag or a long scroll. Raise it for an application that misses fast input. |
| `task_retention_days` | integer, 1 to 365 | `7` | No longer used. Accepted so saved settings stay valid; tasks are never removed. Items expire inside each server update, by their own `expires_at`. |
| `done_tasks_max` | integer, 0 to 1000 | `50` | No longer used. Accepted so saved settings stay valid; tasks are never removed. |
| `slow_action_threshold_ms` | integer, 0 to 600000 | `250` | Log a local breakdown when an action exceeds this end-to-end duration, including an action with feedback still pending. `0` turns off the slow-action log. |

Both task limits are instance settings only. Active tasks, tasks whose origin item is still present and tasks referenced by retained items, files or deferred lists survive both limits. Removing a task removes files it alone owns. [Forget history](../guides/cli.md#forget-wifedive-history) clears the entire memory store on demand.

Shortcut chords use the names of the main keys, such as `ctrl`, `alt`, `shift`, `win`, `space`, `f5` and letters. Put any distinct modifiers before the final key and separate the names with `+`. Names are case-insensitive. Plain `tab` is reserved for reviews and returns [`HOTKEY_INVALID`](errors.md#hotkey_invalid). A chord such as `shift+tab` is allowed. Windows can refuse to register a valid chord.

While a Wifedive review card is visible, pressing **Tab** alone continues the review without starting
the `keyboard_quiet_period_ms` timer. Windows still delivers the key to the foreground app. A press
on a replaced card cannot continue its replacement. Outside a review, plain Tab counts as ordinary
keyboard input. Modified Tab counts as ordinary input unless bound to a call shortcut. This includes
modifiers held by automation.

`get-status` answers with the instance's configured settings under `settings`, including `record`, `performance_stats` and the numeric tunables. The shortcut is reported as a chord string or `"off"`. A call reads its settings when it starts. Changing any `wifedive` setting (`portos instances update`, or the Droid settings window's Save) restarts the instance, so a call already running ends and the next call starts with the new values.

The top-level `thinking` flag in `get-status` can be true while an open call waits for a response to accepted text or microphone speech. Its 30-second timeout is fixed and independent of `secure_desktop_wait_ms`. See [the droid's call states](../guides/agent-avatar.md).

During and after a call, `portos wifedive status --json` returns `latency` with stage percentiles, the ten slowest actions, diagnostic counters and estimate labels. See [the CLI guide](../guides/cli.md#commands).

`get-displays` (`portos wifedive displays`) answers with every display (`id`, the name `monitor:<name>` takes; `primary`; `x`, `y`, `width` and `height` in pixels; `available`, whether a call can use it in this version, the primary display only) and the instance's `display`. Nothing is captured.

`record` (`portos wifedive analytics record <EVENT>`) queues one usage statistics event, such as `{"event": "wd_feature", "name": "screen"}`, and answers `{recorded}`: whether statistics are being sent. Only `wd_install`, `wd_update`, `wd_setup_step`, `wd_error` and `wd_feature` are taken this way, with the parameters [the table](../guides/cli.md#usage-statistics) lists; anything else is `INVALID_PARAMS` with reason [`ANALYTICS_EVENT_INVALID`](errors.md#analytics_event_invalid). `start-call` and `say` take `trigger` (`click`, `talk`, `wake_word`, `hotkey` or `cli`, the default) for the session's statistics, and `analytics: false` to send none for that call.

A setting of the wrong type, or a quiet period that is not a whole number from 0 to 10000, is `INVALID_CONFIG` with reason `SETTING_TYPE` (or `QUIET_PERIOD_RANGE` for a number out of range). Any other number outside its range is `INVALID_CONFIG` with reason `SETTING_RANGE`. A `video_base_fps` higher than `video_max_fps` is `INVALID_CONFIG` with reason `VIDEO_FPS_ORDER`.

### `agent` plugin settings (`[config]`)

The droid; see [the droid guide](../guides/agent-avatar.md). `portos agent setup`, `portos agent settings set` (and the tray's Droid settings… window), `portos agent avatar` and `portos agent wake-enroll` write these for you. A change to any of them restarts the droid (`instances/update`): it applies from the next call, and a call in progress ends.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `name` | string | `"Droid"` | Display name of the `assistant` route, and the droid's name in its instructions. |
| `codex_path` | string | the Codex Port OS ships beside the worker, then `PATH` | The Codex executable (`codex`, or `codex.exe`/`codex.cmd` on Windows). `portos agent setup --codex` sets it. Set it to use another Codex, such as the patched one `voice = "realtime"` needs. |
| `portos_path` | string | beside the worker, then `PATH` | The `portos` executable the droid uses for local MCP tools (`portos --home <home> mcp`). `portos agent setup` sets it to itself. |
| `model` | string | the default of the models Codex lists for your account | The Codex model for agent turns. Unset, the droid asks Codex which models your account has and uses the one Codex marks as its default (the daemon log says which). |
| `voice` | `"live"`, `"realtime"`, `"grok"`, `"wifedive"` or `"off"` | `"live"` | `grok` uses [Grok Voice](../guides/agent-avatar.md#grok-voice) with an xAI account grant or the `agent` instance secret `xai-api-key`. `live`: a GPT-Live (realtime v3) voice call; works with the stock Codex. `realtime`: the Realtime API (v2); needs the patched Codex. `wifedive`: the droid's window is the face of a wifedive call, which sees the screen and acts on it; the window never keeps the keyboard and shows in screen capture like any window. Talk, the character and the wake word start a call (`start-call`) on the `wifedive` route through `portos_path`, End call and Stop end it (`end-call`), the input line says typed text into it (`say`), and the window shows where the call is ([the droid guide](../guides/agent-avatar.md#2-talk-to-it)); it needs the `wifedive` plugin installed and running, and uses Codex for sign-in and short plan usage checks. A signed-in droid can call immediately. The reader exits after the check. Another agent's `start-session` is refused with [`WIFEDIVE_NOT_AVAILABLE`](errors.md#wifedive_not_available). `off`: no voice call, captions only. Anything else is [`VOICE_INVALID`](errors.md#voice_invalid). |
| `voice_name` | string | the voice's own | The voice the droid speaks in: a GPT-Live voice the droid's Codex lists (`thread/realtime/listVoices`, `v3`), such as `aube`, `juniper`, `himari`, `miko` or `hanul`, with `voice = "live"`, or a Realtime API voice it lists (`v2`: `alloy`, `ash`, `ballad`, `cedar`, `coral`, `echo`, `marin`, `sage`, `shimmer`, `verse` on Codex 0.171) with `voice = "realtime"`. Lowercase letters, at most 32 ([`VOICE_NAME_INVALID`](errors.md#voice_name_invalid)). On `live` a name Codex does not list is left out of the call (the account's voice speaks); on `realtime` it falls back to `marin`. When Codex cannot be asked, Codex 0.171's lists stand in. Choosing an agent in the tray (Choose agent...) sets it, with `vrm` or `character`. It never changes your ChatGPT account's voice. |
| `delegate_provider` | `"auto"`, `"grok"`, `"chatgpt"` or `"off"` | `"auto"` | Follow the voice. Grok Voice accepts any choice. GPT Live and Off can select either agent. GPT Realtime keeps ChatGPT and Skydive uses its own agent. |
| `grok_agent_model` | Grok text and vision model ID | `"grok-4.7"` | Model for delegated and typed tasks. The speech model stays separate. |
| `grok_agent_instructions` | string, at most 4,000 characters | none | Extra instructions for the Grok agent. |
| `grok_local_tools` | bool | `true` | Offer local Port OS device tools to the Grok agent. App windows still require explicit computer access. |
| `grok_camera` | bool | `false` | Allow the Grok agent to request a camera snapshot during a local voice call. This is separate from `camera` for ChatGPT. |
| `grok_auth` | `"account"` or `"api_key"` | `"api_key"` | Choose the saved Grok account grant or the `agent` instance secret `xai-api-key`. There is no implicit fallback between them. |
| `grok_model` | `"grok-voice-latest"` or `"grok-voice-3.0"` | `"grok-voice-latest"` | Speech-to-speech model for Grok. |
| `grok_voice` | string | `"eve"` | Built-in voice name or a custom voice ID. Stored separately from `voice_name`. |
| `grok_session_idle_seconds` | integer, 5 to 3600 | `20` | End a Grok call after this many seconds of quiet. Applies independently of `hang_up_when_quiet`. |
| `grok_speed` | number, 0.7 to 1.5 | `1.0` | Speech speed multiplier. |
| `grok_instructions` | string, up to 4,000 characters | none | Persona and instructions sent only to Grok. |
| `grok_reasoning_effort` | `"none"` or `"high"` | `"none"` | Reasoning effort during the call. |
| `grok_live_transcript` | bool | `true` | Ask Grok for partial input transcripts. |
| `grok_web_search` | bool | `true` | Allow Grok voice and background tasks to search the web. |
| `grok_x_search` | bool | `true` | Allow Grok voice and background tasks to search X. |
| `grok_resumption` | bool | `true` | On a lost connection, try to resume the same call using a conversation ID held in memory. xAI can retain conversation context for up to 30 minutes after disconnection. |
| `live_instructions` | string, at most 4000 characters | none | Your persona and instructions for the voice: on `voice = "live"`, the first developer item of each call (`thread/realtime/start`'s `initialItems`), before Port OS's own rules for gestures and the camera, which stay. Unused on `realtime` and `off`. Longer is [`LIVE_INSTRUCTIONS_TOO_LONG`](errors.md#live_instructions_too_long). |
| `codex_instructions` | string, at most 8000 characters | none | More instructions for the droid's Codex brain: added to the end of the `AGENTS.md` in its Codex home, under "Your person's own instructions". Longer is [`CODEX_INSTRUCTIONS_TOO_LONG`](errors.md#codex_instructions_too_long). |
| `codex_reasoning_effort` | `"minimal"`, `"low"`, `"medium"`, `"high"`, `"xhigh"`, `"max"` or `"ultra"` | Codex's default | The reasoning effort for agent turns: `model_reasoning_effort` in the droid's Codex `config.toml`. Not every model takes every effort: `portos agent settings --json` lists each model's. Anything else is [`REASONING_EFFORT_INVALID`](errors.md#reasoning_effort_invalid). |
| `codex_service_tier` | `"default"`, `"priority"`, `"flex"` or `"ultrafast"` | Codex's default | The service tier for agent turns: `service_tier` in the droid's Codex `config.toml`. `priority` is ChatGPT's Fast mode: on `gpt-6.1-terra` it took a see-and-click step from about 1.7 s to 1.2 s. Not every model has every tier (`model/list` says which). Anything else is [`SERVICE_TIER_INVALID`](errors.md#service_tier_invalid). |
| `direct_speech` | bool | `false` | On a `voice = "live"` call, the Codex brain hears you directly: each line you say starts a turn, or, while one runs, reaches the brain before its next step without stopping it (`thread/inject_items`). GPT-Live only listens, and says the brain's messages as the brain writes them; it is told never to answer or hand work over itself. Off, GPT-Live talks with you and hands work to the brain. Unused on `realtime`, `wifedive` and `off`. |
| `direct_screen` | bool | `false` | With `direct_speech`, each line you say reaches the brain with a picture of the window in front, taken through the `computer` instance (so only an allowed application's window, in a computer-use session), with the IDs to act on it: "what is on my screen?" is answered in one step, without the brain looking first. The picture goes to the model only with a line you said during a call. Off, the brain looks only when it decides to. With `voice = "wifedive"`, Wifedive handles the call and screen sharing. Both `direct_speech` and `direct_screen` remain valid and are ignored during the call. |
| `camera` | bool | `false` | During a voice call (`live` or `realtime`), the droid sees through the camera. Its Codex brain gets a `camera` tool that returns the current still frame (a JPEG of at most 640 px and 64 KiB) when you ask what it sees. On `realtime`, each time you start speaking (at most every 3 seconds) one frame that fits one data-channel message also goes to the realtime model with your turn; the two newest stay in the conversation. Frames are never stored or logged. With `voice = "off"` or `"wifedive"` the camera stays off. `false` never opens the camera. |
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
