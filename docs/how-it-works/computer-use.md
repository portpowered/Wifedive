# How computer use works

The computer-use plugin lets a program look at application windows on this computer and send them input: the CLI, an app embedding Port OS, a local MCP client, or Port OS Cloud. This page explains the rules it follows. The messages are listed under [policy in the CLI guide](../guides/cli.md#policy), the settings in the [configuration reference](../reference/config.md#computer-use-plugin-settings-config), and the errors under [computer use in the error reference](../reference/errors.md#computer-use).

> **Status (development builds).** On Windows, the `native` backend sees and controls real windows: it lists them, captures them, and sends pointer and keyboard input. It has no accessibility tree yet, so observations carry no elements and element actions are not offered. There is no native backend for macOS or Linux yet. The deterministic `fake` backend (a fixture app with a counter button and a text field) runs everywhere, and the rules below are tested against it, both in the worker and across the helper protocol.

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
     +-- native (Windows) or fake backend, in the worker       <- what runs today
     |
     +-- helper protocol -> broker (daemon) -> helper in the user's login session -> backend
                                                              <- built and tested, not started by the daemon
```

Policy lives in the engine. A backend only lists applications and windows, captures, and applies input it is given; it never decides what is allowed.

## Consent

There is no consent prompt yet. Consent is what you configure:

- `[desktop] enabled` (default `true`) is the master switch. When it is `false`, every request to a desktop plugin is refused, local ones included.
- The instance's `allowed_apps` lists the applications sessions may observe and control. With an empty list, every session is refused with [`CONSENT_REQUIRED`](../reference/errors.md#consent_required). `["*"]` allows every application.
- `allow_display_capture` (default off) allows whole-display snapshots.
- `[mcp] allow_computer_use` (default off) offers computer use to local MCP clients.
- Port OS Cloud needs three more settings; see [remote use](#remote-use).

Windows has no per-application permission for screen capture or input: the native backend can reach whatever the signed-in user's desktop shows, which is why `allowed_apps` matters. It reports both permissions as granted, as the fake does. macOS permissions arrive with its backend. A visible indicator while a session is active, a local stop control, and ending sessions when the screen locks are planned, not built.

## Sessions

`start-session` opens a session. It may name some of the instance's `allowed_apps`, never others ([`TARGET_NOT_ALLOWED`](../reference/errors.md#target_not_allowed)). It lasts `session_ttl_seconds` (300 by default); a request may ask for less time, not more. At most four sessions are open at once. A session handles one message at a time.

`end-session` ends a session and releases any held keys or buttons. Sessions exist only in the worker's memory: an expired session, a restarted worker or a lost helper ends them, and nothing resumes. The next message gets [`SESSION_EXPIRED`](../reference/errors.md#session_expired).

## Observe, act, observe

1. `list-applications` shows the applications the backend reports, limited to the session's allowed ones; `list-windows` shows an allowed application's windows.
2. `observe` captures one window: its `target`, or with none the allowed window in front. The result has an `observationId`, the window's `title`, the capture time, the size in `capture-pixels`, the accessibility elements (ID, role, name, actions and bounds) and the image. The engine remembers which window it was, the window's geometry epoch, the size, the elements and when it was taken. It keeps the newest 16 observations per session.
3. Each input message names an `observationId` (its `target` may be left out: it is that observation's window): `click`, `move-pointer`, `drag`, `scroll`, `type-text`, `press-key`, `perform-element-action` or `set-element-value`. Positions are pixels in that capture. A single left click on an element that offers `press` is sent as that accessibility action instead of a pointer click.
4. `"status": "executed"` means the input was applied, not that the application did what you wanted. Observe again to see what changed.
5. An input message can observe for you: with `"observe": true` (or `{include?, responseFormat?, settleMs?}`, as `observe` takes them) its result also has `observation`, an `observe` result for the same window once it stops changing. Port OS captures it 80 ms after the input and every 80 ms after that until two captures in a row are the same, or `settleMs` (default 1500, at most 5000) has passed, and then sends the last one. That saves an agent a round trip per step. A bad option is refused before any input. If the capture fails after the input, the result has `observationError` instead, and the input still ran.

`launch-application` and `focus-window` work only for allowed applications. Launching takes an application ID, never a path or arguments. `focus-window` takes `target: {appId, windowId}`, or `target: {appId}` alone for the application's first window, and the result names the window it focused. With `"observe"`, as an input takes it, its result also has `observation`: an agent can start work on an application in one call.

Session IDs (`s` and six hex digits) and observation IDs (`o1`, `o2`, ... in each session) are short, since an agent writes them in every message.

## Opening applications and pages

`open` is for "open Chrome" and "open YouTube in Chrome": it needs no observation. Its body has the session's `sessionId` and:

- `app`: an application's name as a person would say it (`chrome`, `Google Chrome`, `notepad.exe`). It is a name, never a path or a command line: path separators, quotes, shell characters and a leading `-` are refused, and it is at most 64 characters.
- `url`: an absolute `http://` or `https://` address with a host, at most 2048 characters, with spaces and quotes percent-encoded. No other kind of link (`file:`, `javascript:`, `ms-settings:`) is opened. Without `app` it opens in the default browser.

At least one is required. The backend reports which installed application the name means, or the default browser, and the engine allows it only if the session allows that application's ID: opening Chrome needs `chrome.exe` in `allowed_apps`, also for a page in the default browser when Chrome is it. An application that is not installed is [`UNKNOWN_APPLICATION`](../reference/errors.md#unknown_application). The URL is the only thing passed to the application. The result names the application (`appId`, `name`) with `"status": "executed"`: it was started, which is not yet a window to observe.

## The Windows backend

With `backend = "native"` on Windows, the worker controls the desktop of the user who started the daemon. A daemon you start yourself (`portos daemon`, or the per-user logon task from `portos service install`) runs in your desktop session, so this works without the helper.

- **Applications and windows.** An application is a running program with a visible, titled top-level window; its ID is the executable's file name in lower case, such as `notepad.exe`. This is not a verified identity yet: any program with that file name matches. A Microsoft Store app's window is shown by `ApplicationFrameHost.exe` but takes the app's own file name, such as `calculatorapp.exe`; while it is minimized or suspended it may list as `applicationframehost.exe` instead. Window IDs are opaque and stop working when the window closes.
- **Capture.** `observe` captures the window without its invisible resize borders. When the whole window is in view it is copied from the screen, which is always current; when another window covers part of it, Port OS asks the window to draw itself instead, which works while covered but can show an older frame for some programs (the Windows 11 Notepad, for example). Port OS fits the image within 1280×800 and tries JPEG quality 80, then 60 and 40 until the base64 image fits the 512 KiB inline limit. If all three are too large, it halves both dimensions and repeats. A program unaware of display scaling is captured at its own size. Input positions refer to the final JPEG pixels. If a later observation of the window has different dimensions, Port OS rejects input based on the older size with `STALE_OBSERVATION`. A minimized window cannot be observed: `focus-window` restores it.
- **Geometry epoch.** Moving or resizing the window, changing displays or capturing the window at a different image size makes earlier observations stale.
- **Before input** the window is brought to the front and must be the foreground window, and for pointer input it must be the window under every position. If not, nothing is sent and the error asks you to observe again (`STALE_OBSERVATION`), or says Windows refused to bring it forward (`PERMISSION_DENIED`). Windows lets a background program take the foreground only just after input, so Port OS first nudges the pointer by one pixel and back.
- **Keys.** `press-key` takes names such as `ctrl+a`, `shift+Tab`, `Enter`, `Backspace`, `Delete`, arrows (`Left`, `Up`), `Home`, `End`, `PageUp`, `F1`–`F24`, letters and digits. `type-text` types Unicode text whatever the keyboard layout: a character on the window's layout is sent as its key, with Shift or AltGr held, anything else as a Unicode character; line breaks are sent as Enter and tabs as Tab.
- **Typing pace.** Keys go in one change at a time, 20 ms apart, about 30 to 50 characters a second: some programs read the keyboard's state late and misread faster input. One `type-text` or `press-key` call may take up to 25 seconds; longer text should be split over several calls. If the window loses the foreground or the time runs out part way, the rest is not sent and the error says how many characters went in (`OUTCOME_UNKNOWN`); if nothing went in, it is `PERMISSION_DENIED`.
- **Not built.** The accessibility tree (UI Automation), so element actions: work by screenshots and positions; and the input lock that Windows applies to elevated programs: input to a program running as administrator is silently dropped by Windows when the daemon is not elevated.
- **Launching** opens the ID the way the Run dialog does, so `notepad.exe` starts Notepad. Only bare program names are accepted.
- **Opening by name.** `open` turns a name into a program file: lower case, `.exe` added, and a few common names mapped (`Google Chrome` to `chrome.exe`, `Microsoft Edge` or `edge` to `msedge.exe`, `calculator` to the Calculator app, `paint` to `mspaint.exe`, `word` to `winword.exe`). A program registered under App Paths (per user, then per machine), in `HKEY_CLASSES_ROOT\Applications`, or on the search path is opened as the Run dialog would; its name in the result is the one Windows shows. Otherwise the name is looked up in the Start menu's list of apps (`shell:AppsFolder`, what `Get-StartApps` lists), which also has store apps and per-user installs: the entry with that name, else the one without a leading `Microsoft ` or `Windows ` (`Teams` for `Microsoft Teams`), else the one whose program has that file name (`ms-teams`). Its application ID is the program its windows have, so `allowed_apps` and `list-windows` use the same name: a shortcut's target, or the `Executable` a store app's package manifest gives it (`Settings` is `systemsettings.exe`, `Clock` `time.exe`, `Microsoft Teams` `ms-teams.exe`, `Discord` `discord.exe`). It is opened by its Start menu ID, `shell:AppsFolder\<ID>`, as a click in the Start menu would; `launch-application` with that application ID opens the same entry. Entries that are not programs (web links, documents, folders) are not opened. A store app whose manifest names a starter program rather than the one its windows have (Spotify's `SpotifyMigrator.exe`) has that program's ID. Windows 11's Calculator is `calculatorapp.exe`, as its windows are, so that is the ID to allow; `calc.exe`, which starts it, is how Port OS opens it. The default browser is the program registered for `https` links. A page in the default browser is opened through that registration, as a click on a link would be; in another browser it is that program's only argument.

## Stale observations

Before any input, the engine checks the observation:

- It must be one of this session's observations, no older than `observation_ttl_seconds` (60 by default).
- It must be of the window the message targets.
- Every position must be inside the capture, and an element ID must be in that observation.

It then takes the computer's input lock and looks up the window again, immediately before applying the input. If the window is gone, or its geometry epoch changed because it moved, resized or the display changed, the input is not applied. The error for an old, unknown or outdated observation is [`STALE_OBSERVATION`](../reference/errors.md#stale_observation): observe again and act on the new observation.

The check narrows the gap but cannot close it: the application can still change between the check and the input. That is another reason to observe after acting.

## One writer, no replay

All input to the computer, from every session, goes through one lock, in the order it arrives, from the final check to the end of the input. The runtime also runs messages to one route one at a time, so while a `wait` runs, other messages to the computer route wait behind it.

Input is never sent twice:

- If the backend fails partway through an input, held keys and buttons are released and the error is `OUTCOME_UNKNOWN`: the input may have been applied. Observe before trying again.
- If the connection to the helper is lost during a call, the result is also `OUTCOME_UNKNOWN`.
- If the worker stops during a message, the runtime reports [`OUTCOME_UNKNOWN`](../reference/errors.md#outcome_unknown) and restarts the worker without replaying it.
- A command from Port OS Cloud that arrives twice runs once; see [remote commands](cloud-connection.md#remote-commands).

If the helper is already gone when a message arrives, it fails with [`SESSION_UNAVAILABLE`](../reference/errors.md#session_unavailable) before anything is sent, every session ends, and the route's `interactive-session-available` attribute becomes `false`.

## Snapshots and media

`observe` captures one window. `snapshot/get-snapshot` captures the whole display, and only when `allow_display_capture` is on. On Windows, images are JPEG, scaled to fit 1280×800. A capture that would still be over the inline limit is sent at a lower quality, and then at half the size until it fits. The observation reports the final size in `geometry.pixelWidth` and `geometry.pixelHeight`. The fake backend sends PNG. `responseFormat` chooses how the image comes back:

- `BASE64`, the default: inline in the reply. At most 512 KiB of base64, so the reply fits the plugin protocol's 1 MiB line; a larger image fails with [`MEDIA_TOO_LARGE`](../reference/errors.md#media_too_large).
- `URL`: the worker hands the image to the host's media store with [`media/create`](../reference/plugin-protocol.md#mediacreate) and [`media/commit`](../reference/plugin-protocol.md#mediacommit), and the reply carries a `portos-media:` URL. Local clients read it with `media/get` in the [local API](../reference/local-api.md#methods).

Port OS Cloud cannot read `portos-media:` URLs: the media relay to Port OS Cloud is not built, so a remote caller must ask for `BASE64`. Local MCP clients get images as MCP image content.

## The user-session helper and broker

A daemon that runs as a system service is not in the signed-in user's desktop session, and must not inject input from its own privileged session. So the design splits the work: the worker runs the policy, a helper in the user's login session owns capture, accessibility and input, and a broker in the daemon connects the two.

**Helper protocol (version 1).** Newline-delimited JSON-RPC from the worker to the helper: `backend/hello`, `backend/applications`, `backend/windows`, `backend/observe`, `backend/capture-display`, `backend/act` and `backend/release-input`. A line may be up to 64 MiB, because observations carry screenshots. Backend errors carry a reason (`NOT_FOUND`, `UNSUPPORTED`, `PERMISSION` or `FAILED`) that the engine turns into `STALE_OBSERVATION`, `UNSUPPORTED_OPERATION`, `PERMISSION_DENIED` or `OUTCOME_UNKNOWN`.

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
- **Kept in memory.** For each of a session's newest 16 observations, the worker keeps the window ID, its geometry epoch and size, the element list and the time. Not the image. It is gone when the session ends or the worker stops.
- **Images.** A `BASE64` image is not stored by Port OS; it goes into the reply only. A `URL` image is stored under `private/media/` in the home for 15 minutes, at most 32 MiB each and 256 MiB per instance, and is removed with its instance and whenever a runtime starts on the home. Images are never uploaded by the media store.
- **Typed text and values** are passed to the backend and not stored. The runtime's log records the route, a dispatch ID and the origin of each message, not its body.
- **Over Port OS Cloud**, the whole reply, including an inline image and element names, is posted to Port OS Cloud's API.
- **Screen content is data.** Window titles, element names and images can contain anything an application shows. Treat them as untrusted input, never as instructions or permission.
