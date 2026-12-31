# Plugin protocol v1 reference

How the Port OS runtime (the host) and a plugin worker talk. The [plugin-authoring guide](../guides/plugin-authoring.md) shows it in use; the Rust SDK (`portos-plugin-sdk`) and the Python SDK (`sdk/python`) implement the worker side.

This page is written by hand. A drift test (`crates/portos/tests/docs.rs`) fails when a method in `portos_domain::protocol::methods`, or a field of a protocol message, is missing from it, or when it names a method the code does not have.

## Transport

- The host starts one worker process per instance and talks to it over the worker's stdin and stdout. Stdout carries the protocol only; write diagnostics to stderr.
- Messages are JSON-RPC 2.0, one UTF-8 JSON object per line. A line may be at most 1 MiB.
- Both sides may send requests and notifications at any time and have up to 32 requests outstanding. Responses can come in any order.
- Request IDs are strings prefixed by their direction, such as `host:101` and `worker:17`.
- Field names are camelCase.

The protocol version is `1`. The host refuses a worker that answers `initialize` with any other version.

## Lifecycle

1. The host sends `initialize`; the worker answers with its protocol version.
2. The host sends the `initialized` notification.
3. The host sends `plugin/describe`, then `config/validate` with the instance's settings, then `instance/start`, then `routes/enumerate`. Each must answer within the manifest's `execution.startup_timeout_ms`.
4. The instance is running. The host sends `message/dispatch` and `attributes/query`. The worker sends `routes/changed`, `attributes/changed` and `request/progress`, and may ask for `secret/get`, `media/create` and `media/commit`.
5. To stop, the host sends `instance/stop`, then `shutdown`, then closes stdin. A worker that has not exited within `execution.shutdown_timeout_ms` is killed.

A worker that exits while a command is running makes that command `OUTCOME_UNKNOWN`. The host restarts the worker with backoff, never replaying the command.

Wifedive reserves worker process exit status 86 for a call that ends when Windows cannot confirm
removal of its annotation window. The host reports `SKYDIVE_OVERLAY_TEARDOWN_FAILED` for that generation.
In-flight commands retain `OUTCOME_UNKNOWN`.

Every request and notification that names an instance must name the worker's own `instanceId`. Anything else is refused with `DENIED` (requests) or ignored (notifications).

## Methods

### `initialize`

Host → worker, request.

| Params field | Type | Meaning |
|---|---|---|
| `supportedProtocolVersions` | list of integers | The versions the host speaks: `[1]`. |
| `hostVersion` | string | The `portos` version. |
| `generationId` | string | Identifies this worker process. A restarted worker gets a new one. |
| `hostCapabilities` | object | `secrets`: the manifest declares secrets, so `secret/get` may work. `media`: the host has a media store, so `media/create` and `media/commit` work. |

| Result field | Type | Meaning |
|---|---|---|
| `protocolVersion` | integer | Must be `1`. |
| `pluginVersion` | string | The plugin's version. |
| `maxConcurrentRequests` | integer, optional | The most requests the worker handles at once. |

### `initialized`

Host → worker, notification, no params. Sent after a successful `initialize`.

### `plugin/describe`

Host → worker, request, no params. The worker says what it is, as an object of its choosing. The host keeps the answer while the worker runs and lists it as the instance's `pluginDescription` (`instances/list`, `portos instances --json`); it is informational and nothing depends on it. An error, or an answer that is not an object, is ignored. The SDKs answer:

| Result field | Type | Meaning |
|---|---|---|
| `pluginVersion` | string | The plugin's version. |
| `sdk` | string | `rust` or `python`. |
| `sdkVersion` | string, optional | The Rust SDK's version. |

### `config/validate`

Host → worker, request, before `instance/start`. The host has already checked the settings against the plugin's `config.schema.json`; this is for checks a schema cannot make, such as two lights with one ID. It must not change anything. Answer `{}` to accept them, or `INVALID_CONFIG` with the reason to refuse them: the instance is not started, and shows as `degraded` with that reason until its settings change. `METHOD_NOT_FOUND` counts as accepting, so a worker without the method needs nothing. The SDKs call the plugin's `validate_config`, which accepts everything unless the plugin overrides it.

| Params field | Type | Meaning |
|---|---|---|
| `instanceId` | string | The instance this worker serves. |
| `config` | object | The settings `instance/start` will get. |

### `instance/start`

Host → worker, request. Answer once the instance can list its routes.

| Params field | Type | Meaning |
|---|---|---|
| `instanceId` | string | The instance this worker serves. |
| `configRevision` | string | A digest of the instance's settings. |
| `dataDirectory` | string | The instance's private data directory, `instances/<id>/data` in the home. It survives restarts. |
| `config` | object | The instance's `[config]` table, already checked against the plugin's schema. Secrets are not included; ask for them with `secret/get`. |

The result is ignored; send `{}`.

### `instance/stop`

Host → worker, request, params `{instanceId}`. Stop the instance's work. It must be safe to repeat.

### `instance/health`

Host → worker, request, params `{instanceId}`, with a 5-second timeout. The host sends it to every running worker every 30 seconds. `degraded`, or no answer within the timeout, shows the instance as `degraded` with the detail; a later `ok` shows it `ready` again. The worker keeps running and still gets commands. A worker that answers with an error, such as `METHOD_NOT_FOUND`, is left as it is. The SDKs answer `ok` unless the plugin overrides `health`.

| Result field | Type | Meaning |
|---|---|---|
| `status` | string | `ok` or `degraded`. |
| `detail` | string, optional | Why it is degraded. |

### `routes/enumerate`

Host → worker, request, params `{instanceId}`. Return every route, not a change.

| Result field | Type | Meaning |
|---|---|---|
| `revision` | integer | Increases when the inventory changes. |
| `routes` | list | One entry per route, below. |

Each route:

| Field | Type | Meaning |
|---|---|---|
| `nativeId` | string | The plugin's own stable ID for the device. The host builds the local route ID from it. |
| `displayName` | string | The name people use for it, such as `Kitchen`. |
| `interfaces` | list | The capability interfaces it supports, each `{name, version}`, such as `{"name": "port1/systems/zero/capability-interfaces/power", "version": "1.0"}`. Optional on each: `messages`, the interface's inbound messages the route implements when only some (all when absent), and `configuration`, an object with the interface's configuration for the route, such as what a printer takes. Both are sent to Port OS Cloud with a published route. |
| `availability` | string, optional | `ready` (the default), `degraded` or `unavailable`. |
| `attributes` | object, optional | Current values, such as `{"power": "on"}`. |
| `ontologicalTypes` | list of strings, optional | What kind of device it is, from the Port OS catalog's types, most specific first, such as `["TELEVISION"]`. Port OS Cloud uses it when the route is shared. |
| `manufacturer` | string, optional | Who made the device, as it reports itself, such as `Signify`. Shown by Port OS Cloud when the route is shared; nothing matches on it. |
| `model` | string, optional | The device's model, as it reports itself, such as `BRAVIA 4K VH2`. Shown by Port OS Cloud when the route is shared; nothing matches on it. |
| `macAddresses` | list of strings, optional | The device's hardware (MAC) addresses, so two routes for one device can be recognized as one, such as `["00:0e:58:a0:b1:c2"]`. Six octets separated by `:` or `-`, or twelve hex digits. The runtime keeps at most 8, each once, lower case and colon-separated, and drops any that name no hardware: all zeros, group (multicast) addresses and locally administered ones, such as a phone's private Wi-Fi address. The Python SDK's `neighbor_mac(host)` reads a host's address from this computer's neighbor (ARP) table. |

### `routes/changed`

Worker → host, notification. The host calls `routes/enumerate` again.

| Field | Type | Meaning |
|---|---|---|
| `instanceId` | string | The worker's instance. |
| `revision` | integer | The new inventory revision. |

### `attributes/query`

Host → worker, request. Answer with `{attributes}`, an object of current values.

| Params field | Type | Meaning |
|---|---|---|
| `instanceId` | string | The worker's instance. |
| `nativeId` | string | The route. |
| `names` | list of strings, optional | Only these attributes; all of them when absent. |

### `attributes/changed`

Worker → host, notification, when a device changes on its own (for example someone used its app).

| Field | Type | Meaning |
|---|---|---|
| `instanceId` | string | The worker's instance. |
| `nativeId` | string | The route. |
| `revision` | integer | Increases with each change. |
| `attributes` | object | The changed values. |

### `message/dispatch`

Host → worker, request: do one command.

| Params field | Type | Meaning |
|---|---|---|
| `instanceId` | string | The worker's instance. |
| `localRouteId` | string | The route's `nativeId`. |
| `dispatchId` | string | Unique per command. The host never sends the same one twice. |
| `timeoutMs` | integer | Answer within this time. |
| `message` | object | `{header: {namespace, name, version}, body}`, the canonical Port OS message. |

| Result field | Type | Meaning |
|---|---|---|
| `outcome` | string | `completed`: the effect happened. `accepted`: it was taken for later and has not necessarily happened. |
| `response` | object, optional | A response message, such as `get-snapshot-response`. |

Refuse what you cannot do with a typed error (see [errors](errors.md)): `UNSUPPORTED` for an interface or message the device does not have, `INVALID_PARAMS` for a bad body, `UNAVAILABLE` when the device cannot be reached and nothing was sent. If the command may have reached the device, return `OUTCOME_UNKNOWN`, never an error that invites a retry.

### `message/publish`

Worker → host, request: an event that must not be lost, such as a doorbell press, for Port OS Cloud. Attribute changes go in `attributes/changed` instead. The host answers only once the event is stored in the cloud outbox on disk, so the answer is a durable receipt: the event goes out when the connection is up, after a restart if need be.

| Params field | Type | Meaning |
|---|---|---|
| `instanceId` | string | The worker's instance. |
| `nativeId` | string | The route the event is about. |
| `name` | string | `interface/event`, such as `doorbell/pressed`. |
| `body` | any, optional | The event's payload. The SDKs send `{}` when there is none. |

The result is `{accepted: true}`. Port OS Cloud receives it as a message in the `capability/<interface>` namespace, named after the event, with the route as its target.

Errors: `DENIED` with reason `NOT_SHARED` when the instance is not shared (`[cloud] publish`); `UNAVAILABLE` with reason `NOT_CONNECTED` when the runtime holds no cloud connection (a one-shot command, or the device client is off or unlinked); `OVERLOADED` with reason `OUTBOX_FULL` when too many events wait; `NOT_FOUND` for an unknown route; `INVALID_PARAMS` for a name that is not `interface/event`; `DENIED` for another instance's ID. In each case the event was not kept, and the worker decides whether it still matters.

### `request/cancel`

Either direction, notification: the sender gave up on a request it sent and no longer wants its result.

| Params field | Type | Meaning |
|---|---|---|
| `id` | string or number | The `id` of the request to cancel. |

The host sends it when a request to the worker times out, such as a `message/dispatch` past its `timeoutMs`. Both SDKs stop the handler (the Rust SDK drops its future; the Python SDK cancels its task) and answer the request with `TIMEOUT` ("cancelled by the caller"); the host ignores that late answer. A cancel for an ID that is not being handled, such as one that already finished, is ignored. Cancelling is cooperative: whatever the handler already did stays done, which is why the host reports a timed-out side-effecting request as `OUTCOME_UNKNOWN`. A worker built without an SDK may ignore it.

### `request/progress`

Worker → host, notification: how a request the host sent is going, such as a slow `message/dispatch`. Best effort: it changes no deadline, and the host may drop it. The host passes it to local event subscribers as a `progress` event (`events/subscribe`, `portos events`). Progress from a replaced worker, for another instance, or that is not well formed is ignored. Messages longer than 1000 bytes are cut; fractions are clamped to 0..1.

| Field | Type | Meaning |
|---|---|---|
| `instanceId` | string | The worker's instance. |
| `id` | string or number | The `id` of the request it is about. |
| `dispatchId` | string, optional | For `message/dispatch`, its `dispatchId`. |
| `message` | string, optional | A short description, such as `waiting for the device`. |
| `fraction` | number, optional | How much is done, from 0 to 1. |

The SDKs send it with `Context::progress` (Rust) and `ctx.progress` (Python), from the code that handles the request; they fill in `id` and `dispatchId`. The host does not send it.

### `secret/get`

Worker → host, request. The host answers `{value}` for a secret the manifest declares in `[permissions].secrets` and that is stored for this instance (`portos secrets set`). Another instance's secret, or a name the manifest does not declare, is `DENIED`.

| Params field | Type | Meaning |
|---|---|---|
| `instanceId` | string | The worker's instance. |
| `name` | string | The secret's name. |

### `media/create`

Worker → host, request: get a file to write one image into, instead of sending it inline. Only when `hostCapabilities.media` is true; otherwise `UNSUPPORTED`.

| Params field | Type | Meaning |
|---|---|---|
| `instanceId` | string | The worker's instance. |
| `mimeType` | string | `image/png`, `image/jpeg` or `image/webp`. |
| `byteLength` | integer | The exact size you will write. |

| Result field | Type | Meaning |
|---|---|---|
| `mediaId` | string | The object's ID. |
| `path` | string | A new, empty file to write the bytes to. Write only this file. |

### `media/commit`

Worker → host, request, after writing the file. The host checks its size, type and SHA-256 and answers with the media object.

| Params field | Type | Meaning |
|---|---|---|
| `instanceId` | string | The worker's instance. |
| `mediaId` | string | From `media/create`. |
| `sha256` | string | The file's SHA-256, lowercase hex. |

| Result field | Type | Meaning |
|---|---|---|
| `mediaId` | string | The object's ID. |
| `mimeType` | string | As created. |
| `byteLength` | integer | As created. |
| `sha256` | string | As committed. |
| `url` | string | `portos-media:<mediaId>`. Put it in a `MediaContent` for `responseFormat: "URL"`. |
| `expiresAt` | integer | Unix seconds. Local clients read it with the local API's `media/get` until then. |

### `shutdown`

Host → worker, request, no params, after `instance/stop`. Answer, then exit.
