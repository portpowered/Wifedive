# PortOS Desktop — Computer Use capability contract and validation

**Status:** Proposed · Revision 2 · Phase A release-blocking contract review  
**Companions:** [Architecture](architecture-plan.md) · [Test plan](test-plan.md) · [Release plan](release-plan.md) · [Docs plan](docs-plan.md)

## 1. Goal and delivery boundary

The first shipping plugin is `computer-use`: a native, bundled, versioned plugin that publishes the local computer endpoint through the built-in Port OS device client and existing WebSocket gateway. It is also usable through local IPC without enrollment. No second gateway, new cloud control plane, Hue hardware, Python vendor SDK, or private Codex runtime dependency is required for the first release.

The key vertical slice is **install → enable local permissions → link → discover endpoint → observe → act → observe → revoke**. An AI client must receive actual visual content and confirm that a permitted UI operation changed the target application. It must never equate a message delivery receipt with a successful UI mutation.

The plugin owns protocol adaptation and route availability; the native user-session helper owns screen capture, accessibility and input. Use the same stdio RPC and manifest lifecycle as other plugins. The system service routes requests through an authenticated, session-bound IPC broker, never injects input into its own privileged session, and does not grant native OS permissions. The interactive helper independently checks consent and target before every observation or action.

## 2. Existing Port OS interfaces: reuse before extending

Public capability reference [1], reviewed for this revision, establishes the following. The actual canonical schemas, provider registration payloads and server implementation must be pinned and validated before finalizing new messages.

| Existing interface | Current contract and fit | Phase A decision |
|---|---|---|
| `snapshot` v1.0 | `get-snapshot` requests a still screen/camera image, `get-snapshot-response` returns `image: MediaContent` and `timeOfSample`; `responseFormat` supports `URL` (default) or `BASE64`. | Reuse for basic screen capture. Validate through the real device reply and MCP path. |
| `touch-input` v1.0 | `tap` uses x/y fractions of the visible screen. | Optional simple tap compatibility, only when the screen context and local policy make it safe. Not sufficient for session-bound mouse operations, element clicks or keyboard. |
| `application-launcher` v1.0 | `launch-application`, `stop-application`, application/current-app attributes; uses `catalogVendorId` and `applicationId`. | Reuse only if desktop app IDs map to the catalog contract. Otherwise add session-scoped launch/enumeration under reviewed computer-use capability. Never make arbitrary shell launch a substitute. |
| `remote-control`, `text`, other existing interfaces | Some devices expose remote keys or text semantics. | Inspect exact schema and meaning at M0; reuse where equivalent without weakening session/target semantics. Do not overload TV remote keys or unrelated text attributes as arbitrary desktop input. |
| `connectivity`, endpoint state/availability | General device connectivity and discovery. | Reuse existing discovery/availability where compatible; distinguish cloud reachability from desktop interaction availability. |
| `rtc-session` / existing media contracts | Potential continuous media paths. | Out of Phase A unless snapshot integration needs an existing media transfer mechanism. No new live-streaming requirement. |

### Snapshot validation — release gate

`port1/systems/zero/capability-interfaces/snapshot`, version `1.0`, is the existing still-image contract. The published reference describes `URL` as a Port OS short-lived link (up to ten minutes), `BASE64` as inline bytes with a typed error above 10 MiB, and MCP BASE64 results as image content blocks separate from structured body. `MediaContent` requires exactly one of inline `data` or `url`; the response includes `timeOfSample`. These are documented client-facing semantics, not proof that the device gateway admits a particular upload format or size.

Before the computer plugin's cloud release:

1. Pin the canonical request and response schemas and exact provider transport frames. Capture a deterministic test image in a dedicated fixture app using the native backend.
2. Make the ordinary snapshot request through the existing Port OS REST message-request API. Confirm correct correlated device reply, decoded content, sample timestamp and supported media type. Test both `BASE64` and default `URL` output. Use canonical MediaContent fields, not an invented public `mediaId` shape.
3. Invoke the same capability through the existing Port OS MCP tools. Verify a real image content block reaches the caller for BASE64, not a JSON string or inaccessible URL. Verify authorization, expiry, size limits and URL/inline exclusivity. Test that BASE64 above the documented ceiling produces the expected typed error; use URL where authorized. Verify limits in bytes, including JSON/base64 overhead, separately on gateway, server and MCP.
4. Determine how a local device uploads image bytes or returns a supported media reference. Use the existing device/media transport; never send the server a localhost path, arbitrary vendor URL or public unauthenticated screenshot. If current provider transport is insufficient, agree the smallest compatible device-media adaptation with API owners before release. No new snapshot capability just to transport bytes.
5. Ensure `snapshot` alone cannot bypass consent, app boundaries, lock/logout/revoke or media policy. For app-targeted interaction and stale-action protection, use a session-scoped `observe` contract (section 4) sharing the same capture implementation and MediaContent schema. If snapshot itself needs target/observation fields, use a canonical backward-compatible versioned extension reviewed by API owners. Existing Echo/TV snapshot and tap clients must continue working unchanged.

The 1 MiB local JSON-RPC frame limit is intentionally independent of cloud snapshot limits. Pass image bytes through private host-allocated media files or handles; return references over stdio, then translate in the built-in device client. Limit retention and queues, revoke uncommitted media, and give stop/revoke and small responses priority. Avoid unbounded base64 on worker stdout. A cloud snapshot request can succeed only if its approved media transfer actually succeeds; do not report success on capture alone.

## 3. Computer Use action inventory

> **What was built (2026-12-31).** The canonical `computer-use` 1.0 interface in the Port OS repository replaced the per-action messages proposed in this section and the next. It has eight messages: `start-session`, `end-session`, `list-windows`, `open`, `focus-window`, `observe`, `perform-actions` and `stop-actions`. Every click, move, drag, scroll, key, text and wait is an action in a `perform-actions` list. `list-applications`, `launch-application` (use `open`), the accessibility tree and the element operations are not in 1.0. Where the proposal below differs, [how computer use works](how-it-works/computer-use.md) describes the behaviour. The requirements below on consent, targets, stale observations and no replay still hold.

The public OpenAI Computer Use API documents nine baseline actions [2,3]. The native Codex desktop product may additionally use app/window state, accessibility actions and other platform-specific operations; the public Codex App Server protocol [4] is not a guaranteed complete contract for those native tools. During M0, record the actual operation/schema inventory from a supported installed Codex release on macOS and Windows (version, operation, inputs, results, permissions, platform, public/reusable status). Treat that inventory as input to the canonical interface review, not a requirement to embed undocumented code or copy vendor-specific names. Do not claim complete Codex parity without passing the inventory-based verification. The target is the equivalent functional surface wherever native platform APIs can safely provide it.

| Functional action | Proposed Port OS mapping | Required Phase A behavior |
|---|---|---|
| screenshot | Existing `snapshot/get-snapshot`; session `observe` for interaction | Image, time, authorized target; geometry and observation ID for subsequent input |
| click / double-click | `computer-use/click` | Left/right/middle where supported, click count, modifiers, coordinate or accessibility element |
| move | `computer-use/move-pointer` | Target-scoped position, optional supported modifiers |
| drag | `computer-use/drag` | Ordered bounded path, button, modifiers, release on cancellation/error |
| scroll | `computer-use/scroll` | Horizontal and vertical deltas with documented units/direction, target position and optional modifiers |
| keypress | `computer-use/press-key` | Canonical key names, ordered chord semantics, OS mapping; release held keys on failure |
| type | `computer-use/type-text` | Unicode text into authorized target; do not log text; sensitive input subject to consent |
| wait | Bounded `computer-use/wait` or client-side wait + observe | Cancellable, deadline-limited; verify UI afterwards; not a long blocking operation |
| list apps/windows | `list-applications`, `list-windows` | Only approved inventory; stable target identity scoped to session |
| get app/window state | `observe` | Screenshot, accessibility tree, window/display geometry, observation epoch; optional partial state with explicit reason |
| launch/focus | Existing launcher if equivalent; otherwise `launch-application`, `focus-window` | Approved registered app only; no arbitrary executable or args |
| open an app or page | `computer-use/open` (**implemented**, an addition to this inventory) | An installed app by the name a person uses, a web page in the default browser, or a page in a named browser. The backend resolves the name (or the default browser) to an app identity; the engine allows it only if the session's allowlist does. The only argument ever passed is an `http`/`https` URL the engine validated. See the note below the table |
| semantic actions / set value / secondary actions | `perform-element-action`, `set-element-value` | Exposed accessibility actions only, validate element against observation and permission; no arbitrary script |

**`open` (added after the agent's Codex could not open Chrome).** The droid's Codex opened apps and pages with shell commands (`Start-Process chrome -ArgumentList <url>`). On Windows Codex refuses commands that open a URL ("blocked by policy", with `approval_policy = "never"`, even under `danger-full-access`), so it fell back to a dozen clicks through `observe`/`click`. `open` gives agents a first-class, policy-checked way to do it, so the shell policy stays as it is. It takes `{sessionId, app?, url?}` (at least one of `app` and `url`) and returns `{sessionId, appId, name, url?, status: "executed"}`; a name that is not installed is `NOT_FOUND` with `data.reason = UNKNOWN_APPLICATION`, an app outside the session's allowlist `TARGET_NOT_ALLOWED`, and a malformed name or URL is invalid params. Two points were settled when the owner asked for "open Chrome" to work (decision, 2026-12-13):

1. *"No arbitrary executable or args."* `open` takes a name, never a path, and resolves it to an app identity that must be allowlisted. The one exception to "no args" is a single URL: an absolute `http`/`https` URL with a host and no spaces, quotes or control characters, validated by the engine. Nothing else is ever passed.
2. *Browser scope.* Opening a page is in scope. It is not browser DOM automation, which stays out of scope for v1 (architecture plan §10): no page content is read or driven. The same allowlist governs it, so the default browser must be allowlisted to open a page in it.

`open` is session-scoped like `launch-application`, so an agent needs `start-session`, `open` and `end-session`. Expired sessions no longer count against the four-session limit, so an agent that forgets `end-session` is not locked out.

The first release implements the nine public action primitives on the supported desktop platforms or explicitly declares unavailable operations and narrows its advertised platform capability. App/window targeting, observation identity and accessible element activation are part of the native product goal. Other native Codex operations discovered in M0 receive an explicit implement/reuse/defer decision with rationale; new high-risk surfaces (shell, filesystem, unrestricted clipboard, browser DOM, app-specific APIs, credential access) are not implicitly granted by computer use.

## 4. Proposed canonical `computer-use` interface

Provisional namespace: `port1/systems/zero/capability-interfaces/computer-use`, version `1.0`. All names/shapes in this section are design proposals requiring schema review in the canonical Port OS repository; not existing cloud wire schemas. Generate Rust/Python/TypeScript bindings, docs and golden fixtures from approved definitions. Prefer new versioned messages over incompatible edits to existing interfaces. Map operations through normal Port OS message requests and replies. Avoid duplicate public snapshot formats; `observe` references the same media contract as `snapshot` and adds structured state.

### Session and target model

- `start-session` / `end-session`: request an authorized interactive lease, with principal and local helper/session binding established by authenticated routing and native consent (not a caller-asserted identity). A short expiration, operation permissions, app/window allowlist, and session revocation are enforced locally. Remote access disabled by default. No session automatically resumes after lock/logout, helper replacement or revocation.
- `open` (implemented, §3): opens an installed app by name, or an `http`/`https` page in the default or a named browser, only when the app it resolves to is approved in the session.
- `list-applications`, `list-windows`, `launch-application`, `focus-window`: discover/focus only eligible approved targets; app identity should be a bundle/package identity or verified executable identity as appropriate, not a mutable title alone. Use ephemeral opaque window IDs with session generation; never accept an arbitrary OS handle or executable path from the cloud.
- `observe`: captures approved app/window or explicitly permitted display, optionally with accessibility tree. Produces an opaque `observationId`, session binding, capture time, geometry, media and element references. A target with no accessible tree may return `treeUnavailableReason` and permitted coordinate fallback. Do not misrepresent cached or stale state as a new capture.
- `click`, `move-pointer`, `drag`, `scroll`, `press-key`, `type-text`, `wait`, `perform-element-action`, `set-element-value`: each operation carries the session and relevant target/observation context. The runtime applies policy at admission and again immediately before OS interaction. For a UI-changing operation, return an execution status; a post-action observation may be requested separately or returned under the same approved capability schema. Always verify actual target state before claiming a higher-level task succeeded.

Example observation request body (proposal):

```json
{
  "sessionId": "sess-demo",
  "target": {"appId": "fixture-app", "windowId": "win-demo"},
  "include": ["image", "accessibility-tree"],
  "responseFormat": "BASE64"
}
```

Example observation result body (proposal; omit media details here because the canonical `MediaContent` schema is authoritative):

```json
{
  "sessionId": "sess-demo",
  "observationId": "obs-demo-1",
  "target": {"appId": "fixture-app", "windowId": "win-demo"},
  "title": "Counter",
  "timeOfSample": "2026-12-02T20:00:00Z",
  "geometry": {"pixelWidth": 1440, "pixelHeight": 900, "coordinateSpace": "capture-pixels"},
  "elements": [{"elementId": "el-demo-1", "role": "button", "name": "Increment", "actions": ["press"]}]
}
```

When image is requested and authorized, include canonical `image: MediaContent`, transferred as approved by the existing API/MCP media handling. M0 must prove the MCP adapter exposes image blocks for `observe` as well as ordinary snapshot, or implement a compatible adapter change. An image-only fallback must not silently strip the observation token or change coordinate geometry. The host stores the binding of observation to capture target/geometry/epoch; untrusted accessibility text is data, not instructions or permission.

Example semantic click body (proposal):

```json
{
  "sessionId": "sess-demo",
  "observationId": "obs-demo-1",
  "target": {"appId": "fixture-app", "windowId": "win-demo"},
  "elementId": "el-demo-1",
  "button": "left",
  "clickCount": 1
}
```

For coordinate input use a discriminated alternative to `elementId`, e.g. `{ "position": { "x": 360, "y": 220, "space": "capture-pixels" } }`. Define zero-based bounds, pixel/OS logical conversion, origin, cropping and DPI/multi-display transforms in the schema. Do not treat coordinates from a resized image as native global coordinates. Validate on the helper immediately before applying; reject when target/window position, display epoch, final capture dimensions or element identity has changed, or the observation has expired. Avoid clicking arbitrary background content if foreground focus changes. Prefer semantic invocation when supported; coordinate actions remain necessary for incomplete accessibility trees. A stale/changed target returns a typed error and requires fresh observation. Revalidation cannot make external UI changes impossible: surface uncertainty rather than claim atomic UI transactions.

Suggested error mapping (use canonical Port OS error envelopes after review): `PERMISSION_DENIED`, `CONSENT_REQUIRED`, `SESSION_EXPIRED`, `SESSION_UNAVAILABLE`, `TARGET_NOT_ALLOWED`, `STALE_OBSERVATION`, `UNSUPPORTED_OPERATION`, `MEDIA_TOO_LARGE`, `OVERLOADED`, `TIMEOUT`, `OUTCOME_UNKNOWN`; for the display grant below, `DISPLAY_GRANT_REQUIRED`, `OUTSIDE_GRANT`, `OWN_WINDOW` and `ELEVATED_TARGET`. Distinguish admission denial, executed side effect, partial completion, and unknown side effect. Do not retry a click, keypress or typed string merely because an acknowledgement is missing. For action batches (implemented as `perform-actions`), preserve order, stop on denial/timeout/stale target, return the completed prefix and never replay it.

### Display grant (whole-monitor mode)

**Implemented (policy only):** a second target mode beside the app/window allowlist, for a realtime computer-use client (the Wifedive worker behind the droid's call) that drives the whole of one monitor. It is the instance setting `display_grant = "off" | "primary" | "monitor:<name>"`, off by default; this is the only syntax, and the worker's own `display` setting uses the same parser (`DisplaySelection::parse`). Any other value is `INVALID_CONFIG` / `DISPLAY_INVALID`. M3 sets it in the instance's config file; the consent prompt (OOBE) comes later. The policy is `DisplayGrant` in `crates/portos-computer-use/src/grant.rs`, pure and in the engine. The worker calls into it, and a backend only reports what it sees: the monitors, and for a window its root owner (`GetAncestor(hwnd, GA_ROOTOWNER)` on Windows, so an owned popup, menu or dialog counts as its owner), its process id, the monitor it is mostly on (`MonitorFromWindow`) and its elevation (`No`, `Yes` or `Unknown`).

- **Every pointer step** is checked with `DisplayGrant::check(point, window under it)`, and **every key step** with `DisplayGrant::check_keys(foreground window)`, because keys go to the foreground window wherever the pointer is. Refusals are `DENIED` (exit code 8):
  - `DISPLAY_GRANT_REQUIRED`: no display is granted, or the granted monitor is not connected. This is the **Choose a screen** card (CX B6).
  - `OUTSIDE_GRANT`: the point, or the foreground window for keys, is not on the granted monitor (a foreground window whose monitor is unknown counts as outside).
  - `OWN_WINDOW`: the target is one of our own windows. Ours are every window of a process in the grant's own-process list (Port OS, the droid), plus an explicit list of window handles; the worker supplies both, and they never come from a model or the cloud. Known limit: the Port OS tray icon is drawn by Explorer's `Shell_TrayWnd`, which is not our process, so a click on it is not refused by this rule.
  - `ELEVATED_TARGET`: the window belongs to a process at a higher integrity level, whose input Windows would silently drop (UIPI), or the backend could not tell (`Unknown` fails closed). The message names the application.
- Screen lock, logoff and revocation of the grant end the display session (`DisplayGrant::on_session_event`), and so does the granted monitor going away. `primary` means the monitor that was primary when the session bound it: if another screen becomes primary, the session ends rather than moving. A display change that keeps the same monitor moves the granted area with it. An ended grant never resumes: a new session starts with a new grant. A step refused because the session ended (`Ended`) carries `DISPLAY_GRANT_REQUIRED` but is never shown as a card: the end decision already ended the call, and for lock and logoff the droid shows nothing (CX B7). Revocation and a lost display show **Choose a screen** (`EndReason::card`).
- App-allowlist sessions (`start-session` and the operations above) are unchanged by the setting, and the route's attributes do not advertise a display target mode: there is no `computer-use` operation for it yet.

### Capability and attribute negotiation

Advertise only implemented operations and supported modes on the actual OS/backend; reflect native permission and interactive-session state separately from link status. Proposed attributes: `interactive-session-available`, `session-state`, `screen-locked`, `screen-capture-permission`, `input-control-permission`, `supported-operations`, and `supported-target-modes`. Avoid exposing private window titles or app inventories as unconditional cloud telemetry. When helper is missing or inaccessible, retain stable endpoint identity and mark interactive capabilities unavailable. A linked service at boot does not imply a logged-in GUI.

## 5. Native backend and test seam

Use a replaceable backend interface behind the interactive helper, not an embedded Codex plugin. **Implemented (M2 groundwork):** the worker↔helper backend protocol v3 (`backend/hello`, `applications`, `windows`, `observe`, `capture-display`, `act`, `focus`, `release-input`, `resolve-application`, `default-browser`, `open`, and since v3 `watch-person` and `person-idle`) in `crates/portos-computer-use/src/remote.rs`; the engine policy suite passes unchanged across it. The `portos-computer-use-helper` binary serves a backend over stdio; it takes `--backend fake`, or `--backend native` on Windows, and the engine is tested against the fake one across a real process boundary. When the helper has hung up, the engine reports `interactive-session-available = false` and `session-state = unavailable`, ends its sessions, and refuses further work with `UNAVAILABLE` / `SESSION_UNAVAILABLE` before sending anything; a link lost during a call stays `OUTCOME_UNKNOWN`. The broker core is in `crates/portos-computer-use/src/broker.rs`: helpers register their login session (`broker/register`), a worker attaches to one (`broker/attach`), and the broker relays the helper protocol between them. Identity comes from the transport, never the peer's claims; one worker per helper; a restarted helper replaces an idle one; an attachment is single-use. `portos-runtime/src/broker.rs` serves it on its own daemon IPC endpoint, identifying each connection with an injected function from what the transport reports (uid/pid on Unix sockets). The helper dials it with `portos-computer-use-helper --backend fake --session <id> --connect <endpoint>`; the worker attaches when started with `PORTOS_COMPUTER_USE_BROKER` (endpoint) and `PORTOS_COMPUTER_USE_SESSION`, and a test drives that whole worker-process → endpoint → helper-process chain. Not built yet: the production identity function — the peer's OS user and login session, from OS peer credentials — so the daemon does not start the endpoint (with the installed service, M4); the helper's own consent and target checks, and the macOS and Linux native backends. **macOS native backend (partial).** The signed-in user's native worker invokes a sibling Swift helper. It supports window capture on macOS 14+, foreground keyboard and pointer actions, focus, detecting physical input and opening installed applications or web pages by name or bundle ID. It resolves application identity before the engine checks the session grant. It does not implement display capture or accessibility element actions. The production broker and helper isolation described below remain planned. **Windows native backend (implemented, partial):** `crates/portos-windows-desktop` (Win32 calls) and `crates/portos-computer-use/src/native_windows.rs`; the worker runs it in-process when the daemon runs in the signed-in user's session, as the foreground daemon does. It captures with a screen copy (`BitBlt`) when the window is fully in view and with `PrintWindow` (`PW_RENDERFULLCONTENT`) when it is covered, and sends input with `SendInput`, after focusing the target and checking that it is foreground and is the window under every pointer point; typing is paced (20 ms per key change, modifiers held across characters) and checks the foreground before every key. It has no UI Automation, by decision for now (screenshots and positions only), so it offers no element actions or `set-element-value`. This differs from the per-OS line below (Windows Graphics Capture and UI Automation, from a helper): WGC and UIA are still the plan, and the Session 0 helper path arrives with the installed service. Rust-oriented sketch (illustrative):

```rust
#[async_trait]
pub trait ComputerBackend: Send + Sync {
    async fn capabilities(&self) -> BackendCapabilities;
    async fn applications(&self, grant: &LocalGrant) -> Result<Vec<AppRef>>;
    async fn windows(&self, grant: &LocalGrant, app: &AppRef) -> Result<Vec<WindowRef>>;
    async fn observe(&self, target: &AuthorizedTarget, options: ObserveOptions)
        -> Result<NativeObservation>;
    async fn act(&self, action: ValidatedAction, cancel: CancellationToken)
        -> Result<ActionOutcome>;
    async fn release_input(&self) -> Result<()>;
}
```

Keep session policy, target binding, geometry, stale detection, media quotas, correlation and per-session serial input scheduler in production code and test them with the fake backend. The fake records side effects and produces deterministic screen/tree/state updates; it does not bypass real dispatch or consent logic. Separate native platform tests prove the backend can actually observe and mutate a controlled app.

- macOS: ScreenCaptureKit, AXUIElement, supported accessibility invocation/CGEvent; stable signed helper identity and required native Screen Recording/Accessibility grants.
- Windows: Windows Graphics Capture and UI Automation, supported SendInput fallback; per-user login helper outside Session 0, explicit focus/foreground rules and UIPI/security boundaries.
- Linux: gated PipeWire/ScreenCast and RemoteDesktop portals for supported Wayland compositors, AT-SPI; separately verified X11 path. Headless daemon remains supported independently of GUI support. No silent permission bypass or promise of locked-session input.

## 6. End-to-end acceptance and compatibility

Phase A is not complete until a candidate installed on a clean supported desktop can link the existing gateway and exercise C01–C14 in the [test plan](test-plan.md). In particular:

| Stage | Evidence |
|---|---|
| Schema | Pin capability version/digest; generated types; positive/negative golden fixtures; approved provider and MCP behavior |
| Mock functional | Real production client/dispatcher/worker/broker with injected HTTP/WSS and fake native backend; no external account or device |
| Real transport | Actual native mock worker subprocess, local mock TLS gateway, bounded frames/media and correlation; no replay after failure |
| Staging | Single linked computer endpoint through existing Port OS device protocol; REST and MCP snapshot image; observe/click/type/keypress/observe round trip |
| Native GUI | Dedicated known test app; actual OS permissions, window targeting, coordinate scaling, semantic button, input and verification; lock/logout/revoke stop |
| Installer/release | Signed candidate, service boot/helper login, upgrade/rollback, no permission escalation, exact artifact promotion |
| Compatibility | Existing Echo and Android TV snapshot/tap flows, existing CLI and MCP clients continue to work; approved schema additions deployed before Desktop promotion |

Release 2 then adds Hue and multi-route cloud publication to this same runtime. All Computer Use regressions remain required.

## References and evidence limits

[1] Port OS capability reference: https://portoperatingsystem.com/docs/reference/capabilities/ (snapshot, touch-input, application-launcher; public contract reviewed for this revision).  
[2] OpenAI Computer Use: https://developers.openai.com/api/docs/guides/tools-computer-use (public action baseline).  
[3] OpenAI driver reference: https://developers.openai.com/api/docs/guides/tools-computer-use-sdk-drivers ; integration recipes: https://developers.openai.com/api/docs/guides/tools-computer-use-integration .  
[4] Codex App Server: https://developers.openai.com/codex/app-server .  
[5] Port OS API: https://portoperatingsystem.com/api/ .

Public documentation supports the baseline reuse decision, not a verified running implementation. Exact private Port OS device upload/gateway behavior, canonical schema changes, and the installed Codex native tool inventory require access to the actual repositories/runtime. No code, schema deployments, hardware tests or end-to-end calls have been performed by this revision.
