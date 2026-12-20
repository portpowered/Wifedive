# PortOS Desktop — architecture and delivery plan

**Status:** Proposed for engineering review · Revision 2 · 2 December 2026 (Pacific time)  
**Scope:** Local runtime, device-client integration, plugin protocol, configuration, packaging, tests and release.  
**Companions:** [Engineering test plan](test-plan.md) · [Computer-use capability contract](computer-use-contract.md) · [Release plan](release-plan.md) · [Docs plan](docs-plan.md) · [Plan validation](plan-validation.md) · [Product README](../README.md)

## 1. Executive decision

Build `portos-desktop` as a lightweight local Port OS runtime, not a second Home Assistant or a new cloud backend. The existing Port OS API and capability vocabulary remain authoritative. The daemon hosts local endpoint/route implementations and ships with a first-party Port OS device client. If a user links an account, that client connects to the existing device WebSocket service and forwards messages and reports. No cloud account is required for local control. The same executable runs headless on ARM Linux and as a managed service on desktop platforms.

**Design commitments agreed in discussion:** Rust daemon; independently supervised plugins, Python support; MCP-style, multiplexed JSON-RPC over stdio; declarative filesystem configuration; persistent interpreter and dependency environments; a default-installed Port OS device client; native OS service management; separate interactive computer-use helper; and comprehensive deterministic functional, concurrency, installation and release testing.

**Proposed choices to ratify:** Tauri 2 for the management UI, TOML + JSON Schema for config, SQLite for derived operational state, `uv` for CPython provisioning, named pipes/Unix sockets for local IPC, signed immutable packages and a first-party plugin catalog. These are design decisions, not current product behavior. Exact versions, support matrix, license review and private server contracts must be pinned during M0.

### Product delivery: two releases (priority decision)

**Phase A / Release 1 — Computer Use + Port OS connection.** The first customer-facing plugin is the bundled native `computer-use` plugin, not Philips Hue. A customer installs Desktop, starts the service and user-session helper, enables computer-use permissions, links Port OS Cloud, and lets an authorized AI client observe and operate a supported application through the existing Port OS endpoint and WebSocket connection. The first release proves the complete observe → act → observe loop, including image delivery to MCP, and can be used locally without linking. A mock native plugin and a Python fixture are engineering tools, not customer integrations. Keep the generic Python/runtime design and test the fixture path early; Hue hardware, bridge pairing and catalog-specific Python dependency coverage do not gate Release 1. If managed Python is exposed in Release 1, the full generic Python runtime safety/offline tests gate that feature; otherwise ship the native path first and finish production provisioning before Release 2.

**Phase B / Release 2 — Philips Hue + general integration expansion.** Ship the first production Python integration: discover/pair a Hue Bridge, expose lights using canonical capability schemas, support local control while offline and optional cloud publication. Prove multiple instances with shared immutable environments and isolated state. Preserve the Release 1 computer endpoint, credentials, local config and capabilities during upgrade. No requirement to release Hue before the computer product is usable.

### Goals and non-goals

| Goals | Not in first release |
|---|---|
| Website download → install → enable Computer Use → optionally link cloud → observe/control authorized desktop | New cloud gateway, new public device API, full Home Assistant compatibility |
| Run at boot on managed machines; survive UI closure and outages | Arbitrary remote shell, public untrusted plugin marketplace |
| Small core; no required Python, Docker, Node or database server on host | Always-on computer control while locked, logged out or asleep |
| File/CLI-driven reproducible configuration | Complex local automation editor or full cloud clone |
| One consistent Port OS capability and message model | Real-time video transport before screenshot MVP; Philips Hue and other production Python integrations (Phase B) |

### Proposed acceptance budgets (measure, not promises)

Bare release daemon: target 10–30 MiB idle RSS on representative Linux ARM64, <1% idle CPU on a defined benchmark host, <2 seconds to local readiness excluding provisioning/network, 5–20 MiB compressed core binary, no normal inbound TCP listener. Establish actual budgets on each OS; report aggregate memory for Python workers and desktop separately. An installed plugin should start without package downloads. Remote gateway reconnection must never gate local readiness. Initial load target: 100 routes, 8 workers, 32 concurrent requests per worker by default, with bounded memory and no lost terminal responses.

## 2. Context and reuse

Port OS already defines endpoint discovery and management, routes, capability-interface versions, attributes, messages, durable message requests, authorization links, OAuth resource audiences, MCP and simulators [1–3]. Reuse those schemas and semantics. The Port OS documentation describes the power message header namespace `port1/systems/zero/capability-interfaces/power`, message name `turn-on`, version `1.0` [1]. Do not add a parallel device/action ontology.

Home Assistant is useful as the pattern for an integration lifecycle, discovery and state/event modeling; reuse standalone Python libraries, not an emulation of `hass`. Terraform/go-plugin is a precedent for separately launched processes, negotiated compatibility and plugin distribution; its normal RPC is not all stdio. Codex App Server is the relevant precedent for bidirectional newline-delimited JSON-RPC and asynchronous messages. MCP is appropriate for the external AI API (which Port OS already provides), not the required complete internal plugin contract [4–7].

### Reuse inventory and verification gates

| Source | Candidate reuse | Gate before extraction |
|---|---|---|
| `portpowered/portos-echo` | Device client, OAuth/DPoP credential lifecycle, WSS reconnect, endpoint registration, JSONL codec/RPC pending map, subprocess supervision, configuration persistence, test fixtures | Review exact current files and tests; extract generic modules without breaking Echo. Prior discussion identified `echo-mcp-auth`, `echo-codex` RPC/IO/codec/supervisor and `echo-config` as candidates, not guaranteed stable APIs. |
| `portpowered/portos-cli` | HTTP-client injection conventions, command/response fixtures, expected API errors, optional future local target | Inspect Go tests and reusable fixtures; preserve existing CLI behavior. Do not rewrite the CLI. |
| Existing `portos-rust` workspace, if present | Canonical Rust types, HTTP/device client, fixtures | Determine actual repo/package ownership, versions and license; prefer existing shared library over creating `portos-rs`. |
| `portpowered/portos-android-tv` | Existing device-provider behavior, snapshot/input/application capability semantics | Compare canonical schemas and permission behavior. |
| `portpowered/portos-ui-rust` | Design tokens for desktop application | Confirm WebView/CSS integration and versioning. |
| Port OS API and docs | Canonical schemas, device contract, simulators, REST/MCP | Pin source commit/spec digest and obtain provider-side contract fixtures. |

**Evidence boundary:** the published API and organization listing were rechecked for this plan; direct current GitHub source-file requests for Echo/CLI/Rust were unavailable. Private `portos-api` handlers and existing test implementations were not inspected in this turn. M0 must confirm file paths, exact gateway envelopes, device credentials and multi-route support against source; no fabricated existing Rust interface names are asserted. See references.

## 3. System architecture and process topology

```mermaid
flowchart TD
    U[Port OS Cloud clients / existing MCP] --> C[Existing Port OS API and device gateway]
    C <-->|Existing authenticated device WSS / HTTPS| D[portos daemon: built-in device client]
    S[OS service manager] --> D
    D --- R[Local registry / dispatch / policy]
    R --- F[Config reconciler / runtime manager / SQLite]
    R <-->|Private JSON-RPC stdio| N[Bundled native computer-use worker - Phase A]
    R <-->|Authenticated user-session broker| A[portos-desktop user-session helper]
    R <-->|Private JSON-RPC stdio - Phase B| H[Hue worker: instance A]
    R <-->|Private JSON-RPC stdio - Phase B| J[Hue worker: instance B]
    R <-->|Same local management IPC| L[portos CLI / app-server / mcp]
    A --> B[Native accessibility / screenshot / input]
```

The Phase A computer plugin is a real native plugin with a manifest and the same stdio lifecycle as other workers. Its OS-facing backend is executed only in the authorized desktop helper, via daemon-brokered session IPC; it never injects input from the system service. The helper owns the OS permissions and enforces the session grant again. The OS owns daemon supervision. The daemon owns plugin worker supervision and persistent installation configuration. The interactive helper runs in the user's login session, not as a privileged service. The cloud device client is built in by default, starts only when enrolled and enabled, and is not an installable third-party plugin. Local UI and CLI use the same local API. There is no second cloud message router and no public local listener by default.

### Runtime boundaries

| Component | Owns | Must not own |
|---|---|---|
| `portos` runtime composition root | Dependency construction, lifecycle, service status | Vendor-specific logic |
| Local registry and dispatcher | Local endpoint/route identity, schema validation, dispatch policy, state, correlation | Cloud-only access token or vendor-specific state assumptions |
| Plugin supervisor | Child process generations, resource limits, lifecycle | Package signing keys, OAuth cloud credentials |
| Runtime/package manager | Immutable interpreter/environment/package installation, GC | Instance state, cloud enrollment |
| Config reconciler | Desired state, validation, diff, apply | UI-owned database configuration |
| Built-in device client | Existing device enrollment, gateway, cloud message mapping and state reports | Local plugin startup dependency on network |
| Desktop helper | User session consent, local management UI, native computer backend | System-wide arbitrary commands or cloud credentials |
| `portos` CLI subcommands | Administration, local diagnostics, one-shot control | Separate configuration engine |

### Port OS endpoint integration decision

Treat Desktop as a Port OS device that uses the existing gateway (`wss://devices.portoperatingsystem.com/devices/{authLinkId}`) and the existing `POST /messages` reply path. Use one connection per enrolled installation. Local plugins supply endpoint/route descriptors and dispatch handlers; cloud publication maps to the device protocol.

The validation against the backend ([plan-validation.md](plan-validation.md) §4) found that **no route-registration path exists for devices today**: each device type currently needs its own cloud plugin. Desktop must not ship a per-device cloud plugin. Instead, Release 1 depends on new backend work: a generic **device-declared routes** path, where an enrolled device publishes its own endpoints, routes and interface declarations through a device-owned plugin (`auth.devicePairing: true`), and the backend admits them under that auth link. This is on the Release 1 critical path, and it serves the Phase A computer endpoint and the Phase B Hue lights alike.

Replies go over the WebSocket when appropriate (small results, acks) and over `POST /messages` otherwise (media, large payloads, or when the socket is down), using the same message ID so the backend deduplicates. Upstream WebSocket messages also need gateway and backend changes (plan-validation §4a), negotiated at connect as a new subprotocol version; until they land, `POST /messages` is the only reply path. Do not create a new gateway or invent alternative public endpoint IDs. Unlinked operation must support multiple local routes independently of cloud topology.

## 4. Domain shapes and ownership

| Concept | Identity and lifetime |
|---|---|
| Installation | Persistent UUID and optional cloud auth link; created once, stable across upgrades; not hostname or PID |
| Package | Immutable signed plugin release identified by ID, version, digest and platform |
| Instance | Stable instance UUID with readable config name; references package, config and private data |
| Worker generation | Ephemeral ID per spawn; scopes pending requests and events |
| Local route | Stable namespaced identity derived from installation/instance/native device ID, not IP address or discovery order |
| Local endpoint | User-facing aggregate using Port OS endpoint/interface shape; may have multiple local routes |
| Cloud route and endpoint | Server-assigned resource IDs; mapping persisted separately, using native provider IDs as supported by canonical protocol |
| Message dispatch | Local ID, optional opaque cloud correlation token, origin, deadline and outcome |
| Attributes/events | Canonical capability versions and values, with local revisions, observation time, availability and freshness |

Phase A requires only one linked host computer endpoint; do not make generalized multi-route cloud admission a launch blocker unless the existing single-host registration itself is incompatible. Phase B validates the multiple-device mapping.

Local endpoint and route types should wrap or reference generated Port OS types rather than duplicate them. Version capability schemas independently of local plugin protocol and package release. Unknown optional fields must not crash the consumer; reject unknown required operations predictably. Local derived metadata (worker generation, route ownership, observation timestamps) is separate from canonical payloads. A provider may report stale/unavailable attributes without losing identity. Preserve cloud-side user disablement/authorization rules during rediscovery.

**Phase A illustrative local route record (not a cloud wire schema):**

```json
{
  "localRouteId": "local:installation-uuid:computer-instance-uuid:host",
  "instanceId": "computer-instance-uuid",
  "nativeId": "host",
  "displayName": "This computer",
  "interfaces": [
    {"name": "port1/systems/zero/capability-interfaces/snapshot", "version": "1.0"},
    {"name": "port1/systems/zero/capability-interfaces/computer-use", "version": "1.0"}
  ],
  "availability": "ready"
}
```

`computer-use` is proposed; its declaration and supported operations must come from the approved capability schema. The route remains stable when the user logs out; mark interactive availability appropriately. Phase B's multi-light route example follows.

**Illustrative Phase B local route record (not a cloud wire schema):**

```json
{
  "localRouteId": "local:installation-uuid:instance-uuid:light-123",
  "instanceId": "instance-uuid",
  "nativeId": "light-123",
  "displayName": "Living room light",
  "interfaces": [{"name": "port1/systems/zero/capability-interfaces/power", "version": "1.0"}],
  "availability": "ready"
}
```

Generate actual interface declarations, message bodies and attributes from the canonical Port OS spec, and validate fixtures against it. Do not treat this example as a provider-registration payload.

## 5. Local plugin protocol v1

### Transport decision and multiplexing

Use JSON-RPC 2.0 encoded as one UTF-8 JSON object per newline over the worker's private stdin/stdout. Stdout is protocol-only; stderr is diagnostics. No listening plugin sockets, no base64 video, no Terraform RPC runtime dependency. Start with one child per configured instance; one child may manage many routes. Permit multiple outstanding requests and reverse requests/notifications. Logical multi-instance workers may be negotiated later, without making them necessary for v1.

Each peer has an independent reader and single serialized writer. The reader matches responses to a pending map or dispatches incoming requests to bounded handler tasks; it never awaits the handler while it owns the read loop. Use direction-prefixed IDs (`host:101`, `worker:17`) scoped to a generation, with exactly one terminal result/error per accepted request. Notifications have no ID and cannot receive JSON-RPC replies. Reserve capacity for terminal responses and control messages; bulk telemetry is coalesced or explicitly rejected according to class. This prevents a plugin reverse request (e.g. `secret/get`) from deadlocking a host command. Stdio is an ordered byte stream: priority cannot interrupt a frame already being written; separate media transport and limits solve head-of-line blocking for large data. Responses can complete out of order; request IDs, not order, correlate them.

Initial configurable defaults: maximum frame 1 MiB; 32 inflight requests per worker, lower plugin-declared limits permitted; bounded notification queue 256; 64 KiB inline media policy threshold; initialization 30 s, shutdown 10 s; separate per-route serial lanes for conflicting commands; bounded global dispatch pool. Do not use unbounded channels or unbounded line reads. Define per-message deadlines using host monotonic time (send remaining budget, not a different process's clock), bounded stderr/log rate, partial writes, invalid UTF-8, malformed frames and EOF handling. Reject oversized frames safely and terminate abusive workers. Reserve independent capacity for reverse requests. v1 excludes JSON-RPC batch requests; respond with a documented protocol error for unsupported batches. All mutations require a request unless explicitly classified as best-effort notifications.

### Handshake and method contract

```json
{"jsonrpc":"2.0","id":"host:1","method":"initialize","params":{"supportedProtocolVersions":[1],"hostVersion":"0.1.0","generationId":"gen-123","hostCapabilities":{"secrets":true,"media":true}}}
{"jsonrpc":"2.0","id":"host:1","result":{"protocolVersion":1,"pluginVersion":"0.1.0","maxConcurrentRequests":8}}
{"jsonrpc":"2.0","method":"initialized","params":{}}
{"jsonrpc":"2.0","id":"host:2","method":"instance/start","params":{"instanceId":"hue-home","configRevision":"sha256:example","dataDirectory":"/var/lib/portos/instances/hue-home/data","config":{"bridge_host":"192.168.1.20","application_key":"secret://hue-home/application-key"}}}
```

Host validates handshake and compatibility before accepting other operations. `instance/start` must finish only when the instance can enumerate its initial route inventory (or report a typed degraded condition). `instance/stop` is graceful and idempotent. Methods below are proposed; create versioned JSON schemas for every request, response and event, plus generated Rust and Python types. `instanceId` refers to the configured binding assigned by the host; verify it on every worker-originated call.

| Method | Direction | Kind / semantics |
|---|---|---|
| `initialize` / `initialized` | Host → worker | Request / notification; version negotiation |
| `plugin/describe` | Host → worker | Request; runtime capability and metadata |
| `config/validate` | Host → worker | Request; no side effects |
| `config/discover`, `config/pair` | Host → worker | Request; bounded setup flow with explicit consent |
| `instance/start`, `instance/stop`, `instance/health` | Host → worker | Requests; lifecycle and readiness |
| `routes/enumerate` | Host → worker | Request; authoritative complete inventory, revision |
| `routes/changed` | Worker → host | Notification; revision/invalidation, host re-enumerates on gap |
| `attributes/query` | Host → worker | Request; selected current values |
| `attributes/changed` | Worker → host | Notification; revision and observed attributes; coalesce snapshots |
| `message/dispatch` | Host → worker | Request; canonical Port OS message, local route, deadline, dispatch ID |
| `message/publish` | Worker → host | Request for important events; durable acceptance or typed failure |
| `request/progress` | Either | Notification; best effort, correlated ID |
| `request/cancel` | Either | Notification; cooperative, no promise side effect was undone |
| `secret/get` | Worker → host | Request; exact instance and secret scope |
| `media/create`, `media/commit` | Worker → host | Requests; bounded private object, validate size/type/ownership |
| `shutdown` | Host → worker | Request; drain and exit |

Example dispatch (message header is sourced from the public capability model; the full envelope is local and proposed):

```json
{"jsonrpc":"2.0","id":"host:101","method":"message/dispatch","params":{"instanceId":"hue-home","localRouteId":"light-123","dispatchId":"dispatch-789","timeoutMs":5000,"message":{"header":{"namespace":"port1/systems/zero/capability-interfaces/power","name":"turn-on","version":"1.0"},"body":{}}}}
{"jsonrpc":"2.0","id":"host:101","result":{"outcome":"completed"}}
```

### Error and reliability contract

Use JSON-RPC standard errors for parse/invalid request/method/params/internal errors; document a stable application error range and typed data (`UNAVAILABLE`, `OVERLOADED`, `DENIED`, `TIMEOUT`, `INCOMPATIBLE_PROTOCOL`, `OUTCOME_UNKNOWN`, etc.). `accepted` is not `completed`; a lost process after a side effect is `OUTCOME_UNKNOWN`. Never blindly retry clicks, typing, toggles, security-sensitive actions or other non-idempotent commands. Maintain local dispatch records keyed by source + stable command ID, distinguish queued/started/completed/unknown and persist outcome before acknowledgement when required. In-flight requests fail on EOF/generation change, late responses cannot affect replacement workers. Commands from cloud and local UI share route-level policy and arbitration. Delivery is not exactly-once; replay only under explicit semantics. Snapshot/attribute changes may coalesce; important event publication gets a durable receipt or explicit failure. No silently lost terminal response.

## 6. Filesystem-driven configuration and instance lifecycle

### Installation layout

```text
PORTOS_HOME/                         # portable/dev override
  config/portos.toml
  config/instances.d/computer-local.toml # Phase A, bundled native plugin
  config/instances.d/hue-home.toml      # Phase B
  config/instances.d/hue-office.toml    # Phase B
  config/policies.d/computer.toml
  plugins/computer-use/0.1.0/         # Phase A verified native release
    plugin.toml
    config.schema.json
    bin/portos-computer-worker
  plugins/philips-hue/0.1.0/          # Phase B verified release
    plugin.toml
    config.schema.json
    pyproject.toml
    uv.lock
    wheels/
  runtimes/python/<build-id>/
  runtimes/environments/<env-key>/
  instances/<instance-uuid>/data/     # persistent vendor state
  instances/<instance-uuid>/metadata.json
  private/                           # restricted credentials; OS vault where supported
  state/portos.db                    # observed state, mapping, journal, dispatch/outbox
  state/last-known-good/             # durable validated configuration
  cache/                             # disposable downloads and uv cache
  logs/                              # bounded/redacted, or OS logging
```

Use `C:\ProgramData\PortOS` for Windows machine data and a restricted service identity; macOS system data `/Library/Application Support/PortOS`; Linux `/etc/portos` config, `/var/lib/portos` state, `/var/cache/portos` cache, package-owned binary paths. The home is one directory unless its `layout.toml` names another `config_dir` or `cache_dir`; the Debian package writes one for `/etc/portos` and `/var/cache/portos` ([release plan §6](release-plan.md#6-artifacts-per-release)). Per-user installations use OS application-data directories. Separate config, mutable state, secret storage and cache with explicit ACLs. Config is authoritative desired state; SQLite is not the only source of configuration. A UI edit and CLI edit go through the same validation and atomic write API. Service account owns protected directories; ordinary users cannot replace executable packages or point the service at arbitrary executables.

```toml
# portos.toml — proposed v1
schema_version = 1
[daemon]
name = "Living Room Computer"
log_level = "info"
[plugins]
trusted_keys = []          # ed25519:<base64> keys whose plugin.sig is accepted
allow_unsigned = true # on by default for now; turn it off to load only signed plugins
[runtimes.python]
manager = "uv"
default_version = "3.13"
allow_system_python = false
[device_client]
enabled = false                 # shipped by default; no network until enrolled
provider = "portos"
[desktop]
enabled = true
remote_control = false
```

```toml
# instances.d/computer-local.toml — Phase A, proposed
schema_version = 1
[instance]
id = "computer-local"
plugin = "computer-use"
version = "0.1.0"
enabled = true
[lifecycle]
mode = "user-session"
restart = "on-failure"
[config]
observation_enabled = false
input_enabled = false
[cloud]
publish = false
```

This desired configuration declares the native plugin; it never confers OS permission or remote-control consent. The daemon may keep its route registered while no authorized helper is present, marking interactive capability unavailable. `user-session` means the native execution backend is bound to the active authorized session, not that the service may spawn UI in Session 0. The broker, worker and helper must agree on generation and session identity. The UI/CLI writes the same configuration, and the native helper collects actual consent.

The following Hue example is retained for Phase B and for generic protocol illustration, not a first-release task.

```toml
# instances.d/hue-home.toml
schema_version = 1
[instance]
id = "hue-home"
plugin = "philips-hue"
version = "0.1.0"
enabled = true
[lifecycle]
mode = "always"
restart = "on-failure"
[config]
bridge_host = "192.168.1.20"
application_key = "secret://hue-home/application-key"
[cloud]
publish = false
```

Use immutable instance UUIDs persisted independently of friendly names, or explicitly document that the configured `id` cannot be renamed without migration (implemented: the second; see `docs/how-it-works/plugins.md`, "Renaming an instance"). Multiple configured instances of the same package share a dependency environment but not their mutable state or secrets.

### Reconciliation algorithm

1. Load a coherent snapshot of configuration files; reject duplicate IDs, bad paths and unknown schema versions. Validate against package manifest/config schemas without network or worker mutation.
2. Canonicalize and hash desired state, compare to observed generation/revision, compute a pure typed `Plan` (install/provision/start/stop/replace/publish/unpublish/no-op).
3. Acquire per-instance serialization and config revision preconditions. Stage verified package and runtime changes before disrupting the old worker; enforce policy changes promptly. Apply deterministic dependency ordering. Start replacement after stopping conflicting old generation; verify health and inventory before making ready.
4. Persist the accepted revision and per-step results. On failure keep previous validated config and, if safe, restart known-good generation; otherwise expose degraded state (implemented: the accepted files are copied to `state/last-known-good/`, and a daemon or app-server that starts with an invalid configuration runs that copy with the device client, cloud publication and remote and MCP desktop control off; the steps of the last full apply, with each instance's revision and error, are kept in `state/last-apply.json` and reported by `daemon/status`). Do not restart a revoked permission under old policy. Retry transient errors with backoff, never silently overwrite user files.
5. Observe filesystem events with debounce; periodic full scan catches lost watcher events. Serialize reconcile triggers; after a new config revision arrives during apply, schedule next reconcile. Avoid duplicate starts, stale plan commits and race with shutdown. Distinguish invalid input, transient provisioning failure, and intentional deletion. Removing an instance withdraws routes; preserve data until explicit purge.

CLI: `config validate`, `config plan`, `config apply`, `reload`, `instance restart`, `instance enable/disable`, `plugin install/remove`, `doctor` (implemented as `portos instances restart|enable|disable`, which edit the instance file in place; `reload` is `portos config apply`; `plugin remove` refuses a release any instance file names). Use CAS revision on UI writes, atomic temp-write/fsync/rename where supported; define multi-file transaction semantics (manifest or commit marker for grouped writes; v1 file edits converge after debounce). A pure planner and injectable executor enable comprehensive isolation tests. Watcher is a trigger, not source of truth.

### Instance state machine

```text
Configured -> Provisioning -> Starting -> Initializing -> Ready
                   |              |            |           |
                   +--------------+------------+----> Backoff / Degraded
Ready -> Draining -> Stopping -> Disabled / Removed / Starting
```

Modes: `always` (stateful integrations), `on-demand` (cached routes, start on dispatch, idle timeout), `user-session` (interactive helper only), `manual` (development). First release may implement always/manual and user-session availability; on-demand is compatible follow-on (implemented: routes cached in `state/routes/<instance>.json`, the instance started once to learn them and then by a command, and stopped after 5 minutes without one, or `lifecycle.idle_timeout_seconds`). Persistent instance survives restart/reboot, upgrades and disabling. Generation changes on spawn. On failure mark routes unavailable, resolve in-flight outcomes, stop descendants, restart with capped jittered backoff and circuit breaker (implemented: waits double from 1 s to 30 s, each a random point in its upper half; ten restarts in a row of workers that ran under a minute leave the instance `degraded` until the configuration is applied again). On configuration replacement drain new work, stop instance, stop process, persist state, then start replacement. Explicit shutdown wins over restart/backoff. Resource ownership is generation-scoped; no orphan process or duplicated route ownership.

## 7. Python runtime and plugin packages

Install managed pinned CPython only when needed. Use `uv` to provision, never to supervise a running worker. Lock interpreter patch/build, platform ABI, dependency artifacts, package digest and SDK compatibility. Environment key is the hash of those values. Share a read-only immutable virtual environment per key; each instance gets a writable data directory, private working/temp directory and scoped secrets. Invoke its interpreter directly (`python -I -m portos_hue`, Windows `Scripts/python.exe`). Install the SDK/plugin as locked wheels so isolated mode can import them; no implicit working-directory imports. CPython/venv paths are fixed at provisioning; do not move venvs after creation. Use a per-key provisioning lock, verify hashes and offline wheelhouse, validate import and handshake, then atomically mark ready. Incomplete environments are never executable. Keep currently referenced and authorized rollback versions; GC only after checking live workers and durable references. Reboot offline with an already provisioned environment must work. No runtime `pip install`, arbitrary shell hooks or source compilation on customer machines by default. ARM wheel coverage is a release gate.

```toml
# plugin.toml — proposed signed manifest
manifest_version = 1
[plugin]
id = "philips-hue"
version = "0.1.0"
name = "Philips Hue"
[protocol]
minimum = 1
maximum = 1
transport = "stdio-jsonrpc"
[runtime]
kind = "python"
python = "3.13"               # resolved to pinned build in release manifest
entrypoint = "portos_hue"
lockfile = "uv.lock"
[instance]
config_schema = "config.schema.json"
state_schema_version = 1
process_model = "per-instance"
[execution]
max_concurrent_requests = 8
startup_timeout_ms = 30000
shutdown_timeout_ms = 10000
[permissions]
local_network = true
secrets = ["application-key"]
desktop = false
```

Phase A native manifest (proposed fields; validate against the same manifest schema as Python):

```toml
manifest_version = 1
[plugin]
id = "computer-use"
name = "Computer Use"
version = "0.1.0"
[protocol]
minimum = 1
maximum = 1
transport = "stdio-jsonrpc"
[runtime]
kind = "native"
executable = "bin/portos-computer-worker"
[instance]
config_schema = "config.schema.json"
state_schema_version = 1
process_model = "per-instance"
[execution]
max_concurrent_requests = 8
[permissions]
desktop = true
```

The manifest requests broker access only; it is not a grant to capture or inject input. Adapt executable name to platform (.exe on Windows). Use a single host instance by default. Native package uses `kind = "native"` and verified relative executable. Package manifest is signed with hashes for each artifact and platform; configuration references a pinned release. Reject path traversal, symlink escapes, malicious archives, unexpected executables and unsigned packages in production. Separate runtime package, plugin release, instance data and running process lifetimes. Migrations operate on backed-up instance data with compatibility checks. Never claim a process boundary is a security sandbox: first release permits curated signed plugins only. Stronger worker isolation is a separate milestone.

### Python SDK shape

```python
# Proposed API; generated capability types supply the actual schemas.
from portos_sdk import Instance, Plugin, run
from portos_sdk.capabilities import power

class Hue(Instance):
    async def start(self, ctx, config):
        self.ctx = ctx
        self.bridge = await connect_bridge(
            config["bridge_host"], await ctx.secrets.get("application-key"))

    async def enumerate_routes(self):
        return await self.bridge.portos_routes()

    @power.turn_on
    async def turn_on(self, route, message):
        await self.bridge.set_power(route.native_id, True)
        await self.ctx.publish_attributes(route.native_id, await self.bridge.state(route.native_id))

    async def stop(self):
        await self.bridge.close()

run(Plugin(instance=Hue))
```

SDK handles framing, correlation, event loop, bounded concurrency, exceptions, cancellation, schema validation, route lifecycle and host calls. Plugin implements vendor operations. Inject vendor client/factory for tests. The first production integration is the bundled native computer-use plugin (Phase A), alongside native/Python test fixtures. The first production Python integration is Philips Hue (Phase B: pair/discover/power/brightness/color/state); system telemetry, Sonos/MQTT/Home Assistant bridge are later unless separately approved. The mock package is never installed in production catalog. Local discovery is opt-in and network permissions are explicit.

## 8. Built-in Port OS device client

The default-installed client is a Rust adapter over the existing Port OS device protocol, not a new cloud subsystem or a generic external plugin. Generalize existing Echo behavior behind shared client interfaces; use one writer for refresh rotation and credential state. Its lifecycle is independent of integrations: `Unlinked -> Authorizing -> LinkedOffline -> Connecting -> Online -> Backoff/Revoked`. Never start plugin workers just because a cloud connection opens; never stop them on cloud disconnect.

### Enrollment and authorization

- **OAuth client.** Add a new built-in public client, `port1/systems/zero/oauth-clients/desktop`, next to the existing Web, CLI and Android TV clients in the backend (`backend/internal/server/startup/clients.go`, `ensureBuiltInClient`). It allows only the device-code and refresh-token grants, has no redirect URIs and no secret. Because `ensureBuiltInClient` reconciles additively and does not reconcile `RequiresPKCE` or the name, set them correctly on the first deploy.
- **Enrollment uses the device-code flow, in the app and headless alike.** Only device-code grants carry `device_auth_id` and the auth-link claim the gateway requires, so a browser authorization-code + PKCE flow cannot reach the gateway. (Checked against the backend in 2026-12: the code grant mints no `device_auth_id`; `POST {api}/plugin-auth-code-exchanges` pairs only a caller whose token carries one, and records the auth link on that device authorization, which a refresh then reads; and the desktop client has no redirect URIs. A real browser callback would need backend work: a code grant that creates a device authorization bound to the DPoP key, or a verification page that redirects to a registered loopback address once approved.) The user chooses **Sign in** (or runs `portos cloud link`); the daemon starts a device authorization, the app opens the verification page with the code in it (`verification_uri_complete`), so the user only approves, and the daemon polls the token endpoint; the app goes on by itself once linked, so it feels like a callback, and shows the code small for signing in on another device. No loopback listener is needed. The daemon owns persistent enrollment; the helper only displays the code.
- **Signing in is required at first run.** The tray's setup window (first start and **Setup…**) goes on to the agent only once this computer is linked; a failed sign-in offers only **Try again**. This is a change from "cloud is optional everywhere": the CLI, the daemon and headless installs still work unlinked, and local control never needs the cloud.
- **DPoP and tokens.** DPoP is required at device authorization, on the token request and on refresh (`cnf.jkt`); access tokens themselves are plain Bearer and there are no nonces. Each device authorization needs a fresh key; persist it in platform key storage. Request resource-bound tokens (RFC 8707) so they are delegated and scope-checked, with device-only scopes and no `/mcp` audience. No invented connection-ticket requirement.
- Store credentials under service identity (Windows DPAPI/CNG or equivalent service-accessible secure store, macOS service-accessible Keychain, Linux system service store or restricted files with documented trade-offs). Serialize refresh, atomically persist rotations, redact tokens and keys. Revocation/disconnect terminates remote dispatch and clears appropriate grant/mappings without erasing local plugins. Never expose cloud keys to workers.
- Publish only explicitly shared routes and capabilities; `device_client.enabled` and per-instance/route publication policy must both permit access. Local policy remains authoritative; authenticated cloud traffic is not a universal permission grant. Preserve existing cloud ACLs and grant semantics.

### Connection, dispatch and synchronization

```mermaid
sequenceDiagram
    participant UI as Local UI or CLI
    participant C as Existing Port OS API / gateway
    participant D as Built-in device client
    participant R as Local dispatcher
    participant P as Plugin worker
    C->>D: Existing gateway message with route / correlation
    D->>R: Map and authorize local dispatch
    R->>P: message/dispatch via stdio
    P-->>R: Typed result and attribute update
    R-->>D: Persist and correlate outcome
    D->>C: Existing device message / report API
    UI->>R: Local command uses same dispatcher
```

Use existing gateway address, framing, heartbeat, route admission, reconnect and report contracts; pin exact fixtures at M0. Echo prior discussion identified `wss://devices.portoperatingsystem.com/devices/{authLinkId}` as a candidate, to verify against current source. HTTPS device operations should use canonical API, e.g. `/messages`, as required by actual protocol; `/message-requests` is the public durable request surface, not a reason to create a second device protocol [1]. Preserve opaque server correlation and route IDs. Maintain `(installation, instance, native route)` → cloud resource mapping, authoritative local availability and state revisions. Do not use names as cloud identity or let rediscovery re-enable a remotely disabled endpoint.

On connect reconcile explicitly shared routes and snapshots using existing provider semantics, wait for readiness/registration as appropriate, then accept remote dispatch. Distinguish cloud request ID, opaque correlation token, local dispatch ID, RPC ID and worker generation. Deduplicate replay by canonical command identity where available; persist side-effect classification and unknown outcome. If gateway contract does not provide a stable replay key, do not claim cross-reconnect deduplication; negotiate a supported key or reject ambiguous replays. Existing API idempotency keys must be reused for supported operations; verify the exact endpoint-specific semantics. Durable event outbox uses bounded disk quota, explicit expiry and retry class; coalesce superseded attributes, preserve important events or surface backpressure. Resume/ack only if protocol supports it; otherwise reconnect and reconcile fresh state, not blindly replay expired actions. Heartbeats, jitter, network wake, proxy behavior, TLS, refresh serialization and retry classification must be exercised by mocks and real staging tests.

### API compatibility checklist (M0)

Obtain pinned provider/device-gateway frames for registration, message dispatch, response/report, reconnect, credential refresh/revoke, route disable and removal. Prove one linked desktop installation receives messages via the existing connection. Phase A must prove single-host computer endpoint registration, discovery, screenshot and input through the existing gateway and MCP. Prove the device-declared routes path (§3) with the host endpoint in Phase A and two distinct local routes before the Hue release. Verify the desktop OAuth client, device-code grant, token scopes/audiences, DPoP use, media transport limits, public endpoint schema versions and staging isolation. No new public cloud service is in scope.

## 9. Local application and administration API

Use authenticated named pipes on Windows, Unix domain sockets on macOS/Linux. Validate OS peer identity and role (administrator, local operator, user-session helper), restrictive ACLs/permissions, session ownership and bounded framing. Separate administration and control authorization; do not grant arbitrary service execution or writable package directories through IPC. A transport-independent local service API supports both CLI and app, and an optional Port OS REST-compatible adapter later. Avoid requiring loopback HTTP in production; device-code enrollment needs no callback listener. Headless development may offer a controlled loopback server disabled by default.

| API group | Proposed operations |
|---|---|
| Daemon | `daemon/status`, `daemon/health`, `daemon/diagnostics` |
| Plugins | `plugins/list`, `plugins/install`, `plugins/remove`, `plugins/versions` |
| Instances | `instances/list`, `instances/create`, `instances/update`, `instances/enable`, `instances/disable`, `instances/restart`, `instances/delete` |
| Configuration | `config/get`, `config/validate`, `config/plan`, `config/apply`, `config/reload` |
| Local devices | `endpoints/list`, `endpoints/get`, `endpoints/query`, `routes/list`, `message/dispatch`, `messages/status` |
| Cloud | `cloud/status`, `cloud/link`, `cloud/unlink`, `cloud/publication/update` |
| Subscriptions | `events/subscribe`, `logs/subscribe` with limits and explicit cursor gaps |
| Interactive desktop | `desktop/register-session`, `desktop/consent`, `desktop/session/end` |

The local methods are proposed IPC method names, not current cloud paths. If a local REST adapter is later required, reuse `/endpoints`, `/endpoint-query`, `/routes` and `/message-requests` shapes where applicable; document unsupported cloud-only features. The `portos` CLI is installation administration (run modes in §11a). Existing `portos-cli` remains cloud-oriented; a future `--local` target is optional and should share domain fixtures.

Desktop UI (Tauri 2 proposed): Phase A foregrounds Computer, Cloud, Settings and Logs; Devices/Plugins lists the bundled computer endpoint and plugin. Phase B adds Hue setup/discovery and a fuller Devices/Plugins view. Generate forms from JSON Schema; structured pairing flows are temporary and persist config + secret refs. Closing the window leaves the daemon and tray helper running; explicit quit stops interactive capability without affecting headless workers. The helper shows the device-code and opens the verification page; it never runs a listener. Use Port OS design tokens if compatible. The UI must not be required for first boot or config repair. **Implemented ahead of the Tauri app:** `portos-tray` (Windows and macOS; tray-icon, tao and wry), a tray launcher that starts the daemon and the droid, opens the droid on click, has a three-step first-run page (Codex, the droid's camera setting, done) and the per-user start at sign-in; its Quit leaves the daemon running, as above. See `docs/guides/cli.md`.

## 10. Native computer use and media

Computer Use is the **first shipping plugin and the primary Phase A vertical slice**, not a later optional add-on. Bundle a signed native `computer-use` worker with the daemon and a native execution backend in the authorized user-session helper. The worker uses the ordinary plugin protocol; the helper is reached only through the daemon's authenticated session broker. The cloud device client publishes the single computer endpoint through the existing Port OS gateway. No new AI-facing server is needed.

The detailed [Computer-use capability contract](computer-use-contract.md) specifies the Phase A interface review, proposed message shapes, Codex/OpenAI action coverage, snapshot validation and end-to-end acceptance tests. The public Port OS capability reference confirms that `snapshot` v1.0 already supports screen capture (`get-snapshot`, `get-snapshot-response`), `responseFormat=BASE64` with an MCP image content block and `URL` output. Reuse it for basic capture; do not invent another screenshot message. The current `touch-input/tap` only carries normalized screen coordinates and cannot by itself describe rich mouse/keyboard input or bind a click to a specific observation and session. `application-launcher` can be reused if its catalog vendor/application identity maps correctly to desktop applications. Add a versioned canonical `computer-use` interface only for missing semantics; extend `snapshot` compatibly only if the reviewed contract cannot provide secure target/observation metadata. Use the existing Port OS message-request/reply paths; no direct cloud-to-helper bypass. Codex App Server is a protocol reference, not an undocumented runtime dependency. The public OpenAI Computer Use API action set is the baseline; inspect the actual installed Codex desktop tool schemas during M0 for additional native operations and record per-platform availability.

| Platform | Capture | UI inspection / actions | Input | Session |
|---|---|---|---|---|
| macOS | ScreenCaptureKit | AXUIElement | Accessibility action / CGEvent | LaunchAgent or LoginItem, OS consent |
| Windows | DXGI Desktop Duplication (Windows Graphics Capture as fallback) | UI Automation | UI Automation / SendInput | Per-user process; Session 0 service cannot interact |
| Linux | PipeWire/XDG ScreenCast portal; supported X11 fallback | AT-SPI | RemoteDesktop portal or X11 | Logged-in desktop, compositor-dependent consent |

Define a `ComputerBackend` trait and a replaceable fake backend for CI. Do not promise feature parity: publish supported operations and unavailable reasons. Session binds requesting principal, local user/session, authorized apps, operations, expiration and consent. Separate observe and input grants; secure/locked/login surfaces denied; no silent escalation or bypass of OS permission. Validate target application/window and snapshot epoch before coordinate or element actions; translate pixel scaling/display coordinates explicitly; stale snapshots require fresh observation. Serialize conflicting input operations, cancel on lock/logout/revocation, visible tray/session indicator and local stop action. Shell/file/browser DOM automation are separate capabilities and out of scope for v1. Opening an allowlisted app, or an `http`/`https` page in an allowlisted browser (`computer-use/open`), is in scope; it reads and drives no page content. Screenshot content and accessibility labels are untrusted inputs, never authorization. Audit actions without logging captured images or typed text.

### Media contract

Stdio is control plane. Inline small thumbnails only within frame/policy limits. `media/create` allocates a host-owned bounded destination (private file/handle, never arbitrary path), `media/commit` verifies size, type, hash and instance ownership, produces local media reference. Expire objects, enforce quotas, block path/symlink traversal, remove temporary files on failure or revocation. Local clients request authorized media separately; cloud adapter uses existing supported snapshot/media relay contract. Do not assume a generic object upload API exists. Verify inline snapshot limits and authorized relay transfer in M0. Real-time video/audio uses a future separate relay/WebRTC data plane, not stdout or the control WSS. Media saturation must not block ordinary control responses, session revocation or other workers (including light commands in Phase B). Screenshot storage defaults to ephemeral with short retention and no diagnostic upload.

**Implemented (development):** `crates/portos-media` is the host's store under `private/media/`. `media/create` checks the type (PNG, JPEG, WebP), the declared size (at most 32 MiB) and the instance's quota (256 MiB, committed and pending), and creates a new, empty file under `pending/` that only that instance can commit. `media/commit` checks the instance, that the file is still a regular file (not a link), its size, SHA-256 and leading bytes, then moves it to `objects/` with a `portos-media:<id>` URL; a failed check deletes it. Objects expire after 15 minutes, uncommitted destinations after 2 minutes, and a removed instance's media goes with it. Expiry uses the monotonic clock with an in-memory index, so media lives only as long as the runtime: the home's owner empties the store when it opens it (F30). The plugin host offers it as `hostCapabilities.media` and binds both calls to the worker's instance on the blocking pool; the Rust SDK has `Context::store_media`; the computer-use plugin answers `responseFormat: URL` with it; local clients read objects with `media/get`. The Python SDK has `Context.store_media`. Not done: the cloud relay for media (it waits for the backend's media path), and per-route authorization of `media/get` beyond the local API's own access rules.

## 11. Daemon and OS runner

Use a single Tokio runtime behind thin OS adapters; the OS starts/stops/restarts the daemon, daemon supervises plugins. A common runtime receives dependencies, configuration and a cancellation token. Run in foreground under launchd/systemd; do not fork/daemonize. On Windows compile SCM support into `portos.exe` via `windows-service`, not an external runner. All service adapters translate stop/shutdown into common cancellation, report readiness appropriately and use bounded graceful shutdown. Enforce one daemon per installation using OS locks and private IPC; handle sleep/wake and crash recovery. Modes and subcommands (`portos daemon`, `--service` on Windows, `--config`, `--home`, `portos config validate`) are defined in §11a.

```rust
// Illustrative signatures; not a compiled implementation.
async fn run(config: Config, deps: RuntimeDeps, shutdown: CancellationToken) -> Result<()> {
    let runtime = Runtime::initialize(config, deps).await?;
    runtime.start_local().await?;
    runtime.start_optional_device_client().await?; // nonblocking; failure is degraded
    shutdown.cancelled().await;
    runtime.shutdown().await
}
```

| Platform | Installer | OS supervision | Interactive helper | Start |
|---|---|---|---|---|
| Windows x64 (ARM64 gated) | Signed MSI via WiX | SCM service `PortOS`; recovery restart, restricted service identity; visible in services.msc | Per-user logon startup, named pipe | Service boot; helper login |
| macOS arm64/x64 or universal | Signed/notarized PKG/app | launchd LaunchDaemon for system boot; LaunchAgent for optional per-user mode | LaunchAgent/LoginItem using stable signed app identity | Boot or login per mode |
| Linux amd64/arm64 | `.deb` (built by `scripts/package_deb.py`, unsigned; [release plan §6](release-plan.md#6-artifacts-per-release)); signed APT channel | systemd service `portos.service`, non-root `portos` system user, `/etc/portos`, `/var/lib/portos` and `/var/cache/portos` (`packaging/debian`) | Optional user service / autostart | Boot; helper login |

Example systemd unit (packaging must validate per distro):

```ini
[Unit]
Description=Port OS Daemon
Wants=network-online.target
After=network-online.target
[Service]
Type=simple
User=portos
Group=portos
ExecStart=/usr/bin/portos daemon --config /etc/portos/portos.toml
Restart=on-failure
RestartSec=5
TimeoutStopSec=30
StateDirectory=portos
CacheDirectory=portos
NoNewPrivileges=true
[Install]
WantedBy=multi-user.target
```

Prefer no network-online boot dependency if it delays local startup on target distributions; test and remove ordering if unnecessary. Additional hardening is compatibility-tested (filesystem protection, scoped USB/Bluetooth access). Windows Job Objects and Unix process groups/cgroups ensure descendants are terminated on worker/service stop; parent-death behavior must be tested on each OS. macOS service registration/user approval and Accessibility/Screen Recording grants cannot be bypassed by installers. On shared PCs, route each computer-use session to the authorized logged-in user; never pick arbitrary active session by default. Support portable per-user/dev mode; system installs require admin approval. MSI install/uninstall/repair use native service registration and recovery settings. Data kept on uninstall unless explicitly purged; revoke/unlink instructions and status clear. Installer should leave no running orphan or service registration after uninstall.

## 11a. Run modes: one `portos` binary as service, CLI daemon, embedded server or one-shot tool

The runtime ships as one executable, `portos`, with subcommands, the way a Codex installation provides an interactive CLI, an `app-server` a host program embeds over stdio, and an MCP server. The packaged service, the desktop app, a Raspberry Pi in a closet and a script that turns off the lights all run the same runtime and the same plugins. They differ only in who owns the process lifetime and which local API transport is exposed.

| Mode | Command | Lifetime owner | Local API transport | Typical user |
|---|---|---|---|---|
| Installed service | `portos daemon --service` (Windows SCM) / `portos daemon` under launchd or systemd | OS service manager | Named pipe / Unix socket (§9) | Desktop app customers; managed machines |
| Foreground CLI daemon | `portos daemon` in a terminal | The user's shell (Ctrl-C = graceful stop) | Named pipe / Unix socket in the user's home | Headless and home-server users; developers; computer use in a logged-in session without installing a service |
| Embedded app-server | `portos app-server --listen stdio://` (also `unix://<path>`, `pipe://<name>`) | The parent process; stdin EOF or `shutdown` = exit | Newline-delimited JSON-RPC 2.0 local API on stdio | Another program hosting Port OS locally (home-server stacks, agent runtimes, test harnesses) |
| Local MCP server | `portos mcp` | The MCP client (Codex, Claude Code and similar) | MCP over stdio | Customers controlling local devices from an AI coding or agent tool, with or without the cloud |
| One-shot commands | `portos devices control "Living room" power turn-off`, `portos hue pair`, `portos status` | A single command | Talks to a running daemon over IPC; otherwise runs an ephemeral in-process runtime | Scripts, cron jobs, quick manual control |

### Rules shared by all modes

- **Home directory.** `--home` (or `PORTOS_HOME`) selects the installation home. Installed services use the system home (§6). Other modes default to a per-user home in the OS application-data directory, so the CLI works without admin rights.
- **One owner per home.** One runtime owns a home at a time, enforced by an OS file lock. Commands that find a running daemon for the home connect to it over IPC. Commands that find none start an ephemeral runtime that takes the lock, starts only the instances the command needs, does the work and exits. They print a one-line hint to run `portos daemon` for faster repeated use. `--no-ephemeral` turns that into an error for scripts that must use the daemon.
- **One code path.** Every mode uses the same composition root, config reconciler, plugin supervisor, registry, dispatcher and policy. Modes only swap the lifetime source (OS service, terminal signal, parent stdin) and the local API transport adapter. No mode gets separate business logic, and the functional test suite drives all of them (see the [test plan](test-plan.md) run-mode scenarios).
- **Cloud is optional for the CLI, the daemon and headless use** (the tray's first-run setup requires signing in, §8). `portos cloud link` runs the device-code flow: it prints the code, and the browser opens when a desktop is available. Any long-running mode (service, foreground daemon, embedded app-server) can hold the cloud connection. One-shot ephemeral runs never open the device gateway, because a second socket for the same auth link would replace the daemon's.
- **Embedded app-server contract.**
  - The method set is exactly the §9 local API (`instances/*`, `config/*`, `endpoints/*`, `message/dispatch`, `events/subscribe`, `cloud/*`, `daemon/*`).
  - It starts with an `initialize` handshake that carries the protocol version.
  - Its framing is the same bounded JSON-RPC 2.0 peer as the plugin protocol (shared `portos-jsonrpc` crate).
  - It runs with the parent's user identity: the parent is trusted, the same as for a stdio MCP server.
  - It starts no IPC listener unless `--listen` asks for one.
  - It exits cleanly with no orphaned workers when the parent closes stdin or exits. Child workers are tied to it with Job Objects or process groups.
- **Local MCP server contract.**
  - Exposes a small tool set mapped onto the same dispatcher: list or query endpoints, read attributes, `control` with canonical capability messages. Tool names and shapes mirror the cloud Port OS MCP tools (`endpoint_query`, `control`) so prompts and skills carry over.
  - Requires no cloud account.
  - Desktop computer-use operations are **excluded by default**: they need an explicit local opt-in in policy, because handing desktop control to a local agent is a separate consent from cloud sharing.
  - Image results follow the same `MediaContent` → MCP image block mapping as the cloud.
- **Computer use in CLI modes.** When `portos daemon` runs in the user's own logged-in session, the native computer backend can run in-process with the same consent checks, and no separate helper or session broker is needed. The service and helper split (§10) is required only when the daemon runs as a system service. This makes the foreground CLI daemon a valid Phase A delivery path for developers and early adopters.

### Example: headless lights (Phase B)

```sh
portos init                                   # create ~/.portos (per-user) with portos.toml
portos plugin install philips-hue             # signed catalog package, managed Python provisioned once
portos hue pair                               # press the bridge button when prompted
portos devices list
portos devices control "Living room" power turn-off
portos daemon                                 # optional: keep running for fast commands, events, cloud
```

Add it to a Codex or Claude Code MCP config:

```toml
# ~/.codex/config.toml (illustrative)
[mcp_servers.portos]
command = "portos"
args = ["mcp"]
```

### Packaging the modes

- **Every distribution includes the same `portos` binary.** The desktop installers (MSI/PKG) put it on `PATH`. Standalone signed archives (`.zip` for Windows, `.tar.gz` for macOS and Linux) contain only the CLI and the bundled native plugins, run with no installer and no admin rights, and use the per-user home.
- **Package managers come after archives.** Package-manager channels (winget, Homebrew, signed APT) are added per target once that target's install tests pass.
- **`portos service install|uninstall`** registers the archive binary as a system or user service, for customers who start with the CLI and later want it to start at boot. It uses the same service definitions as the installers (§11). **Implemented (development):** the per-user mode, a systemd user unit on Linux and a launchd LaunchAgent on macOS that run `portos daemon --home <home>`, with `--dry-run`; and on Windows a Task Scheduler logon task that runs the daemon through `portosw.exe` (no console window, restart after a failure). The system service (on Windows SCM, which needs the `windows-service` dependency) arrives with the installers (M4).

## 12. Security, operations and telemetry

Threat model: malicious or compromised plugin, local unauthorized account, stolen refresh token, cloud account takeover, duplicate messages, stale desktop target, dependency tampering, media exfiltration, prompt injection from observed UI, DoS and process leaks. Curated signed plugins, least-privilege service user, private IPC ACLs, explicit publish/desktop grants, scoped credential retrieval, verified artifacts, bounded queues/frames/disk, generation-scoped ownership, redacted logs, separate media authorization, signed updates. Process isolation is crash isolation; it is not a complete sandbox. For untrusted plugins require stronger OS sandbox/container design and independent security review. Do not pass secrets in process arguments or general environment; retrieve through scoped RPC. Prevent a writable configuration directory from becoming privileged arbitrary executable launch. Verify path containment and ownership on every install/load. Test local peer authentication and cross-instance access.

Observability: structured tracing with installation/instance/generation/dispatch IDs, queue depths, reconnects, retries, runtime provisioning duration, state age, worker exit causes, availability, startup metrics and service health. Separate debug logs from sensitive data; bound stderr and retention. Local diagnostics should function offline. Expose `portos doctor` with redacted report, config validation, runtime health, cloud link and session status. Support a diagnostic export only with explicit user initiation; never include keys, screenshot contents or typed text. Record metrics and audit metadata for remote control, policy changes and plugin installs. Define corruption recovery/backup and DB migrations; only rebuild derived state when safe, never silently discard identity, secrets or durable unknown-outcome journal.

## 13. Repository and code organization

Prefer reuse in the existing shared Rust workspace if it exists. Otherwise extract the minimal generic pieces into `portos-rs` (proposed name) incrementally, preserving Echo tests. Do not create a duplicate SDK solely to fit this directory tree. A suggested monorepo for the new product:

```text
portos-desktop/
  README.md  AGENTS.md  Cargo.toml  Cargo.lock  rust-toolchain.toml
  crates/
    portos/                     # single binary: composition root, service adapters, CLI, app-server, mcp
    portos-local-mcp/           # local MCP adapter over the local API (§11a)
    portos-runtime/             # orchestration, RuntimeDeps, lifecycle
    portos-domain/              # canonical schema adapters / local identities
                                # JSONL peer + device client come from shared portos-rs crates
                                # (portos-jsonrpc, portos-auth, portos-device, portos-types); see plan-validation.md §9
    portos-plugin-host/         # spawn and generations
    portos-runtime-manager/     # package, uv provisioning, GC
    portos-config/              # loader, schema, planner, executor, watcher
    portos-registry/            # endpoints, routes, attributes, SQLite
    portos-dispatch/            # policy, correlation, dedupe
    portos-local-api/           # local IPC service + client
    portos-media/              # object lifecycle and quota
    portos-computer/           # backend interface + platform implementations
    portos-testkit/            # fake transport/clock/process/vendor, fixtures
  apps/desktop/                # Tauri UI + user-session helper
  sdk/python/                  # SDK, pyproject, uv.lock, tests
  plugins/computer-use/        # Phase A: manifest, config schema, native worker
  plugins/philips-hue/         # Phase B: manifest, config schema, locked Python
  plugins/system/
  schemas/plugin/v1/           # local RPC + manifests
  schemas/portos/              # pinned upstream spec metadata/generated types
  fixtures/portos/             # sanitized golden request/response/WS frames
  tests/fixtures/plugins/      # native + Python mock plugins; never published
  tests/functional/            # isolated runtime scenarios
  tests/process/               # actual stdio subprocesses
  tests/installation/          # platform install/upgrade/reboot scripts
  tests/staging/               # authorized cloud simulator/hardware tests
  packaging/windows/          # WiX source
  packaging/macos/            # PKG, entitlements, launchd plist
  packaging/debian/           # control, service unit, postinst/prerm
  docs/                        # layout in docs-plan.md: plans, adr/, how-it-works/, guides/, reference/, development/, operations/
  .github/workflows/ci.yml
  .github/workflows/package.yml
  .github/workflows/install-test.yml
  .github/workflows/nightly.yml
  .github/workflows/release.yml
```

Keep domain pure and interfaces dependency-light. Concrete adapters depend inward on contracts; domain/runtime never imports OS or vendor implementations. Avoid cyclic crates or a trait for every internal helper. First extract codec and transport only if reusable in both Echo and Desktop. Version shared SDK with contract fixtures and run consumer regression tests before promotion.

## 14. Dependency injection and test strategy summary

The detailed [engineering test plan](test-plan.md) is part of this design, not follow-up polish. Use a composition root and explicit dependency injection at real side-effect boundaries. The same functional scenario runs with scripted HTTP/WebSocket, fake plugin transport or real subprocess, temporary filesystem and SQLite, deterministic clock and ID source. The production parser, message routing, reconciliation planner and lifecycle must stay in the test path. A fake `DeviceClient` alone is insufficient: test the real client with an injectable request executor analogous to Go `http.RoundTripper`, plus an injectable WebSocket connector. Likewise test the real JSONL peer over in-memory duplex pipes and actual mock native/Python workers. Contract fixtures compare exact upstream shapes and unknown field tolerance. CI builds real packages, installs into clean privileged test VMs, verifies service restart, reboots, plugin persistence, upgrade/uninstall and offline operation. Release promotes the exact verified signed artifacts, never rebuilds after testing. Dedicated staging and physical devices validate assumptions mocks cannot.

## 15. Delivery milestones and definition of done

### Phase A — Release 1: Computer Use + Connect

| Milestone | Work and acceptance gate |
|---|---|
| M0 Capability and contract spike | Pin actual Port OS gateway and capability schemas; validate snapshot URL/BASE64/MCP output; review Codex-native operation inventory, existing input/launcher interfaces, session/observation semantics, OAuth and single endpoint registration; obtain owner approval for canonical additions. Spike Windows Session 0, macOS TCC and Linux compositor support. Review Echo/CLI/Rust reuse. |
| M1 Testable core and native plugin host | Dependency injection, RPC multiplexing, config reconciliation, registry, dispatch, shutdown, native mock worker, signed package/manifest, scripted cloud and real subprocess tests. Generic Python fixture path may be developed in parallel; no physical Hue dependency. The single `portos` binary with `daemon` (foreground) and `app-server --listen stdio://` modes (§11a) and run-mode tests M01–M06. **Docs:** `CONTRIBUTING.md`, `AGENTS.md`, `TESTING.md`, generated CLI/config/local-API references with drift checks (DOC01–DOC06 in CI). |
| M2 First production plugin: Computer Use | Bundled native worker, authenticated user-session broker, fake backend and deterministic GUI app; screenshot, app/window inspection, accessibility and input according to the capability matrix; explicit local consent and stop, stale observation validation, lock/logout/revoke, no replay of uncertain input. Real GUI tests per advertised platform. |
| M3 Built-in Port OS device client | Desktop OAuth client (device code + DPoP), existing device gateway; host endpoint published through the new device-declared routes path (§3). Authorized REST/MCP snapshot and action cycle, correlated results, image content verified; reconnect and unlink; same local dispatch works unlinked. Deploy approved backward-compatible capability changes to staging first. `portos cloud link` device-code flow from CLI and app (M13). **Docs:** how-it-works for cloud connection; connect-to-Port-OS guide; backend-side capability docs and agent skill submitted with the monolith changes. **Implemented (development):** `crates/portos-cloud` has the enrollment and credential half: the device-code link against the `port1/systems/zero/oauth-clients/desktop` client with Ed25519 DPoP proofs (the form the token service and the Port OS CLI use), the device scopes and RFC 8707 `resource`, a grant stored in `private/cloud/grant.json` (interim, until the OS vaults), and token refresh with one owner that keeps the grant on network failures and removes it on `invalid_grant`. HTTP is injected and tested against a scripted token service (F10, F14). The connection half is written against a `Gateway` trait and tested with a fake gateway: connect with the access token, one refresh on a 401, exponential backoff with jitter up to a minute, and a stop on revocation or unlink (F13–F15); remote commands with an identity are recorded in `private/cloud/replay.json` before they run, so a duplicate gets the recorded result and one interrupted by a crash gets `OUTCOME_UNKNOWN` (F16); expired commands never run; events wait in a bounded, coalescing outbox in `private/cloud/outbox.json` (F17); the connection fills it with the attributes of published instances' routes (`Runtime::subscribe_shared` and `shared_snapshot`): every declared route's last known values each time it comes online or the declaration changes, then each `attributes/changed` with its `sampledAt`, as `control-routes-provider/attribute-report` messages, and only Port OS catalog attributes (`portos_domain::catalog`) of the route's declared interfaces; the shared routes are declared to the backend's Port OS Device plugin as a `route-discovery/route-discovery-report` for the installation ID on every connect and on change, each in its `computer` or `media` profile (a route that fits neither, such as a light, is not declared); a worker's `message/publish` event for a published instance is stored in the outbox before the worker gets `{accepted: true}`, and refused with `NOT_SHARED` or `NOT_CONNECTED` otherwise. `portos_runtime::cloud::CloudDispatch` runs remote commands through the runtime with the cloud origin, by opaque route ID only, on the same per-route lane and policy as local ones (F11, F12, F15). HTTPS to the token service is `portos_cloud::HttpsClient` (reqwest over rustls with the OS certificate store, no redirects, 10 s connect and 30 s request timeouts); `[device_client] auth_url` and `api_url` choose the service and must be `https://`, except plain HTTP on loopback for tests. `portos cloud link` runs the device-code flow in the terminal (code on stderr, link state on stdout, `ALREADY_LINKED` when a grant exists) and is tested end to end against a loopback token service (M13, headless). `portos cloud unlink` and `cloud/unlink` revoke the refresh token at `{auth}/auth/revoke` (RFC 7009, `client_id`, no DPoP) and remove the grant and queued events whether or not the server confirmed it (`revokedAtServer`). `portos cloud status` shows the stored link without tokens. For the app, `cloud/link` on a daemon or embedded app-server returns the code at once and polls in the background (`portos_runtime::cloud::Linker`): one link at a time, `cloud/status` shows `linking` or the last failure, and `cloud/unlink` or shutdown abandons a waiting link. The WebSocket transport is `portos_cloud::WsGateway` (tokio-tungstenite over rustls with the OS certificate store) against the existing gateway contract: `[device_client] gateway_url` (default `wss://devices.portoperatingsystem.com/devices/{authLinkId}`), the auth link from the access token's `https://portpowered.com/auth-link` claim, Bearer auth, a text `ping` every 45 s, close codes 4000 (reconnect now), 4401 (refresh, three in a row stop), 4403/4409 (stop, `refused`) and 4503 (back off), and replies and events posted to `{api}/messages` with an `Idempotency-Key`. The daemon and an embedded app-server hold the connection (`portos_runtime::cloud::Connection`); one-shot commands never connect. It follows `[device_client]` changes and unlinking, and `cloud/status` reports `connection`. Tested end to end with the `portos` binary against a loopback gateway (`portos_testkit::FakeGateway`). Before connecting, a link whose access token has no auth-link claim is paired with the backend's Port OS Device plugin (`[device_client] device_plugin_id`): `POST {api}/plugin-auth-code-exchanges` with the access token, `principalId: "~self"` and the installation ID as `deviceId`, then a refresh, whose token carries the claim (`portos_cloud::Tokens::pair`); a refusal or a refreshed token without the claim stops the connection as `refused`. Replies follow the backend's device-declared routes contract (phase 1, `docs/design/2026-12-03-device-declared-routes.md` in the backend): the plugin's response message, otherwise an `attribute-report` of the command interface's state read from the worker after the command (there is no plain acknowledgement), or `error-dispatch` with a catalog `DispatchError`, with `context.correlationToken` = the command ID; route IDs outside the backend's `[A-Za-z0-9][A-Za-z0-9._:-]{0,127}` are declared and addressed as `h:` + a SHA-256 digest of the local route ID, and a declaration carries at most 32 routes. The controller side, for an example that drives the owner's own devices (the Skydive Roborock), is `portos_cloud::controller`: `Controller` (async) and `BlockingController` (owns a current-thread runtime, for plain threads) open the stored link and send one capability message with `POST {api}/message-requests` (`target: {type: ENDPOINT, id, routeId?}`, `responseType: SYNC`, a fresh `Idempotency-Key`, the link's access token as plain Bearer) and return the reply message, or read an endpoint with `GET {api}/endpoints?id=`. Errors are `ControllerError`: `NotLinked`, `Unauthorized` (refused again after one refresh), `Refused { code, message }` (the plugin's `providerCode` such as `remote_control_move_in_progress` when given), `Timeout` (for a send: not sent), `OutcomeUnknown` (a `TIMED_OUT` delivery, a 5xx, or no reply after sending; never resent) and `Http`. A 401 is the only retry: one refresh, then the same request under the same key. Processes sharing one stored link take the grant another one refreshed instead of spending a rotated refresh token (`Tokens` reloads the store before a refresh and after `invalid_grant`). Tested against a loopback API; `tests/live_controller.rs` (ignored, `PORTOS_CONTROLLER_LIVE=1`) reads one endpoint's remote-control bounds. Not done: the backend's side is on a branch and not deployed, so against the real service pairing is refused and the connection is `refused`. `portos cloud link` opens the page in the default browser when stderr is a terminal and a desktop exists (`--no-browser` turns it off). `cloud/publication/update` (`portos cloud publish|unpublish <instance>`) sets `[cloud] publish` per instance, keeping the file's comments, and a running daemon applies it before replying; publication per route is not done. |
| M4 Installable Computer Use product | Tauri UI, service/runner, signed Windows MSI/macOS PKG, gated Linux packages; install→login→consent→connect→observe→act→observe, actual service/helper lifecycle, mocked installed-service CI and real GUI suite. No Hue UI dependency. `portos` on PATH from installers; standalone signed CLI archives (beta) with `portos service install`, one-shot commands and `portos update` (M07–M10, I16, I19–I20). **Docs:** install guides, computer-use permissions/privacy, use-with-AI-assistants, run-modes, troubleshooting, uninstall; docs-driven install E2E (test plan §8a) green on every advertised path. **Implemented (development):** `portos service install` for per-user services (§11a) and `portos update --from <dir>`, which verifies signed `release.json` metadata (expiry, no downgrade, archive SHA-256) and swaps the binary, keeping `portos.old` for rollback (release plan §3). `portos update check` and `portos update --url` read a release channel over HTTPS with the same checks. The Debian package and the macOS package (LaunchDaemon as `_portos`) are built unsigned; the per-user MSI (with the `portos-tray` launcher, on the user's `PATH`) is built and install-tested by the release workflow, the Homebrew and winget manifests are written and checked, and `portos update` leaves installer-owned binaries to their installer. Not done: the Tauri UI in either installer, the Windows system service (SCM; the per-user logon task is done), signing and notarization, and hosted update channels. |
| M5 Release 1 | Signed exact candidate promoted after all applicable core, computer-use, cloud, installation, run-mode, docs, concurrency, security, compatibility and rollback gates and release scenarios R01–R09, following the [release plan](release-plan.md) checklist (backend prerequisites in production first); product README and website clearly advertise supported platforms/capabilities; versioned docs and release notes published. |

**Release 1 acceptance:** a fresh supported desktop can be installed and linked from the UI; Port OS discovers the single computer endpoint; an authorized AI client obtains a visible screenshot, inspects a test application, clicks a button, types text, sends a key combination and verifies the resulting state. All supported baseline actions pass the contract suite. Local stop/lock/unlink prevents further remote action; reconnect never repeats a click. Native service and user helper are supervised independently. No dependency on Philips Hue or a real Hue bridge.

### Phase B — Release 2: Philips Hue

| Milestone | Work and acceptance gate |
|---|---|
| M6 Production Python runtime and multi-instance integration | Complete or harden managed pinned CPython, immutable locked environments, offline provisioning and restart, SDK, package catalog and isolated instance lifetimes. Validate route admission and multiple cloud endpoints with existing gateway; keep one installation device client. |
| M7 Philips Hue integration | Pair/discover bridges, map each light to canonical power/brightness/color interfaces, query/report state, local controls without cloud, optional publication. Vendor HTTP/discovery mocks and dedicated physical bridge smoke. Two configured bridges share environment but not state. Headless CLI flow (`portos hue pair`, `portos devices control … turn-off`) and `portos mcp` for Codex/Claude Code (M07–M08, M12). **Docs:** Philips Hue guide, headless/Raspberry Pi install, local MCP guide, plugin-authoring and SDK docs (internal or public per SDK decision). **Implemented (development):** `plugins/philips-hue` (Python, stdlib only) maps each light to power, brightness, color and color-temperature with canonical attributes, polls for outside changes, and maps bridge failures to typed errors (unreachable → `UNAVAILABLE`, rejected key → `DENIED`, hang-up after a command → `OUTCOME_UNKNOWN`). Native IDs come from the light's Zigbee unique ID. It is tested against a fake bridge (`tests/fixtures/hue-bridge`) in Python and through the `portos` binary, including two bridges as independent instances; see the [Hue guide](guides/philips-hue.md). Differences from this plan: pairing is `pair.py` piped into a new generic `portos secrets set`, not `portos hue pair`, and `portos doctor` reports a missing key; the instance config has only `bridge_host` (the key is the manifest-declared `application-key` secret, not a `secret://` reference in config); discovery (mDNS, `_hue._tcp.local`, opt-in by running `pair.py`) only finds the address to pair with, and the instance keeps a configured `bridge_host`; packaging waits for M6, so the guide installs from a checkout. A physical-bridge smoke test exists (`tests/python/test_philips_hue_physical.py`, opt-in through environment variables) but has not been run against a real bridge. Not done: publication. **Docs done:** the [Hue guide](guides/philips-hue.md) and a tested [plugin-authoring guide](guides/plugin-authoring.md); the local MCP setup is in the [CLI guide](guides/cli.md#use-from-an-ai-coding-tool-portos-mcp). A headless/Raspberry Pi install guide waits for Linux release archives (M4). |
| M8 Release 2 | Signed Desktop/Hue update and compatibility matrix; verify fresh install and Release 1 → Release 2 migration preserves computer endpoint, identity, credentials and consent, without silently expanding permissions. Regression of all Release 1 gates; Hue, Python and multi-route gates now mandatory for advertised targets. Standalone CLI archives GA, `.deb`/APT, winget and Homebrew channels for targets whose install tests pass (I16–I18, docs-driven §8a); release scenarios R01–R09; versioned docs and R1→R2 upgrade notes published. |

Packaging, permissions, snapshot/media validation and API compatibility work should start during M0, in parallel with M1. Initial proposed GUI release targets are Windows x64 and macOS arm64, subject to native tests and OS minimums; Linux amd64/arm64 daemon/headless builds remain part of the target architecture and CI, but Linux GUI or headless distribution is advertised only after its relevant gates. Additional architectures require equivalent evidence. If a backend cannot implement an operation safely, return typed unsupported/unavailable and do not claim parity. Full public Python release can follow the native-first slice, but keep fixture-driven test coverage for the common plugin contract from the beginning. The test plan defines phase-specific gates; no hardware gate for Phase B delays Phase A.

### Open decisions and blockers

1. Exact current existing device-client interface, provider authentication and gateway frames; multi-route admission and server mapping. Verify with `portos-api` source owners.
2. Where to place reusable Rust client and fixture packages: existing `portos-rust` versus extracting from Echo. Confirm actual repository state and avoid duplication.
3. Native redirect registration, key/credential storage per service account, precise DPoP enforcement and refresh behavior.
4. Canonical computer-use capability additions and platform operations; validate snapshot v1.0 end-to-end, device upload path, MCP image blocks, observation binding and any compatible schema extension before M2.
5. Pinned CPython build/wheel coverage, first supported OS versions, GUI implementation and signed distribution channels.
6. Threat model sign-off, worker isolation scope, update key custody, rollback and retention policy, staging tenant/fixture ownership.
7. Actual benchmark budgets and concurrency capacity, validated by test suite; proposed defaults are not measured results.

### References

[1] Port OS HTTP API: https://portoperatingsystem.com/api/ (rechecked; endpoint/route/message/simulator/OAuth references).  
[2] Port OS docs and capability index: https://portoperatingsystem.com/docs/index/  
[3] Port OS access rules and scopes: https://portoperatingsystem.com/docs/user-guides/how-to-set-up-access-rules-for-port-os/  
[4] Home Assistant core: https://contributors.home-assistant.io/architecture/core/ ; integration config entries: https://developers.home-assistant.io/docs/config_entries_index/  
[5] HashiCorp go-plugin: https://github.com/hashicorp/go-plugin  
[6] Codex App Server: https://developers.openai.com/codex/app-server  
[7] MCP Rust SDK: https://github.com/modelcontextprotocol/rust-sdk  
[8] Port OS GitHub organization: https://github.com/portpowered (organization listing rechecked; repositories identified); Echo: https://github.com/portpowered/portos-echo ; CLI: https://github.com/portpowered/portos-cli ; Android TV: https://github.com/portpowered/portos-android-tv ; UI Rust: https://github.com/portpowered/portos-ui-rust . Current detailed source access unavailable in this turn.  
[9] uv Python versions: https://docs.astral.sh/uv/concepts/python-versions/  
[10] OAuth native apps, DPoP, device authorization: https://www.rfc-editor.org/rfc/rfc8252 ; https://www.rfc-editor.org/rfc/rfc9449 ; https://www.rfc-editor.org/rfc/rfc8628  
[11] Windows service: https://docs.rs/windows-service/latest/windows_service/ ; interactive services: https://learn.microsoft.com/en-us/windows/win32/services/interactive-services  
[12] Apple ServiceManagement: https://developer.apple.com/documentation/servicemanagement/smappservice ; ScreenCaptureKit: https://developer.apple.com/documentation/screencapturekit  
[13] systemd service documentation: https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html  
[14] XDG RemoteDesktop portal: https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.RemoteDesktop.html  
[15] TUF secure updates: https://theupdateframework.io/  
[16] Port OS capability reference (snapshot, touch-input, application-launcher): https://portoperatingsystem.com/docs/reference/capabilities/ (rechecked in this revision).  
[17] OpenAI Computer Use API and driver reference: https://developers.openai.com/api/docs/guides/tools-computer-use ; https://developers.openai.com/api/docs/guides/tools-computer-use-sdk-drivers . These document the public computer action set, not a guaranteed complete Codex desktop-native tool contract.  

The linked precedent docs are design references; exact upstream versions and contract details must be pinned during implementation. No product code, installers, tests or cloud deployments have been implemented by this planning document.
