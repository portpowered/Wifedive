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

| Method | Params | Result |
|---|---|---|
| `initialize` | `{clientInfo}` | `{protocolVersion, serverInfo, installationId}` |
| `initialized` | — | `null` (optional acknowledgement) |
| `daemon/status`, `daemon/health` | — | status object, `{status: "ok"}`. In the status, `starting` is `true` while a daemon or app-server that is already listening has not finished starting its instances (until then its instance counts are not final), and `lastKnownGood` is `true` while a runtime that started with an invalid configuration runs the last one it accepted ([configuration](../how-it-works/configuration.md#when-a-bad-edit-lands)). `lastApply` is `null` or `{finishedAt, lastKnownGood, changes, failed}` for the last full apply on the home, `failed` being its failed steps as `{action, instance, ok, error}` |
| `config/validate`, `config/plan` | — | validation, plan |
| `config/apply` (alias `config/reload`) | — | reconcile report |
| `instances/list` | — | `{instances}`, each `{id, plugin, version, status, generationId?, routes, lastError?, revision, pluginDescription?}`; `pluginDescription` is what the running worker said about itself (`plugin/describe` in the [plugin protocol](plugin-protocol.md#plugindescribe)) |
| `daemon/diagnostics` | — | `{ok, checks}`: the checks `portos doctor --json` prints, without its daemon check, plus a `runtime` check, a `warn` for each degraded or backing-off instance with its last error, and a `warn` while the last known good configuration runs. `ok` is `false` when any check is `fail`. Never includes a secret value |
| `events/subscribe` | `{types?}` | `{subscription, seq}`; sends this connection an `events/event` notification `{subscription, event}` for each later local event, until `events/unsubscribe` or the connection closes. `types` limits it to those event types. Events after `seq` follow; one may arrive before this reply. Only over a connection to a daemon or app-server (`UNSUPPORTED` otherwise); at most 32 subscriptions at once (`OVERLOADED`) |
| `events/unsubscribe` | `{subscription}` | `{subscription}`; no event of it is sent once this returns. `NOT_FOUND` for an unknown or ended subscription |
| `logs/subscribe` | `{}` | `{subscription, seq}`; sends this connection a `logs/line` notification `{subscription, line}` for each later line the process logs, where `line` is `{seq, text}` without colour codes, or `{type: "gap", missed}` when the connection fell behind. Lines are not stored, and which are written depends on the log level. Same limits as `events/subscribe` (shared count of 32) |
| `logs/unsubscribe` | `{subscription}` | `{subscription}`; same as `events/unsubscribe` |
| `config/get` | — | `{config, instances, lastKnownGood}`: the configuration the runtime applied last, which may differ from the files until the next apply. `config` is `portos.toml` (`null` before any was applied); each instance is its file as read, with `file` and `revision` |
| `plugins/install` | `{from, force?}` | `{plugin, version, path, signature, key, trust}`; installs the release in the directory `from` (an absolute path on the daemon's computer), as `portos plugin install` does. `CONFLICT` with reason [`PLUGIN_INSTALLED`](errors.md#plugin_installed) when that version is installed and `force` is not `true`; `INVALID_PARAMS` when `from` is relative or does not hold a release that loads and verifies. Installing runs nothing: an instance has to name the release |
| `plugins/versions` | `{plugin}` | `{versions}`: the installed releases of one plugin as `plugins/list` gives them, each with `usedBy`, the instance files that name it (applied or not). `NOT_FOUND` when none is installed |
| `plugins/remove` | `{plugin, version}` | `{plugin, version, path, removed}`; removes a release, as `portos plugin remove` does. `CONFLICT` with reason [`PLUGIN_IN_USE`](errors.md#plugin_in_use) and `data.instances` while an instance file names it, or while the applied configuration still runs it (apply first); `NOT_FOUND` when it is not installed |
| `plugins/list` | — | `{plugins}`: each installed release as `{id, version, name, signature, key, trust, path}` (`signature` is `trusted`, `untrusted` or `unsigned`; `trust` is `trusted-key`, `bundled`, `allow-unsigned` or `refused`, see [plugin signatures](../guides/cli.md#plugin-signatures)), or `{id, version, error, path}` for one that does not load, as `portos plugin list --json` prints them |
| `instances/enable`, `instances/disable` | `{instance}` | `{instance, enabled, changed, applied}`; sets `[instance] enabled` in the instance file. `applied` is `true` when a daemon or app-server applied it before answering |
| `instances/create` | `{instance, plugin, version, config?}` | `{instance, file, changed, applied}`; writes `instances/<instance>.toml` with `config` (a JSON object) as its `[config]`, after checking it as an apply would. `INVALID_CONFIG` with `data.issues` when it would not be valid, `CONFLICT` ([`INSTANCE_EXISTS`](errors.md#instance_exists)) when an instance file already has the ID |
| `instances/update` | `{instance, config}` | `{instance, file, changed, applied}`; replaces the instance's `[config]`, keeping the rest of its file. `changed` is `false` when it already had that configuration |
| `instances/delete` | `{instance}` | `{instance, file, changed, applied}`; removes the instance's file. Its secrets and saved state are kept |
| `instances/restart` | `{instance}` | `{instance}`; stops the instance's worker, if any, and starts a new generation from the applied configuration. `UNAVAILABLE` in a one-shot runtime or when it does not start, `NOT_FOUND` for an unknown instance, `CONFLICT` ([`INSTANCE_DISABLED`](errors.md#instance_disabled)) for a disabled one |
| `endpoints/list` (alias `routes/list`) | — | `{routes}` |
| `endpoints/query` | `{query?, interface?}` | `{routes}` |
| `endpoints/get` | `{target}` | `{route}` |
| `attributes/query` | `{target}` | `{route, attributes}` |
| `message/dispatch` | `{target, message: "power/turn-off[@1.0]", body?, timeoutMs?, origin?}` | dispatch outcome. An error raised after the command got its dispatch ID, such as `OUTCOME_UNKNOWN`, carries it as `data.dispatchId`, for `messages/status` |
| `messages/status` | `{dispatchId?}` | With `dispatchId`, that command; without, `{messages}`, the last 256 commands newest first. Each is `{dispatchId, route, routeName, instance, message, origin, state, startedAt, finishedAt?, error?, progress?}`: `message` is the header (`namespace`, `name`, `version`), `origin` is `local`, `mcp` or `cloud`, and `state` is `running`, `completed`, `accepted`, `failed` (it did not happen; safe to retry) or `outcomeUnknown` (it may have happened, including when the caller stopped waiting). `progress` is the plugin's last report for a running command, `{message?, fraction?}`. Kept in memory only, so a one-shot runtime or a restarted daemon has none. `NOT_FOUND` for an ID that is not among them |
| `media/get` | `{mediaId}` (the ID or its `portos-media:` URL) | `{mediaId, mimeType, byteLength, sha256, url, expiresAt, data}` with `data` in base64. A plugin returns a `portos-media:` URL instead of inline data when asked for `responseFormat: "URL"`, for example `snapshot/get-snapshot`. Objects live in the home's `private/media/` for 15 minutes and only as long as the runtime that stored them; `NOT_FOUND` once expired, after a restart, or when the instance was removed |
| `cloud/status` | — | `{linked, state}`, and `scope` and `accessTokenExpiresAt` when linked. While a `cloud/link` waits, `state` is `linking` with the same fields `cloud/link` returned (`mode` says which kind); a browser link older than 10 minutes shows as failed (`LINK_EXPIRED`). After a link failed or could not start (for example `CLOUD_UNREACHABLE`, `LINK_DENIED` or `STATE_MISMATCH`), `lastLinkError` is the error. On a daemon or embedded app-server, a linked home also has `connection`: `online`, `connecting`, `offline`, `disabled`, `refused` or `revoked` |
| `cloud/unlink` | — | `{linked: false, wasLinked, revokedAtServer}`; `revokedAtServer` is `true` only when Port OS Cloud confirmed the revocation. A link still waiting for approval is abandoned first |
| `cloud/publication/update` | `{instance, publish}` | `{instance, publish, changed}`; sets `[cloud] publish` in the instance file and applies it when the instance is running |
| `cloud/link` | `{mode?, redirectPort?}` | Device code (no params, or `mode: "device"`): `{linked: false, state: "linking", mode: "device", userCode, verificationUri, verificationUriComplete, expiresAt}` at once; show the code and open the address. The runtime then waits for approval in the background, so call it on a daemon or an embedded app-server, and watch `cloud/status`. Calling it again while it waits returns the same code. Browser (`mode: "browser"` with `redirectPort`, the port of the caller's one-shot listener on `127.0.0.1`): `{linked: false, state: "linking", mode: "browser", authorizeUrl, expiresAt}`; open `authorizeUrl`, and hand the callback that arrives at `http://127.0.0.1:<redirectPort>/callback` to `cloud/link/complete` within 10 minutes. The runtime keeps the sign-in's DPoP key, PKCE verifier and `state`, and runs no listener. Starting a link of either kind replaces a waiting one (a waiting device-code link is returned as it is). `CONFLICT` (`ALREADY_LINKED`) when linked |
| `cloud/link/complete` | `{state, code?, error?, errorDescription?}` | The browser link's callback, as it arrived: checks `state`, redeems `code` and stores the link, then answers like `cloud/status`. A callback with an `error` ends the link: `access_denied` (Cancel on the consent page) is `DENIED` (`LINK_DENIED`), any other is `CLOUD_REJECTED`. `NOT_FOUND` (`NO_PENDING_LINK`) when no browser link waits (the runtime restarted, or the link was cancelled, replaced or finished); `DENIED` (`STATE_MISMATCH`) when `state` is not the link's, which ends it; `TIMEOUT` (`LINK_EXPIRED`) after 10 minutes. A refused code is `CLOUD_REJECTED` with `data.oauthError`; no reply from Port OS Cloud is `OUTCOME_UNKNOWN` (the code may have been spent: check `cloud/status`, then sign in again) |
| `shutdown` (alias `daemon/stop`) | — | `{}` |

`origin` may be `"local"` (the default) or `"mcp"`. Use `"mcp"` when you forward requests from an AI assistant, so the MCP policy applies. A client can never claim the cloud origin.

Unknown params fields are errors for `media/get`, `cloud/publication/update`, `cloud/link`, `cloud/link/complete` and the `instances/*` (other than `instances/list`), `plugins/install`, `plugins/versions`, `plugins/remove`, `events/subscribe`, `events/unsubscribe`, `logs/subscribe`, `logs/unsubscribe` and `messages/status` methods; other methods ignore them.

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
