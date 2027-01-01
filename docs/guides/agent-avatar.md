# The droid: a voice agent with an avatar

The bundled `agent` plugin puts a small animated character, the droid, on your desktop. Say its wake word or click it, and talk. You can also use [Grok Voice](#grok-voice) without signing in to ChatGPT. By default its brain is [Codex](https://developers.openai.com/codex): the plugin runs `codex app-server` as a child process, and Codex's agent does the work with the shell and with Port OS (`portos mcp`), so it can control your devices, open applications and hand coding jobs to Codex or Claude Code.

> **Check Codex permissions if you choose a ChatGPT delegate.** By default (`unattended = true`) the droid's Codex runs with `sandbox_mode = "danger-full-access"` and `approval_policy = "never"`: it runs any command it decides to, as you, without asking. Anything that can reach the droid can ask it to do things: your voice, a click, and any program that can send it a Port OS message, including MCP clients such as Claude Code. The plugin's manifest does not set `permissions.desktop`, so the `[desktop]` and `[mcp]` policy does not gate it. Set `unattended = false` to keep Codex's workspace sandbox and approvals. The droid cannot show an approval request yet and refuses it, so commands that need approval do not run.

> **Platforms.** Windows and macOS. The window is a native webview: WebView2 on Windows, WKWebView on macOS. The plugin is not shipped on Linux.

## 1. Set it up

For Grok alone, run `wifedive grok` from a full desktop install. Continue
at [Grok Voice](#grok-voice). The setup below describes the ChatGPT path.

For Wifedive from a local Windows build, use the [development setup script](cli.md#try-wifedive-from-a-build). It sets `voice = "wifedive"` in the development home's droid settings and opens setup. Rerunning it keeps the droid's other settings. Grant the display in **Your screen** before using **Talk**.

You need Port OS installed (see the [quick start](quick-start.md)). You do not need to install Codex: on Windows and macOS the `agent` plugin ships its own copy, Codex 0.175.0 (`codex.exe` or `codex`, with `codex-code-mode-host`), beside its worker. Port OS pins that version and its SHA-256 in `codex.release` and fetches it from OpenAI's GitHub release when it is packaged, so the droid uses the Codex it was tested with whatever Codex you have installed. Add the droid:

```sh
portos agent setup
```

`setup` installs the bundled `agent` plugin release (from `plugins/agent` beside `portos`, or `../lib/portos/plugins/agent` when `portos` is in `/usr/local/bin` on macOS; `--from <DIR>` names another release directory), creates the `agent` instance with `portos_path` set to this `portos`, and runs the doctor. On Windows and macOS a new droid is Claudia (the first agent installed with Port OS, see [section 3](#3-use-your-own-character)) with her voice; where her pack is not installed (Linux, a build from source) it is the eyes. Running `setup` again does not change the character. `--codex <FILE>` sets the Codex executable (`codex_path`); otherwise the plugin uses the Codex beside its worker (the one Port OS ships), then the first on `PATH`. A Codex on your `PATH` is not used while the shipped one is there. A release that is already installed is not reinstalled unless you pass `--force`; running `setup` again only updates `portos_path` (and `codex_path`).

With Grok selected the doctor checks for the installed plugin and a stored xAI credential offline. Otherwise the doctor checks that Codex is found and runs (`codex --version`), and whether `claude` is on `PATH`. Run it again at any time:

```sh
portos agent doctor
```

```text
Codex:   C:\Users\me\AppData\Local\PortOS\plugins\agent\0.7.0\bin\codex.exe 0.175.0 (bundled with Port OS)
Claude:  C:\Users\me\.local\bin\claude.exe
Droid:   set up
```

The part in brackets says where that Codex came from: `bundled with Port OS`, `codex_path` or `from PATH`. When the droid uses a Codex from `PATH` (a build from source, or a release without the shipped Codex), the advice says so and names the version Port OS ships; when the shipped copy answers with another version, it says to run `portos agent setup` again. When no Codex is found it says to run `portos agent setup` from an installed Port OS or to set `codex_path`, and exits with code 69, as `setup` does. `--json` prints `{ready, codex: {path, source, version}, bundled_codex, claude, instance, plugin: {version, trust, refusal?}, realtime?: {state, refusal?}, advice}`; a refused plugin release makes it not ready. `codex.source` is `bundled`, `configured` or `path`; `bundled_codex` is the Codex version this Port OS ships. `realtime` is there with `voice = "realtime"`: `works` or `refused` from the droid's last call on the Realtime API with this Codex (kept in `realtime-call.json` in the droid's data folder), else `unknown` until a call is tried. The patched Codex and the stock one have the same version, so nothing short of a call tells them apart; a refusal adds advice.

The release is unsigned, but the copy bundled with your installation (the MSI, the packages or the archive) loads as it is, with no change to `config/portos.toml`: its files match the bundle beside `portos` (see [plugin signatures](cli.md#plugin-signatures)). `portos agent doctor` shows it as `bundled`. A release from a development build, or one installed with `--from` from elsewhere, loads only with this in `config/portos.toml`:

```toml
[plugins]
allow_unsigned = true
```

The droid runs inside the Port OS daemon, in your desktop session: run `portos daemon`, or `portos service install` to start it at login (see [running as a daemon](run-as-daemon.md)).

In tray setup, choosing a character or changing the camera writes those settings individually, so a voice selection saved at the same time is preserved. When a bundled Wifedive worker is already running, it reads the droid's new Codex sign-in on the next call.

`portos agent setup` creates the droid with the wake word off (`wake_engine = "off"`): click the character to talk. To wake it by voice, enroll a wake word (section 4):

```sh
portos agent wake-enroll hey-droid-1.wav hey-droid-2.wav hey-droid-3.wav
```

### Signing in

The droid has its own Codex home (`CODEX_HOME`), `<home>/instances/agent/data/codex`, separate from your `~/.codex`. When it starts signed out, the window shows a ChatGPT sign-in code and an address: open the address, sign in and enter the code. The sign-in is stored in that folder.

To reuse the sign-in you already have instead, copy it once:

```sh
portos agent setup --copy-codex-auth
```

This copies `auth.json` from your Codex home (`CODEX_HOME`, or `~/.codex`) into the droid's, readable only by you.

Wifedive setup with the Skydive voice skips the sign-in when you are signed in to Codex already (`~/.codex/auth.json`, or `CODEX_HOME`): its calls use that sign-in. Otherwise setup uses the droid's sign-in card. Use the ChatGPT account that has Skydive access.
If a code expires or you cancel, select **Check again** for a new code. If you choose **Refuse** on
**Your screen**, finish setup and grant a screen later in Settings. With a grant, **Try it**
opens the droid. Press **Talk** to start a real call and ask it to circle the clock. A new visible
pen or highlighter stroke completes practice. Press **End call** when you're finished.

The plugin rewrites `config.toml` and `AGENTS.md` in the droid's Codex home every time it starts, from the instance's settings; edit the instance, not those files. `AGENTS.md` tells the droid who it is and how to use its tools.

## 2. Talk to it

Say the wake word, click the character, or press **Talk**, the round green button with a phone in the bottom-right corner of the window. The droid starts a session and listens. While a session is open, the window owns the microphone and the wake word is not heard. Once the call is up it stays up, however quiet, until you hang up or say goodbye and the droid hangs up (`hang_up_when_quiet = true` ends a quiet call as below instead). A session without a call up ends after `session_idle_seconds` (30 by default) without speech or replies. It does not run out while the window's voice call is being set up, and counts from when the call is up. A window that does not ask for its call within that time finds the session over: wake the droid again.

The window is small, frameless and stays on top. A faint grip marks the strip along its top: drag the strip to move the window. Hovering the strip shows a bar with three buttons at its right, **⋯** (the Port OS Wifedive menu), **–** (minimize) and **✕** (close); they are also reachable with Tab, which shows the bar, and are labelled for screen readers. The strip covers only the top 22 pixels, so clicking the character still wakes the droid. Closing the window does not stop the droid, and the droid does not open it again by itself: the tray's **Open droid** (or clicking the tray icon, `show-avatar`) opens it again, as does `portos instances restart agent`. The other way round, the window never outlives the droid: when the droid's worker stops, whether `portos stop`, a restart of the instance, or the worker or the daemon being killed outright, the window and its webview (`msedgewebview2.exe` on Windows) close with it. The worker starts `portos-avatar` with `--exit-with-stdin` and holds the other end of the window's stdin, which the system closes however the worker ends.

Choose **⋯ → Usage…** or **Usage…** in the tray. On a Grok-only profile this shows a local estimate of this UTC month's completed voice calls and connected minutes. It cannot measure xAI task charges. A profile with only a Grok background agent explains that limit. You can also see the voice estimate in **Droid settings…**.

If the droid uses ChatGPT, Usage shows your ChatGPT plan. Each bar shows the percentage used in one time window and when it resets. **Credits** shows your balance or **Unlimited** when Codex reports it. A warning explains when a limit may prevent a call. It stays until Codex confirms you can use that plan again, even if the percentage drops. Switching accounts clears the warning and loads the new plan. The window refreshes when you open it, every 60 seconds and when you return to it. It also shows live updates from a running Codex session. Wifedive closes its reader after each check. If usage is unavailable, **Sign in** opens the droid and checks your account. Follow the device-code instructions there if you’re signed out or Codex needs a ChatGPT login to read your plan, even if you already use an API key. A service error can interrupt the check. You can retry by returning to Usage or running `portos agent usage --json` without restarting the droid. The droid keeps the numbers in memory only.

The **⋯** menu has the tray's actions: **Choose agent…** opens the tray's window at its agents (setup is there too), **Settings…** the tray's [Droid settings](#5-settings) window (the screen a Wifedive call may see is set there), **Usage…** shows usage for this profile, and **Start at sign-in** turns starting Port OS at sign-in on or off (a tick shows it is on). Enter, Space or ↓ opens it, the arrow keys, Home and End move through it, and Escape closes it; a click outside only closes it. The droid runs the `portos-tray` beside `portos` for this (`--choose-agent`, `--settings`, `--usage`, `--tasks`, `--setup`, `--start-at-sign-in`, `--status`; see [the tray launcher](cli.md#the-tray-launcher-portos-tray)). Choose agent, Settings, Usage and Tasks and notes need the tray to be running, and the droid never starts one itself; where there is no tray (Linux, a build from source) or none runs, the items are greyed out and the menu says why: **The Port OS Wifedive tray isn't installed here** or **The Port OS Wifedive tray isn't running**. A tray that fails says why in the menu too.

**The call button.** In the bottom-right corner of the window, a round button starts and ends calls. While the droid sleeps or waits it is green with a phone and is named **Talk**. From the click (or the wake word) until the session ends it is red with the phone turned down and is named **End call**. That includes **Connecting…**, so a call that is slow to connect can be cancelled. End call hangs up on the page, tells the worker (`POST /v1/ended` with `hang-up`), and the worker ends the session at once, even while the droid is thinking or speaking. The button then says **Call ended** and the droid goes back to sleep. The button is a real button: Tab reaches it, it shows a focus ring, Enter or Space presses it, and screen readers read its name. It does not drag the window, and it does not animate with **reduce motion** set. It is hidden while the droid sets up or signs in.

**Sounds.** The window plays short tones, like Echo's, so that you can hear when a call starts and ends: a rising two-note tone (750 Hz, then 1000 Hz) when you click or say the wake word, a short chime when the call connects, and a falling tone (1000 Hz, then 750 Hz) when the call ends for any reason. A call that fails plays a lower falling tone (500 Hz, then 375 Hz). The chime fades out as soon as the droid starts talking, so it never covers the droid's first words. The tones are quiet, are made in the page (there are no sound files), and play only on this computer: they are not sent into the call. To turn them off, set `sounds = false` ([settings](#5-settings)).

The call button also says where a call is: hover it for its name and the status (**End call: Connecting…**), and while the call connects the button pulses (not with **reduce motion** set). There is no status pill, badge or dot over the window. While the droid sleeps or waits for the wake word there is no status: the droid looks asleep and the button says **Talk**.

| The status | When |
|---|---|
| **Connecting…** | From the click or the wake word until the voice call is up (with `voice = "off"`, until the session opens). **Connecting… (Codex is starting)** while the click waits for Codex to start. |
| **Connecting… (Codex is slow)** | When Codex has not answered the call after 5 seconds; it usually answers in one or two. The droid may be restarting a Codex that stopped answering (see [Troubleshooting](#troubleshooting)). |
| **Listening** | In a session, while you can talk. |
| **Thinking** | The droid is working on what you said. |
| **Speaking** | The droid is talking, or showing its reply. |
| **Call ended** | For 2.5 seconds after the session ends, or after you press End call. |

Screen readers hear each change from a polite live region that is not shown. During sign-in they hear none: the sign-in card says what to do.

**When something fails**, an error card under the window strip says so, as every Port OS window does: a short title, with an **×** at its top right that dismisses it (so does Escape), what happened and what to do in one paragraph of plain words, and at the bottom its code (`CALL_FAILED`), small, and **Details**, which shows the original message, on the left and **Try again** on the right. Try again is a click on **Talk**. The card is an alert, so screen readers read it at once, and it stays until you dismiss it, try again or a new call starts. It shows when:

| Title (code) | When |
|---|---|
| **Couldn't connect** (`CALL_FAILED`) | The voice call did not start: Codex refused it, or its connection failed. |
| **Couldn't use the microphone** (`MICROPHONE_UNAVAILABLE`) | The microphone did not open: blocked (by Windows or macOS privacy settings), missing, in use by another app (close it, or wait for it to let go), or unavailable for another reason, with the error's name in the page's console. |
| **The droid isn't ready** (`AGENT_NOT_READY`) | The droid cannot take a click: Codex is missing or stopped, still starting (a click waited 8 seconds for it), or you have not signed in to ChatGPT. |
| **Couldn't reach the droid** (`DROID_UNREACHABLE`) | Its worker did not answer. |
| By the droid's code | The droid has an error, such as **Codex stopped** (`CODEX_EXITED`) or **Codex isn't installed** (`CODEX_NOT_FOUND`); the droid's caption is under Details. |

A code the window does not know shows **Error**, the code, **Something went wrong.** and what to try. The worker logs a click, wake word or call it refuses, with the reason (`agent: wake ignored: …`, `agent: voice call refused: …`, `portos logs`).

Asleep (idle, no session), the droid looks it: the fallback eyes half close, dim and glow slowly, as if breathing, and stop blinking; a VRM character takes its resting pose (Echo's `sleeping`: head down, eyes closed, a slow doze). A click, the wake word or a session from another agent wakes it at once, in its usual state. The breathing is a CSS animation of opacity only, so an idle window costs almost nothing, and with **reduce motion** set in the system it does not animate.

The window's webview keeps its data (WebView2's user data folder on Windows: its cache and site storage) in the droid's data folder, `<home>/instances/agent/data/webview`, which the plugin passes to `portos-avatar` as `--data`. Nothing is written beside `portos-avatar` in the installed plugin release, so the release keeps matching the bundled copy. Port OS 0.5.0 left that folder in the release on Windows (`plugins/agent/<version>/bin/portos-avatar.exe.WebView2`), so `portos agent doctor` showed the plugin as `allow-unsigned` instead of `bundled`; `portos agent setup` removes it. Close the droid's window first: while a 0.5.0 window is open, the folder cannot be removed, and a reinstall fails with "Access is denied". The tray's own window keeps its webview data in `<home>/state/tray-webview`.

What you hear depends on `voice`:

| `voice` | What it does |
|---|---|
| `live` (default) | A voice call with GPT-Live (Codex's realtime v3), in your ChatGPT account's voice. Works with the stock Codex. |
| `grok` | A [Grok Voice](#grok-voice) call directly with xAI. Requires an account or API key with voice access. |
| `realtime` | A voice call over the Realtime API (v2). Needs the patched Codex from Echo (patch 0005), set with `codex_path` (the Codex Port OS ships is the stock one), with `codex-code-mode-host` (`.exe` on Windows) from the same build beside it, or code mode and the droid's brain tools fail; `portos agent doctor` says when it is missing, and whether the voice works once a call has been tried. With the stock Codex, a call fails with [`REALTIME_NEEDS_PATCHED_CODEX`](../reference/errors.md#realtime_needs_patched_codex), and the droid's status names the problem from then on. |
| `wifedive` | A call with wifedive, which sees your screen and acts on it ([wifedive](../wifedive-cx.md)). The droid's window is its face: asleep with no call, awake during one, with [the input line](#the-input-line-wifedive) under it. The window makes no call of its own, and the droid uses Codex for sign-in and plan usage. Calls start independently of the usage check. Talk, a click on the character and the wake word start the `wifedive` plugin's call, End call ends it, and the window shows where it is ([the wifedive call](#the-wifedive-call)). Needs the `wifedive` plugin installed and running. |
| `off` | No voice call. The droid takes text from Port OS messages (below) and shows its replies as captions. |

With `voice = "live"` and `direct_speech = true`, GPT-Live listens and speaks the answers that Codex writes. Enable `direct_screen` to send Codex a picture of the frontmost allowed window with each spoken request. The `computer` instance controls which windows it can see. Windows captures use JPEG.

Ending a direct call clears pending speech and the screen session. The next call uses a fresh Codex thread, so a delayed answer stays with the old call. The droid discards Codex's raw diagnostic output to keep credentials and session IDs out of daemon logs.

If Codex loses the reply to a spoken request, the droid reports [`CODEX_LOST`](../reference/errors.md#codex_lost). The warning stays visible across a Codex restart until you dismiss it or a new session starts. The droid never resends the request. Check whether the agent acted before asking again.

With `voice = "wifedive"`, the Wifedive worker handles speech and the granted display. The droid keeps both direct settings for when you switch back to `live`.

**The window with `voice = "wifedive"`.** wifedive sees the whole screen, so the droid's window keeps out of its way: it shows in screen capture like any other window (screenshots, screen recorders such as OBS and screen sharing show it, and so does the model), and it never keeps the keyboard. It does not take the keyboard as it opens, and whenever it does get it (a click anywhere on it: **Talk**, **End call**, the character, a card, the menu, a grip or the strip; or coming forward), it gives it back to the app you were in as soon as the click or drag is over (the window notes each other app's window as it comes to the front), so a game or a piano page you are playing keeps its keys. A minimized app stays minimized. The one time it keeps the keyboard is while you type in the input line (below): from your click in its field until Enter, Escape or a click elsewhere. Switching to another app while you type (Alt+Tab, a click) ends the typing: coming back to the droid later does not put the keyboard in the field again. The worker starts `portos-avatar` with `--wifedive` for this.

The call's ink appears on the granted display and in the model's capture. Clicks pass through to
the app below the ink, and the current app keeps focus. The ink clears when the display changes
or the call ends.

### Grok Voice

1. On a new desktop installation, choose **Continue with Grok**. Running `wifedive grok` selects that path directly. Leave **Use Grok for background tasks** checked for app and device control. Clear it if you only have voice access. To switch later, end any current call and open **Droid settings…**. Choose **Grok Voice (xAI)** under **Talk to** and set **Background agent** to **Same as voice** or **Off** before verification.
2. Choose **Sign in with your X or Grok account** when available. Follow the link and confirm the device code on xAI's page. Alternatively, choose **API key** and verify your xAI key. The tray checks the voice catalogue for calls and the selected model for background tasks before storing the credential. Model availability and actual billing depend on the xAI account. A failed check leaves the selected voice unchanged.
3. Pick a voice such as **Eve** or **Ara**, or enter a custom voice ID. Select a speech model and speed, set your instructions, and review the search and reconnect options. **Save** applies your choices to the next call.
4. Click the microphone next to **Ask Grok** (or **Talk** if you chose a different delegate) and allow microphone access. Talk over a reply to interrupt it. Click **Stop**, end the call or ask Grok to hang up.

Your system's microphone indicator may turn on while the call connects.
Wifedive waits for the voice service to be ready before sending microphone
audio. You can cancel while the droid checks your account.

A successful replacement of your current key or account takes effect when you
verify it. Closing settings does not undo that replacement. To keep the saved
configuration usable, Wifedive checks both your existing and proposed voice
and agent access before replacing the credential. To switch to a more
restricted key, first save settings that use only its capabilities.

Grok receives the microphone audio, typed prompts, voice instructions and tool results directly over an encrypted connection. It can use web and X search by default. xAI may charge for calls and searches. Grok hangs up after 20 seconds of quiet by default. Turning on resumption lets xAI keep conversation context for up to 30 minutes. If the connection drops during a call, Port OS tries up to five times to resume it when a conversation ID is available. Ending a call or switching providers discards that ID.

**Background agent** defaults to **Same as voice**. Grok Voice delegates tasks
to Grok. Tasks can use Port OS device tools, show results on the droid and
act on permitted windows while the call stays open. The Grok agent has
no shell or ChatGPT apps. Choose **Off** to keep speech and search only.
A Grok voice with a ChatGPT agent or GPT Live with a Grok agent requires
both accounts. GPT Realtime and Skydive keep their own agents. A call
keeps its selected provider even if its network connection drops.

When Grok Voice hands a request to the selected agent, that agent can receive
recent user speech from this call, including corrections, and typed requests. That
includes ChatGPT if you chose it for background work. Each handoff includes at most 16 recent lines and 8,000 bytes of quoted
context. It uses the latest matching transcript received before the handoff.
If no matching words have arrived, the agent receives the task description.
The agent can retain earlier messages in its conversation. Turning off
**Transcribe as you speak** requests fewer updates during a turn.
Transcription can be wrong. Check exact wording before sending a message.

**Computer access** starts off on a new profile. Choose apps and grant
access explicitly. This affects every local Port OS MCP client. It does
not turn on remote control. On Mac use bundle IDs such as `com.apple.TextEdit`.
On Windows use executable names such as `notepad.exe`. Check the status
after granting native screen capture and input permissions.

On Mac, the droid brings an approved window forward before sending input.
If several windows belong to the same app, put the one you want on top
first. If you take control during a task, the droid should ask before continuing.

If macOS needs permissions, choose **Open Accessibility** or **Open Screen
Recording** in **Computer access**. Look for Wifedive or the Port OS helper
in the list. To add the helper manually, choose **Show helper in Finder**
and drag `portos-mac-backend` to the permission list. Port OS checks
that the installed helper matches the bundled copy before revealing it.
Restart if macOS asks, then choose **Check again**. These shortcuts never
grant access on your behalf.

**Grok camera**
is separate and off by default. During a Grok Voice call, the camera opens
only for a requested snapshot and closes after capture. App-window images, requested camera images
and tool output can reach xAI when permitted. A session started by a
published Port OS assistant route cannot authorize the Grok delegate to use
your local MCP tools.

**Use the right profile in the terminal.** In a full desktop archive the
examples below use `portos`. The local Mac development installer needs
`sh scripts/install_wifedive_mac.sh --grok` to include the droid.
That app normally uses `~/.portos-grok`. For that install, define this
function and use `wifedive_portos` wherever these examples say `portos`,
including when storing a key or changing app permissions. If you launched
with `--home`, set `PORTOS_HOME` to that same path first.

```sh
wifedive_portos() {
  "$HOME/Applications/Wifedive.app/Contents/Resources/Grok/portos" \
    --home "${PORTOS_HOME:-$HOME/.portos-grok}" "$@"
}
wifedive_portos agent doctor --grok
```

This example replaces the local app grant with just TextEdit, then removes it.

```sh
portos agent computer-access --app com.apple.TextEdit
portos agent computer-access
portos agent grok-ask "What windows can you see in TextEdit?"
portos agent computer-access --off
```

When you grant access for the first time, the desktop app can install
its bundled computer-control helper. Wifedive refreshes that copy on a
same-version upgrade if its files still match the installation receipt.
It preserves the apps you chose and any later revocation. If the daemon
is using the old copy, quit Wifedive and stop that profile's daemon
before reopening it. Independently installed and edited copies stay yours
to update.

Speaking over a reply stops its audio and blocks late requests from that turn.
If you take control with your mouse or keyboard while Grok is acting, check
what it completed. Give a new instruction to resume. A queued request or
an automatic follow-up cannot restart control.
To interrupt work already in progress, ask the droid to cancel the task. Hanging up also
cancels pending work. A delayed reply or an acknowledgment of cancellation
cannot restart a task. If a request might have reached a device and the result
is unknown, the agent blocks further tasks in that call. Check the app or
device, end the call and start another before giving new instructions. The local **Grok Voice** usage estimate
counts completed calls in the UTC month they ended. It excludes time
spent reconnecting. It can miss time if the process stops unexpectedly.
Refer to xAI for charges, including text, search and image inputs.

End a call before changing providers. To go back, choose **GPT Live** or another configured voice in **Talk to**. If this profile needs ChatGPT sign-in, sign in with Codex and use `portos agent setup --copy-codex-auth` first. Your previous GPT voice stays separate.

For terminal sign-in, run `wifedive grok --login` or `portos agent grok-login` and follow the browser prompt. Account sign-in requires a build configured with an xAI OAuth client. A sign-in stores a refreshable grant under `private/xai/credential`. Port OS reads it at connection time and renews it near expiry. To remove the local grant, end your call and sign out in Settings or run `portos agent grok-logout`. This leaves the separate API key in the profile's secret store untouched.

If `XAI_API_KEY` is already set in your shell, run these commands to save
the key locally, select Grok and check the profile.

```sh
printf '%s' "$XAI_API_KEY" | portos secrets set agent xai-api-key
portos agent settings set voice=grok delegate_provider=auto grok_auth=api_key grok_voice=ara grok_speed=1.1
portos agent doctor
```

The settings command checks access with xAI when you turn on Grok voice
or background tasks, change how you sign in to Grok, or change the active
Grok agent model. If the profile already uses those settings, replacing the
key or changing only the speaker or speed skips that check. This also applies
to profiles created with `--grok-default`. `portos agent doctor` checks local
readiness only. To check a replacement key with xAI, open **Droid settings**,
choose **API key**, enter the key and select **Verify and store**.

Use `portos agent settings set voice=off delegate_provider=grok` for
Grok tasks without speech. `wifedive grok --ask` and `portos agent grok-ask`
also run one-off tasks without changing the selected voice. Both can
use a model-scoped key. **Local tools** can disable Port OS tools for
Grok without changing permissions for other clients.

### Ask Grok

When both voice and background tasks use Grok, type under the character and
press **Enter** or click **Send**. From idle this starts a text conversation
without opening a voice connection, microphone or camera. You can ask follow-up
questions after each answer. Computer access still requires a grant for each app.
During your own voice call, a typed message goes into that call instead.

**Stop** ends the conversation and cancels any pending task. An action already
sent to an app may still have taken effect. The line also works with voice off
and Grok selected for tasks. It stays hidden during sessions another agent started.
The local page includes the current session scope (`line`) in its authenticated
`/v1/say` and `/v1/stop` requests. A stale scope returns HTTP 409.

### The input line (wifedive)

With `voice = "wifedive"` a light, rounded line runs the full width of the window under the character, for typing and talking to the call alike. It is the call's only control: there is no separate **Talk** button. Its microphone starts a call when there is none, as Talk does, and its **Stop** ends the call, as End call does. The call shortcut still starts and ends calls. [Ask Grok](#ask-grok) has its own controls. Other voices keep the call button.

| State | Left | Right |
|---|---|---|
| Ready (no call, or the microphone off) | the field, with a grey *Control computer* | an outline microphone: a click starts the call if there is none and turns the microphone on |
| Listening (the microphone on) | the field; typing still works | four short level bars, then a round black **Stop** |
| Typing (the field has text) | what you typed | as in the state underneath |

- **Enter** sends what you typed into the call (starting one if there is none) and gives the keyboard back to the app you were in; the field is cleared once the text went. If it did not, the error card says why and your text stays in the field. A blank line sends nothing; **Escape** gives the keyboard back and keeps the text.
- The field takes up to 1000 characters. From 900 on, a counter shows how many you have typed; at 1000 it turns red, and a key or paste that does not fit shakes the line.
- **Stop** ends the call, as End call does (it releases any key or button the model holds and closes the session), clears the field and puts the microphone back.
- The level bars move only with the microphone's level, at most 15 times a second, and sit still in silence.

Enter and Stop reach the call; the microphone only switches the line to Listening in this version (no audio is sent, and the bars stay still). The page sends the line's commands to the worker as `POST /v1/say` (the text, at most 4096 bytes; 204 once it went into the call, 503 when it did not), `POST /v1/mic` (`on` or `off`) and `POST /v1/stop`.

### The wifedive call

To start fresh, end the call, then select **Droid settings → Screen and microphone → Forget history** beside **Record calls** and confirm. This clears saved tasks, notes and conversation history. Your recordings, traces, call list, settings and screen grant stay in place. Opening **Forget history** or **Delete my data** hides the previous action’s result. Each call also [drops expired items and prunes old completed tasks](cli.md#forget-wifedive-history).

After ending a call, use **Droid settings → Screen and microphone → Delete my data** to [clear local Wifedive data](cli.md#delete-local-wifedive-data). The confirmation includes your screen, audio and text recordings. A result card lists what was removed, including any Wifedive entries in the droid's logs. If deletion is refused, the card explains why. This keeps your settings and the droid's shared ChatGPT sign-in.

On Windows, open Droid settings and find **Talk or end call shortcut** under **Ease of use**. The shortcut starts off. Click it (or press Enter or Space on it) and it asks you to press the shortcut: press the combination you want, such as **Ctrl+Alt+W**, with at least one of Ctrl, Alt, Shift or Win (an F key may stand alone). It shows as keycaps and is saved at once. Escape cancels, and **Off** turns the shortcut off. Settings rejects **Tab** alone because it continues a visible review, and keeps the old shortcut when it refuses a combination. With the Wifedive window open, press the shortcut from any app to press **Talk**. Press it again to end the call, including while it connects. Holding the keys down does not repeat the action. Closing the window releases the shortcut. Settings keeps the Windows result current while it is open, including when you open the droid later.

Settings shows the saved choice and whether Windows registered it. If another program already holds the shortcut, choose a different chord or release it in that program. Reopen the droid if the saved shortcut failed to register when the window was open. The call button remains available.

With `voice = "wifedive"` the call is the `wifedive` plugin's (`portos wifedive`), and the droid's worker drives it through the local API with its `portos` (`portos_path`), as `portos devices control wifedive wifedive <MESSAGE>` does:

| You | The droid sends |
|---|---|
| **Talk**, a click on the character, the wake word | `start-call`, with the droid's own windows (`own_windows`), which the call never captures as a target nor clicks |
| **Enter** in the input line | `say` with the text (a call starts first when none runs, and the text waits up to about 11.5 s for it to open) |
| **End call**, **Stop**, another agent's `end-session` with the call's `session-id` | `end-call` |

Where the call is comes from the `wifedive` route's attributes (`callState`, `paused`, `busy`, `thinking`), which the worker follows with `portos events --type attributes --type instance`. It reads the call's status with `get-status` whenever that may have changed unseen: as the watch starts, after missed events (a `gap` line), and when the wifedive instance changes. When no wifedive instance answers (it stopped mid-call), the call is over and the droid sleeps. The character is awake during a call and asleep with none; the call button says where it is:

| The route | The call button |
|---|---|
| `connecting` | End call: **Connecting…** |
| `open` | End call: **Listening** |
| `open`, `thinking` (the server accepted your request) | End call: **Thinking**, the character thinking |
| `open`, `busy` (commands are running on the desktop) | End call: **Working**, the character thinking |
| `open`, `paused` (you took the mouse) | End call: **Paused** |
| `closing` | End call: **Call ended** |
| `idle` | Talk, after **Call ended** for 2.5 s; asleep |

**Thinking** starts when the server acknowledges typed text or creates a task from microphone speech. An acknowledgment for a request that already finished leaves the current call state alone. Thinking ends at the first command batch, when the task for that request finishes, when your mouse or keyboard interrupts the droid, on a server error, when the call starts closing, or after 30 seconds. **Paused** takes priority over **Working**, and **Working** takes priority over **Thinking**. Skydive sends no audio back, so **Speaking** does not show. Attribute changes can reach the window up to about half a second late, and changes that come and go within that time can show as one. The droid's own attributes (`state`, `session-id`) show the call while it is up, with a session ID of its own (`wifedive-1`, `wifedive-2`, …).

If Wifedive tries to control an app running as administrator, the step is refused and the droid shakes its head once. Each shake finishes even if another gesture arrives or the call ends. The call continues and the daemon log names the app. If the next call fails to start, the droid does not repeat those shakes. You can use the app yourself or reopen it without administrator privileges. [Elevated target](../reference/errors.md#elevated_target)

If the microphone disconnects or is unavailable during a Wifedive call, the droid shows **Couldn't use the microphone**. You can type and press Enter to continue the call. The card scrolls above the input line even at the shortest window height. Reconnecting the microphone or switching to a working one in Windows resumes voice input and clears the card. [Microphone unavailable](../reference/errors.md#microphone_unavailable)

Open **⋯ → Tasks and notes** in the Wifedive droid to read the last saved active, queued and done tasks during or after a call. It opens its own window, like Usage, with the same Port OS styles: one card per task with its state, and each note under it. Choose a note's title to open and read it. The window shows plaintext notes and marks each encrypted note **Saved note unavailable on this device**. Wifedive cannot decrypt these notes. With no saved tasks it says **No saved tasks yet.** Choose the menu item again, or **Try again** after a failed read, to read the latest saved snapshot. If the snapshot is unreadable, the window shows **Your saved tasks couldn't be read**. It needs the tray, like the other windows, and the droid's **End call** button stays on the droid.

If Wifedive starts fresh after keeping aside an unreadable saved file, the droid shows **Your saved tasks couldn't be read** once for that call. You can dismiss the card and keep talking, or use **End call**. A failed save during the call ends it with **Your tasks couldn't be saved**. Both use `SKYDIVE_STORE_UNREADABLE`. The first arrives in the status `notice` attribute, and the failed save is an `UNAVAILABLE` error. Ending a call releases held input and stops capture, audio and the connection even while a save is still finishing. [Wifedive store errors](../reference/errors.md#skydive_store_unreadable)

If the call cannot start or end, the window says why: a click on Talk shows the card and the droid stays asleep; the wake word, End call, Stop and Enter put the droid in the error state with the card for 8 seconds, or until you close it. The codes are [`WIFEDIVE_REFUSED`](../reference/errors.md#wifedive_refused) (a call is already running, or no wifedive instance), [`WIFEDIVE_UNREACHABLE`](../reference/errors.md#wifedive_unreachable) (no daemon, or no `portos`), [`WIFEDIVE_CALL_FAILED`](../reference/errors.md#wifedive_call_failed) (such as the computer being locked) and [`WIFEDIVE_OUTCOME_UNKNOWN`](../reference/errors.md#wifedive_outcome_unknown) (no answer: run `portos wifedive status` before trying again). The computer going to sleep is not one of these: you did it. A call that sleep ends goes back to sleep with no card, even when text you pressed Enter on was still waiting for the call to open ([`SKYDIVE_SUSPENDED`](../reference/errors.md#skydive_suspended)); the text is not said, and the next Talk starts a new call. The `portos` commands are the worker's children and end with it; on Windows they are in a job that ends them however the worker ends, killed outright included (elsewhere, only when it exits).

On Windows, install the MSI or unpack the archive and start the tray. When the tray creates the `wifedive` instance it can select the Wifedive voice for a droid whose voice has never been chosen. If you already chose a different voice or restored the default, you can opt in with `portos agent settings set voice=wifedive`. Sign in with the ChatGPT account that has Skydive access, then grant a display in **Your screen**.

**Checking it by hand** (Windows):

1. Start the tray from the installation and complete the Codex sign-in and screen grant. The bundled worker reads the droid's credential file when a call starts. `portos instances list` shows the instance running, and `portos wifedive status` shows the call `idle`.
2. Open the droid from the tray. Its window opens asleep, with the input line.
3. Click **Talk**. The character wakes, the button shows **End call** and **Connecting…**, then **Listening**; `portos wifedive status` shows the call `open`.
4. Type a short request in the input line and press Enter: the field clears and the call takes the text (**Working** while it acts).
5. Click **End call**. The button says **Call ended**, then **Talk**, and the character sleeps; `portos wifedive status` shows `idle` with `reason` `user_stop`.
6. Click **Talk** again, then **Stop** in the input line: the call ends as in step 5.
7. With the droid running, find its watch and the worker in PowerShell: `Get-CimInstance Win32_Process -Filter "Name='portos.exe'" | Where-Object CommandLine -like '*events --type attributes*' | Select-Object ProcessId, ParentProcessId`. `ProcessId` is the watch, `ParentProcessId` the worker (`portos-agent-worker.exe`). Kill the worker outright: `taskkill /F /PID <ParentProcessId>`. Then `Get-Process -Id <ProcessId>` finds no such process: the watch ended with the worker. (The daemon starts the droid again, with a new watch.)

### Resizing the window

The window starts at 360 × 480 and can be resized in two ways, as an image editor's or a picture-in-picture window's corners and edges work:

- **The corners scale it.** Drag the grip in the bottom-left or bottom-right corner (faint diagonal lines; the pointer becomes a diagonal resize arrow). The window keeps its shape, so the character gets bigger or smaller with the same framing. The other top corner stays where it is.
- **The bottom edge frames the character.** Drag the short handle in the middle of the bottom edge up or down. The width stays, so the character stays the same size, and the height shows more or less of it: the head, then the shoulders, then down to where the figure ends (for Claudia, her waist). It is continuous, not a set of steps. The window never gets shorter than the character's face: at its shortest it still shows the chin, so the mouth and expressions stay in view. A VRM character (Vita, Shibu, Shino or your own model) goes down to its head alone: a 360-wide window is then 223 px tall. The fallback eyes have no body; they stay in the window's upper middle and scale with it.
- **Ctrl+scroll** (or a trackpad pinch) over the window scales it as the corners do, around its top middle. **Ctrl+=** and **Ctrl+-** scale it by 10%, and **Ctrl+0** puts back the first size, 360 × 480.

The window is at least 240 wide and 200 tall, and at most 900 wide and 1600 tall, never larger than its monitor, and between half and two and a half times as tall as it is wide; a character pack narrows that to the heights between its chin and where its figure ends (its [`frame.framing`](../reference/character-pack.md#framing)), and a VRM character to between its chin (0.62 times the width) and two and a half times the width. The smallest still fits the window's buttons and the subtitles beside the call button; the largest keeps the droid a companion beside your work rather than a window over it. The top bar's buttons stay at the top, the call button, the subtitles and the captions at the bottom, and a card the droid shows scrolls inside its panel when the window is too short for it.

The window opens in the middle of the main screen the first time it ever opens, as you set Port OS up. After that it opens in the screen's bottom-right corner, just above the taskbar. Once you move it by its top bar, it opens where you left it, with the size you left it at; a spot no screen shows any more (a monitor unplugged since) goes back to the corner. Both are kept in `window.json` in the droid's data folder (`<home>/instances/<id>/data/webview/`); delete it to start over.

The size is remembered: the window opens at the size it had when it last closed, in `window.json` in its data folder (`<home>/instances/agent/data/webview`), within the monitor it opens on. Moved to a monitor with a different scale, it keeps its size and the character redraws sharp. The grips are for the mouse and are hidden from screen readers; from the keyboard, the shortcuts do the same. The operating system's own window edges do not resize it: they would fight the transparent, borderless window. The grips work the same way on macOS (the page drives the resize, not the OS), but so far they have been tried on Windows only.

### Subtitles

During a call, what the droid says shows as subtitles at the bottom of the window, to the left of the call button, on its row and never over it (so do its captions and notes such as **Starting Codex**), in time with its voice: a line appears when you hear its words and stays at least long enough to read. A line is at most two rows; long sentences are cut at commas, then between words. The last line stays until the droid talks again. When the call ends, lines already said still show for up to 2.5 seconds, then the subtitles clear. Only the droid's words are shown, never yours. Both voices have subtitles. On GPT-Live (`live`) the words arrive a little ahead of the voice, a word or two at a time: a line appears as the droid starts the sentence or clause after the pause before it (or a second after its words, if there is no pause to hear) and grows word by word as you hear them. Its first words show within about 0.25 seconds of being said. The line before it then stays at least 0.8 seconds rather than its full reading time, since it was on screen while it was said. Without a call (`voice = "off"`), the droid's replies show as captions instead; a text reply during a call (for example to another agent) shows as a caption too.

The subtitles are as wide as their line, centred in the room left of the button, and a line of two rows grows upward from the bottom of the window. Their type is 30 px, and smaller, down to 20 px, for a line that needs more than two rows; in a window too small for the line (the narrowest, 240 wide), down to 14 px.

**Readings over Chinese, Japanese and Korean.** A line in Chinese, Japanese or Korean shows its reading above the text, in smaller type, as ruby: furigana over Japanese kanji (今日 with きょう above it), pinyin with tone marks over Chinese characters (银行 with yín háng), and the Revised Romanization over Korean hangul (안녕 with annyeong). Kana, Latin letters, digits and punctuation get none. The droid's worker finds the readings in dictionaries built into it (Echo's `echo-ruby`, from IPADIC, Unicode's Unihan and `phrase-pinyin-data`), on this computer, with no network; the window asks it for each line (`POST /v1/readings`) and shows the line without readings until they come, a moment later. A reading is the dictionary's most likely one: a name or an unusual word may be read wrong.

### Interrupting

Talk over the droid to interrupt it. When the realtime model cuts its reply off, the droid stops at once: its mouth closes, the rest of that reply is dropped from the subtitles, and it listens to you. What was already on screen stays. A cough or a short noise that the model does not take as an interruption cuts nothing: the droid talks on.

### The camera

With a ChatGPT agent, `camera = true` opens the camera for GPT Live and GPT Realtime calls. The camera light stays on during the call. If you deny access, the call continues with voice only. A Grok agent uses the separate `grok_camera` setting. [Grok Voice](#grok-voice) opens the camera only for a requested snapshot. GPT Live with a Grok agent keeps the camera open during the call when that setting is on. Both settings start off. Text-only and Skydive sessions leave the droid's camera off.

- **Ask it what it sees.** During a call the droid's Codex brain has a `camera` tool. Ask "what colour is this?" or "what am I holding?" and the voice hands the question to the brain, which calls the tool: the window takes one still frame, a JPEG of at most 640 px and 64 KiB, and gives it to that turn. This works with the stock Codex on GPT-Live (`live`), which cannot take images itself: the droid starts the call telling GPT-Live that it has no vision and must hand every such question to the brain, and that until the answer comes it may say only that it is looking. The answer takes about 10 seconds. With no window open, or no camera, the tool answers with a typed error ([`NO_AVATAR_PAGE`](../reference/errors.md#no_avatar_page), [`NO_CAMERA`](../reference/errors.md#no_camera), [`CAMERA_TIMEOUT`](../reference/errors.md#camera_timeout)) and the droid says it cannot see. The tool is there only for the call's turns, not for text requests.
- **On the Realtime API (`realtime`)** the realtime model also gets a frame each time you start speaking (at most once every 3 seconds), a JPEG that fits one message of the call's data channel, labelled as context, not a request. Only the two newest frames stay in the conversation; older ones are deleted from it.

The droid keeps frames in memory only and records nothing between turns. To turn on camera access, use the switch for your agent in [Droid settings](#5-settings). The next call uses it.

### Gestures

Ask the droid to wave, nod or shake its head and it does: its Codex brain has a `gesture` tool that plays a short movement on the character, in a voice call or a text request, while it answers. It also uses one now and then when it fits, such as a wave for hello. The gestures are `wave`, `nod`, `shake_head`, `thumbs_up`, `happy`, `sad`, `surprised` and `thinking` (Echo's built-in emotes). A VRM character plays the emote (arms, head, face); a character pack plays the animation its manifest maps to it (none if it maps none); the eyes play a small movement of their own for each, on top of the voice's. A gesture lasts about one to two and a half seconds, then the character goes back to what it was doing; a new one replaces it. During a Wifedive refusal, other gestures wait until the head shakes finish. In a voice call, the voice model often answers in words ("Sure, waving now", "Hi there!") and does not pass the request on. So the droid also plays what it says it does:
- It says it makes a gesture: `wave`, `waves` or `waving`; `nod`, `nods` or `nodding`; "shake my head"; "thumbs up".
- Or you asked for one of those ("can you wave?", "nod if you agree") and its reply does not refuse ("I can't", "I won't"). The gesture plays when the reply's first phrase ends.

The droid plays each gesture at most once a reply, and only from words that name a movement, never from the mood. A gesture already playing is not started again when the brain's tool asks for it too.

To add a gesture, or change a built-in one, put a definition in Echo's emote format (format 1: a `name`, a `description` the brain reads, `duration_ms` from 300 to 8000, and 2 to 32 `keyframes` from 0 to `duration_ms`) in a file named `<name>.json` in an `emotes` folder beside the droid's `vrm` file (a character pack plays only the gestures its manifest maps). Names are lowercase letters, digits and `_`. The brain sees the folder's gestures when its next conversation starts; a file that is not a valid definition of its name is skipped, and the worker logs why. The eyes play a small hop for a gesture of their own.

With no window open the tool answers [`NO_AVATAR_PAGE`](../reference/errors.md#no_avatar_page), and a name that is no gesture [`UNKNOWN_GESTURE`](../reference/errors.md#unknown_gesture); the droid says so.

### Hanging up

Say goodbye, or ask the droid to hang up or end the call, and it says a short goodbye and hangs up itself. Its Codex brain has an `end_call` tool. On GPT-Live (`live`) the call starts with a rule that tells GPT-Live to hand hanging up to the brain. When the tool is called, the worker waits until the droid has stopped speaking for a second, so the goodbye is heard, but never more than 6 seconds. Then it ends the session as End call does: the call button says **Call ended** and the falling tone plays. The tool is offered only when `voice` is `live` or `realtime`. In a text request (a Port OS message, or `voice = "off"`) there is no call: the tool answers that there is nothing to hang up and hangs up nothing.

### Surfaces

The droid can show a card in its window: a light's status with a button to turn it off, a list, a timer. Ask for one ("show me a card with the kitchen light status and a button to turn it off") and its Codex brain draws it with its `show_surface` tool; other agents and scripts show one with the `generative-ui` interface ([below](#6-the-droid-and-other-agents)). In the default narrow window the card covers the top of the face; in a window 640 px or wider it sits beside it. The × puts it away (it can be shown again by an update); a new card replaces the old one, and a new card brings the window forward.

**Buttons.** Clicking a button asks the droid, as if you had said it: the click becomes a turn, `Screen action <name> on surface <id>. Context: {...}. Screen data: {...}`, with the button's event name, its context (values bound to the card's data filled in) and the card's data. The droid then does what the button says, for example turns the light off through `portos mcp`, and may update the card. While the droid is busy with a turn, a click does nothing; the page only names the card and the button, and the droid reads the action from the card it holds.

**What is drawn.** Only the components of the droid's catalog: Text (Markdown headings and emphasis only), Image (`https://` only), Icon (the interface's names), Row, Column, List, Card, Divider and Button, and Timer with the TV catalog. Every text is shown as text, never as HTML, and nothing in a card runs code. Anything else is refused with a typed error ([`UNSUPPORTED_COMPONENT`](../reference/errors.md#unsupported_component), [`A2UI_INVALID`](../reference/errors.md#a2ui_invalid)) and nothing of the call is drawn. Cards stay in memory only, until they are closed or the droid stops.

## 3. Use your own character

With no character, the droid is a pair of glowing eyes. On Windows and macOS, Port OS comes with four characters, each with its own voice: Claudia, a 2D character and the droid's default, and three VRM characters, Vita, Shibu and Shino. The tray's **Choose agent…** offers them and the eyes; see [the tray launcher](cli.md#the-tray-launcher-portos-tray).

Claudia is drawn by her [character pack](../reference/character-pack.md): she idles, sleeps and wakes, listens, thinks and speaks with her mouth following the voice. Gestures play as her own animations: `happy` and `thumbs_up` celebrate, `surprised` looks confused, `thinking` thinks, `sad`, `nod`, `shake_head` and `wave` have animations of their own. She uses WebGL, and a slower 2D canvas where WebGL is not available. While a character loads, the window says **Loading…**; if her pack cannot be drawn, the window shows the eyes.

A VRM character is drawn without the thin dark outline and white rim VRoid gives its models (MToon's outline and rim matcap), at all times: the pointer over the character no longer shows them. The model file is not changed. (The tray's Choose agent... still shows them on a character while the pointer or the keyboard is on it.)

To use a VRM character of your own (VRM 0.x or 1.0, at most 48 MiB):

```sh
portos agent avatar my-character.vrm
```

The file is checked, copied to `<home>/instances/agent/data/avatar.vrm`, and set as `vrm` (and `character` removed). A file that is not a VRM is refused with exit code 3 ([`VRM_INVALID`](../reference/errors.md#vrm_invalid), [`VRM_TOO_LARGE`](../reference/errors.md#vrm_too_large)). If the configured file goes missing later, the droid shows the eyes again.

A [character pack](../reference/character-pack.md) of your own, a folder with a `character.json`, installs the same way:

```sh
portos agent avatar --trust my-character/
```

The pack is checked (its manifest and every file's size and SHA-256), copied to `<home>/instances/agent/data/character`, and set as `character` (and `vrm` removed). A pack runs its own script in the droid's window, so it needs `--trust`: without it, `avatar` refuses with exit code 8 ([`CHARACTER_UNTRUSTED`](../reference/errors.md#character_untrusted)) and changes nothing. A pack that breaks the format is refused with exit code 3 ([`CHARACTER_NOT_FOUND`](../reference/errors.md#character_not_found), [`CHARACTER_INVALID`](../reference/errors.md#character_invalid), [`CHARACTER_TOO_LARGE`](../reference/errors.md#character_too_large)), and one of a newer format or a reserved kind with exit code 1 ([`CHARACTER_UNSUPPORTED`](../reference/errors.md#character_unsupported)). Archives are not read; unpack one first.

## 4. The wake word

The wake word is learned from your own recordings. Record yourself saying it three or more times, each in its own WAV file (any rate or channel count; 16-bit PCM or 32-bit float), with only the word in each, between 0.25 and 3 seconds long once silence is trimmed:

```sh
portos agent wake-enroll hey-droid-1.wav hey-droid-2.wav hey-droid-3.wav
```

This writes `<home>/instances/agent/data/wake.json` and sets `wake_engine = "template"` and `wake_model` to it. A recording that is silent, too short or too long is refused with exit code 3 ([`WAKE_ENROLL_INVALID`](../reference/errors.md#wake_enroll_invalid)).

The matcher compares what the microphone hears with each recording (MFCC features aligned with dynamic time warping) and wakes when the similarity reaches `wake_threshold`, from 0 to 1 (default 0.5). Raise it if the droid wakes by itself; lower it if it misses you. After a wake it stays deaf for 1.5 seconds. Everything runs on this computer; no audio leaves it until a session starts a voice call.

Other wake settings:

- `wake_engine = "tone"` wakes on a sustained 1 kHz tone (at least 300 ms), for tests and demos.
- `wake_engine = "off"` turns the wake word off; click the character instead.
- `wake_wav` reads wake audio from a WAV file instead of the microphone, played once at real-time pace, for tests and demos.
- `microphone_device` picks the input device whose name contains it (any case); by default, the system's default input.

If the microphone cannot be opened, the droid still starts, without the wake word, and `portos instances list` shows it degraded with the reason.

## 5. Settings

The settings most people change are in the tray's **Droid settings…** window (also **Settings…** in the droid window's **⋯** menu), and in `portos agent settings`:

- **Voice model** (first): **Talk to** offers Skydive, GPT Live, GPT Realtime, [Grok Voice](#grok-voice) and Off. Unset is GPT Live; Wifedive's setup picks Skydive. With Skydive the page hides GPT Live's own settings (the voice, its instructions, **Delegate agent**, the camera and the quiet time) and shows **Screen and microphone**; with GPT Live it is the other way round.
- **Character & voice:** the character (its button opens Choose agent… to change it), the voice (`voice_name`), with ▶ for a sample of the voices the agents use, and **Voice agent instructions**: your persona and instructions for the live voice (`live_instructions`, up to 4,000 characters). GPT-Live hears them first, when each call starts; Port OS's own rules for gestures and the camera still follow them.
- **Delegate agent:** **Delegate agent instructions**, more instructions for Codex, the droid's delegate agent (`codex_instructions`, up to 8,000 characters), added to the end of its `AGENTS.md` under "Your person's own instructions"; its model (`model`) and reasoning effort (`codex_reasoning_effort`). The window shows what Codex is told already, and lists the models the droid's Codex offers once it has signed in.
- **Behaviour:** the camera (`camera`), the sounds when a call starts and ends (`sounds`), and how long a quiet conversation lasts (`session_idle_seconds`). The window puts the quiet time in its range (5 to 3600 seconds) when you leave the field or save; empty is the default, 30.
- **Screen and microphone** (only with a `wifedive` instance and Skydive chosen; saved in that instance, which restarts): the screen the agent can see and use (`display`; Off, or the main display, the only one a call can use in this version; a new grant needs **I understand that it can click and type anywhere on this display** ticked), the microphone (`microphone`; Windows' default, or one by name), **Record calls on this computer** (`record`, off by default: each call's screen, microphone and Skydive's replies are kept in the instance's data folder for replay; nothing is uploaded), how many seconds an administrator prompt may pause a call (`secure_desktop_wait_ms`, 1 to 600, put in its range like the quiet time), and **Send anonymous usage statistics** (`analytics`), with **See exactly what is sent** ([usage statistics](cli.md#usage-statistics)). The other wifedive tuning keys stay in the instance's file ([reference](../reference/config.md#wifedive-plugin-settings-config)).

**The voices offered** for ChatGPT are the ones the droid's Codex lists (`thread/realtime/listVoices`): its GPT-Live (`v3`) voices with `voice = "live"`, Japanese, Korean and other languages' voices among them (Codex 0.171 lists 26, such as `himari`, `miko`, `hanul` and `leher`), and its Realtime API (`v2`) voices with `voice = "realtime"`. Codex gives only their names, so the menu shows each by its name. The droid asks Codex as Codex starts and keeps the list in its data folder (`voices.json`); when the window opens with a list older than 10 minutes, `portos agent settings` asks the running droid again (`list-voices`, waiting up to 4 seconds). When Codex cannot be asked (the droid is not running, or its Codex is too old for `listVoices`), the window offers Port OS's built-in lists, Codex 0.171's, and its ⓘ says so. A voice you choose goes to Codex as it is. On `live`, a voice Codex's list does not have is left out of the call, so your ChatGPT account's voice speaks rather than the call failing; on `realtime`, it falls back to `marin`.

The voice is set for the droid's calls only, never for your ChatGPT account. Port OS's Echo now speaks with the account's voice and changes it with Codex's `account/voiceSettings`, because Codex 0.174 stopped taking a voice for each call. The droid does not: the Codex it runs (0.171) still takes a voice for each call and has no `account/voiceSettings`, and writing the account's voice would change it in every ChatGPT app you use.

Each instruction field has a **Prompting guide ↗** link to OpenAI's guide for that kind of agent (the [Realtime prompting guide](https://developers.openai.com/cookbook/examples/realtime_prompting_guide) and the [Codex prompting guide](https://developers.openai.com/cookbook/examples/gpt-5/codex_prompting_guide)), which opens in your browser. An ⓘ beside a setting's name explains it on hover or keyboard focus.

```sh
portos agent settings                       # what they are now
portos agent settings set live_instructions="You are Captain Droid. Say ahoy when you answer." codex_reasoning_effort=high
portos agent settings set live_instructions=   # back to none
```

Each change is checked before anything is saved: a value that is wrong or too long is refused (exit code 2; in the window, the field says why). Saving changes the droid's instance through the local API, so the droid restarts with the new settings: they apply from your next call, and a call in progress ends. Every setting takes effect this way; none needs Port OS restarted.

The droid's instance is `config/instances.d/agent.toml`. Its `[config]` keys:

| Key | Type | Default | Meaning |
|---|---|---|---|
| `name` | string | `"Droid"` | The droid's name: the device's display name, and its name in `AGENTS.md`. |
| `codex_path` | string | the Codex Port OS ships beside the worker, then `PATH` | The Codex executable. `setup --codex` sets it. |
| `portos_path` | string | beside the worker, then `PATH` | The `portos` the droid's Codex starts as its MCP server. `setup` sets it. |
| `model` | string | the default of the models Codex lists for your account | The Codex model for agent turns. Unset, the droid asks Codex which models your account has and uses the one Codex marks as its default (the daemon log says which). |
| `voice` | `"live"`, `"realtime"`, `"grok"`, `"wifedive"` or `"off"` | `"live"` | See [talk to it](#2-talk-to-it). `wifedive` needs the `wifedive` plugin ([the wifedive call](#the-wifedive-call)). |
| `voice_name` | string | the voice's own | The voice it speaks in, such as `juniper` or `himari` on `live` or `cedar` on `realtime`: any voice the droid's Codex lists (see [the voices offered](#5-settings)). The tray's Choose agent… sets it. Your ChatGPT account's voice is not changed. |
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
| `live_instructions` | string, at most 4,000 characters | none | Your persona and instructions for the voice: the first thing GPT-Live is told on each call (`voice = "live"`), before Port OS's own rules, which stay. Not used on `realtime` or `off`. |
| `codex_instructions` | string, at most 8,000 characters | none | More instructions for the droid's Codex brain, added to the end of its `AGENTS.md`. Where they disagree with how its tools work, the tools' rules win. |
| `codex_reasoning_effort` | `"minimal"`, `"low"`, `"medium"`, `"high"`, `"xhigh"`, `"max"` or `"ultra"` | Codex's default | How hard Codex thinks on agent turns (`model_reasoning_effort` in its `config.toml`). Not every model takes every effort; the settings window offers the ones the chosen model lists. |
| `camera` | bool | `false` | During a voice call, the droid can look through the camera when asked (its `camera` tool); on `realtime` a frame also goes to the realtime model when you start speaking. See [the camera](#the-camera). |
| `wake_engine` | `"template"`, `"tone"` or `"off"` | `"template"` | See [the wake word](#4-the-wake-word). |
| `wake_model` | string | none | The enrolled wake word (`wake.json`). Required with `template`. |
| `wake_threshold` | number, 0 to 1 | `0.5` | How close to a recording the audio must be to wake. |
| `wake_wav` | string | none | Read wake audio from this WAV file instead of the microphone. |
| `microphone_device` | string | the default input | Part of the input device's name, any case. |
| `avatar` | `"window"` or `"none"` | `"window"` | `none` opens no window; the avatar page is still served on loopback (tests, or another screen). |
| `avatar_port` | integer, 0 to 65535 | `0` | The avatar page server's loopback port; 0 picks a free one. |
| `vrm` | string | none (the eyes) | The character's `.vrm` file. `portos agent avatar` and the tray's Choose agent… set it. |
| `character` | string | Claudia, for a new droid on Windows and macOS | The character pack's folder, drawn instead of `vrm`. `portos agent avatar --trust`, `portos agent setup` and the tray's Choose agent… set it. See [character packs](../reference/character-pack.md). |
| `session_idle_seconds` | integer, 5 to 3600 | `30` | How long a session without a voice call up (or any session, with `hang_up_when_quiet`) waits without activity before it ends. Setting up the voice call counts as activity, and so does work the call asked Codex to do (opening an app, say), for up to 15 minutes. |
| `hang_up_when_quiet` | bool | `false` | End a voice call after `session_idle_seconds` of quiet. Off, a ChatGPT call stays until you hang up or the droid does. Grok always uses `grok_session_idle_seconds`. |
| `unattended` | bool | `true` | Safeguards off: Codex runs with full access and never asks for approval. `false` keeps Codex's workspace sandbox and approvals. |

For example, the droid with the wake word off and no voice, as an instance file:

```text
schema_version = 1

[instance]
id = "agent"
plugin = "agent"
version = "0.1.0"

[config]
portos_path = "C:\\Program Files\\PortOS\\portos.exe"
wake_engine = "off"
voice = "off"
```

`portos agent settings set`, `portos agent avatar` and `portos agent wake-enroll` change these keys for you; a running daemon applies the change by restarting the droid.

## 6. The droid and other agents

The droid is a Port OS device: route `agent/assistant`, named after `name`, with the `assistant-session` and `generative-ui` interfaces. Its attributes are `state` (`setup`, `idle`, `listening`, `thinking`, `speaking` or `error`), `session-id` and `origin` (`wake`, `user` or `port-os`).

**Claude (or any MCP client) to the droid.** With [`portos mcp`](local-mcp-codex-claude.md) added to Claude Code, Claude calls the `control` tool with target `"Droid"`, message `"assistant-session/start-session"` and this body:

```json
{ "initialText": "Turn off the kitchen light and tell me when it's done." }
```

`start-session` starts the session a click on **Talk** starts, for the `voice` you chose, and the text goes into it as your first words:

- **The droid asleep (no session).** The droid's window opens if it was closed and comes forward (even if it was minimized), the page plays Talk's sound and makes Talk's call, with **Connecting…** and **End call** as for a click, and the call stays up until someone hangs up, as for a click.
  - `voice = "live"` (GPT-Live): the droid's Codex answers the text first, then the page makes the call, and as soon as it is up the text and that answer go into it (`thread/realtime/appendText`, then `thread/realtime/appendSpeech`), and GPT-Live says the answer, about a second after the connect chime. The reply's `state` is `thinking`.
  - `voice = "grok"` sends `initialText` (up to 65,536 UTF-8 bytes) as a user turn after the window connects. The initial state is `listening`.
  - `voice = "realtime"` (Realtime API): once the call is up, the page sends the text into it as your words and asks for a reply, and the voice answers it. The reply's `state` is `listening`.
  - `voice = "off"`: no call. The text is a turn, and its answer is shown as a caption. The reply's `state` is `thinking`.
  - `voice = "wifedive"`: refused with [`WIFEDIVE_NOT_AVAILABLE`](../reference/errors.md#wifedive_not_available) (type `UNAVAILABLE`, exit code 1 from `portos devices control`); nothing starts. Start the call with `portos wifedive start`, or send it text with `portos wifedive say <TEXT>`.
- **A session already open** (the user's call, or another agent's): no second call. On GPT-Live the droid's Codex answers the text, then the text and the answer go into the call (`thread/realtime/appendText` as your words, then `thread/realtime/appendSpeech`), and GPT-Live says the answer. On the Realtime API the page sends the text into the call once the droid has finished what it is saying. The reply's `sessionId` is the open session's.
- **No `initialText`**: the session alone, as a click on Talk starts it (`state` `listening`).

Nothing is ever said in the computer's own voice: with a voice, the call says it; with `voice = "off"`, the answer is a caption. If the call cannot be made, it fails as a click's call does: the window shows the same error, the worker logs why (`agent: voice call refused: …` when Codex is not ready), and the session idles out.

**"Your code just finished."** To have the droid tell you when Claude Code finishes, give Claude Code a [Stop hook](https://docs.claude.com/en/docs/claude-code/hooks) that runs:

```sh
portos devices control Droid assistant-session start-session --body '{"initialText": "Tell me in one short sentence that my Claude Code task just finished."}'
```

The droid calls you (or speaks into the call you are on) and says it. The reply to `start-session` comes at once: `{sessionId, state}`, with `state` as above. From a terminal the same is:

```sh
portos devices control Droid assistant-session start-session --body '{"initialText": "What is on my calendar?"}'
portos devices control Droid assistant-session end-session --body '{"sessionId": "s-1"}'
```

With `voice = "wifedive"`, `end-session` with the droid's `session-id` during a call (`wifedive-1`, …) ends the call (`end-call`).

While the droid's Codex is answering a text (`state` `thinking`), or a text is still waiting for its call to connect, another `start-session` with `initialText` is refused with [`AGENT_BUSY`](../reference/errors.md#agent_busy) (exit code 7); it is not queued. While the droid is speaking in a call, a text is taken: on GPT-Live its answer goes into the call when the droid's Codex has it, and on the Realtime API the page sends it when the droid stops speaking.

**The droid to Claude and Codex.** The droid's `AGENTS.md` tells it to hand coding work to `codex exec --cd <repo> "<task>"` or `claude -p "<task>"`, and to ask Claude what it has done with `claude -p --continue "<question>"` (or `--resume <session-id>`) in the repository. These are the `codex` and `claude` on its `PATH`; the doctor reports whether `claude` is there.

**Local droid controls.** Five more messages on `assistant-session` are Port OS Desktop's own, for local clients such as the [tray launcher](cli.md#the-tray-launcher-portos-tray). From Port OS Cloud or an MCP client they are refused with [`LOCAL_ONLY`](../reference/errors.md#local_only). `show-avatar` opens the droid's window if it is closed and brings it to the front; `close-avatar` closes it (the instance keeps running, and the wake word still opens it). Neither takes a body or starts a session. `list-voices` asks the droid's Codex for its voices now, keeps them for the settings, and answers `list-voices-response` with `{live, realtime, source: "codex", fetchedAt}`; a Codex that cannot list them is [`CODEX_REFUSED`](../reference/errors.md#codex_refused), and a droid whose Codex has not started is [`AGENT_NOT_READY`](../reference/errors.md#agent_not_ready).

```sh
portos devices control Droid assistant-session show-avatar
```

`usage` returns the [plan snapshot](../reference/local-api.md#plan-usage). `sign-in` opens the droid and checks whether you need a new device code. If the window cannot start, `show-avatar` and `sign-in` fail with [`AVATAR_WINDOW_FAILED`](../reference/errors.md#avatar_window_failed).

**Showing a card in the droid's window.** The route also has the canonical `generative-ui` interface 1.0, whose configuration says what the window draws (`catalogIds`, `maxPayloadBytes` 512 KiB, and a `display` of 360×480 at `TEN_FOOT`, the only viewing distance the interface has). `show-surface` replaces the card with a new one, `update-surface` changes it (components by id, or the data model at a JSON Pointer), `close-surface` takes it away, `get-surface` answers `get-surface-response` (the card's components, data model, `sequence` and `visible`) and `get-components` answers `get-components-response` (each component's properties as JSON Schema, and how it is drawn). The bodies are the interface's: `{"surfaceId", "a2ui": [A2UI 1.0 messages]}`.

```sh
portos devices control Droid generative-ui show-surface --body '{"surfaceId": "hello", "a2ui": [
  {"version": "1.0", "createSurface": {"surfaceId": "hello", "catalogId": "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json"}},
  {"version": "1.0", "updateComponents": {"surfaceId": "hello", "components": [
    {"id": "root", "component": "Card", "child": "text"},
    {"id": "text", "component": "Text", "text": "## Hello"}]}}]}'
portos devices control Droid generative-ui get-surface --body '{}'
portos devices control Droid generative-ui close-surface --body '{"surfaceId": "hello"}'
```

Interface 1.0 has no interactive components and no message for a user's action. Button is the droid's own addition, as on Port OS Echo: its `action` is `{"event": {"name", "context"}}` and a click goes to the droid's brain as a turn ([buttons](#surfaces)), not back to the agent that showed the card. A bad call is refused whole with `INVALID_PARAMS` (exit code 2); updating or closing a card the droid no longer shows is [`SURFACE_NOT_HELD`](../reference/errors.md#surface_not_held) (exit code 7).

**The droid to your devices.** Its Codex has `portos mcp` (this home) as its `portos` MCP server, so it can find and control devices like any MCP client. MCP policy applies to it: to let it use computer use, set `[mcp] allow_computer_use = true` (see [Policy](cli.md#policy)).

## Troubleshooting

- `portos agent doctor` says what is missing. `portos instances list` shows the instance's state and, when degraded, why (Codex stopped, no wake word, no microphone).
- The window shows "Sign in to ChatGPT" with a code: finish the sign-in, or run `portos agent setup --copy-codex-auth`.
- A command the droid ran may or may not have finished when Codex stops in the middle of a turn ([`CODEX_LOST`](../reference/errors.md#codex_lost)); check before asking again.
- Hanging up the voice call, or ending the session, while the droid works on a text request stops that request ([`TURN_CANCELLED`](../reference/errors.md#turn_cancelled)); it may have done part of it.
- Codex's own messages appear in the daemon's log, prefixed `codex:` (`portos logs`).
- A Codex that has stopped answering (seen after hours on a busy machine) is restarted by the droid. When Codex does not answer starting a conversation within 10 seconds, or another request (reading the account, starting or ending a call, sending a turn) within 30, the droid kills that `codex app-server`, with any process it started, and starts a fresh one; the log says `agent: codex did not answer <method>; restarting it`, then `agent: codex restarted`. A call waits for this and is started on the fresh Codex, so a click still connects, only later; if the fresh Codex does not answer either, the call fails with [`CODEX_TIMEOUT`](../reference/errors.md#codex_timeout) and the next click tries a third. The conversation so far is lost with the old Codex. A turn that was already sent is never sent again ([`CODEX_LOST`](../reference/errors.md#codex_lost)). If Codex does not start again, the instance shows it as stopped; `portos instances restart agent` starts it.
- A Codex that does not start is started again, without a restart of the instance. Under heavy load, a fresh `codex app-server` once never answered its first request, `initialize`, and the droid stayed degraded until the instance was restarted. Now, when Codex does not answer `initialize` in time, or exits as it starts, the droid kills it, with any process it started (on Windows too when it had already exited), and tries again after 1 second, then 2, then 5, then every 30 seconds until one starts. The first attempt waits 20 seconds for `initialize`, the second 40 and each later one 60, so a Codex that is slow to start is not killed again and again: after a restart of the droid, Codex once took 10 to 14 seconds to answer, and when every attempt waited only 10 seconds the droid killed each one just before it answered and stayed stuck for three minutes. The log says `agent: starting codex (attempt N)`, then `agent: codex did not start (attempt N): <why>; trying again in <ms> ms`, or `agent: codex started (attempt N)`. Meanwhile the window's caption and `portos instances list` say **Codex is starting (attempt N)**, with the last reason, and the instance is `degraded`; it is healthy again by itself once Codex starts. A click meanwhile shows **Connecting… (Codex is starting)** and waits for Codex, up to 8 seconds, then goes through; if Codex is still not up by then, the window says **Codex is still starting** and the next click tries again. A missing Codex is not tried again: `portos agent doctor` says why. A Codex that stops later is started again the same way: when it stops answering (a call's `thread/start` goes unanswered for 10 seconds, so the droid restarts it, and the fresh one does not answer `initialize` in time either, as happened on a busy machine), or exits, the call or turn going on fails with **Codex stopped** (`CODEX_EXITED`), the log says `agent: codex stopped (<why>); starting it again`, and the droid shows **Starting Codex again** and is ready once Codex starts. Before, it stayed degraded until the instance was restarted.
- The window showed WebView2's **Out of Memory** page (seen after about three and a half hours with Claudia). Her renderer recorded every frame's transforms on a canvas it never drew, so the page's memory grew until it crashed; that is fixed, and the window now watches the page's memory. Every 30 seconds the page reports its JavaScript heap and element count to the window, which, on Windows, also reads its webview's largest process (the page's renderer). The daemon's log (`portos logs`, instance `agent`) has a line `portos-avatar: page memory: heap <n> MB, <n> elements, renderer <n> MB` when the page loads and every ten minutes after; a renderer that keeps growing over hours is a leak worth reporting. Over 768 MB (or a 256 MB heap) the log says `over its soft ceiling` and the page mounts its character again, which drops its canvases and GPU memory (not during a call). Over 1 GB (or a 512 MB heap) it says `over its hard ceiling` and the page reloads, after the call if there is one. If the page stops reporting for three minutes while the window shows (its renderer crashed or hangs), the log says `the page stopped reporting … reloading it`, with the last figures, and the page reloads, so the droid comes back by itself. Crash reports are in `<instance data>\webview\EBWebView\Crashpad\reports`.

Every reason the plugin reports is in the [error reference](../reference/errors.md#agent-droid).
