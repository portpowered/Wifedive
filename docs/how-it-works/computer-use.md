# How computer use works

The computer-use plugin lets a program look at application windows on this computer and send them input: the CLI, an app embedding Port OS, a local MCP client, or Port OS Cloud. This page explains the rules it follows. The messages are listed under [policy in the CLI guide](../guides/cli.md#policy), the settings in the [configuration reference](../reference/config.md#computer-use-plugin-settings-config), and the errors under [computer use in the error reference](../reference/errors.md#computer-use).

> **Status (development builds).** The `native` backend sees and controls real windows on Windows, macOS and Linux under X11: it lists them, captures them, and sends pointer and keyboard input. No backend reads the accessibility tree. The deterministic `fake` backend (a fixture app with a counter button and a text field) runs everywhere, and the rules below are tested against it, both in the worker and across the helper protocol. The Linux backend is also tested against a private X server; the Windows and macOS backends need a real desktop.

## The pieces

```text
  caller: CLI, app, local MCP client, Port OS Cloud
     |  message to the "computer" route
     v
  runtime: the route's lane, then policy ([desktop], [mcp], [cloud])
     |  plugin protocol (stdio)
     v
  computer-use worker: the engine (sessions, allowlist, observations, input lock)
     |
     +-- native or fake backend, in the worker                 <- what runs today
     |
     +-- helper protocol -> broker (daemon) -> helper in the user's login session -> backend
                                                              <- built and tested, not started by the daemon
```

Policy lives in the engine. A backend only lists applications and windows, captures, and applies input it is given; it never decides what is allowed.

## Consent

Choose [Computer access](../guides/agent-avatar.md#grok-voice) in Droid settings
or grant access with [`portos agent computer-access`](../guides/cli.md#commands).
The app picker requires explicit confirmation. These settings govern each request.

- `[desktop] enabled` (default `true`) is the master switch. When it is `false`, every request to a desktop plugin is refused, local ones included.
- The instance's `allowed_apps` lists the applications sessions may observe and control. With an empty list, every session is refused with [`CONSENT_REQUIRED`](../reference/errors.md#consent_required). `["*"]` allows every application.
- `allow_display_capture` (default off) allows whole-display snapshots.
- `[mcp] allow_computer_use` (default off) offers computer use to local MCP clients.
- Port OS Cloud needs three more settings; see [remote use](#remote-use).

Windows and X11 have no per-application permission for screen capture or input: the native backend can reach whatever the signed-in user's desktop shows, which is why `allowed_apps` matters. It reports both permissions as granted, as the fake does. On macOS, grant Screen Recording and Accessibility in System Settings. The app can open the relevant panes and show the verified helper in Finder. A visible indicator while a session is active, a local stop control, and ending sessions when the screen locks are planned, not built.

The Mac helper checks that its original worker is still running just before sending
new input or activating an app. Accessibility hit tests have a half-second timeout.
A delayed result cannot start a new input event after the helper's two-second
deadline. Cleanup still attempts every key and button release.

## Sessions

A local MCP client can only act in sessions started through MCP on the same
worker and route. Removing MCP access ends those sessions and stops pending
input. A separate CLI or cloud session normally keeps running. Replacing the worker,
for example after changing the app list, ends all its sessions and releases
held input. A revoked session cannot return a pending observation.

The worker reserves one of its four request slots for stopping input or
ending sessions, so a busy desktop can still be stopped. On revocation the
daemon first tries to end the session sending input. If the worker cannot
confirm an end, the daemon asks that worker to shut down and terminates it
if necessary. Other sessions on that worker can be interrupted. The daemon
reports an unconfirmed stop as [`OUTCOME_UNKNOWN`](../reference/errors.md#outcome_unknown)
on the next explicit configuration apply, even if the file watcher noticed
the change first. The access change can already be in effect. Check the
active grant and whether any keys or mouse buttons remain down before
resuming work. The same checks apply when replacing the app list, disabling or
removing the instance, or restarting its worker.

An expired session immediately loses its authority to send input. The daemon
keeps up to four cleanup records per worker until it confirms release. If all
slots have records, a new session first clears expired ones. A worker that
disappears with outstanding sessions also leaves the outcome unconfirmed.
Ending a session waits for any dispatched app launch, focus change or input
release to finish, even if the requesting client disconnected.

`start-session` opens a session. It may name some of the instance's `allowed_apps`, never others ([`TARGET_NOT_ALLOWED`](../reference/errors.md#target_not_allowed)). It lasts `session_ttl_seconds` (300 by default); a request may ask for less time, not more. At most four sessions are open at once. A session handles one message at a time.

`end-session` ends a session: a list of actions that is running stops, and held keys and buttons are let go before it answers. The same happens when the session's time is up. Sessions exist only in the worker's memory: an expired session, a restarted worker or a lost helper ends them, and nothing resumes. The next message gets [`SESSION_EXPIRED`](../reference/errors.md#session_expired).

## Observe, act, observe

1. `list-windows` shows the windows of the session's allowed applications, the one in front first: `windowId`, `appId`, `appName` and `title`.
2. `observe` captures one window: its `windowId`, or with none the allowed window in front. The answer's `observation` has an `observationId`, the `window`, the `image`, its size (`pixelWidth`, `pixelHeight`), the capture time and when it expires. The engine remembers which window it was, the window's geometry epoch, the size and when it was taken. It keeps the newest 16 observations per session.
3. `perform-actions` does a list of `actions` in the window of an `observationId`. Positions are pixels in that picture. This is the only way to send input.
4. `"outcome": "COMPLETED"` means every input was applied, not that the application did what you wanted. Observe again to see what changed.
5. A list can observe for you: with `"observeAfter": {}` (or `{"settleMs": ...}`) its answer also has `observation`, for the same window once it stops changing. Port OS captures it 80 ms after the last action and every 80 ms after that until two captures in a row are the same, or `settleMs` (default 1500, at most 5000) has passed, and then sends the last one. That saves an agent a round trip per step. A bad option is refused before any input. If the capture fails, the answer comes without `observation`, and still says what was done.

`focus-window` takes a `windowId` of an allowed application and brings that window to the front.

## The actions

A list has 1 to 50 actions and may take up to 15 seconds by its own timings (`maxBatchActions` and `maxBatchDuration` in the interface's configuration). It is checked whole first: one bad action refuses the list with [`ACTION_INVALID`](../reference/errors.md#action_invalid), and nothing is sent.

| `type` | Fields | What it does |
|---|---|---|
| `MOVE` | `position`, `durationMs` | Moves the pointer, over `durationMs` when given. |
| `CLICK` | `position`, `button`, `count` 1–3, `holdMs`, `modifiers` | Clicks at `position`, or where the pointer is. With `holdMs` the last press is held that long. |
| `BUTTON_DOWN`, `BUTTON_UP` | `button` | Presses a button where the pointer is and leaves it down, or lets it go. |
| `DRAG` | `path` of 2–64 positions, `button`, `durationMs`, `modifiers` | Presses at the first position, follows the path and lets go at the last. Without `durationMs`, at about the speed of a hand. |
| `SCROLL` | `position`, `deltaX`, `deltaY` (notches, up to 100), `modifiers` | Positive is right and down. |
| `KEY_PRESS` | `key`, `modifiers`, `count` 1–50, `holdMs` | Presses and lets go of a key. |
| `KEY_DOWN`, `KEY_UP` | `key` | Presses a key and leaves it down, or lets it go. |
| `TYPE_TEXT` | `text`, up to 10,000 characters | Types Unicode text. |
| `WAIT` | `durationMs` | Pauses. |

`button` is `LEFT` (the default), `RIGHT` or `MIDDLE`. `modifiers` are `CONTROL`, `SHIFT`, `ALT` and `META` (the Windows or Command key). `key` is a W3C key value, such as `a`, `Enter`, `Tab`, `ArrowLeft`, `F5` or a space. Any one hold, move or pause is at most 10 seconds.

**Held input.** Whatever a list leaves down is let go when it ends. With `keepHeldMs` (at most 10000) it stays down that long after a list that ran to its end, so the next list can go on with it, for example to look halfway through a drag. A list without `keepHeldMs` lets go of it at its end, and a list from another session at its start. `heldButtons` and `heldKeys` in the answer say what is still down.

**How a list ends.** The answer has `outcome` and `completedActions`, how many actions were done for certain:

- `COMPLETED`: all of them.
- `STOPPED`: it ended early, and the action it ended in had no effect on the application.
- `UNKNOWN`: it ended early, and that action may have taken effect, in part or whole. Look before you repeat it.

`stopReason` says why it ended early:

- `STALE_OBSERVATION`: the window moved, changed size or closed, or another window covers the position.
- `USER_ACTIVE`: the person used their own mouse or keyboard.
- `STOP_REQUESTED`: somebody sent `stop-actions`.
- `SESSION_ENDED`: the session ended or expired.
- `PERMISSION_DENIED`: the system refused the input.
- `FAILED`: the backend failed or took too long.

**Stopping.** `stop-actions` ends the session's running list and answers once nothing is held. It and `end-session` go past the queue of messages to the computer. While a session is open, Port OS also watches for the person's own mouse and keyboard, and only for when they were last used. Injected input does not count, and on Windows and Linux neither does pointer motion under 8 pixels. When the person acts, a running list stops. A new one waits up to 3 seconds for them to be still for 1.5 seconds, then gives up with `USER_ACTIVE`. If the watch cannot start, lists run without it.

While a button is down, the window may move with the pointer, so positions stay those of the observed picture.

Session IDs (`s` and six hex digits) and observation IDs (`o1`, `o2`, ... in each session) are short, since an agent writes them in every message.

## Opening applications and pages

`open` is for "open Chrome" and "open YouTube in Chrome": it needs no observation. Its body has the session's `sessionId` and:

- `app`: an application's name as a person would say it (`chrome`, `Google Chrome`, `notepad.exe`). It is a name, never a path or a command line: path separators, quotes, shell characters and a leading `-` are refused, and it is at most 64 characters.
- `url`: an absolute `http://` or `https://` address with a host, at most 2048 characters, with spaces and quotes percent-encoded. No other kind of link (`file:`, `javascript:`, `ms-settings:`) is opened. Without `app` it opens in the default browser.

At least one is required. The backend reports which installed application the name means, or the default browser, and the engine allows it only if the session allows that application's ID: opening Chrome needs `chrome.exe` in `allowed_apps`, also for a page in the default browser when Chrome is it. An application that is not installed is [`UNKNOWN_APPLICATION`](../reference/errors.md#unknown_application). The URL is the only thing passed to the application. The answer names the application (`appId`, `appName`): it was started, which is not yet a window to observe.

## The Windows backend

With `backend = "native"` on Windows, the worker controls the desktop of the user who started the daemon. A daemon you start yourself (`portos daemon`, or the per-user logon task from `portos service install`) runs in your desktop session, so this works without the helper.

- **Applications and windows.** An application is a running program with a visible, titled top-level window; its ID is the executable's file name in lower case, such as `notepad.exe`. This is not a verified identity yet: any program with that file name matches. A Microsoft Store app's window is shown by `ApplicationFrameHost.exe` but takes the app's own file name, such as `calculatorapp.exe`; while it is minimized or suspended it may list as `applicationframehost.exe` instead. Window IDs are opaque and stop working when the window closes.
- **Capture.** `observe` captures the window without its invisible resize borders. When the whole window is in view it is copied from the screen, which is always current; when another window covers part of it, Port OS asks the window to draw itself instead, which works while covered but can show an older frame for some programs (the Windows 11 Notepad, for example). Port OS fits the image within 1280×800 and tries JPEG quality 80, then 60 and 40 until the base64 image fits the 512 KiB inline limit. If all three are too large, it halves both dimensions and repeats. A program unaware of display scaling is captured at its own size. Input positions refer to the final JPEG pixels. If a later observation of the window has different dimensions, Port OS rejects input based on the older size with `STALE_OBSERVATION`. A minimized window cannot be observed: `focus-window` restores it.
- **Geometry epoch.** Moving or resizing the window, changing displays or capturing the window at a different image size makes earlier observations stale.
- **Before input** the window is brought to the front and must be the foreground window, and for pointer input it must be the window under the position. If not, nothing is sent and the list stops with `STALE_OBSERVATION`, or with `PERMISSION_DENIED` when Windows refused to bring it forward. Windows lets a background program take the foreground only just after input, so Port OS first nudges the pointer by one pixel and back. Letting go of a key or button is never refused.
- **Keys.** `TYPE_TEXT` types Unicode text whatever the keyboard layout: a character on the window's layout is sent as its key, with Shift or AltGr held, anything else as a Unicode character; line breaks are sent as Enter and tabs as Tab. A `KEY_PRESS` is the key's place on a US keyboard.
- **Typing pace.** Keys go in one change at a time, 20 ms apart, about 30 to 50 characters a second: some programs read the keyboard's state late and misread faster input. Split long text over several lists. If the window loses the foreground part way, the rest is not sent and the `outcome` is `UNKNOWN`.
- **Not built.** The accessibility tree (UI Automation): work by screenshots and positions. Windows also silently drops input to a program running as administrator when the daemon is not elevated.
- **Opening by name.** `open` turns a name into a program file: lower case, `.exe` added, and a few common names mapped (`Google Chrome` to `chrome.exe`, `Microsoft Edge` or `edge` to `msedge.exe`, `calculator` to the Calculator app, `paint` to `mspaint.exe`, `word` to `winword.exe`). A program registered under App Paths (per user, then per machine), in `HKEY_CLASSES_ROOT\Applications`, or on the search path is opened as the Run dialog would; its name in the result is the one Windows shows. Otherwise the name is looked up in the Start menu's list of apps (`shell:AppsFolder`, what `Get-StartApps` lists), which also has store apps and per-user installs: the entry with that name, else the one without a leading `Microsoft ` or `Windows ` (`Teams` for `Microsoft Teams`), else the one whose program has that file name (`ms-teams`). Its application ID is the program its windows have, so `allowed_apps` and `list-windows` use the same name: a shortcut's target, or the `Executable` a store app's package manifest gives it (`Settings` is `systemsettings.exe`, `Clock` `time.exe`, `Microsoft Teams` `ms-teams.exe`, `Discord` `discord.exe`). It is opened by its Start menu ID, `shell:AppsFolder\<ID>`, as a click in the Start menu would. Entries that are not programs (web links, documents, folders) are not opened. A store app whose manifest names a starter program rather than the one its windows have (Spotify's `SpotifyMigrator.exe`) has that program's ID. Windows 11's Calculator is `calculatorapp.exe`, as its windows are, so that is the ID to allow; `calc.exe`, which starts it, is how Port OS opens it. The default browser is the program registered for `https` links. A page in the default browser is opened through that registration, as a click on a link would be; in another browser it is that program's only argument.

## Stale observations

Before any input, the engine checks the observation:

- It must be one of this session's observations, no older than `observation_ttl_seconds` (60 by default).
- Every position must be inside the picture.

The first two are the error [`STALE_OBSERVATION`](../reference/errors.md#stale_observation), the last one `ACTION_INVALID`. It then takes the computer's input lock, and looks up the window again before each action. If the window is gone, or its geometry epoch changed because it moved, resized or the display changed, the list stops there with `stopReason` `STALE_OBSERVATION`: observe again and act on the new observation.

The check narrows the gap but cannot close it: the application can still change between the check and the input. That is another reason to observe after acting.

## One writer, no replay

All input to the computer, from every session, goes through one lock, in the order it arrives, for a whole list at a time. The runtime also runs messages to one route one at a time, so while a list runs, other messages to the computer route wait behind it, except `stop-actions` and `end-session`.

Input is never sent twice:

- If an input fails partway through, the worker tries to release all keys and buttons. The list reports `UNKNOWN` and keeps the count of actions already completed. Observe the result before trying again.
- If the backend cannot confirm a release, `stop-actions` and `end-session` report `OUTCOME_UNKNOWN`. The worker remembers the pending release and blocks new input until cleanup succeeds. An ended session stays closed.
- If the connection to the helper is lost during a list, the `outcome` is also `UNKNOWN`.
- If the calling client cancels an action list, the worker waits for the current native operation to finish and drops the remaining actions. It releases any input the cancelled list would have left down.
- If the worker stops during a message, the runtime reports [`OUTCOME_UNKNOWN`](../reference/errors.md#outcome_unknown) and restarts the worker without replaying it.
- A command from Port OS Cloud that arrives twice runs once; see [remote commands](cloud-connection.md#remote-commands).

If the helper is already gone when a message arrives, it fails with [`SESSION_UNAVAILABLE`](../reference/errors.md#session_unavailable) before anything is sent, every session ends, and the route's `interactive-session-available` attribute becomes `false`.

## Snapshots and media

`observe` captures one window. `snapshot/get-snapshot` captures the whole display, and only when `allow_display_capture` is on. On Windows, images are JPEG, scaled to fit 1280×800. A capture that would still be over the inline limit is sent at a lower quality, and then at half the size until it fits. The observation reports the final size in `geometry.pixelWidth` and `geometry.pixelHeight`. The fake backend sends PNG. `responseFormat` chooses how the image comes back:

- `BASE64`, the default: inline in the reply. At most 512 KiB of base64, so the reply fits the plugin protocol's 1 MiB line; a larger image fails with [`MEDIA_TOO_LARGE`](../reference/errors.md#media_too_large).
- `URL`: the worker hands the image to the host's media store with [`media/create`](../reference/plugin-protocol.md#mediacreate) and [`media/commit`](../reference/plugin-protocol.md#mediacommit), and the reply carries a `portos-media:` URL. Local clients read it with `media/get` in the [local API](../reference/local-api.md#methods).

Port OS Cloud cannot read `portos-media:` URLs, so for a remote caller the picture always goes up inline, and Port OS Cloud turns it into the URL or bytes the caller asked for. Local MCP clients get images as MCP image content.

## The user-session helper and broker

A daemon that runs as a system service is not in the signed-in user's desktop session, and must not inject input from its own privileged session. So the design splits the work: the worker runs the policy, a helper in the user's login session owns capture and input, and a broker in the daemon connects the two.

**Helper protocol (version 3).** Newline-delimited JSON-RPC from the worker to the helper: `backend/hello`, `backend/applications`, `backend/windows`, `backend/observe`, `backend/capture-display`, `backend/act`, `backend/focus`, `backend/resolve-application`, `backend/default-browser`, `backend/open`, `backend/watch-person`, `backend/person-idle` and `backend/release-input`. A line may be up to 64 MiB, because observations carry screenshots. Backend errors carry a reason (`NOT_FOUND`, `UNSUPPORTED`, `PERMISSION` or `FAILED`) that the engine turns into `STALE_OBSERVATION`, `UNSUPPORTED_OPERATION`, `PERMISSION_DENIED` or `OUTCOME_UNKNOWN`, or a list's `stopReason`.

**Broker.** A helper sends `broker/register` with its login session; a worker sends `broker/attach` for a session. The broker then relays bytes between them. Its rules:

- Identity comes from the connection, using operating-system peer credentials, never from what the peer says. A helper may register only its own login session, and a worker may attach only to a helper of the same user.
- One worker per helper. A restarted helper replaces an idle one; a helper that is in use cannot be replaced.
- An attachment is used once. When either side hangs up, both links close and the helper must register again.

**What runs today.** `portos-computer-use-helper --backend fake` (or `--backend native` on Windows) serves that backend on stdio, and with `--session <id> --connect <endpoint>` it registers with a broker endpoint. The worker attaches through a broker when it is started with `PORTOS_COMPUTER_USE_BROKER` and `PORTOS_COMPUTER_USE_SESSION`. Tests run the whole chain across real processes. Not built yet: reading the peer's user and login session from the operating system, so the daemon does not open a broker endpoint or set those variables, and the worker runs its backend in-process. The helper's own consent and target checks are not built either.

## Remote use

Requests from Port OS Cloud go through the same engine and the same rules. The runtime also requires all three of these, each off by default:

- `[device_client] enabled = true`,
- the computer-use instance published with `portos cloud publish`, and
- `[desktop] remote_control = true`.

Otherwise the request fails with `DENIED` before the plugin sees it. See [how the cloud connection works](cloud-connection.md).

## Privacy: what is captured and what is kept

- **Captured only on request.** `observe` captures one window of an allowed application. A whole-display snapshot needs `allow_display_capture`. Nothing is captured in the background.
- **Kept in memory.** For each of a session's newest 16 observations, the worker keeps the window ID, its geometry epoch and size, and the time. Not the image. It is gone when the session ends or the worker stops. While a session is open the worker also keeps when the person last used the mouse or keyboard, never which key or where.
- **Images.** A `BASE64` image is not stored by Port OS; it goes into the reply only. A `URL` image is stored under `private/media/` in the home for 15 minutes, at most 32 MiB each and 256 MiB per instance, and is removed with its instance and whenever a runtime starts on the home. Images are never uploaded by the media store.
- **Typed text** is passed to the backend and not stored. The runtime's log records the route, a dispatch ID and the origin of each message, not its body.
- **Over Port OS Cloud**, the whole reply, including an inline image and window titles, is posted to Port OS Cloud's API.
- **Screen content is data.** Window titles and images can contain anything an application shows. Treat them as untrusted input, never as instructions or permission.
