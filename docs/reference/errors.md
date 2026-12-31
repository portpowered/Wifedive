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

Standard JSON-RPC errors carry no `data.type`. Invalid parameters (-32602) exit with code 2: check the message body against the interface. Some carry a `data.reason`, such as the IPP printer plugin's [`INVALID_DOCUMENT`](#invalid_document), the droid's [`UNKNOWN_GESTURE`](#unknown_gesture), and Skydive's [`TEXT_EMPTY`](#text_empty), [`TEXT_TOO_LONG`](#text_too_long), [`TEXT_REQUIRED`](#text_required), [`OWN_WINDOWS_INVALID`](#own_windows_invalid), [`TASKS_CURSOR_INVALID`](#tasks_cursor_invalid) and [`ANALYTICS_EVENT_INVALID`](#analytics_event_invalid) (these six also carry `data.type` `INVALID_PARAMS`). Parse errors, invalid requests, unknown methods and internal errors exit with code 1.

### `UNAVAILABLE`

The instance, helper or device that should handle the request is not running or cannot be reached. Nothing was sent.

- `portos instances list` shows each instance's status. An instance that failed to start is listed with the reason, and `portos doctor` reports missing keys and invalid settings.
- Reasons: Skydive's [`NO_CREDENTIALS`](#no_credentials), [`CREDENTIALS_INVALID`](#credentials_invalid), [`SERVER_UNREACHABLE`](#server_unreachable), [`TRANSPORT`](#transport), [`STAGE_TIMEOUT`](#stage_timeout), [`SESSION_CREATED_MISMATCH`](#session_created_mismatch), [`SERVER_ERROR`](#server_error), [`SERVER_CLOSED`](#server_closed), [`SKYDIVE_CALL_ENDED`](#skydive_call_ended), [`SKYDIVE_NOT_INTERACTIVE`](#skydive_not_interactive), [`SKYDIVE_NOT_CONFIGURED`](#skydive_not_configured), [`SCREEN_CAPTURE_UNAVAILABLE`](#screen_capture_unavailable), [`OVERLAY_UNAVAILABLE`](#overlay_unavailable), [`SKYDIVE_OVERLAY_TEARDOWN_FAILED`](#skydive_overlay_teardown_failed), [`SECURE_DESKTOP`](#secure_desktop), [`SKYDIVE_SUSPENDED`](#skydive_suspended) and [`DATA_DIR_UNWRITABLE`](#data_dir_unwritable), then [`SESSION_UNAVAILABLE`](#session_unavailable), [`BRIDGE_UNREACHABLE`](#bridge_unreachable), [`DEVICE_UNREACHABLE`](#device_unreachable), [`CLOUD_UNREACHABLE`](#cloud_unreachable), [`CLOUD_REJECTED`](#cloud_rejected), [`PAIRING_INCOMPLETE`](#pairing_incomplete), [`UPDATE_SOURCE_UNREACHABLE`](#update_source_unreachable), [`DAEMON_STOPPED`](#daemon_stopped), [`CODEX_NOT_FOUND`](#codex_not_found), [`USAGE_UNAVAILABLE`](#usage_unavailable), [`CODEX_EXITED`](#codex_exited), [`CODEX_REFUSED`](#codex_refused), [`CALL_FAILED`](#call_failed), [`REALTIME_NEEDS_PATCHED_CODEX`](#realtime_needs_patched_codex), [`AGENT_NOT_READY`](#agent_not_ready), [`WIFEDIVE_NOT_AVAILABLE`](#wifedive_not_available), [`WIFEDIVE_UNREACHABLE`](#wifedive_unreachable), [`WIFEDIVE_CALL_FAILED`](#wifedive_call_failed), [`AGENT_STOPPED`](#agent_stopped), [`NOT_STARTED`](#not_started), [`AVATAR_SERVER_FAILED`](#avatar_server_failed), [`AVATAR_WINDOW_FAILED`](#avatar_window_failed), [`MICROPHONE_UNAVAILABLE`](#microphone_unavailable), [`NO_AVATAR_PAGE`](#no_avatar_page), [`NO_CAMERA`](#no_camera), and the [tray's](#tray-launcher) [`PORTOS_NOT_FOUND`](#portos_not_found), [`PORTOS_FAILED`](#portos_failed), [`DAEMON_START_FAILED`](#daemon_start_failed), [`SIGN_IN_FAILED`](#sign_in_failed), [`DROID_SETUP_FAILED`](#droid_setup_failed), [`WIFEDIVE_SETUP_FAILED`](#wifedive_setup_failed), [`DROID_UNREACHABLE`](#droid_unreachable), [`DROID_NOT_STARTED`](#droid_not_started) and [`AGENT_NOT_INSTALLED`](#agent_not_installed), and the [`wifedive` command line's](#the-wifedive-command-line) [`NO_INTERACTIVE_SESSION`](#no_interactive_session) and [`SELF_TEST_FAILED`](#self_test_failed).

### `OVERLOADED`

Too many requests are waiting on one worker, or too many computer-use sessions are open (four per instance). Nothing was done. Retry after a moment, or end a session you no longer need with `computer-use end-session`.

Reasons: [`OUTBOX_FULL`](#outbox_full), [`MEDIA_QUOTA_EXCEEDED`](#media_quota_exceeded), and Skydive's [`SKYDIVE_BUSY`](#skydive_busy) (a refused offer with HTTP 429, or the call's full queue).

### `DENIED`

Policy refused the request before anything was done. The message names the rule. The usual causes are:

- an MCP client asked for computer use without `[mcp] allow_computer_use = true`;
- a cloud command arrived without `[desktop] remote_control = true`;
- a plugin refused the request: see the reasons below.

Reasons: Skydive's [`ENDPOINT_REFUSED`](#endpoint_refused) and [`SKYDIVE_NO_ACCESS`](#skydive_no_access) (HTTP 403), [`CONSENT_REQUIRED`](#consent_required), [`TARGET_NOT_ALLOWED`](#target_not_allowed), [`PERMISSION_DENIED`](#permission_denied), [`DISPLAY_GRANT_REQUIRED`](#display_grant_required), [`OUTSIDE_GRANT`](#outside_grant), [`OWN_WINDOW`](#own_window), [`ELEVATED_TARGET`](#elevated_target), [`UNAUTHORIZED`](#unauthorized), [`PRINTING_DISABLED`](#printing_disabled), [`LINK_DENIED`](#link_denied), [`GRANT_REVOKED`](#grant_revoked), [`TOKEN_EXPIRED`](#token_expired), [`PAIRING_REFUSED`](#pairing_refused), [`UPDATE_SIGNATURE_INVALID`](#update_signature_invalid), [`UPDATE_EXPIRED`](#update_expired), [`UPDATE_DOWNGRADE`](#update_downgrade), [`UPDATE_CHECKSUM_MISMATCH`](#update_checksum_mismatch), [`UPDATE_TOO_LARGE`](#update_too_large), [`UPDATE_MANAGED_INSTALL`](#update_managed_install), [`LOCAL_ONLY`](#local_only), [`CHARACTER_UNTRUSTED`](#character_untrusted), and the [`wifedive` command line's](#the-wifedive-command-line) [`NOT_SIGNED_IN`](#not_signed_in). See [Policy](../guides/cli.md#policy).

### `TIMEOUT`

A request without side effects, such as a read, took too long. Retrying is safe. A command that times out after it was delivered is reported as [`OUTCOME_UNKNOWN`](#outcome_unknown) instead.

Reasons: Skydive's [`SKYDIVE_NOT_OPEN`](#skydive_not_open), [`LINK_EXPIRED`](#link_expired), [`COMMAND_EXPIRED`](#command_expired), [`CODEX_TIMEOUT`](#codex_timeout), [`CALL_TIMEOUT`](#call_timeout), [`CAMERA_TIMEOUT`](#camera_timeout), [`DAEMON_TIMEOUT`](#daemon_timeout).

### `INCOMPATIBLE_PROTOCOL`

A plugin worker or the desktop helper speaks a protocol version this `portos` does not support. Install a plugin release built for this version of Port OS, or update `portos`.

The Skydive server can cause it too: [`OFFER_REJECTED`](#offer_rejected) with a 4xx status other than 401, 403, 426 or 429 (for example 400) means the app and the server disagree on the request, and [`SKYDIVE_CLIENT_OUTDATED`](#skydive_client_outdated) that the server no longer takes this version. Update `portos`.

### `OUTCOME_UNKNOWN`

The command was delivered, then the worker stopped, the connection dropped or the wait ran out. **The device may have acted.** Read its state (`portos devices show <device>`) before you retry, because retrying blindly could act twice. Port OS never retries these itself. A local command's error has its `data.dispatchId`; a running daemon shows what it knows of the command with `portos devices commands <id>` (`messages/status`).

If the desktop worker cannot confirm [session cleanup](../how-it-works/computer-use.md#sessions),
check whether input is still held and review `portos agent computer-access`.
A grant change, instance edit or restart may have taken effect even when
a key or mouse button release failed. Do not repeat input blindly.

If `portos instances update` loses its reply from the daemon, check the instance file before trying again. The change may already be on disk. For `portos instances restart`, check `portos instances list` before retrying. The restart may have succeeded. The CLI reports [`DAEMON_DISCONNECTED`](#daemon_disconnected) when the connection closes and [`DAEMON_REPLY_TIMEOUT`](#daemon_reply_timeout) when the reply deadline expires.

Reasons: [`INSTANCE_CREATE_UNCONFIRMED`](#instance_create_unconfirmed), Skydive's [`OFFER_OUTCOME_UNKNOWN`](#offer_outcome_unknown), [`SKYDIVE_OUTCOME_UNKNOWN`](#skydive_outcome_unknown) and [`SKYDIVE_OVERLAY_TEARDOWN_FAILED`](#skydive_overlay_teardown_failed), [`PARTIAL`](#partial), [`INTERRUPTED`](#interrupted), [`CODEX_LOST`](#codex_lost), [`TURN_FAILED`](#turn_failed), [`TURN_TIMEOUT`](#turn_timeout), [`TURN_CANCELLED`](#turn_cancelled), [`WIFEDIVE_OUTCOME_UNKNOWN`](#wifedive_outcome_unknown). Computer use also reports `OUTCOME_UNKNOWN` as the reason when the backend failed partway through an input action.

### `NOT_FOUND`

No device, route or session matches. `portos devices list` shows what exists. A device can disappear when its plugin stops reporting it, for example a light removed from the Hue bridge.

Reasons: [`SESSION_EXPIRED`](#session_expired), [`UNKNOWN_APPLICATION`](#unknown_application), [`NOT_LINKED`](#not_linked), [`UNKNOWN_JOB`](#unknown_job), [`UPDATE_NOT_A_RELEASE`](#update_not_a_release), [`UPDATE_NO_ARCHIVE`](#update_no_archive), [`UPDATE_NO_PREVIOUS`](#update_no_previous), [`SESSION_NOT_FOUND`](#session_not_found).

### `INVALID_CONFIG`

`portos.toml`, an instance file, a plugin manifest or the home's `layout.toml` is invalid, or an instance's `[config]` breaks its plugin's schema. Run `portos config validate`, which names each file and problem, or `portos doctor`. The daemon keeps running its last valid configuration until you fix it.

Reasons: the [agent plugin's](#agent-droid) settings and files, such as [`WAKE_MODEL_REQUIRED`](#wake_model_required), [`VRM_INVALID`](#vrm_invalid) and [`CHARACTER_INVALID`](#character_invalid), and the tray's [`CAMERA_NOT_SAVED`](#camera_not_saved), [`AGENT_NOT_SAVED`](#agent_not_saved) and [`WIFEDIVE_NOT_SAVED`](#wifedive_not_saved).

### `UNSUPPORTED`

The device does not offer that interface or message, or the plugin cannot do it, for example color on a white-only bulb. `portos devices show <device>` lists its interfaces. Nothing was done.

Reasons: Skydive's [`TOO_LARGE`](#too_large), [`UNSUPPORTED_OPERATION`](#unsupported_operation), [`CHARACTER_UNSUPPORTED`](#character_unsupported), [`BACKEND_UNAVAILABLE`](#backend_unavailable), [`MEDIA_TOO_LARGE`](#media_too_large), [`MEDIA_TYPE_NOT_ALLOWED`](#media_type_not_allowed), [`DOCUMENT_URL_UNSUPPORTED`](#document_url_unsupported), [`UPDATE_NO_TRUSTED_KEY`](#update_no_trusted_key), and the [`wifedive` command line's](#the-wifedive-command-line) [`PLATFORM_UNSUPPORTED`](#platform_unsupported) and [`DESKTOP_POLICY_MISSING`](#desktop_policy_missing).

### `CONFLICT`

The request no longer matches the current state. From the CLI, this usually means a device name matched several routes. The message lists the candidates; pass a route ID instead.

Reasons: Skydive's [`SKYDIVE_ALREADY_RUNNING`](#skydive_already_running), [`STALE_OBSERVATION`](#stale_observation), [`DUPLICATE_COMMAND`](#duplicate_command), [`ALREADY_LINKED`](#already_linked), [`INSTANCE_DISABLED`](#instance_disabled), [`INSTANCE_EXISTS`](#instance_exists), [`PLUGIN_IN_USE`](#plugin_in_use), [`PLUGIN_INSTALLED`](#plugin_installed), [`NO_MEDIA_SESSION`](#no_media_session), [`AGENT_BUSY`](#agent_busy), [`WIFEDIVE_REFUSED`](#wifedive_refused), [`USER_ACTIVE`](#user_active), and the [`wifedive` command line's](#the-wifedive-command-line) [`SESSION_IN_USE`](#session_in_use).

## Reasons

### Computer use

These come from the computer-use plugin. Its rules are in the [computer-use contract](../computer-use-contract.md).

#### `CONSENT_REQUIRED`

Type `DENIED`. The session would allow no applications: the instance's `allowed_apps` is empty, or the request named none. List the applications Port OS may control in the instance's `[config] allowed_apps`.

#### `TARGET_NOT_ALLOWED`

Type `DENIED`. The application is not in this session's allowed list, or not in the instance's `allowed_apps`. Start a session that names it, after adding it to `allowed_apps` if needed.

#### `UNKNOWN_APPLICATION`

Type `NOT_FOUND`. `computer-use/open` could not find an installed application by that name, the computer has no default browser for a page, or the system could not start the application. Nothing was opened. On Windows a name is a program's file name with or without `.exe` (`chrome`, `notepad.exe`) or a common name such as `Google Chrome` or `Microsoft Edge`; the program must be registered under App Paths or on the search path, or the name must be an app in the Start menu (`Settings`, `Clock`, `Teams`).

In Wifedive Spotlight a missing app retains `NOT_FOUND` / `UNKNOWN_APPLICATION` (exit 7).
If the grant refuses a window, Spotlight keeps the `DENIED` reason (`OWN_WINDOW`, `ELEVATED_TARGET`
or `OUTSIDE_GRANT`, exit 8) and never launches another app. A restore or activation request that
Windows accepted but Wifedive could not verify within 500 ms, or an indeterminate launch, retains
`OUTCOME_UNKNOWN` (exit 6). Check the desktop before retrying.

For each failed resolution, the box shows **No results** for one second. Enter returns `failed`
with code `execution_failed` to the model. The executor and local log retain the RPC type and
reason without the query or window title. The exit codes describe the corresponding RPC errors.
The call continues.

#### `PERMISSION_DENIED`

Type `DENIED`. The operating system has not granted screen capture or input control. The other cause is a full-display snapshot while `allow_display_capture` is off. The `screen-capture-permission` and `input-control-permission` attributes show what is granted.

Wifedive Spotlight also uses this reason (exit 8) when Windows denies permission to bring a
window forward or rejects a restore or focus request. Enter reports `failed` / `execution_failed`.

#### `DISPLAY_GRANT_REQUIRED`

Type `DENIED`, exit code 8. A whole-display session (the droid's Wifedive call) has no display to act on: the instance's `display_grant` is `"off"` (the default), or the granted monitor is not connected. Nothing was sent. The droid shows **Choose a screen**. Set `display_grant` in the computer-use instance's `[config]`. A Wifedive call refuses to start with it too when the Wifedive instance's `display` is `"off"` or not set (the default: setup skipped, or the screen step not finished); choose a screen in Droid settings (**Screen and microphone**, with the tick), or set `display` yourself (see [its settings](config.md#wifedive-plugin-settings-config) for what that grants). The same reason comes back for a step after the display session ended (lock, logoff, the grant turned off); that one is never shown as a card, because the call already ended, and a session that ended never resumes by itself. A Wifedive call whose display is disconnected while it runs ends with this reason (anything it held is let go first), and the droid shows **Choose a screen**. A display missing at one look only (a mode change, a driver reset) refuses steps meanwhile; missing at two looks in a row ends the call.

The [`wifedive` command line](#the-wifedive-command-line) uses it too, exit code 2: on Linux, `wifedive run --desktop` with the model needs `--display-grant primary` (or `monitor:<name>`), and was refused before anything was opened or written. The same exit comes when the named monitor is not on the X11 display (the message lists the monitors it has), or after the run's input was revoked.

#### `OUTSIDE_GRANT`

Type `DENIED`, exit code 8. The point, or the window that keys would go to, is not on the granted monitor (or there is no such window). Nothing was sent. In a Wifedive call the step is answered `failed` to the model and the daemon's log names the reason; the call goes on.

#### `OWN_WINDOW`

Type `DENIED`, exit code 8. The input would have landed on a Port OS window (the droid, its popups and dialogs, any window of a Port OS process), which computer use never controls. Nothing was sent. In a Wifedive call these are the windows and processes the droid named in `start-call` (`own_windows`, `own_processes`).

#### `ELEVATED_TARGET`

Type `DENIED`, exit code 8. The target window belongs to a program running as administrator, so Windows would silently drop the input, or Port OS could not tell whether it does. Nothing was sent; the message names the program. Use it yourself, or run it normally. In a Wifedive call the step is answered `failed` to the model and the daemon's log names the program. The `refused` attribute counts the step with the fixed reason `ELEVATED_TARGET`, the droid shakes its head once, and the call continues.

#### `USER_ACTIVE`

Type `CONFLICT`. The person is using their own keyboard or mouse (on Linux, an X11 input event that did not come from XTEST), so the agent's input was refused and anything it held was let go. Nothing was sent. The message says how long to wait: steps go through again once the person has been still for 1.5 seconds. Look again before acting, because the screen may have changed. The `wifedive` command line's guarded desktop on Linux answers a model's step with it.

The Grok delegate also reports `USER_ACTIVE` (exit 7) if a follow-up from the same request tries to restart computer control after an interruption. No follow-up ran. A new user request is required even after the quiet period.

#### `SESSION_EXPIRED`

Type `NOT_FOUND`. The session ended, timed out or never existed. Sessions do not survive a helper restart. Start a new one.

#### `SESSION_UNAVAILABLE`

Type `UNAVAILABLE`. No interactive desktop session is reachable, usually because the desktop helper is not running or the user is signed out. On Linux the native backend also returns it when there is no X11 display to bind to: a pure Wayland session, no `DISPLAY` and no local graphical login of this user, or an X server that refuses the connection; the message says which. Nothing was sent. Open sessions end.

#### `STALE_OBSERVATION`

Type `CONFLICT`. The observation is unknown or too old, or the window is gone. A window that changes while `perform-actions` runs is not an error: the answer has `outcome: STOPPED` with this as its `stopReason`. On Windows a newer capture of the same window with different JPEG dimensions also invalidates the old coordinates. Observe again and act on the new observation.

#### `UNSUPPORTED_OPERATION`

Type `UNSUPPORTED`. This backend cannot do the operation, the message is one that `perform-actions` replaced (the error says so), or the request asked for `URL` media from a host without a media store. Check the `supported-operations` attribute, or request `BASE64` media.

#### `BACKEND_UNAVAILABLE`

Type `UNSUPPORTED`. The instance's `backend` setting names a backend this system does not have, so the instance does not start. The native backend is built for Windows, macOS and Linux under X11; elsewhere use `backend = "fake"` to try the plugin. The message lists the backends available.

#### `ACTION_INVALID`

Type `INVALID_PARAMS` (exit code 2). An action in a `perform-actions` list is wrong: an unknown type or field, a position outside the observed picture, a key this computer cannot press, or a value out of range. The message names the action, counting from 0. The whole list is refused and nothing was sent.

#### `BATCH_TOO_LONG`

Type `INVALID_PARAMS` (exit code 2). A `perform-actions` list has more actions, or would take longer, than one list may. `data.maxBatchActions` and `data.maxBatchDuration` (milliseconds) are the limits. Nothing was sent: split it into several lists.

#### `OBSERVE_INVALID`

Type `INVALID_PARAMS` (exit code 2). `observeAfter` in a `perform-actions` is not an object, has an unknown key, or a `settleMs` outside 0–5000. `responseFormat` goes beside it, not in it. Nothing was sent.

#### `MEDIA_TOO_LARGE`

Type `UNSUPPORTED`. The image is larger than the inline limit, or than the 32 MiB a stored media object may be. The Windows backend shrinks its captures to fit the inline limit, so this comes from other backends. Observe a smaller window, or request `URL` media.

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

Type `DENIED`. The link was declined on the Port OS website. Run `portos cloud link` again to get a new code.

#### `LINK_EXPIRED`

Type `TIMEOUT`. The link code expired before it was approved. Run `portos cloud link` again and approve the new code sooner.

#### `GRANT_REVOKED`

Type `DENIED`. Port OS Cloud no longer accepts this computer's link, for example because it was removed on the website. The stored link is deleted. Run `portos cloud link` again.

#### `TOKEN_EXPIRED`

Type `DENIED`. A run that was handed a Port OS access token as a file (the Skydive container's `/run/secrets/portos/token`) has a token that expired, is about to, or that Port OS Cloud refused with a 401. That token is never refreshed. Nothing is revoked and no link is stored there: inject a fresh one made by `portos cloud token --export` on the computer that is linked.

#### `CLOUD_UNREACHABLE`

Type `UNAVAILABLE`. No reply from Port OS Cloud: no network, a proxy or a firewall. The link is kept and used again once the network is back.

#### `CLOUD_REJECTED`

Type `UNAVAILABLE`. Port OS Cloud refused the request or sent a reply the client cannot read. `data.oauthError` has the server's error code when there is one.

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

#### `DAEMON_DISCONNECTED`

Type `OUTCOME_UNKNOWN`, exit code 6. The daemon connection closed after the CLI sent an instance update, restart or device command. Check the instance or device state before trying again.

#### `DAEMON_REPLY_TIMEOUT`

Type `OUTCOME_UNKNOWN`, exit code 6. The daemon did not reply before the CLI's deadline for an instance update, restart or device command. Check the instance or device state before trying again.

### Instances

#### `INSTANCE_EDIT_FAILED`

Type `INTERNAL_ERROR` (exit code 1). Port OS could not lock or write the instance configuration or its settings state.

#### `INSTANCE_DISABLED`

Type `CONFLICT`. `portos instances restart` (or the local API's `instances/restart`) named an instance whose file has `enabled = false`. Nothing was started. Run `portos instances enable <instance>`, which also starts it on a running daemon.

#### `INSTANCE_EXISTS`

Type `CONFLICT`. `portos instances create` (or `instances/create`) named an ID that an instance file already has, perhaps under another file name. Nothing was written. Pick another ID, or change the existing instance with `portos instances update`.

#### `INSTANCE_CREATE_UNCONFIRMED`

Type `OUTCOME_UNKNOWN` (exit code 6). The CLI sent an instance creation request and lost the reply or timed out. The instance file may already exist and the worker may be running. Check `portos instances list` before retrying.

### Plugins

#### `PLUGIN_IN_USE`

Type `CONFLICT`. The local API's `plugins/remove` named a release that an instance file still names, applied or not, or that the applied configuration still runs; `data.instances` lists them. Nothing was removed. Remove those instances or move them to another version, then try again. `portos plugin remove` reports the same with exit code 7.

#### `PLUGIN_INSTALLED`

Type `CONFLICT`. The local API's `plugins/install` found that version of the plugin already installed. Nothing was changed. Pass `force: true` to replace it, or give the new release another version. `portos plugin install` reports the same with exit code 1; pass `--force` there.

### Agent (droid)

These come from the [agent plugin](../guides/agent-avatar.md) and `portos agent`. Errors marked internal are JSON-RPC internal errors (-32603) with no `data.type`. Problems found while the droid starts, such as a missing Codex or microphone, do not stop the instance: the droid shows them in its window, and `portos instances list` shows the instance degraded with the message.

#### `USAGE_UNAVAILABLE`

Type `UNAVAILABLE`, exit code 1. The droid is starting, sign-in is incomplete, or Codex could not return a usable plan snapshot. Choose **Sign in** in Usage to check your account. Codex may require a ChatGPT login even with a saved API key. A service failure does not require a new device code. Retry `portos agent usage` without restarting the droid. If it persists, check `portos agent doctor`.

#### `CODEX_NOT_FOUND`

Type `UNAVAILABLE`. Codex could not be started: no file at `codex_path` (or no Codex beside the worker, where Port OS ships one, or on `PATH`), or it failed to run. Run `portos agent setup` from an installed Port OS, which installs the agent plugin with its Codex, or set `codex_path`, then run `portos agent doctor`.

#### `CODEX_EXITED`

Type `UNAVAILABLE`. The `codex app-server` process closed its output while the droid waited for an answer. The droid goes to `error`; `portos instances restart agent` starts Codex again. A turn that was already sent is reported as [`CODEX_LOST`](#codex_lost) instead.

#### `CODEX_REFUSED`

Type `UNAVAILABLE`. Codex answered a request (such as reading the account, starting a thread, starting a turn or listing its voices for `list-voices`) with an error, given in the message. Nothing was done. A Codex too old or too new for the plugin is the usual cause: update Codex and run `portos agent doctor`.

#### `CODEX_TIMEOUT`

Type `TIMEOUT`. Codex did not answer a request in time, such as starting (`initialize`: 20 seconds on the first attempt, 40 on the second, then 60), reading the account (30 seconds) or starting a thread (10 seconds). A Codex that does not start in time is killed and started again after 1, 2, 5, then every 30 seconds, and the instance is `degraded` with **Codex is starting (attempt N)** until one starts. Nothing was asked of the agent. A turn that was already sent is reported as [`CODEX_LOST`](#codex_lost) instead. The droid takes a Codex that does not answer as stuck: it restarts it, and asks a fresh Codex once more to read the account or start the thread before it reports this error. Try again: the next request goes to a fresh Codex.

#### `CODEX_LOST`

Type `OUTCOME_UNKNOWN`. Codex stopped or stopped answering after a turn was sent. This includes a direct spoken request sent as `turn/start` or added to a running turn with `thread/inject_items`. The droid does not resend it. For a direct request, the warning stays visible through automatic recovery until dismissed or a new session starts. **The agent may have acted.** Check what it was asked to do before asking again.

#### `CODEX_LOGIN_UNEXPECTED`

Internal. Codex answered the ChatGPT sign-in request in a form the plugin does not understand, usually because the Codex version is too old or too new. Update Codex, or sign in with `portos agent setup --copy-codex-auth`.

#### `CODEX_THREAD_UNEXPECTED`

Internal. Codex answered `thread/start` without a thread ID. Update Codex.

#### `CODEX_VOICES_UNEXPECTED`

Internal. Codex answered `thread/realtime/listVoices` (for `list-voices`, or as the droid starts) with no voices for GPT-Live or the Realtime API. Nothing is kept, and the Droid settings window offers Port OS's built-in voices. Update Codex.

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

Type `CONFLICT`. `start-session` arrived while the droid was still working on a turn, or with `initialText` while another agent's text was still waiting for the droid's call to connect. It was not queued. Wait until its `state` is no longer `thinking` (or the call is up), then send it again.

#### `AGENT_NOT_READY`

Type `UNAVAILABLE`. The droid is not set up yet: Codex is missing, still starting, or signed out. Its `state` is `setup` and its window says what is needed.

#### `WIFEDIVE_NOT_AVAILABLE`

Type `UNAVAILABLE`. The droid is set to `voice = "wifedive"`, and another agent sent it `start-session`. The droid's wifedive call is started from its own window (Talk, the character, the wake word or the input line), not for another agent. Nothing was started. Start a call with `portos wifedive start`, or send it words with `portos wifedive say <TEXT>`.

#### `WIFEDIVE_REFUSED`

Type `CONFLICT`. With `voice = "wifedive"`, the wifedive route refused what the droid sent it (`portos` exited 7): a call is already running (`start-call`), or no single wifedive instance is running. The message says which. Nothing was done. A click on Talk shows the card and leaves the droid asleep; the wake word, End call, Stop and the input line put the droid in the error state with the card for 8 seconds, or until you close it. Run `portos wifedive status` and `portos instances list`.

#### `WIFEDIVE_UNREACHABLE`

Type `UNAVAILABLE`. With `voice = "wifedive"`, the droid could not reach the wifedive route: it could not run its `portos` (`portos_path`), or no daemon is running (`portos` exited 4). Nothing was sent. Start Port OS, or run `portos agent setup` again to set `portos_path`. Shown as `WIFEDIVE_REFUSED` is.

#### `WIFEDIVE_CALL_FAILED`

Type `UNAVAILABLE`. With `voice = "wifedive"`, the wifedive route answered what the droid sent it with a failure (`portos` exited 1, or with another code), such as the computer being locked ([`SKYDIVE_NOT_INTERACTIVE`](#skydive_not_interactive)) or no sign-in ([`NO_CREDENTIALS`](#no_credentials)). The message has what `portos` said. Run `portos wifedive status`, then try again. Shown as `WIFEDIVE_REFUSED` is; typed text stays in the input line.

A failure the person can act on keeps the route's own reason instead, with the same type and what `portos` said as the message (the droid reads the reason from the typed line `portos` prints with `PORTOS_ERROR_FORMAT=json`, see [exit codes](../guides/cli.md#exit-codes), never from the words): [`SKYDIVE_NO_ACCESS`](#skydive_no_access), [`SKYDIVE_BUSY`](#skydive_busy), [`SKYDIVE_CLIENT_OUTDATED`](#skydive_client_outdated), [`DISPLAY_GRANT_REQUIRED`](#display_grant_required), [`SCREEN_CAPTURE_UNAVAILABLE`](#screen_capture_unavailable), `AGENT_NOT_READY` (no sign-in, or the server refused it) and `CALL_FAILED` (the Skydive server can't be reached, or the connect timed out: offline, or a firewall or VPN in the way). A call that ends while the agent was acting adds that the last action may not have finished (Wifedive CX C1). A call the person did not end (it dropped, the server ended it, wifedive failed, a secure desktop stayed up, the display went away, the call's tasks and notes couldn't be saved) shows the card of its reason too ([`SKYDIVE_CONNECTION_LOST`](#skydive_connection_lost) and the rest), for 8 seconds or until you close it; then the droid sleeps. Wifedive CX §5 has each card's words.

#### `WIFEDIVE_OUTCOME_UNKNOWN`

Type `OUTCOME_UNKNOWN`. With `voice = "wifedive"`, what the droid sent the wifedive route may have reached it, but no answer came: `portos` exited 6, did not answer in time (10 s; `say`, which may wait for a call to open, 18 s) and was stopped, or printed what the droid could not read. A call may have started or ended, or text may have been said. The droid never sends it again by itself. Run `portos wifedive status` before you try again. Shown as `WIFEDIVE_REFUSED` is. When `portos` says why with [`OFFER_OUTCOME_UNKNOWN`](#offer_outcome_unknown) and `data.status` 503 (the server answered the call's offer with 503), the card is [`SKYDIVE_BUSY_UNSURE`](#skydive_busy_unsure) instead.

#### `SKYDIVE_BUSY_UNSURE`

Type `OUTCOME_UNKNOWN`. With `voice = "wifedive"`, the Skydive server answered the call's offer with 503 (`portos` exited 6 with [`OFFER_OUTCOME_UNKNOWN`](#offer_outcome_unknown) and `data.status` 503). The card says "OpenAI is busy", and that wifedive isn't sure the call started: the server may hold a session all the same (Wifedive CX B4). The droid never starts it again by itself. Wait a minute, run `portos wifedive status`, then try again. Shown as `WIFEDIVE_REFUSED` is.

#### `AGENT_STOPPED`

Type `UNAVAILABLE`. The droid stopped while the request was being handed to it. Nothing was done. Check `portos instances list`.

#### `SESSION_NOT_FOUND`

Type `NOT_FOUND`. `end-session` named a session that is not the droid's current one. Its `session-id` attribute shows the current session.

The [`wifedive` command line](#the-wifedive-command-line) uses it too, exit code 2: `wifedive sessions show` or `rm` named a saved session the store does not have. `wifedive sessions` lists them.

#### `SESSION_ID_REQUIRED`

Invalid params (-32602, exit code 2). `end-session` needs a `sessionId` in its body.

#### `DISPLAY_INVALID`

Type `INVALID_CONFIG`. The Wifedive `display` setting is not `"off"`, `"primary"` or `"monitor:<name>"`, or the computer-use `display_grant` setting is not `"off"`, `"primary"` or `"monitor:<name>"`.

#### `ENDPOINT_NOT_LOOPBACK`

Type `INVALID_CONFIG`. The Wifedive `endpoint` setting is for tests and must name this computer (localhost or a loopback address). The instance does not start.

#### `SETTING_TYPE`

Type `INVALID_CONFIG`. A Wifedive setting has the wrong type. `display`, `auth_file`, `endpoint` and `video_capture` are strings. `trace`, `analytics`, `record` and `video_hold_early_changes` are true or false. `hotkey` accepts strings and booleans. The quiet periods, `secure_desktop_wait_ms`, `context_bitrate_kbps`, `inspect_bitrate_kbps`, `video_base_fps`, `video_max_fps`, `video_predict_refreshes`, `encoder_quality_vs_speed`, `video_gpu_priority`, `input_step_ms`, `slow_action_threshold_ms`, `task_retention_days` and `done_tasks_max` are whole numbers. A non-boolean `record` in `start-call` or `say` returns `data.type = "INVALID_PARAMS"` with this reason (exit code 2).

#### `QUIET_PERIOD_RANGE`

Type `INVALID_CONFIG`. A Wifedive quiet period (`pointer_quiet_period_ms`, `keyboard_quiet_period_ms` or `click_quiet_period_ms`) is outside 0 to 10000 milliseconds.

#### `SETTING_RANGE`

Type `INVALID_CONFIG`. A Wifedive number setting is outside its range, or a setting that takes one of a few names has another. The [config reference](config.md#wifedive-plugin-settings-config) gives the allowed values for each setting.

- `secure_desktop_wait_ms` 1000 to 600000
- `context_bitrate_kbps` and `inspect_bitrate_kbps` 100 to 100000
- `video_base_fps` and `video_max_fps` 1 to 240
- `video_predict_refreshes` 0 to 8
- `encoder_quality_vs_speed` 0 to 100
- `video_gpu_priority` 0 to 7
- `video_capture` `"duplication"` or `"graphics_capture"`
- `input_step_ms` 1 to 100
- `slow_action_threshold_ms` 0 to 600000
- `task_retention_days` 1 to 365
- `done_tasks_max` 0 to 1000

#### `VIDEO_FPS_ORDER`

Type `INVALID_CONFIG`. The Wifedive `video_base_fps` setting is higher than `video_max_fps`. The steady frame rate cannot be above the most frames a second; raise `video_max_fps` first or lower `video_base_fps`. The instance does not start.

#### `NOT_STARTED`

Type `UNAVAILABLE`. The droid's instance has not finished starting. Retry in a moment.

#### `AVATAR_SERVER_FAILED`

Type `UNAVAILABLE`. The avatar page server could not listen on loopback, usually because `avatar_port` is taken. The instance does not start. Set `avatar_port = 0` to pick a free port.

#### `LOCAL_ONLY`

Type `DENIED`, exit code 8. Wifedive's `delete-data` and `forget-history` are available only through the local API. Port OS Cloud and MCP requests are refused before dispatch.

Type `DENIED`. `show-avatar`, `close-avatar`, `list-voices`, `sign-in` and `usage` are Port OS Desktop's own messages for clients on this computer (`portos devices control`, the tray, `portos agent settings`). They are refused when they come from Port OS Cloud or an MCP client; an agent brings the droid forward with `start-session`.

`wifedive/get-tasks` also uses this reason for MCP and Port OS Cloud requests. The task snapshot is available through the local API.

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

#### `GROK_TASK_INVALID`

Type `INVALID_PARAMS`, exit code 2. Supply nonempty text, at most 65,536 UTF-8 bytes, to `agent grok-ask` or `wifedive grok --ask`.

#### `GROK_AGENT_MODEL_INVALID`

Type `INVALID_CONFIG` or `INVALID_PARAMS` when saving. Use a Grok text and vision model ID such as `grok-4.7`.

#### `GROK_AGENT_INSTRUCTIONS_TOO_LONG`

Type `INVALID_CONFIG` or `INVALID_PARAMS` when saving. Keep the agent instructions within 4,000 characters.

#### `GROK_AGENT_REFUSED`

Type `UNAVAILABLE`, exit code 1. Check the selected model, account plan and API key permissions.

#### `GROK_AGENT_BUSY`

Type `OUTCOME_UNKNOWN`, exit code 6. The background agent queue is full. Check pending actions before asking again.

#### `DELEGATE_PROVIDER_INVALID`

Type `INVALID_CONFIG` or `INVALID_PARAMS` when saving. Use `auto` to follow the selected voice or choose a supported [voice and agent pair](../guides/agent-avatar.md#grok-voice).

#### `DROID_NOT_INSTALLED`

Type `UNAVAILABLE`, exit code 1. Install the full desktop package with the agent plugin and tray beside the CLI.

#### `COMPUTER_APP_INVALID`

Type `INVALID_PARAMS`, exit code 2. Choose 1 to 64 distinct application identifiers. Paths, commands and wildcards are refused.

#### `DESKTOP_DISABLED`

Type `DENIED`, exit code 8. The desktop master switch in `portos.toml` prevents granting computer access.

#### `COMPUTER_PLUGIN_MISSING`

Type `UNAVAILABLE`, exit code 1. Install a desktop package with the native computer-use plugin.

#### `COMPUTER_ACCESS_CONFLICT`

Type `CONFLICT`, exit code 7. An existing desktop instance or permission scope conflicts with the requested grant. Review `portos agent computer-access` before changing it.

#### `COMPUTER_ACCESS_CONFIG`

Type `INVALID_CONFIG`, exit code 3. Check the profile with `portos config validate`.

#### `COMPUTER_ACCESS_WRITE`

Type `UNAVAILABLE`, exit code 1. Check the profile's file permissions. If rollback or live activation cannot be confirmed, the command reports `OUTCOME_UNKNOWN`. Inspect both saved and running permissions before trying again.

#### `GROK_AUTH_INVALID`

Type `INVALID_CONFIG` or `INVALID_PARAMS` when saving. Choose `account` or `api_key` for `grok_auth`.

#### `GROK_ACCOUNT_UNAVAILABLE`

Type `UNAVAILABLE`. This build has no OAuth client configured for xAI or xAI refused its registration or requested scopes. Use an API key or install a build that supports Grok account sign-in.

#### `GROK_SIGNIN_EXPIRED`

Type `UNAVAILABLE`. The account is missing, the grant is no longer valid or the device code expired. Sign in again.

#### `GROK_SIGNIN_DENIED`

Type `UNAVAILABLE`. Device authorization was declined. The previous credential is unchanged.

#### `GROK_ACCOUNT_STORE`

Type `UNAVAILABLE`. The private account store is busy or inaccessible. Close other sign-in attempts and check profile permissions.

#### `GROK_KEY_REQUIRED`

Type `UNAVAILABLE`, exit code 1. Save an xAI key in Droid settings or supply it on stdin to `portos secrets set agent xai-api-key`.

#### `GROK_KEY_REJECTED`

Type `UNAVAILABLE`. xAI rejected the credential (HTTP 401). Verify a replacement key in Droid settings.

#### `GROK_KEY_CHANGED`

Type `UNAVAILABLE`. The key changed during a disconnected call. Start a new call to use the new credential.

#### `GROK_PLAN_REFUSED`

Type `UNAVAILABLE`. xAI denied voice access (HTTP 403). Check the account plan and key permissions.

#### `GROK_UNREACHABLE`

Type `UNAVAILABLE`. The request to xAI failed or returned an invalid response. Check connectivity and try again. The voice selection is unchanged.

#### `CODEX_SIGN_IN_REQUIRED`

Type `UNAVAILABLE`. Sign in to Codex and run `portos agent setup --copy-codex-auth` before switching from Grok to a ChatGPT call.

#### `VOICE_CALL_ACTIVE`

Type `CONFLICT`, exit code 7. End the current call before switching voice providers, changing accounts or signing out.

#### `VOICE_TEXT_TOO_LONG`

Type `INVALID_PARAMS`, exit code 2. Grok's `initialText` exceeds 65,536 UTF-8 bytes.

#### `GROK_MODEL_INVALID`

Type `INVALID_CONFIG` or `INVALID_PARAMS` when saving. Choose `grok-voice-latest` or `grok-voice-3.0`.

#### `GROK_VOICE_INVALID`

Type `INVALID_CONFIG` or `INVALID_PARAMS` when saving. Choose a built-in Grok voice or a valid custom voice ID. A session that refuses the requested settings can also report this as `UNAVAILABLE`.

#### `GROK_SPEED_INVALID`

Type `INVALID_CONFIG` or `INVALID_PARAMS` when saving. Choose a speed from 0.7 to 1.5.

#### `GROK_REASONING_EFFORT_INVALID`

Type `INVALID_CONFIG` or `INVALID_PARAMS` when saving. Choose `none` or `high`.

#### `GROK_INSTRUCTIONS_TOO_LONG`

Type `INVALID_CONFIG` or `INVALID_PARAMS` when saving. Use at most 4,000 characters.

#### `VOICE_INVALID`

Type `INVALID_CONFIG`, or `INVALID_PARAMS` when saving through `portos agent settings set`. `voice` must be `live`, `realtime`, `grok`, `wifedive` or `off`.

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

#### `SERVICE_TIER_INVALID`

Type `INVALID_CONFIG`. `codex_service_tier` is not `default`, `priority`, `flex` or `ultrafast`.

#### `MODEL_INVALID`

Type `INVALID_PARAMS` (exit code 2), with `data.key`. `portos agent settings set model=...` was given a name that is empty, over 64 characters, or has a space in it. Nothing is saved.

#### `SETTING_DUPLICATE`

Type `INVALID_PARAMS`, exit code 2. Each setting can appear only once in a single `portos agent settings set` command.

#### `SETTING_UNKNOWN`

Type `INVALID_PARAMS` (exit code 2), with `data.key`. `portos agent settings set` was given a key that is not one of its settings: `voice`, [the Grok settings](../guides/agent-avatar.md#grok-voice), `voice_name`, `live_instructions`, `codex_instructions`, `model`, `codex_reasoning_effort`, `camera`, `sounds` and `session_idle_seconds`. Change other keys with `portos instances update agent --config`.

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

In an open Wifedive call, `microphone` reporting `lost` or `absent` shows this code on a card while the call continues with typed input. When the microphone reports `live`, the card clears and voice input resumes.

In the setup window's microphone step, the page could not open the microphone to show its level. The card's Details say which step failed (`enumerateDevices`, `getUserMedia` or `AudioContext`) and the browser error's name, constraint and message, such as `getUserMedia failed with NotReadableError (Could not start audio source)`.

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

### Wifedive development setup

These reasons come from the local trust edit used by the [Windows development script](../guides/cli.md#try-wifedive-from-a-build).

#### `DEV_TRUST_INVALID_CONFIG`

Type `INVALID_CONFIG`, exit code 3. The base configuration or its plugin trust settings failed validation before the edit was installed. Run `portos --home <dev home> config validate` to diagnose the configuration locally.

#### `DEV_TRUST_INVALID_HOME`

Type `INVALID_CONFIG`, exit code 3. Validation of the updated development home failed and the original configuration was restored.

#### `DEV_TRUST_IO`

Type `UNAVAILABLE`, exit code 1. Locking or reading the configuration, writing the updated file, or managing the backup failed. Check the development home's permissions.

#### `DEV_TRUST_RESTORE_FAILED`

Type `OUTCOME_UNKNOWN`, exit code 6. The updated home failed validation and the original configuration could not be restored. The `.bak` file remains beside `portos.toml`, and the error message names its path.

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

Type `OUTCOME_UNKNOWN` when the tray cannot confirm whether the daemon created the droid. `portos-tray --check` exits 6. Once the daemon answers again, a tray retry checks for the existing instance before trying to create it.

#### `DROID_UNREACHABLE`

Type `UNAVAILABLE`. The droid did not take `show-avatar` (or `close-avatar`): its instance is stopped or degraded. `portos instances list` says why.

#### `WIFEDIVE_SETUP_FAILED`

Type `UNAVAILABLE` (exit code 1). The tray could not find or install the bundled Wifedive release, finish instance or voice setup, or confirm that the configured version is ready. **Try again** repeats the startup checks. Check `logs/daemon.log` for a worker startup failure. Reinstall Port OS if the bundle is missing or incomplete.

The tray reports `OUTCOME_UNKNOWN` (exit code 6) if it loses the result of bundled provisioning or the daemon does not confirm a configuration apply.

#### `CAMERA_NOT_SAVED`

Type `INVALID_CONFIG`. The setup page could not save the droid's `camera` setting with `portos instances update agent`. The message has the reason; an agent plugin older than the setting refuses it.

Type `OUTCOME_UNKNOWN` when the daemon may have saved the camera setting but did not confirm the edit.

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

Type `OUTCOME_UNKNOWN` when the daemon may have saved the character and voice name but did not confirm the edit.

#### `WIFEDIVE_SETUP_BUSY`

Type `OVERLOADED` (exit code 1). The tray's Wifedive setup queue is full. Setup refused the new request before starting it. Try again.

#### `WIFEDIVE_SETUP_OUTCOME_UNKNOWN`

Type `OUTCOME_UNKNOWN` (exit code 6). The tray lost the answer to a Wifedive setup save, or `portos-tray --quit` could not confirm setup command cleanup or tray exit. A termination failure, a wait failure, or a missed setup cleanup deadline can leave quit unconfirmed. Check the current setting before retrying the save.

#### `WIFEDIVE_NOT_SAVED`

Type `INVALID_CONFIG`. The setup window or Settings could not save a wifedive setting (the microphone, the display grant) with `portos instances update wifedive`, or the usage statistics choice with `portos wifedive analytics on|off`. The message has the reason; a wifedive plugin older than the setting refuses it. Nothing changed.

Type `OUTCOME_UNKNOWN` when the daemon may have saved a Wifedive instance setting but did not confirm the edit.

#### `WIFEDIVE_NOT_SET_UP`

Type `UNAVAILABLE`. A wifedive step or setting was asked for, but there is no `wifedive` instance in the home. `portos instances list` shows the instances; install the wifedive plugin and add an instance of it.

#### `DISPLAY_NOT_CONFIRMED`

Type `INVALID_PARAMS`. The screen step asked to grant a display before **I understand that it can click and type anywhere on this display** was ticked. Nothing was saved: tick it, then **Next**. Revoking a grant (`display = "off"`) needs no tick.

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

#### Refusals from the live view page

The [live view page](../guides/google-cast.md#show-a-live-stream) can refuse too. With type `CONFLICT`: `NO_VIEW` (no view with that `viewId` waits for an answer; ask for a new offer) and `REPLACED` (a newer view took over). With type `UNAVAILABLE`: `NO_WEBRTC` and `NO_H264` (the device cannot play such a stream), `ANSWER_REJECTED` (the answer does not fit the offer) and `VIEW_FAILED` (anything else).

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

`play-uri` loads the URL first, then starts it. A fault on loading, such as `UPNP_ERROR_714` (illegal MIME type: the player does not take that kind of file or stream), changed nothing. A fault on starting comes after the URL was loaded: the player then holds the new URL, stopped, in place of what it had. When the player stopped answering at either step, the error is [`OUTCOME_UNKNOWN`](#outcome_unknown): it may be playing the URL.

### Roku

These come from the [Roku plugin](../guides/roku.md#troubleshooting). It also uses `DEVICE_UNREACHABLE` (port 8060 does not answer, for example with **Control by mobile apps** Disabled; nothing was sent) and `NO_MEDIA_SESSION` (`play`, `pause`, `rewind` or `fast-forward` with nothing playing; nothing was sent), as described for Google Cast.

#### `ECP_LIMITED`

Type `DENIED`. The Roku refused the command (HTTP 403) because its **Control by mobile apps** setting is **Limited**. Nothing changed. On the Roku, set Settings › System › Advanced system settings › Control by mobile apps › Network access to **Permissive** (or **Enabled**).

#### `DEVICE_REFUSED`

Type `UNAVAILABLE`. The Roku answered the request with an HTTP error other than 403 or 404; it did nothing.

### Skydive

During a call, the model receives `failed` with code `inspection_timeout` if the inspect encoder
stalls or repeatedly omits SPS or PPS, the transport does not accept a self-contained still,
or no fresh `computer.inspect.started` follows the write before the deadline. Capture retires
the request and resumes live video. This Skydive command result causes no local JSON-RPC
failure or a change to the CLI exit code.

These come from the Skydive transport (the realtime session the droid's screen control runs over). A failure before the offer is sent (including `TRANSPORT` during local setup) is safe to retry, and so is `SKYDIVE_BUSY` from a refused offer (HTTP 429). A failure after the server may hold a session (`OFFER_OUTCOME_UNKNOWN`, `TRANSPORT` once the offer was accepted, `STAGE_TIMEOUT`, and the session reasons from `SESSION_CREATED_MISMATCH` to `SERVER_CLOSED`) is not: check before you connect again. No message contains a token, an account id or the server's free text.

#### `NO_CREDENTIALS`

Type `UNAVAILABLE`, exit code 1. There is no Codex sign-in to borrow (no `auth.json`). Nothing was sent. Sign in with Codex, then retry.

#### `CREDENTIALS_INVALID`

Type `UNAVAILABLE`, exit code 1. The Codex sign-in file exists but has no token or account id, or is not JSON. Nothing was sent. Sign in with Codex again.

#### `UNAUTHORIZED`

Type `DENIED`, exit code 8. The server answered 401 again after the sign-in was read again. Sign in with Codex again; do not retry in a loop.

#### `TOO_LARGE`

Type `UNSUPPORTED`, exit code 1. A local size limit (the offer SDP or the session body) was exceeded. Nothing was sent. This is a defect: report it.

#### `ENDPOINT_REFUSED`

Type `DENIED`, exit code 8. The offer would have gone somewhere credentials must not go (real credentials only to `https://chatgpt.com`). Nothing was sent. Remove the endpoint override.

#### `SERVER_UNREACHABLE`

Type `UNAVAILABLE`, exit code 1. The request never reached the server (DNS, connect or TLS). Safe to retry once the network is back.

#### `OFFER_REJECTED`

Type `INCOMPATIBLE_PROTOCOL`, exit code 1. The server answered and did not accept the offer, with a status that is none of the three below, such as 400: the app and the server disagree on the request. `data.status` has the HTTP status. Nothing was started; do not retry unchanged.

A refused offer the person can act on has its own reason, with `data.status` too:

- [`SKYDIVE_NO_ACCESS`](#skydive_no_access) for 403,
- [`SKYDIVE_BUSY`](#skydive_busy) for 429,
- [`SKYDIVE_CLIENT_OUTDATED`](#skydive_client_outdated) for 426, or for any status whose `error.code` is `client_outdated`, `unsupported_client_version` or `upgrade_required`.

#### `SKYDIVE_NO_ACCESS`

Type `DENIED`, exit code 8. The server refused the offer with 403: this ChatGPT account can't use Skydive. The droid's card says "This account can't use Skydive" (Wifedive CX A5). Nothing was started. Sign in with an account that has access; do not retry.

#### `SKYDIVE_CLIENT_OUTDATED`

Type `INCOMPATIBLE_PROTOCOL`, exit code 1. The server no longer takes calls from this version (HTTP 426, or an `error.code` that says so). The droid's card says "wifedive needs an update" (Wifedive CX B5). Nothing was started. Update Port OS.

#### `OFFER_OUTCOME_UNKNOWN`

Type `OUTCOME_UNKNOWN`, exit code 6. The offer was sent but no usable answer came back (a timeout, a reset, a 5xx, a 2xx that is not a usable 201). If the local call latency thread fails to start after the answer, this code also applies. The server may hold a session. Never retried: wait, then check before you connect again. When the failure was in the POST itself, `data.stage` is `POST` (before the response arrived) or `answer` (while its body was read). When the server answered with a 5xx, `data.status` has its HTTP status; the droid shows a 503 as [`SKYDIVE_BUSY_UNSURE`](#skydive_busy_unsure).

#### `TRANSPORT`

Type `UNAVAILABLE`, exit code 1. Local setup or the WebRTC side failed (socket, SDP, ICE or DTLS). Before the offer was sent it is safe to retry; after the server accepted the offer a session may exist, so it is not.

#### `STAGE_TIMEOUT`

Type `UNAVAILABLE`, exit code 1, with `data.stage` naming where the connect stopped (and `data.budget_ms` its limit): `ICE` or `DTLS` or `DC open` (8 s after the answer), or `session.created` (1.553 s after the data channel opened). The server accepted the offer, so a session may exist: not retry-safe, check before you connect again. A timeout at the POST or the answer is `OFFER_OUTCOME_UNKNOWN` instead, with `data.stage` `POST` or `answer`. For `session.created` the message is the reference client's: "Timed out waiting for Skydive session.created."

#### `SESSION_CREATED_MISMATCH`

Type `UNAVAILABLE`, exit code 1. The first event was not the `session.created` the app expects, or it did not match the answer (another session, a different revision or history).

#### `SERVER_ERROR`

Type `UNAVAILABLE`, exit code 1. The server sent an error event before `session.created`. The message names its type and code only; the server's text is withheld.

#### `SERVER_CLOSED`

Type `UNAVAILABLE`, exit code 1. The server closed the session before it started. The server's reason is withheld.

#### `SKYDIVE_BUSY`

For Wifedive's `delete-data` and `forget-history`, type `OVERLOADED`, exit code 1, means “End the call first”. Nothing was deleted. Wait for the call to finish before confirming deletion again.

Type `OVERLOADED`, exit code 1. Either the server refused the offer with 429 (`data.status` is 429; the droid's card says "OpenAI is busy", Wifedive CX B4), or text for a running call was refused because the call's queue for the app's requests is full: the session is behind on this computer. Nothing was sent or started either way. Retry in a minute.

A 503 when a call starts is [`OFFER_OUTCOME_UNKNOWN`](#offer_outcome_unknown) instead: the server may hold a session, so it is not retry-safe.

#### `SKYDIVE_CALL_ENDED`

Type `UNAVAILABLE`, exit code 1. Text for a call was refused because the call has ended (it was stopped, or the server closed it), or a call started for the text ended before it opened. Nothing was sent. Start a new call. When the server ended a call the person did not end, the droid's card says "Call ended" (Wifedive CX C3), with the message under Details. For a server reason this version knows, the route's `reason` and the message carry a fixed label: `server_idle_timeout`, `server_time_limit` or `server_policy`; any other reason is `server`. If the server rejects a history reply, the local log can show `server said protocol_error` while status shows `server`. The log accepts only a short code and omits free text.

#### `SKYDIVE_CONNECTION_LOST`

Type `UNAVAILABLE`, exit code 1. The connection dropped or timed out after the server's answer. Any key or button the call held was let go. The droid's card says "Call dropped" (Wifedive CX C1). Wifedive does not automatically reconnect. Check the network and the last action before starting a [new call](../guides/cli.md#wifedive-call-history).

#### `SKYDIVE_PROTOCOL_ERROR`

Type `UNAVAILABLE`, exit code 1. The call ended because a protocol rule broke, such as a request for an unavailable history revision or a page index outside its archive. Before opening a call, Wifedive checks that `session.created` matches the session in the answer and the history, revision and window requested. A mismatch ends the call before desktop commands can run. Any key or button the call held was let go. The droid's card says "Something went wrong" (Wifedive CX C2). Start a new call. If it happens again, report it.

#### `SKYDIVE_CLIENT_OVERLOADED`

Type `UNAVAILABLE`, exit code 1. A required queue or arena ran out of room and the call ended. Held keys and buttons are released. `portos wifedive status --json` reports `overflow.queue`, `overflow.capacity` and `overflow.fill`. For an arena, fill is the number of bytes in use when the allocation was refused.

#### `SKYDIVE_STORE_UNREADABLE`

- **Tasks and notes couldn't read the saved snapshot.** `get-tasks` returns type `UNAVAILABLE`, exit code 1. The Tasks and notes window shows **Your saved tasks couldn't be read**. The read leaves the file and call as they were.
- **Saving failed during a call.** Type `UNAVAILABLE`, exit code 1. An unavailable or full store ends the call on the failed save. This includes updates that would exceed 8 MiB in the saved file or the next session request. The last good copy stays on disk. The droid's card says **Your tasks couldn't be saved**.
- **The saved file couldn't be read when a call started.** If Wifedive can move the file to `state.json.unreadable-<n>`, the call starts fresh and continues. Its successful status includes `notice: "SKYDIVE_STORE_UNREADABLE"`, and the droid shows **Your saved tasks couldn't be read** once for that call. Files over 8 MiB and older snapshots too large to offer on the next call follow the same recovery path.
- **The pruned history could not be saved before a call.** Type `UNAVAILABLE`, exit code 1. The call is refused before sending the offer. The previous saved file remains in place.
- **The saved history number cannot advance.** Type `UNAVAILABLE`, exit code 1. The call is refused and the saved state stays on disk.

#### `SKYDIVE_HISTORY_REFUSED`

A notice, not an error: the call goes on. The server refused the saved history a call offered (it ended the call with `protocol_error` just after Wifedive sent the history), so Wifedive started the call again at once. The first retry offers the saved tasks and files without the earlier items, which are removed from the store. If the server refuses that too, the saved file is kept as `state.json.refused-<n>` in the store folder and the call starts fresh, as on a first install. The successful status includes `notice: "SKYDIVE_HISTORY_REFUSED"` for that call, and the droid shows **Starting without earlier history**: Skydive couldn't use this computer's earlier call history, so this call starts without it. Wifedive remembers the refusal in `store/history.refused`: later calls offer no saved items and need no retry, until **Forget history** or **Delete my data** removes it. A third refusal ends the call as any server close does. The server's own message is never shown or logged.

#### `HOTKEY_IN_USE`

Type `CONFLICT` (exit 7). Windows returned `ERROR_HOTKEY_ALREADY_REGISTERED` for the Wifedive chord. Droid Settings names the chord, for example “Ctrl+Alt+W is in use by another program”. A preflight conflict leaves the changes unsaved. If Windows refuses the shortcut after saving, the choice stays saved and the shortcut is inactive. The status read succeeds and carries this error under `hotkeyError`, with the Windows error code in `data.nativeCode`.

#### `HOTKEY_INVALID`

Type `INVALID_CONFIG` (exit 3). The Wifedive shortcut uses plain Tab, an unknown key, repeated modifiers, or more than one main key. Wifedive reserves plain Tab for reviews. Use the key names from the computer-use keymap.

#### `HOTKEY_REGISTRATION_FAILED`

Type `UNAVAILABLE` (exit 1). Windows could not set up the Wifedive shortcut. The status read succeeds and carries this error under `hotkeyError`, with the Windows result in `data.nativeCode`. A code of 0 means Windows supplied no error code.

#### `SKYDIVE_ALREADY_RUNNING`

Type `CONFLICT`, exit code 7. A call was asked to start while one is already running, starting, or closing but not yet ended. Nothing changed. End the call first, or say text into the running one (text into a closing call ends it and starts the next).

#### `SKYDIVE_NOT_INTERACTIVE`

Type `UNAVAILABLE`, exit code 1. A call cannot start because the user's desktop is not up: the computer is locked, at the sign-in screen or an administrator (UAC) prompt, the session is disconnected, or the worker does not run in the signed-in user's session. Nothing was sent. Unlock the computer, sign in, or answer the administrator prompt, then retry. A start while a call runs is [`SKYDIVE_ALREADY_RUNNING`](#skydive_already_running) first.

#### `SKYDIVE_NOT_OPEN`

Type `TIMEOUT`, exit code 1. Text started or waited for a call that neither opened nor ended within the connect's own limits (about 11.5 s). Nothing was said. The call may still be connecting: read its status before you retry.

#### `SKYDIVE_DELETE_CONFIRM_REQUIRED`

Type `INVALID_PARAMS` (-32602), exit code 2. Wifedive kept all data because deletion was not confirmed. Review [what will be deleted](../guides/cli.md#delete-local-wifedive-data) or [what Forget history removes](../guides/cli.md#forget-wifedive-history) before passing `--yes` to `portos wifedive delete-data` or `portos wifedive forget-history` or sending `{"confirm":true}` to the worker.

#### `SKYDIVE_DELETE_INCOMPLETE`

Type `OUTCOME_UNKNOWN`, exit code 6. Wifedive could not confirm deletion of the memory store for `forget-history` or all local data for `delete-data`. A writer may still be finishing, a file may be locked, or the log or statistics reset may have failed. Some data may already be gone. Check the files and **See what is sent** before trying again. Port OS never retries deletion automatically.

#### `SKYDIVE_NOT_CONFIGURED`

Type `UNAVAILABLE`, exit code 1. A call or deletion was requested before the Wifedive instance had its settings or required data directory. Nothing was sent or deleted. Retry once the instance is ready.

#### `SKYDIVE_RECORDING_UNAVAILABLE`

Type `UNAVAILABLE`, exit code 1. The requested local recording or diagnostic trace could not be
opened in the instance data directory. The call did not send an offer.

#### `SKYDIVE_RECORDING_SIZE_LIMIT`

Notice type `UNAVAILABLE` in `recording.notice`. The 2 GiB recording limit was reached, so the
worker finalized the files and continued the call.

#### `SKYDIVE_RECORDING_WRITE_FAILED`

Notice type `UNAVAILABLE` in `recording.notice`. A file write or finalization failed after recording
started. The call continues and the files may be incomplete.

#### `SCREEN_CAPTURE_UNAVAILABLE`

Type `UNAVAILABLE`, exit code 1. A Wifedive call could not capture the screen: this computer has no display capture or H.264 encoder that works (a remote desktop session or a missing graphics driver can cause it), or the instance's `display` names a display by `monitor:<name>`, which this version cannot capture yet (that instance does not start). Nothing was sent. The daemon's log says which. Use `display = "primary"`, or update the graphics driver.

The [`wifedive` command line](#the-wifedive-command-line) uses it too, exit code 1: `wifedive run --desktop --no-agent` could not capture the screen. The message has the system's error. Nothing was sent. On Linux it also means there is no display at all (`DISPLAY` is not set and this is not a Wayland session) or the X server refused the connection: run it in an X11 session, or under `xvfb-run`.

#### `OVERLAY_UNAVAILABLE`

Type `UNAVAILABLE`, exit code 1. Windows could not create the Wifedive overlay or its hover close button. The call was refused before the offer was sent. During an open call, ink that cannot be presented goes back to the model as `failed` with the Skydive command result code `execution_failed`. The same result covers copy or cut without a selection and paste without a previous copy or cut. The call stays open.

#### `SKYDIVE_OVERLAY_TEARDOWN_FAILED`

Windows could not confirm that the Wifedive overlay and its close button were hidden or destroyed. The worker
exited to remove it and the call ended. The host returns type `UNAVAILABLE` (exit 1) for commands
that cannot reach that worker, or type `OUTCOME_UNKNOWN` (exit 6) if the command may already have
reached it. Both errors carry this reason.

#### `SECURE_DESKTOP`

Type `UNAVAILABLE`, exit code 1. A Wifedive call ended because a secure desktop (an administrator (UAC) prompt, the lock screen or the sign-in screen) stayed up for 30 s. When it came up, any key or button the call held was let go and the call was paused (`paused` is `true`; the agent's next desktop step waited, and was answered `failed` when the call ended); had the user's desktop come back within 30 s the call would have gone on (the step that waited is interrupted, since the pointer may have moved meanwhile, and the agent sends its next one). It does not resume: answer the prompt or unlock the computer, then start a new call.

#### `SKYDIVE_SUSPENDED`

Type `UNAVAILABLE`, exit code 1. A Wifedive call ended because the computer went to sleep. As at a screen lock, any key or button the call held was let go at once, before the computer slept, and the call ended (the droid goes back to sleep with no error card: you did it). It is the route's `reason` for that call, and the error of a `say` that was waiting for the call to open. Nothing reconnects when the computer wakes: start a new call.

#### `DATA_DIR_UNWRITABLE`

Type `UNAVAILABLE`, exit code 1. A Wifedive call on the real desktop was not started because the instance's data directory cannot be written (a call first writes and removes a small file there). The worker keeps the keys and buttons a call holds down in `skydive-held.json` in that directory, so a held key can be released after a crash; without it the call does not start. Nothing was sent. Check the directory's permissions and free space (`portos instances list` shows the instance), then start the call again.

#### `ANALYTICS_EVENT_INVALID`

Type `INVALID_PARAMS` (-32602), exit code 2. A Wifedive usage statistics value is not one this version declares: a `record` message (`portos wifedive analytics record <EVENT>`) whose event, parameter or value is not in the table of [usage statistics](../guides/cli.md#usage-statistics), an event that is not JSON, or a `start-call` or `say` whose `trigger` is not `click`, `talk`, `wake_word`, `hotkey` or `cli`, or whose `analytics` is not true or false. Nothing was recorded, and no call was started. Parameters are a closed set, so free text is never sent.

#### `OWN_WINDOWS_INVALID`

Type `INVALID_PARAMS` (-32602), exit code 2. A Wifedive `start-call` message's `own_windows` is not a list of window handles (integers) or its `own_processes` is not a list of process ids. Nothing was started and the last lists are kept.

#### `SKYDIVE_OUTCOME_UNKNOWN`

Type `OUTCOME_UNKNOWN`, exit code 6. The Wifedive worker failed while it ran `start-call`, `say` or `end-call`, so a call may have started, text may have been said, or the call may have ended. Read the call's state (`portos wifedive status`) before you retry.

#### `TEXT_EMPTY`

Type `INVALID_PARAMS` (-32602), exit code 2. The text to say is empty. Nothing was sent and no call was started.

#### `TASKS_CURSOR_INVALID`

Wifedive could not resume the task snapshot. The cursor was malformed, already used, evicted or lost when the worker restarted. Start a new `get-tasks` read without a cursor. Type `INVALID_PARAMS`, exit code 2.

#### `TEXT_REQUIRED`

Type `INVALID_PARAMS` (-32602), exit code 2. A Wifedive `say` message has no `text` string in its body (`{"text": "..."}`). Nothing was sent and no call was started. `portos wifedive say <TEXT>` always sends one.

#### `TEXT_TOO_LONG`

Type `INVALID_PARAMS` (-32602), exit code 2. The text to say is longer than one request carries: `data.maxBytes` (8,192 bytes of UTF-8). Nothing was sent and no call was started. Say it in shorter parts.

#### `LOG_UNWRITABLE`

Type `UNAVAILABLE`. The daemon or app-server writes one typed warning to stderr when its log directory or file cannot be opened at startup and continues serving. A later write or rotation failure also emits a warning on stderr. The warning does not set a process exit code.

#### `SERVICE_DEFINITION_UNWRITABLE`

Type `UNAVAILABLE`, exit code 1. Port OS could not write the per-user service definition during installation or LaunchAgent migration. During migration, the registered job stays running if the replacement cannot be written.

#### `CALL_HISTORY_UNREADABLE`

Type `UNAVAILABLE`, exit code 1. `portos wifedive history` could not read the instance's `calls.jsonl` or parse a complete record. A missing file is empty history.

#### `CALL_HISTORY_UNWRITABLE`

Type `UNAVAILABLE`. The runtime log reports this error when the worker or its host cannot save call history. The call result is preserved.

#### `WIFEDIVE_RECORDING_UNREADABLE`

Type `UNAVAILABLE`, exit code 1. `portos wifedive timeline DIR` could not read `DIR/index.jsonl`. Check the path is a recording directory.

#### `WIFEDIVE_TIMELINE_UNWRITABLE`

Type `UNAVAILABLE`, exit code 1. `portos wifedive timeline` could not write its HTML page. Choose another place with `--out`.

#### `INVALID_HISTORY_INSTANCE`

Type `INVALID_PARAMS` (-32602), exit code 2. `portos wifedive history --instance NAME` requires a valid instance name.

#### `CALL_LOOP_FAILED`

Type `OUTCOME_UNKNOWN`. A Wifedive call's history records this error when the call loop failed to return its final report.

#### `WORKER_CRASHED`

Type `OUTCOME_UNKNOWN`. A Wifedive worker exited unexpectedly. History records `worker_crashed` with the process exit code or signal when available. A command that may have reached the worker still exits 6 if its outcome is unknown.

### The `wifedive` command line

These come from `wifedive`, the generic Skydive command line ([its guide](../guides/cli.md#the-wifedive-command-line)), with its own exit codes. It also uses [`SESSION_NOT_FOUND`](#session_not_found) and [`SCREEN_CAPTURE_UNAVAILABLE`](#screen_capture_unavailable), and passes on the Skydive reasons above (for example [`NO_CREDENTIALS`](#no_credentials)) where it has no reason of its own. With `SKYDIVE_ERROR_FORMAT=json` it prints the typed error as one JSON line.

#### `PLATFORM_UNSUPPORTED`

Type `UNSUPPORTED`, exit code 4. `wifedive run --desktop` on an OS with no desktop add-on yet (macOS today), or on Linux in a session the add-on cannot capture: pure Wayland with no `DISPLAY` (Wayland capture is not built yet), or an X11 screen that is not 24-bit colour. It is refused before anything is opened or written. Use `wifedive run --grid`, run it on Windows, or on Linux run it under Xorg or Xwayland (set `DISPLAY`).

#### `DESKTOP_POLICY_MISSING`

Type `UNSUPPORTED`, exit code 2. On Windows, `wifedive run --desktop` with the model: refused until permission and activity checks stand in front of the real mouse and keyboard, as they do for Wifedive. (On Linux under X11 they do: there the run needs [`--display-grant`](#display_grant_required) instead.) Nothing was opened or written. For desktop control with those checks, use Wifedive (`portos wifedive`). `wifedive run --desktop --no-agent` still checks the screen capture.

#### `NO_INTERACTIVE_SESSION`

Type `UNAVAILABLE`, exit code 1. Linux: `wifedive run --desktop` found no `DISPLAY` of its own and no active local X11 login of the same user to bind to. This happens from a service or an SSH shell while nobody is logged in at the screen. Nothing was opened or written. Log in at the computer's screen (an X11 session), run it from a terminal there, or set `DISPLAY` (and `XAUTHORITY`) yourself, for example under `xvfb-run`.

#### `SELF_TEST_FAILED`

Type `UNAVAILABLE`, exit code 1. `wifedive test`: at least one live check of this desktop failed; the message names them, and each one's line above it says what happened (no display or session, a capture error, hooks that would not install, input that did not land or was taken for a person's, or no key from you within `--wait` seconds for `--takeover`). Nothing was written. Fix what the line says and run it again; `wifedive check` says what this computer can run.

#### `SESSION_IN_USE`

Type `CONFLICT`, exit code 5. Another run holds the saved session (its lock). Nothing was started. Wait for it to end, or use another `--session` name.

#### `SESSION_INVALID`

Type `INVALID_PARAMS`, exit code 2. The session name is not allowed (1 to 40 lower-case letters, digits and `-`), or `--new` was given for a name that exists, or `--fresh` without a session. Nothing was written.

#### `STORE_UNWRITABLE`

Type `UNAVAILABLE`, exit code 1. The session store (`--store`, `SKYDIVE_STORE` or the platform's data folder) cannot be written: check its permissions and free space. The message names the folder.

#### `SESSION_NEWER`

Type `INVALID_CONFIG`, exit code 2. The session was saved by a newer version (a newer format). It was left as it is. Update `wifedive` to use it.

#### `NOT_SIGNED_IN`

Type `DENIED`, exit code 3. There is no usable ChatGPT sign-in (Codex's `auth.json`), or the server refused it. `data.cause` has the Skydive reason, such as [`NO_CREDENTIALS`](#no_credentials) or [`UNAUTHORIZED`](#unauthorized). Sign in with Codex (or pass `--codex-auth`), then retry.
