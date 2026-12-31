# Local API reference

The methods a program can call on a Port OS runtime: on `portos app-server --listen stdio://` (see [embedding Port OS](../guides/cli.md#embed-in-another-program-portos-app-server)), and on a daemon's local endpoint, which the one-shot `portos` commands use.

This page is written by hand. A drift test (`crates/portos/tests/docs.rs`) fails when a method the local API answers is missing from this table, or when the table names one it does not answer.

## Transport

- JSON-RPC 2.0, one UTF-8 JSON object per line, at most 1 MiB per line.
- `portos app-server` reads requests on stdin and writes responses on stdout. The daemon serves the same methods on a named pipe on Windows and on `state/portos.sock` (mode 0600) in the home elsewhere. On Unix the daemon also checks each connection's peer credentials and closes, unread, a connection from any user other than the socket's owner or root. On Windows the pipe refuses remote clients and is owned by you with an access list that grants you alone, so Windows refuses any other user's process when it opens the pipe (administrators and SYSTEM included), and clients refuse a pipe of the same name that another user created.
- Send `initialize` first. Send `shutdown` to stop an app-server; on a daemon it is `daemon/stop`, which stops the daemon. An app-server whose stdin closes answers every request it has read, then exits, so a host may write its requests and close stdin.
- Requests run concurrently, so responses can come in any order; match them by `id`.
- Errors are JSON-RPC error objects with `data.type`, and `data.reason` where useful; see the [error reference](errors.md).

## Methods

If a configuration change, instance edit or restart retires a computer-use
worker, the runtime first ends its tracked MCP sessions. A failed stop can
return [`OUTCOME_UNKNOWN`](errors.md#outcome_unknown) after a change has
already taken effect. Check `config/get` and `instances/list` before trying again.

| Method | Params | Result |
|---|---|---|
| `initialize` | `{clientInfo}` | `{protocolVersion, serverInfo, installationId}` |
| `initialized` | — | `null` (optional acknowledgement) |
| `daemon/status`, `daemon/health` | — | status object, `{status: "ok"}`. In the status, `starting` is `true` while a daemon or app-server that is already listening has not finished starting its instances (until then its instance counts are not final), and `lastKnownGood` is `true` while a runtime that started with an invalid configuration runs the last one it accepted ([configuration](../how-it-works/configuration.md#when-a-bad-edit-lands)). `lastApply` is `null` or `{finishedAt, lastKnownGood, changes, failed}` for the last full apply on the home, `failed` being its failed steps as `{action, instance, ok, error}` |
| `config/validate`, `config/plan` | — | validation, plan |
| `config/apply` (alias `config/reload`) | — | Reconcile report. An unconfirmed [MCP session stop](../how-it-works/computer-use.md#sessions) reports [`OUTCOME_UNKNOWN`](errors.md#outcome_unknown) even if the watcher started revocation. Check `config/get` before continuing. |
| `instances/list` | — | `{instances}`, each `{id, plugin, version, status, generationId?, routes, lastError?, revision, pluginDescription?}`; `pluginDescription` is what the running worker said about itself (`plugin/describe` in the [plugin protocol](plugin-protocol.md#plugindescribe)) |
| `daemon/diagnostics` | — | `{ok, checks}`: the checks `portos doctor --json` prints, without its daemon check, plus a `runtime` check, a `warn` for each degraded or backing-off instance with its last error, and a `warn` while the last known good configuration runs. `ok` is `false` when any check is `fail`. Never includes a secret value |
| `events/subscribe` | `{types?}` | `{subscription, seq}`; sends this connection an `events/event` notification `{subscription, event}` for each later local event, until `events/unsubscribe` or the connection closes. `types` limits it to those event types. Events after `seq` follow; one may arrive before this reply. Only over a connection to a daemon or app-server (`UNSUPPORTED` otherwise); at most 32 subscriptions at once (`OVERLOADED`) |
| `events/unsubscribe` | `{subscription}` | `{subscription}`; no event of it is sent once this returns. `NOT_FOUND` for an unknown or ended subscription |
| `logs/subscribe` | `{}` | `{subscription, seq}`; sends this connection a `logs/line` notification `{subscription, line}` for each later line the process logs, where `line` is `{seq, text}` without colour codes, or `{type: "gap", missed}` when the connection fell behind. The log level determines which lines are written. The daemon and app-server keep earlier lines in their [local log files](../guides/cli.md#logs). Same limits as `events/subscribe` (shared count of 32) |
| `logs/unsubscribe` | `{subscription}` | `{subscription}`; same as `events/unsubscribe` |
| `config/get` | — | `{config, instances, lastKnownGood}`: the configuration the runtime applied last, which may differ from the files until the next apply. `config` is `portos.toml` (`null` before any was applied); each instance is its file as read, with `file` and `revision` |
| `plugins/install` | `{from, force?}` | `{plugin, version, path, signature, key, trust}`; installs the release in the directory `from` (an absolute path on the daemon's computer), as `portos plugin install` does. `CONFLICT` with reason [`PLUGIN_INSTALLED`](errors.md#plugin_installed) when that version is installed and `force` is not `true`; `INVALID_PARAMS` when `from` is relative or does not hold a release that loads and verifies. Installing runs nothing: an instance has to name the release |
| `plugins/versions` | `{plugin}` | `{versions}`: the installed releases of one plugin as `plugins/list` gives them, each with `usedBy`, the instance files that name it (applied or not). `NOT_FOUND` when none is installed |
| `plugins/remove` | `{plugin, version}` | `{plugin, version, path, removed}`; removes a release, as `portos plugin remove` does. `CONFLICT` with reason [`PLUGIN_IN_USE`](errors.md#plugin_in_use) and `data.instances` while an instance file names it, or while the applied configuration still runs it (apply first); `NOT_FOUND` when it is not installed |
| `plugins/list` | — | `{plugins}`: each installed release as `{id, version, name, signature, key, trust, path}` (`signature` is `trusted`, `untrusted` or `unsigned`; `trust` is `trusted-key`, `bundled`, `allow-unsigned` or `refused`, see [plugin signatures](../guides/cli.md#plugin-signatures)), or `{id, version, error, path}` for one that does not load, as `portos plugin list --json` prints them |
| `instances/enable`, `instances/disable` | `{instance}` | `{instance, enabled, changed, applied}`; sets `[instance] enabled` in the instance file. `applied` is `true` when a daemon or app-server applied it before answering |
| `instances/create` | `{instance, plugin, version, config?}` | `{instance, file, changed, applied}`; writes `instances/<instance>.toml` with `config` (a JSON object) as its `[config]`, after checking it as an apply would. `INVALID_CONFIG` with `data.issues` when it would not be valid, `CONFLICT` ([`INSTANCE_EXISTS`](errors.md#instance_exists)) when an instance file already has the ID |
| `instances/update` | `{instance, config, merge?}` or `{instance, set, remove}` | `{instance, file, changed, applied}`. `config` replaces `[config]` by default. Set `merge: true` to update only the top-level keys supplied in `config`. For a patch, `set` is an object and `remove` is an array of keys. The daemon reads the latest settings under the instance edit lock, removes those keys, then applies `set`. `changed` is `false` when the resulting configuration matches the file. |
| `instances/delete` | `{instance}` | `{instance, file, changed, applied}`; removes the instance's file. Its secrets and saved state are kept |
| `instances/restart` | `{instance}` | `{instance}`; stops the instance's worker, if any, and starts a new generation from the applied configuration. `UNAVAILABLE` in a one-shot runtime or when it does not start, `NOT_FOUND` for an unknown instance, `CONFLICT` ([`INSTANCE_DISABLED`](errors.md#instance_disabled)) for a disabled one. If the CLI loses the reply after dispatch, it reports `OUTCOME_UNKNOWN` (exit 6). Check the worker generation before retrying. |
| `endpoints/list` (alias `routes/list`) | — | `{routes}` |
| `endpoints/query` | `{query?, interface?}` | `{routes}` |
| `endpoints/get` | `{target}` | `{route}` |
| `attributes/query` | `{target}` | `{route, attributes}` |
| `message/dispatch` | `{target, message: "power/turn-off[@1.0]", body?, timeoutMs?, origin?}` | dispatch outcome. An error raised after the command got its dispatch ID, such as `OUTCOME_UNKNOWN`, carries it as `data.dispatchId`, for `messages/status` |
| `messages/status` | `{dispatchId?}` | With `dispatchId`, that command; without, `{messages}`, the last 256 commands newest first. Each is `{dispatchId, route, routeName, instance, message, origin, state, startedAt, finishedAt?, error?, progress?}`: `message` is the header (`namespace`, `name`, `version`), `origin` is `local`, `mcp` or `cloud`, and `state` is `running`, `completed`, `accepted`, `failed` (it did not happen; safe to retry) or `outcomeUnknown` (it may have happened, including when the caller stopped waiting). `progress` is the plugin's last report for a running command, `{message?, fraction?}`. Kept in memory only, so a one-shot runtime or a restarted daemon has none. `NOT_FOUND` for an ID that is not among them |
| `media/get` | `{mediaId}` (the ID or its `portos-media:` URL) | `{mediaId, mimeType, byteLength, sha256, url, expiresAt, data}` with `data` in base64. A plugin returns a `portos-media:` URL instead of inline data when asked for `responseFormat: "URL"`, for example `snapshot/get-snapshot`. Objects live in the home's `private/media/` for 15 minutes and only as long as the runtime that stored them; `NOT_FOUND` once expired, after a restart, or when the instance was removed |
| `cloud/status` | — | `{linked, state}`, and `scope` and `accessTokenExpiresAt` when linked. While a `cloud/link` waits for approval, `state` is `linking` with the same fields `cloud/link` returned. Approval moves directly from `linking` to a stored link; after a link failed or could not start (for example `CLOUD_UNREACHABLE`), `lastLinkError` is the error. On a daemon or embedded app-server, a linked home also has `connection`: `online`, `connecting`, `offline`, `disabled`, `refused` or `revoked` |
| `cloud/unlink` | — | `{linked: false, wasLinked, revokedAtServer}`; `revokedAtServer` is `true` only when Port OS Cloud confirmed the revocation. A link still waiting for approval is abandoned first |
| `cloud/publication/update` | `{instance, publish}` | `{instance, publish, changed}`; sets `[cloud] publish` in the instance file and applies it when the instance is running |
| `cloud/link` | — | `{linked: false, state: "linking", userCode, verificationUri, verificationUriComplete, expiresAt}` at once; show the code and open the address. The runtime then waits for approval in the background, so call it on a daemon or an embedded app-server, and watch `cloud/status`. Read the initial `cloud/status` before enabling sign-in so a slow status response cannot overwrite the new link state. Calling `cloud/link` again while it waits returns the same code. `CONFLICT` (`ALREADY_LINKED`) when linked |
| `shutdown` (alias `daemon/stop`) | — | `{}` |

`origin` may be `"local"` (the default) or `"mcp"`. Use `"mcp"` when you forward requests from an AI assistant, so the MCP policy applies. A client can never claim the cloud origin.

Unknown params fields are errors for `media/get`, `cloud/publication/update` and the `instances/*` (other than `instances/list`), `plugins/install`, `plugins/versions`, `plugins/remove`, `events/subscribe`, `events/unsubscribe`, `logs/subscribe`, `logs/unsubscribe` and `messages/status` methods; other methods ignore them.

For local `message/dispatch` to `wifedive/forget-history`, use target `wifedive/wifedive` and body `{"confirm":true}` after confirming [Forget history](../guides/cli.md#forget-wifedive-history). The worker removes only the memory store. On success, `response.body.removed` contains `"tasks, notes and history"` or is empty if the store was absent. The confirmation, active-call, incomplete deletion and origin checks below apply to both operations.

For local `message/dispatch` to `wifedive/delete-data`, use target `wifedive/wifedive` and body `{"confirm":true}` after confirming that all local recordings, including screen, audio and text, should be deleted. The worker refuses any other value or a missing field with [`SKYDIVE_DELETE_CONFIRM_REQUIRED`](errors.md#skydive_delete_confirm_required) before changing any data. A confirmed request immediately [deletes local Wifedive data](../guides/cli.md#delete-local-wifedive-data). On completion, `response.body.removed` lists the categories removed as strings. An active call returns [`SKYDIVE_BUSY`](errors.md#skydive_busy) without deletion. An unconfirmed cleanup returns [`SKYDIVE_DELETE_INCOMPLETE`](errors.md#skydive_delete_incomplete). Cloud and MCP callers receive [`LOCAL_ONLY`](errors.md#local_only).

For `message/dispatch` to `wifedive/get-status`, `response.body.settings.hotkey` is a chord string or `"off"`. On Windows, when enabled, `hotkeyWorker` and `hotkeyChord` identify the worker process and native binding for the avatar. `hotkeyRegistration` reports `registered`, `taken`, or `native_failure` from the avatar's registration attempt. It is absent while waiting for a report. `hotkeyRegistered` is true after a successful report while the avatar is running. A refusal gives a [typed error](errors.md#hotkey_in_use) in `hotkeyError`, including `data.nativeCode`. Droid Settings sends `{"check_hotkey":"ctrl+alt+w"}` to probe a proposed chord before saving. `hotkeyProbe` reports whether the probe succeeded, with any refusal in `hotkeyError`. Ordinary status reads never reserve the shortcut.

The Wifedive route's `get-status` response includes `media.captureRestarts`,
`media.encoderRestarts` and `media.setup` (the [encoder setup](../guides/cli.md#encoder-setup)) for the current or last call, and `hooks.physical`, `hooks.injected`,
`hooks.motionIgnored` (mouse movements inside the `pointer_deadzone_px` dead zone), and `hooks.callbackUs` and `hooks.lateMs` (our hook callbacks' work in µs and their start delay in ms: `count`, `p50`, `p90`, `p99`, `max`). Transport queue failures use `connection_lost`
and carry the actual ingress, link backlog, or outbound queue in `overflow`. A call that ended because a required
queue or arena ran out of room also reports `overflow` with `queue`, `capacity` and `fill`. An outbound
event over the wire limit reports `outbound_oversized` with the limit and the encoded size in bytes.

Wifedive's route attributes and `get-status` also include `microphone` (`live`, `lost` or
`absent`) and `refused` (an object with a numeric `count` and the fixed `reason`
`ELEVATED_TARGET`). The count rises once for each elevated-target step refused in the open call
and stays at its final value through `closing` and `idle` until the next attempt enters `connecting`.
If startup fails, `idle` retains the previous call's diagnostics with `refused.count` reset to zero.
The microphone reports `lost` while its device is reopening and `absent` outside an open call. Both are successful status fields.

With the instance's `performance_stats` setting on, Wifedive's route attributes also carry `perf`
about once a second while a call is open: the same object `get-status` always reports, with click
and action counts, their rates and the agent's reaction time (see
[the CLI guide](../guides/cli.md#call-performance)).

The Wifedive route attribute `inkDrawn` and the matching `get-status` field count pen and highlighter
strokes successfully presented by the overlay. Fully transparent strokes are excluded, even when
the tool inherits its color from a previous command. Clearing the display or ending the call preserves the
count. It resets to zero when the next attempt enters `connecting`. The `get-status` response also
includes `callsStarted`, the worker's cumulative count of calls started, so setup can detect a call
that ended between polls. Both counts start at zero in a new worker.

### Wifedive tasks and notes

Dispatch `wifedive/get-tasks` with an empty body to read the first page. A response can look like this.

```json
{"tasks":[{"state":"active","title":"Task title","notes":[{"title":"Note title","body":"Note text"},{"available":false}]}]}
```

Task states are `active`, `queued` and `done`. An untitled task uses its saved request.
Each owned file without a plaintext title and body, including an encrypted note, appears as
`{"available":false}`. The worker does not decrypt notes or expose IDs, history or ciphertext.

When the response body includes `cursor`, pass that opaque string once in the next request as
`{"cursor":"…"}`. Repeat until the response omits `cursor`. Pages stay on the same snapshot
even if a call saves new tasks. A first task marked `"continued":true` extends the previous
page's last task. Concatenate its title and append its notes. If the first note also has
`"continued":true`, concatenate its title and body onto the previous last note before appending
the remaining notes. The worker keeps up to four unfinished reads. A restart, eviction or reused
cursor gives [`TASKS_CURSOR_INVALID`](errors.md#tasks_cursor_invalid). Start again without a cursor.

The droid sends `{"menu":true}` when the Tasks and notes window opens (the tray reads the first page of `/v1/tasks`). With usage statistics enabled this records
one `wd_feature` event named `tasks_and_notes`. Subsequent pages and ordinary API reads do not
record the event. The daemon sends one snapshot read at a time independently of call commands.

The droid's authenticated avatar endpoint `/v1/tasks` accepts only `GET`. A `HEAD` request
returns HTTP 405 without reading a snapshot, consuming a cursor or recording a menu opening.

This local-only read opens the latest committed `store/state.json` directly, during or after a call.
A missing snapshot returns `{"tasks":[]}`. An unreadable snapshot returns `UNAVAILABLE` with
reason `SKYDIVE_STORE_UNREADABLE`. Calls from MCP or Port OS Cloud are refused with `DENIED` and
reason `LOCAL_ONLY`. [Error reference](errors.md#skydive_store_unreadable)

### Wifedive recordings

The `wifedive/start-call` and `wifedive/say` dispatch bodies accept optional boolean `record`.
`true` enables recording for a call started by that request. The instance setting `record = true`
enables it for every new call. For either dispatch, a non-boolean value returns
`data.type = "INVALID_PARAMS"` and `data.reason = "SETTING_TYPE"`.

Call status includes `recording` for a recorded call, with `path`, `active`, `dropped` (entries dropped
by the local writer), and a nullable `notice` with `type` and `reason`. `end-call` returns the recording
path after the writer has flushed and closed its files. When configured, `traceDropped` counts
diagnostic trace entries dropped by the writer.

### Plan usage

Send `message/dispatch` to `agent/assistant` with `message` set to `assistant-session/usage` and an empty body. Only local clients can read it. Cloud and MCP requests fail with `DENIED` and `LOCAL_ONLY`. The `usage-response` body is also the output of `portos agent usage --json`.

```json
{
  "primary": {"usedPercent": 23, "windowDurationMins": 300, "resetsAt": 2000000000},
  "secondary": null,
  "credits": {"balance": 12.345, "hasCredits": true, "unlimited": false, "overageLimitReached": null},
  "allowed": true,
  "limitReached": false,
  "rateLimitReachedType": null,
  "spendControlReached": null
}
```

Reset times are Unix seconds. Missing windows, optional times, balances and flags are `null`. The bundled Codex 0.175.0 schema reports only `balance`, `hasCredits` and `unlimited` in `CreditsSnapshot`. Its `overageLimitReached` projection is therefore `null`. A zero balance alone does not establish an overage limit.

The droid reads the default plan bucket through Codex at startup or sign-in and on request. It merges rolling updates. A refresh that started before an update cannot replace it. If updates arrive before the first complete snapshot or during recovery, the droid makes one follow-up read for missing windows, reset times and credits. Device login and account changes clear the previous snapshot and limit warning before reading the new plan. After a limit warning, a lower percentage or a reset time alone cannot clear `limitReached`. The droid asks Codex to confirm recovery. The banner gives a reset time only when every full window has one. Concurrent requests share one read. Wifedive closes the reader after the reply. A busy text turn can leave the last snapshot in use. An unavailable read returns [`USAGE_UNAVAILABLE`](errors.md#usage_unavailable). The tray subscribes separately through the droid’s authenticated loopback `POST /v1/usage/events`. The stream carries only this snapshot or `null` when unavailable.

The Usage window sends `assistant-session/sign-in` with an empty body to the same route. This local-only action opens the droid and checks the account. The droid starts device-code sign-in when signed out or when Codex explicitly rejects the credentials. This includes an explicit authentication requirement when Codex reports an API key, or an HTTP 401. Other service or routing failures leave usage available to retry. The response acknowledges the request. Only the droid displays the code.

## Events

`events/subscribe` sends each event as `{subscription, event}`. Every `event` has `type` and, except `gap`, `seq`: a number that rises by one for each event the runtime sends, so a reader can tell order and spot what it did not receive. Sequence numbers start again when the daemon restarts.

| `type` | Fields | When |
|---|---|---|
| `instance` | `instance`, `status`, `lastError?` | An instance's status (as `instances/list` reports it) or last error changed; `status` is `removed` once it is no longer configured. Checked after every start, stop and worker event and every 30 seconds |
| `apply` | `changes`, `failed`, `lastKnownGood` | A full apply finished: how many instances it started, replaced or stopped, and how many of those failed |
| `attributes` | `instance`, `route`, `attributes` | A device reported changed attributes; `attributes` holds only the changed values |
| `routes` | `instance` | An instance's device list changed; read it again with `endpoints/list` |
| `progress` | `instance`, `request`, `dispatchId?`, `message?`, `fraction?` | A plugin reported how a request is going, such as a slow command (`request/progress` in the [plugin protocol](plugin-protocol.md#requestprogress)); `dispatchId` matches the command's result. Best effort, and only while the worker that sent it runs |
| `gap` | `missed` | This subscriber fell more than 1024 events behind and missed `missed` of them; read the state again |

Events are for keeping a view current, not a log: nothing is stored, and a subscriber sees only what happens while it is subscribed.


The Wifedive route's `get-status` response carries its current or last call's `latency` summary.
Its stage percentiles, slowest actions, dropped observation count and estimate labels use the fields documented in the [CLI guide](../guides/cli.md#commands).

The optional `latency.e2e` object has `version` 1. Under `groups`, each source
(`voice`, `typed` or `unknown`) maps command kinds to `coverage` and populated
`request_to_decision`, `decision_to_visible`, `request_to_visible`, `command_offset`,
`decision_to_input`, `input_to_visible` and `execution` distributions. Each has
`count`, `p50_us`, `p90_us`, `p95_us`, `p99_us` and `max_us`. The first decision counts once per turn.
`last` gives the action kind, source, outcome, reason, corresponding nullable
`*_us` durations, signed `early_decision_us`, `speech_quality` and `visual_quality`.
Group and overall `coverage` count eligible, measured, ambiguous, interrupted,
missing_frame, expired and dropped observations. `unmeasured` counts reasons and
`dropped_observations` reports diagnostic loss. A gap before the first qualifying
change excludes the visual durations with reason `dropped`. An interruption preserves
terminal outcomes and cuts off visual evidence at the interruption time.
Older responses can omit this object.
