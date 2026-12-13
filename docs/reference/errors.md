# Error reference

Every failure from Port OS is typed. The CLI prints the message on stderr and exits with the code in the table below (see [exit codes](../guides/cli.md#exit-codes)). The local API, `portos app-server` and plugins return a JSON-RPC error whose `data.type` names the kind of failure and whose `data.reason`, when present, says more. `portos mcp` returns the message as a tool error.

The anchors on this page are stable: an error's entry is always at `errors.md#<type or reason in lower case>`, for example [`#consent_required`](#consent_required). A test (`crates/portos/tests/docs.rs`) fails when the code gains a type or reason that is not listed here.

**Retrying.** Unless an entry says otherwise, a failed command did not reach the device, so it is safe to retry once the cause is fixed. `OUTCOME_UNKNOWN` is the exception: the device may have acted.

## Types

| `data.type` | JSON-RPC code | CLI exit code |
|---|---|---|
| [`UNAVAILABLE`](#unavailable) | -32001 | 1 |
| [`OVERLOADED`](#overloaded) | -32002 | 1 |
| [`DENIED`](#denied) | -32003 | 8 |
| [`TIMEOUT`](#timeout) | -32004 | 1 |
| [`INCOMPATIBLE_PROTOCOL`](#incompatible_protocol) | -32005 | 1 |
| [`OUTCOME_UNKNOWN`](#outcome_unknown) | -32006 | 6 |
| [`NOT_FOUND`](#not_found) | -32007 | 7 |
| [`INVALID_CONFIG`](#invalid_config) | -32008 | 3 |
| [`UNSUPPORTED`](#unsupported) | -32009 | 1 |
| [`CONFLICT`](#conflict) | -32010 | 7 |

Standard JSON-RPC errors carry no `data.type`. Invalid parameters (-32602) exit with code 2: check the message body against the interface. Some carry a `data.reason`, such as the IPP printer plugin's [`INVALID_DOCUMENT`](#invalid_document) and the droid's [`UNKNOWN_GESTURE`](#unknown_gesture). Parse errors, invalid requests, unknown methods and internal errors exit with code 1.

### `UNAVAILABLE`

The instance, helper or device that should handle the request is not running or cannot be reached. Nothing was sent.

- `portos instances list` shows each instance's status. An instance that failed to start is listed with the reason, and `portos doctor` reports missing keys and invalid settings.
- Reasons: [`SESSION_UNAVAILABLE`](#session_unavailable), [`BRIDGE_UNREACHABLE`](#bridge_unreachable), [`DEVICE_UNREACHABLE`](#device_unreachable), [`CLOUD_UNREACHABLE`](#cloud_unreachable), [`CLOUD_REJECTED`](#cloud_rejected), [`PAIRING_INCOMPLETE`](#pairing_incomplete), [`UPDATE_SOURCE_UNREACHABLE`](#update_source_unreachable), [`DAEMON_STOPPED`](#daemon_stopped), [`CODEX_NOT_FOUND`](#codex_not_found), [`CODEX_EXITED`](#codex_exited), [`CODEX_REFUSED`](#codex_refused), [`CALL_FAILED`](#call_failed), [`REALTIME_NEEDS_PATCHED_CODEX`](#realtime_needs_patched_codex), [`AGENT_NOT_READY`](#agent_not_ready), [`AGENT_STOPPED`](#agent_stopped), [`NOT_STARTED`](#not_started), [`AVATAR_SERVER_FAILED`](#avatar_server_failed), [`AVATAR_WINDOW_FAILED`](#avatar_window_failed), [`MICROPHONE_UNAVAILABLE`](#microphone_unavailable), [`NO_AVATAR_PAGE`](#no_avatar_page), [`NO_CAMERA`](#no_camera), and the [tray's](#tray-launcher) [`PORTOS_NOT_FOUND`](#portos_not_found), [`PORTOS_FAILED`](#portos_failed), [`DAEMON_START_FAILED`](#daemon_start_failed), [`SIGN_IN_FAILED`](#sign_in_failed), [`DROID_SETUP_FAILED`](#droid_setup_failed), [`DROID_UNREACHABLE`](#droid_unreachable), [`DROID_NOT_STARTED`](#droid_not_started) and [`AGENT_NOT_INSTALLED`](#agent_not_installed).

### `OVERLOADED`

Too many requests are waiting on one worker, or too many computer-use sessions are open (four per instance). Nothing was done. Retry after a moment, or end a session you no longer need with `computer-use end-session`.

Reasons: [`OUTBOX_FULL`](#outbox_full), [`MEDIA_QUOTA_EXCEEDED`](#media_quota_exceeded).

### `DENIED`

Policy refused the request before anything was done. The message names the rule. The usual causes are:

- an MCP client asked for computer use without `[mcp] allow_computer_use = true`;
- a cloud command arrived without `[desktop] remote_control = true`;
- a plugin refused the request: see the reasons below.

Reasons: [`CONSENT_REQUIRED`](#consent_required), [`TARGET_NOT_ALLOWED`](#target_not_allowed), [`PERMISSION_DENIED`](#permission_denied), [`UNAUTHORIZED`](#unauthorized), [`PRINTING_DISABLED`](#printing_disabled), [`LINK_DENIED`](#link_denied), [`STATE_MISMATCH`](#state_mismatch), [`GRANT_REVOKED`](#grant_revoked), [`PAIRING_REFUSED`](#pairing_refused), [`UPDATE_SIGNATURE_INVALID`](#update_signature_invalid), [`UPDATE_EXPIRED`](#update_expired), [`UPDATE_DOWNGRADE`](#update_downgrade), [`UPDATE_CHECKSUM_MISMATCH`](#update_checksum_mismatch), [`UPDATE_TOO_LARGE`](#update_too_large), [`UPDATE_MANAGED_INSTALL`](#update_managed_install), [`LOCAL_ONLY`](#local_only), [`CHARACTER_UNTRUSTED`](#character_untrusted). See [Policy](../guides/cli.md#policy).

### `TIMEOUT`

A request without side effects, such as a read, took too long. Retrying is safe. A command that times out after it was delivered is reported as [`OUTCOME_UNKNOWN`](#outcome_unknown) instead.

Reasons: [`LINK_EXPIRED`](#link_expired), [`COMMAND_EXPIRED`](#command_expired), [`CODEX_TIMEOUT`](#codex_timeout), [`CALL_TIMEOUT`](#call_timeout), [`CAMERA_TIMEOUT`](#camera_timeout), [`DAEMON_TIMEOUT`](#daemon_timeout).

### `INCOMPATIBLE_PROTOCOL`

A plugin worker or the desktop helper speaks a protocol version this `portos` does not support. Install a plugin release built for this version of Port OS, or update `portos`.

### `OUTCOME_UNKNOWN`

The command was delivered, then the worker stopped, the connection dropped or the wait ran out. **The device may have acted.** Read its state (`portos devices show <device>`) before you retry, because retrying blindly could act twice. Port OS never retries these itself. A local command's error has its `data.dispatchId`; a running daemon shows what it knows of the command with `portos devices commands <id>` (`messages/status`).

Reasons: [`PARTIAL`](#partial), [`INTERRUPTED`](#interrupted), [`CODEX_LOST`](#codex_lost), [`TURN_FAILED`](#turn_failed), [`TURN_TIMEOUT`](#turn_timeout), [`TURN_CANCELLED`](#turn_cancelled), [`LINK_INTERRUPTED`](#link_interrupted), and [`CLOUD_UNREACHABLE`](#cloud_unreachable) when a browser sign-in's code was sent but no usable reply came (it may have been spent: check `portos cloud status`, then sign in again). Computer use also reports `OUTCOME_UNKNOWN` as the reason when the backend failed partway through an input action.

### `NOT_FOUND`

No device, route or session matches. `portos devices list` shows what exists. A device can disappear when its plugin stops reporting it, for example a light removed from the Hue bridge.

Reasons: [`SESSION_EXPIRED`](#session_expired), [`NOT_LINKED`](#not_linked), [`NO_PENDING_LINK`](#no_pending_link), [`UNKNOWN_JOB`](#unknown_job), [`UPDATE_NOT_A_RELEASE`](#update_not_a_release), [`UPDATE_NO_ARCHIVE`](#update_no_archive), [`UPDATE_NO_PREVIOUS`](#update_no_previous), [`SESSION_NOT_FOUND`](#session_not_found).

### `INVALID_CONFIG`

`portos.toml`, an instance file, a plugin manifest or the home's `layout.toml` is invalid, or an instance's `[config]` breaks its plugin's schema. Run `portos config validate`, which names each file and problem, or `portos doctor`. The daemon keeps running its last valid configuration until you fix it.

Reasons: the [agent plugin's](#agent-droid) settings and files, such as [`WAKE_MODEL_REQUIRED`](#wake_model_required), [`VRM_INVALID`](#vrm_invalid) and [`CHARACTER_INVALID`](#character_invalid), and the tray's [`CAMERA_NOT_SAVED`](#camera_not_saved) and [`AGENT_NOT_SAVED`](#agent_not_saved).

### `UNSUPPORTED`

The device does not offer that interface or message, or the plugin cannot do it, for example color on a white-only bulb. `portos devices show <device>` lists its interfaces. Nothing was done.

Reasons: [`UNSUPPORTED_OPERATION`](#unsupported_operation), [`CHARACTER_UNSUPPORTED`](#character_unsupported), [`BACKEND_UNAVAILABLE`](#backend_unavailable), [`MEDIA_TOO_LARGE`](#media_too_large), [`MEDIA_TYPE_NOT_ALLOWED`](#media_type_not_allowed), [`DOCUMENT_URL_UNSUPPORTED`](#document_url_unsupported), [`UPDATE_NO_TRUSTED_KEY`](#update_no_trusted_key).

### `CONFLICT`

The request no longer matches the current state. From the CLI, this usually means a device name matched several routes. The message lists the candidates; pass a route ID instead.

Reasons: [`STALE_OBSERVATION`](#stale_observation), [`DUPLICATE_COMMAND`](#duplicate_command), [`ALREADY_LINKED`](#already_linked), [`INSTANCE_DISABLED`](#instance_disabled), [`INSTANCE_EXISTS`](#instance_exists), [`PLUGIN_IN_USE`](#plugin_in_use), [`PLUGIN_INSTALLED`](#plugin_installed), [`NO_MEDIA_SESSION`](#no_media_session), [`AGENT_BUSY`](#agent_busy).

## Reasons

### Computer use

These come from the computer-use plugin. Its rules are in the [computer-use contract](../computer-use-contract.md).

#### `CONSENT_REQUIRED`

Type `DENIED`. The session would allow no applications: the instance's `allowed_apps` is empty, or the request named none. List the applications Port OS may control in the instance's `[config] allowed_apps`.

#### `TARGET_NOT_ALLOWED`

Type `DENIED`. The application is not in this session's allowed list, or not in the instance's `allowed_apps`. Start a session that names it, after adding it to `allowed_apps` if needed.

#### `PERMISSION_DENIED`

Type `DENIED`. The operating system has not granted screen capture or input control. The other cause is a full-display snapshot while `allow_display_capture` is off. The `screen-capture-permission` and `input-control-permission` attributes show what is granted.

#### `SESSION_EXPIRED`

Type `NOT_FOUND`. The session ended, timed out or never existed. Sessions do not survive a helper restart. Start a new one.

#### `SESSION_UNAVAILABLE`

Type `UNAVAILABLE`. No interactive desktop session is reachable, usually because the desktop helper is not running or the user is signed out. Nothing was sent. Open sessions end.

#### `STALE_OBSERVATION`

Type `CONFLICT`. The window or element from your last observation is gone or has changed. Observe again and act on the new observation.

#### `UNSUPPORTED_OPERATION`

Type `UNSUPPORTED`. This backend cannot do the operation, or the request asked for `URL` media from a host without a media store. Check the `supported-operations` attribute, or request `BASE64` media.

#### `BACKEND_UNAVAILABLE`

Type `UNSUPPORTED`. The instance's `backend` setting names a backend this system does not have, so the instance does not start. The native backend is built for Windows only so far; elsewhere use `backend = "fake"` to try the plugin. The message lists the backends available.

#### `MEDIA_TOO_LARGE`

Type `UNSUPPORTED`. The image is larger than the inline limit, or than the 32 MiB a stored media object may be. Observe a smaller window, or request `URL` media.

### Media

The host's media store, which keeps images a plugin returns as `portos-media:` URLs (`responseFormat: "URL"`). A plugin sees these from `media/create` and `media/commit`; a local client from `media/get`.

#### `MEDIA_TYPE_NOT_ALLOWED`

Type `UNSUPPORTED`. The store keeps PNG, JPEG and WebP images only.

#### `MEDIA_QUOTA_EXCEEDED`

Type `OVERLOADED`. The instance already holds 256 MiB of media. Objects expire after 15 minutes; try again later or request `BASE64` media.

#### `MEDIA_MISMATCH`

Invalid parameters (-32602, no `data.type`). What the plugin wrote does not match what it declared: a different size, SHA-256 or image type, or the file was replaced. The object is discarded. This is a plugin bug.

### Updates

From `portos update` and `portos update check`. Nothing is changed when any of these is reported: the installed binary stays as it was, and a partial download is removed.

#### `UPDATE_NO_TRUSTED_KEY`

Type `UNSUPPORTED`. This is a development build with no release key built in, so it cannot verify a release. Install a release build. For testing only, `PORTOS_UPDATE_TEST_PUBLIC_KEY` names a test key.

#### `UPDATE_SIGNATURE_INVALID`

Type `DENIED`. `release.json` is not signed by a trusted release key, was changed after signing, or its signed contents are malformed. Get the release again from the official download page.

#### `UPDATE_EXPIRED`

Type `DENIED`. The release metadata has expired, which stops an old release being replayed as new. Get a current release.

#### `UPDATE_DOWNGRADE`

Type `DENIED`. The release is older than the running version. To go back to the version before the last update, run `portos update --rollback`.

#### `UPDATE_CHECKSUM_MISMATCH`

Type `DENIED`. This platform's archive does not match the SHA-256 in the signed metadata: it is damaged or was replaced. Download it again.

#### `UPDATE_NOT_A_RELEASE`

Type `NOT_FOUND`. The directory or release channel has no `release.json` or `release.json.sig`.

#### `UPDATE_NO_ARCHIVE`

Type `NOT_FOUND`. The release has no archive for this platform, or the file it names is missing.

#### `UPDATE_NO_PREVIOUS`

Type `NOT_FOUND`. `portos update --rollback` found no `portos.old` beside the binary: only an update keeps one, and a rollback replaces it with the newer binary.

#### `UPDATE_MANAGED_INSTALL`

Type `DENIED`. An installer or package manager installed this `portos` (the MSI, the macOS package, the Debian package, Homebrew or winget), so `portos update` and `portos update --rollback` leave it alone: replacing the file would make the installer's record wrong. The message says how to update it, such as `brew upgrade portos` or a newer installer. `portos update check` still reports new releases, with `managedBy` naming the installer. The installers mark their binary with `portos.managed` beside it (the MSI) or `lib/portos/managed` under its prefix; a winget install is recognised by winget's `WinGet\Packages` folder.

#### `UPDATE_TOO_LARGE`

Type `DENIED`. A file on the release channel is larger than any release file can be (1 MiB for `release.json`, 1 GiB for an archive), so the download stopped. The channel is misconfigured or not a Port OS release channel.

#### `UPDATE_SOURCE_UNREACHABLE`

Type `UNAVAILABLE`. The release channel could not be reached, or answered with an HTTP error other than 404. Check the network and the channel URL, then try again; nothing was installed.

#### `UPDATE_SOURCE_INVALID`

A usage error (exit code 2). The channel given with `--url` or `[update] url` is not an `https://` URL. Plain `http://` is accepted only on a loopback address, such as a local mirror.

#### `UPDATE_NO_SOURCE`

A usage error (exit code 2). `portos update` was given neither `--from <dir>` nor `--url <url>`, and `portos.toml` has no `[update] url`. No release channel is built in yet.

### Port OS Cloud

These come from the built-in device client that links this computer to Port OS Cloud. `portos cloud link` and `portos cloud unlink` report the link errors now; the connection errors arrive with the device gateway (M3). Unlinking or a revoked link never stops local devices.

#### `NOT_LINKED`

Type `NOT_FOUND`. This computer has no Port OS Cloud link. Run `portos cloud link`.

#### `ALREADY_LINKED`

Type `CONFLICT`. `portos cloud link` (or the local API's `cloud/link`) was run on a computer that is already linked. Nothing was changed. Run `portos cloud unlink` first to link it again, for example to another account.

#### `LINK_DENIED`

Type `DENIED`. The link was declined on the Port OS website: the device code was declined, or Cancel was chosen on the browser sign-in's consent page. Run `portos cloud link` again (or **Try again** in setup).

#### `LINK_EXPIRED`

Type `TIMEOUT`. The link code expired before it was approved, or the browser sign-in was not finished within 10 minutes. Run `portos cloud link` again and approve sooner.

#### `NO_PENDING_LINK`

Type `NOT_FOUND`. A browser sign-in's callback arrived, but no browser sign-in is waiting for it: Port OS restarted, or the sign-in was cancelled, replaced by another, or already finished, before its code was sent to Port OS Cloud. This callback's code was not redeemed by Port OS (`cloud/status` shows this reason as `lastLinkError` when nothing else was waiting). Sign in again. A sign-in cancelled or replaced while its code was already on its way is [`LINK_INTERRUPTED`](#link_interrupted) instead.

#### `LINK_INTERRUPTED`

Type `OUTCOME_UNKNOWN`. The browser sign-in was cancelled, replaced by another sign-in (or a device code), unlinked or shut down while Port OS Cloud was redeeming its code. The code may have been redeemed and this computer authorized at Port OS Cloud, with nothing stored here. Check `portos cloud status`; if it is not linked, sign in again, and remove a stray entry for this computer on the Port OS website if one shows.

#### `STATE_MISMATCH`

Type `DENIED`. A browser sign-in's callback carried a `state` that is not this sign-in's, so it did not come from the sign-in this computer started. The code is not redeemed and the sign-in ends. Sign in again.

#### `GRANT_REVOKED`

Type `DENIED`. Port OS Cloud no longer accepts this computer's link, for example because it was removed on the website. The stored link is deleted. Run `portos cloud link` again.

#### `CLOUD_UNREACHABLE`

Type `UNAVAILABLE`. No reply from Port OS Cloud: no network, a proxy or a firewall. The link is kept and used again once the network is back. While a browser sign-in's code is redeemed, no reply, a server error (HTTP 5xx) or an unreadable reply is type `OUTCOME_UNKNOWN` instead: the code may have been spent. Check `portos cloud status`, then sign in again.

#### `CLOUD_REJECTED`

Type `UNAVAILABLE`. Port OS Cloud refused the request or sent a reply the client cannot read (when a browser sign-in's code is redeemed, only a refusal Port OS Cloud explains, an HTTP 4xx; see [`CLOUD_UNREACHABLE`](#cloud_unreachable)). `data.oauthError` has the server's error code when there is one.

#### `PAIRING_REFUSED`

Type `DENIED`. Port OS Cloud refused to pair this computer's link with the plugin in `[device_client] device_plugin_id`, for example because that plugin is not installed for the account. The link is kept and the connection stops as `refused`. Check `device_plugin_id`, then restart the daemon. See [pairing](../how-it-works/cloud-connection.md#pairing).

#### `PAIRING_INCOMPLETE`

Type `UNAVAILABLE`. Port OS Cloud accepted the pairing, but the refreshed access token names no auth link, so there is nothing to connect through, or names another auth link than the pairing returned. The connection stops as `refused`; restart the daemon to try again.

#### `COMMAND_EXPIRED`

Type `TIMEOUT`. A remote command arrived after its deadline, for example while this computer was asleep or offline. Nothing was done. Send it again if it still makes sense.

#### `DUPLICATE_COMMAND`

Type `CONFLICT`. Port OS Cloud sent a command this computer already received. It ran once: either it is still running and its reply follows, or its result was too large to keep. Nothing was done twice.

#### `INTERRUPTED`

Type `OUTCOME_UNKNOWN`. Port OS stopped while it was running this remote command, and the cloud sent it again. **The device may have acted.** Check its state before you send the command again.

#### `OUTBOX_FULL`

Type `OVERLOADED`. Too many events are waiting to be sent to Port OS Cloud while it is unreachable. Newer values replace older ones for the same attribute, and the oldest values are dropped first. Only events that must not be dropped get this error.

#### `NOT_SHARED`

Type `DENIED`. A plugin published an event (`message/publish`) for an instance that is not shared with Port OS Cloud. The event was not kept. Share the instance with `portos cloud publish <instance>` if Port OS Cloud should receive its events.

#### `NOT_CONNECTED`

Type `UNAVAILABLE`. A plugin published an event while this runtime holds no Port OS Cloud connection: a one-shot command, or a home that is not linked or has `[device_client] enabled = false`. The event was not kept. Run the daemon, or an app-server, with the device client enabled.

### The daemon

#### `DAEMON_STOPPED`

Type `UNAVAILABLE`. `portos mcp` was using a daemon that has stopped since, and no daemon answers now. Nothing was sent. Start the daemon again (`portos daemon`, the tray, or the service); the same MCP session uses it from the next call, without restarting the MCP client. A command that was running when the daemon stopped gets [`OUTCOME_UNKNOWN`](#outcome_unknown) instead.

### Instances

#### `INSTANCE_DISABLED`

Type `CONFLICT`. `portos instances restart` (or the local API's `instances/restart`) named an instance whose file has `enabled = false`. Nothing was started. Run `portos instances enable <instance>`, which also starts it on a running daemon.

#### `INSTANCE_EXISTS`

Type `CONFLICT`. `portos instances create` (or `instances/create`) named an ID that an instance file already has, perhaps under another file name. Nothing was written. Pick another ID, or change the existing instance with `portos instances update`.

### Plugins

#### `PLUGIN_IN_USE`

Type `CONFLICT`. The local API's `plugins/remove` named a release that an instance file still names, applied or not, or that the applied configuration still runs; `data.instances` lists them. Nothing was removed. Remove those instances or move them to another version, then try again. `portos plugin remove` reports the same with exit code 7.

#### `PLUGIN_INSTALLED`

Type `CONFLICT`. The local API's `plugins/install` found that version of the plugin already installed. Nothing was changed. Pass `force: true` to replace it, or give the new release another version. `portos plugin install` reports the same with exit code 1; pass `--force` there.

### Agent (droid)

These come from the [agent plugin](../guides/agent-avatar.md) and `portos agent`. Errors marked internal are JSON-RPC internal errors (-32603) with no `data.type`. Problems found while the droid starts, such as a missing Codex or microphone, do not stop the instance: the droid shows them in its window, and `portos instances list` shows the instance degraded with the message.

#### `CODEX_NOT_FOUND`

Type `UNAVAILABLE`. Codex could not be started: no file at `codex_path` (or none beside the worker or on `PATH`), or it failed to run. Install it (`npm install -g @openai/codex`) or set `codex_path`, then run `portos agent doctor`.

#### `CODEX_EXITED`

Type `UNAVAILABLE`. The `codex app-server` process closed its output while the droid waited for an answer. The droid goes to `error`; `portos instances restart agent` starts Codex again. A turn that was already sent is reported as [`CODEX_LOST`](#codex_lost) instead.

#### `CODEX_REFUSED`

Type `UNAVAILABLE`. Codex answered a request (such as reading the account, starting a thread or starting a turn) with an error, given in the message. Nothing was done. A Codex too old or too new for the plugin is the usual cause: update Codex and run `portos agent doctor`.

#### `CODEX_TIMEOUT`

Type `TIMEOUT`. Codex did not answer a request in time, such as starting (`initialize`: 20 seconds on the first attempt, 40 on the second, then 60), reading the account (30 seconds) or starting a thread (10 seconds). A Codex that does not start in time is killed and started again after 1, 2, 5, then every 30 seconds, and the instance is `degraded` with **Codex is starting (attempt N)** until one starts. Nothing was asked of the agent. A turn that was already sent is reported as [`CODEX_LOST`](#codex_lost) instead. The droid takes a Codex that does not answer as stuck: it restarts it, and asks a fresh Codex once more to read the account or start the thread before it reports this error. Try again: the next request goes to a fresh Codex.

#### `CODEX_LOST`

Type `OUTCOME_UNKNOWN`. Codex stopped or stopped answering after a turn was sent. **The agent may have acted.** Check what it was asked to do before asking again.

#### `CODEX_LOGIN_UNEXPECTED`

Internal. Codex answered the ChatGPT sign-in request in a form the plugin does not understand, usually because the Codex version is too old or too new. Update Codex, or sign in with `portos agent setup --copy-codex-auth`.

#### `CODEX_THREAD_UNEXPECTED`

Internal. Codex answered `thread/start` without a thread ID. Update Codex.

#### `TURN_FAILED`

Type `OUTCOME_UNKNOWN`. Codex reported the agent turn as failed, with its reason as the message. The agent may have done part of the work. The droid shows the reason and goes to `error`.

#### `TURN_TIMEOUT`

Type `OUTCOME_UNKNOWN`. The agent turn did not finish within 15 minutes. It may still have acted.

#### `TURN_CANCELLED`

Type `OUTCOME_UNKNOWN`. The voice call was hung up, or the session ended, while an agent turn ran, so the droid interrupted the turn. **The agent may have done part of the work.** After a hang-up the session ends and the droid goes back to `idle`.

#### `CALL_FAILED`

Type `UNAVAILABLE`. Codex refused or closed the voice call, with its reason as the message.

#### `REALTIME_NEEDS_PATCHED_CODEX`

Type `UNAVAILABLE`. `voice = "realtime"` (the Realtime API) needs Echo's patched Codex, and the droid's Codex refused the call as the stock one does; the message quotes Codex's own (about AVAS). After the first refusal the droid's status names the problem too. Set `voice = "live"`, or install the patched Codex.

#### `CALL_TIMEOUT`

Type `TIMEOUT`. Codex did not answer the voice call within 30 seconds. The droid restarts that Codex. Click the droid to try again.

#### `AGENT_BUSY`

Type `CONFLICT`. `start-session` arrived while the droid was still working on a turn. It was not queued. Wait until its `state` is no longer `thinking`, then send it again.

#### `AGENT_NOT_READY`

Type `UNAVAILABLE`. The droid is not set up yet: Codex is missing, still starting, or signed out. Its `state` is `setup` and its window says what is needed.

#### `AGENT_STOPPED`

Type `UNAVAILABLE`. The droid stopped while the request was being handed to it. Nothing was done. Check `portos instances list`.

#### `SESSION_NOT_FOUND`

Type `NOT_FOUND`. `end-session` named a session that is not the droid's current one. Its `session-id` attribute shows the current session.

#### `SESSION_ID_REQUIRED`

Invalid params (-32602, exit code 2). `end-session` needs a `sessionId` in its body.

#### `NOT_STARTED`

Type `UNAVAILABLE`. The droid's instance has not finished starting. Retry in a moment.

#### `AVATAR_SERVER_FAILED`

Type `UNAVAILABLE`. The avatar page server could not listen on loopback, usually because `avatar_port` is taken. The instance does not start. Set `avatar_port = 0` to pick a free port.

#### `LOCAL_ONLY`

Type `DENIED`. `show-avatar` and `close-avatar` are Port OS Desktop's own messages for clients on this computer (`portos devices control`, the tray). They are refused when they come from Port OS Cloud or an MCP client; an agent brings the droid forward with `start-session`.

#### `AVATAR_WINDOW_FAILED`

Type `UNAVAILABLE`. `show-avatar` could not start the avatar window (`portos-avatar` beside the worker is missing or would not run). Reinstall the plugin with `portos agent setup`.

#### `CODEX_HOME_FAILED`

Internal. The droid could not write `config.toml` or `AGENTS.md` into its Codex home (`<home>/instances/agent/data/codex`). The instance does not start. Check that the folder is writable.

#### `DATA_DIRECTORY_UNEXPECTED`

Internal. The instance's data directory is not inside a Port OS home (`<home>/instances/<id>/data`), so the droid cannot tell its Codex which home to use. The instance does not start.

#### `VRM_NOT_FOUND`

Type `INVALID_CONFIG`. `portos agent avatar` could not read the file. Check the path.

#### `VRM_TOO_LARGE`

Type `INVALID_CONFIG`. The model is larger than 48 MiB. Use a smaller model, for example with fewer or smaller textures.

#### `VRM_INVALID`

Type `INVALID_CONFIG`. The file is not a glTF 2 binary, or it declares neither the VRM 0.x (`VRM`) nor the VRM 1.0 (`VRMC_vrm`) extension. Export it as `.vrm` from a VRM tool.

#### `CHARACTER_NOT_FOUND`

Type `INVALID_CONFIG`. `portos agent avatar` found no readable `character.json` in the folder (or at the path) it was given. Check the path: a pack is a folder with its manifest ([character packs](character-pack.md)).

#### `CHARACTER_INVALID`

Type `INVALID_CONFIG`. The pack's `character.json` breaks a rule of the [format](character-pack.md#characterjson), or one of its files is missing, a link, or not the size or SHA-256 the manifest names. The message says which. Fix the manifest (or the file), or get the pack again.

#### `CHARACTER_TOO_LARGE`

Type `INVALID_CONFIG`. The pack's files are larger than 48 MiB together. Use smaller art.

#### `CHARACTER_UNSUPPORTED`

Type `UNSUPPORTED`. The pack's `format` is newer than this droid's, or its `kind` is one this droid cannot draw (`layered` and `live2d` are reserved). Update Port OS, or use a `script` pack of format 1.

#### `CHARACTER_UNTRUSTED`

Type `DENIED`. The pack is a `script` pack: its code runs in the droid's window. `portos agent avatar` installs one only with `--trust`. Pass it if you trust where the pack came from ([trust](character-pack.md#trust)).

#### `VOICE_INVALID`

Type `INVALID_CONFIG`. `voice` is not `live`, `realtime` or `off`.

#### `VOICE_NAME_INVALID`

Type `INVALID_CONFIG`. `voice_name` is not 1 to 32 lowercase ASCII letters. From `portos agent settings set` it is type `INVALID_PARAMS` (exit code 2), with `data.key`.

#### `WAKE_ENGINE_INVALID`

Type `INVALID_CONFIG`. `wake_engine` is not `template`, `tone` or `off`.

#### `AVATAR_INVALID`

Type `INVALID_CONFIG`. `avatar` is not `window` or `none`.

#### `WAKE_MODEL_REQUIRED`

Type `INVALID_CONFIG`. `wake_engine` is `template` (the default) and there is no `wake_model`. The instance does not start. Run `portos agent wake-enroll` with recordings of your wake word, or set `wake_engine = "off"`.

#### `WAKE_THRESHOLD_INVALID`

Type `INVALID_CONFIG`. `wake_threshold` is outside 0 to 1.

#### `SESSION_IDLE_INVALID`

Type `INVALID_CONFIG`. `session_idle_seconds` is outside 5 to 3600.

#### `LIVE_INSTRUCTIONS_TOO_LONG`

Type `INVALID_CONFIG`. `live_instructions` is over 4,000 characters. From `portos agent settings set` and the Droid settings window it is type `INVALID_PARAMS` (exit code 2), with `data.key`, and nothing is saved.

#### `CODEX_INSTRUCTIONS_TOO_LONG`

Type `INVALID_CONFIG`. `codex_instructions` is over 8,000 characters. From `portos agent settings set` and the Droid settings window it is type `INVALID_PARAMS` (exit code 2), with `data.key`, and nothing is saved.

#### `REASONING_EFFORT_INVALID`

Type `INVALID_CONFIG`. `codex_reasoning_effort` is not `minimal`, `low`, `medium`, `high`, `xhigh`, `max` or `ultra`. From `portos agent settings set` it is type `INVALID_PARAMS` (exit code 2), with `data.key`.

#### `MODEL_INVALID`

Type `INVALID_PARAMS` (exit code 2), with `data.key`. `portos agent settings set model=...` was given a name that is empty, over 64 characters, or has a space in it. Nothing is saved.

#### `SETTING_UNKNOWN`

Type `INVALID_PARAMS` (exit code 2), with `data.key`. `portos agent settings set` was given a key that is not one of its settings: `voice_name`, `live_instructions`, `codex_instructions`, `model`, `codex_reasoning_effort`, `camera`, `sounds` and `session_idle_seconds`. Change other keys with `portos instances update agent --config`.

#### `SETTING_TYPE_INVALID`

Type `INVALID_PARAMS` (exit code 2), with `data.key`. A setting's value is the wrong kind: `camera` and `sounds` take `on` or `off` (`true`, `false`, `yes`, `no`), and `session_idle_seconds` a whole number. Nothing is saved.

#### `AVATAR_PORT_INVALID`

Type `INVALID_CONFIG`. `avatar_port` is outside 0 to 65535.

#### `WAKE_ENROLL_INVALID`

Type `INVALID_CONFIG`. `portos agent wake-enroll` could not learn from a recording: no files were given, a file is not a WAV file it can read, or a recording is silent, shorter than 0.25 seconds or longer than 3 seconds once silence is trimmed. The message names the file. Record just the wake word, clearly, and try again. Nothing was changed.

#### `WAKE_MODEL_INVALID`

Type `INVALID_CONFIG`. The `wake_model` file cannot be read or is not a wake word model from `portos agent wake-enroll`. The instance does not start. Enroll again.

#### `WAKE_WAV_INVALID`

Type `INVALID_CONFIG`. The `wake_wav` file cannot be read as a WAV file. The droid starts without the wake word, degraded.

#### `MICROPHONE_UNAVAILABLE`

Type `UNAVAILABLE`. The microphone could not be opened: no input device, none whose name contains `microphone_device` (the message lists the devices), a sample format it cannot use, or a platform without microphone support. The droid starts without the wake word, degraded; clicking it still works. Check the system's microphone permission and `microphone_device`.

#### `NO_AVATAR_PAGE`

Type `UNAVAILABLE`. The droid's `camera` tool was called with no droid window open to take the picture, or its `gesture` tool with no window open to show the gesture. The error goes back to the droid's Codex turn, which says it cannot see (or gesture); it does not reach the CLI. Open the window (click the droid or `show-avatar`).

#### `NO_CAMERA`

Type `UNAVAILABLE`. The droid's `camera` tool got no picture: every open window said it has no camera (none on the computer, the camera blocked, or no voice call with the camera on), or the tool was called from a text request rather than a voice call's turn. The error goes back to the droid's Codex turn; it does not reach the CLI.

#### `UNKNOWN_GESTURE`

Type `INVALID_PARAMS` (-32602). The droid's `gesture` tool was asked for a gesture it does not have. The message lists the gestures: the built-in ones and the `<name>.json` definitions in the `emotes` folder beside the droid's `vrm`. Nothing is shown. The error goes back to the droid's Codex turn; it does not reach the CLI.

#### `CAMERA_TIMEOUT`

Type `TIMEOUT`. No droid window answered the `camera` tool's picture request within 5 seconds. The error goes back to the droid's Codex turn; it does not reach the CLI. Nothing is kept.

The droid's [surfaces](../guides/agent-avatar.md#surfaces) (`generative-ui`) refuse a bad call whole: nothing of it is drawn, and the surface stays as it was. The same errors go back to the droid's own Codex turn when its `show_surface`, `update_surface` or `close_surface` tool is called. The invalid-parameter ones (-32602, exit code 2) carry `data.type` `INVALID_PARAMS`, and `data.component` and `data.property` where they apply; the message starts with `a2ui[<index>]:`, the message at fault.

#### `A2UI_INVALID`

Invalid parameters. The A2UI is not what interface 1.0 allows: a message that is not `version` `1.0` with exactly one of `createSurface`, `updateComponents` and `updateDataModel`; a `show-surface` that does not start with `createSurface`, or an `update-surface` that has one; a message for another `surfaceId`; an unknown catalog; a property of the wrong kind, or one the component does not have; a missing `root`, a child that does not exist, a component with two parents or a cycle; a button inside a button; more than 1,000 components or deeper than 32. Fix the message the error names and send it again.

#### `UNSUPPORTED_COMPONENT`

Invalid parameters. A component the droid's catalog does not have, such as `TextField`. `get-components` lists the ones it draws: Text, Image, Icon, Row, Column, List, Card, Divider, Button, and Timer with the TV catalog.

#### `A2UI_TOO_LARGE`

Invalid parameters. One call's `a2ui` is over 512 KiB (the configuration's `maxPayloadBytes`). Send less, or split it over `update-surface` calls.

#### `SURFACE_NOT_HELD`

Type `CONFLICT` (exit code 7). `update-surface` or `close-surface` named a surface the droid does not show: it was closed, or replaced by another `show-surface`. `get-surface` says which one it holds.

#### `SURFACE_TOO_LARGE`

Type `CONFLICT` (exit code 7). The updates to one surface would pass 1 MiB in all. Send the surface again with `show-surface`, which starts it afresh.

### Tray launcher

`portos-tray --check` prints these in its `error`, and the tray writes them to `logs/tray.log` in the home. See [the tray launcher](../guides/cli.md#the-tray-launcher-portos-tray).

#### `PORTOS_NOT_FOUND`

Type `UNAVAILABLE`. There is no `portos` (`portos.exe`) beside `portos-tray`. Reinstall; the tray runs the CLI from its own folder.

#### `PORTOS_FAILED`

Type `UNAVAILABLE`. `portos status` or `portos instances list` failed or could not be run. The message has its error; `portos doctor` says more.

#### `DAEMON_START_FAILED`

Type `UNAVAILABLE`. No daemon was running and the tray could not start one. Run `portos daemon` in a terminal to see why.

#### `DAEMON_TIMEOUT`

Type `TIMEOUT`. The daemon the tray started was not ready within 30 seconds. Its log is `logs/daemon.log` in the home; open the droid again from the tray to retry.

#### `SIGN_IN_FAILED`

Type `UNAVAILABLE`. The setup window's **Sign in to Port OS** step could not run `portos cloud link --no-wait` or `portos cloud status`, for example because the daemon stopped. A link that failed at Port OS Cloud has that error instead (`CLOUD_UNREACHABLE`, `LINK_DENIED`, `LINK_EXPIRED`, ...). Run `portos cloud link` in a terminal to see why.

#### `DROID_SETUP_FAILED`

Type `UNAVAILABLE`. There is no droid instance and `portos agent setup` failed, or the droid is needed for a setting and does not exist. Run `portos agent setup` in a terminal to see why. When the message says the agent plugin is not bundled, the installation is missing `plugins/agent` beside `portos`: reinstall Port OS. A missing Codex (exit code 69) is not this error: the setup page shows how to install Codex.

#### `DROID_UNREACHABLE`

Type `UNAVAILABLE`. The droid did not take `show-avatar` (or `close-avatar`): its instance is stopped or degraded. `portos instances list` says why.

#### `CAMERA_NOT_SAVED`

Type `INVALID_CONFIG`. The setup page could not save the droid's `camera` setting with `portos instances update agent`. The message has the reason; an agent plugin older than the setting refuses it.

#### `DROID_NOT_STARTED`

Type `UNAVAILABLE`. Port OS started but the droid's instance did not: it is in `backoff`, `stopped` or `disabled`. The tray's window says so with a retry; `portos instances list` and `logs/instances/agent.log` in the home say why.

#### `AGENT_UNKNOWN`

Type `INVALID_PARAMS`. The agents page asked for an agent that is not in the tray's list. Close the window and open Choose agent... again.

#### `AGENT_NOT_INSTALLED`

Type `UNAVAILABLE`. The agent's character is not in this installation (its VRM model, `agents/<id>/model.vrm`, or its character pack, `agents/<id>/character.json`, beside `portos-tray`). Builds from source have only the droid's face; reinstall Port OS to get the others.

#### `SETTINGS_NOT_SAVED`

Type `INVALID_CONFIG`. The Droid settings window could not save with `portos agent settings set`. The message has the reason; an agent plugin older than the settings refuses them. The window keeps your changes so you can try again.

#### `AGENT_NOT_SAVED`

Type `INVALID_CONFIG`. The agents page could not save the droid's `vrm` and `voice_name` with `portos instances update agent`. The message has the reason; an agent plugin older than `voice_name` refuses it.

### Philips Hue

These come from the [Philips Hue plugin](../guides/philips-hue.md#troubleshooting).

#### `UNAUTHORIZED`

Type `DENIED`. The bridge rejected the application key: it was deleted on the bridge, or belongs to another bridge. Pair again.

#### `BRIDGE_UNREACHABLE`

Type `UNAVAILABLE`. The plugin could not connect to `bridge_host`. Nothing was sent. Check the address in the Hue app, and that the bridge is on and on your network.

#### `PARTIAL`

Type `OUTCOME_UNKNOWN`. The bridge applied part of the change, for example the brightness but not the color. Read the light's state before you retry.

### Google Cast

These come from the [Google Cast plugin](../guides/google-cast.md#troubleshooting).

#### `DEVICE_UNREACHABLE`

Type `UNAVAILABLE`. The plugin could not connect to the Cast device: it is off, asleep without network standby, or has a new address. Nothing was sent.

#### `NO_MEDIA_SESSION`

Type `CONFLICT`. `play` or `pause` was sent while nothing plays on the device. Nothing was sent to it.

#### Refusals from the device

When a Cast device refuses a command, the reason is the device's own refusal type, such as `INVALID_REQUEST`, `LAUNCH_ERROR` or `LOAD_FAILED`, with type `UNAVAILABLE`; the device changed nothing. `INVALID_PLAYER_STATE` comes with type `CONFLICT`: the player could not do that in its current state, for example pausing while it loads.

### IPP printers

These come from the [IPP printer plugin](../guides/ipp-printer.md#troubleshooting). It also uses `DEVICE_UNREACHABLE` (the plugin could not connect to the printer; nothing was printed), as described for Google Cast.

#### `PRINTING_DISABLED`

Type `DENIED`. `print-document` was sent to an instance without `allow_print = true` in its `[config]`. Nothing was sent to the printer; Port OS Cloud refuses it before it reaches this computer. See [Print](../guides/ipp-printer.md#4-print).

#### `UNSUPPORTED_DOCUMENT_FORMAT`

Type `INVALID_PARAMS` (-32602). The printer cannot print the document's `mimeType`: it is neither a format the printer lists nor a PNG the plugin can draw for it. The message lists what the printer takes. Nothing was sent to the printer.

#### `INVALID_DOCUMENT`

Type `INVALID_PARAMS` (-32602). The document is not what its `mimeType` says, or it is a PNG the plugin cannot draw: interlaced, damaged, or over 6 million pixels. Nothing was sent to the printer.

#### `DOCUMENT_TOO_LARGE`

Type `INVALID_PARAMS` (-32602). The document is over 512 KiB, the most that fits inline in one message, or the copies of a PNG drawn as raster pages would be over 64 MiB together. Nothing was sent to the printer.

#### `DOCUMENT_URL_UNSUPPORTED`

Type `UNSUPPORTED`. The document was given as a `url`; only inline `data` is supported for now. Nothing was sent to the printer.

#### `UNKNOWN_JOB`

Type `NOT_FOUND`. `get-job` or `cancel-job` named a job this instance did not send to that printer, or sent before the daemon restarted. The plugin never reads or cancels other people's jobs.

#### Errors from the printer

When the printer answers with an IPP error, the reason is `IPP_STATUS_` and the status code in four hex digits, such as `IPP_STATUS_0403` (client-error-not-authorized). When something on the printer's address answers with an HTTP error, the reason is `HTTP_STATUS_` and the HTTP status, such as `HTTP_STATUS_404`. Either way the printer did not act on the request.

- Reading the printer: type `UNAVAILABLE`.
- `print-document`: the job is checked with Validate-Job first. When the printer would not take it as asked, such as media or sides it lacks (`IPP_STATUS_040B`), or would ignore part of it (`IPP_STATUS_0001`), the type is `INVALID_PARAMS` and nothing is printed. Other refusals, such as `IPP_STATUS_0506` (not accepting jobs), are `UNAVAILABLE`.
- `cancel-job` on a job that has already finished or was canceled: `IPP_STATUS_0404` with type `CONFLICT`.
- When the printer may have taken a job or a cancel but gave no answer, the error is [`OUTCOME_UNKNOWN`](#outcome_unknown): check the printer before you send it again.

### Sonos

These come from the [Sonos plugin](../guides/sonos.md#troubleshooting). It also uses `DEVICE_UNREACHABLE` (the player is off, out of battery, asleep or has a new address; nothing was sent) and `NO_MEDIA_SESSION` (`play` or `pause` with nothing to resume or pause; the player changed nothing), as described for Google Cast.

#### Faults from the player

When a Sonos player refuses a command with a UPnP fault, the reason is `UPNP_ERROR_` and the fault's code, such as `UPNP_ERROR_402` (invalid arguments), with type `UNAVAILABLE`; the player changed nothing. `UPNP_ERROR_701` (transition not available) comes with type `CONFLICT`: the player could not do that in its current state, for example `next` on a radio station. A player that answers with an HTTP error and no fault gives `HTTP_` and the status, such as `HTTP_503`, with type `UNAVAILABLE`.

### Roku

These come from the [Roku plugin](../guides/roku.md#troubleshooting). It also uses `DEVICE_UNREACHABLE` (port 8060 does not answer, for example with **Control by mobile apps** Disabled; nothing was sent) and `NO_MEDIA_SESSION` (`play`, `pause`, `rewind` or `fast-forward` with nothing playing; nothing was sent), as described for Google Cast.

#### `ECP_LIMITED`

Type `DENIED`. The Roku refused the command (HTTP 403) because its **Control by mobile apps** setting is **Limited**. Nothing changed. On the Roku, set Settings › System › Advanced system settings › Control by mobile apps › Network access to **Permissive** (or **Enabled**).

#### `DEVICE_REFUSED`

Type `UNAVAILABLE`. The Roku answered the request with an HTTP error other than 403 or 404; it did nothing.
