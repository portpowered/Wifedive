# wifedive — customer experience

Status: proposed (2026-12-15)
Companions: [architecture plan](skydive-windows-plan.md), [PRFAQ](wifedive-prfaq.md),
[README draft](wifedive-readme-draft.md).

This document describes what it is like to install and use wifedive on Windows: the first run, how a
session starts and ends, what the user sees while the model works, and every error state we know of,
with what we say and what the user can do. The words in quotes are draft copy.

`wifedive` is the working name of the open-source fork of portos-desktop that carries the Skydive client.
It reuses the portos-desktop per-user MSI, the tray and its first window, and the droid's window and
character (from portos-echo), renamed where the name shows.

## 1. Who it is for

Someone on Windows 10 (22H2) or 11 who has a ChatGPT account with access to Skydive and wants to talk to
an agent that can see their screen and use their mouse and keyboard. They are comfortable installing an
app from GitHub, but they are not developers and should never need the command line.

## 2. Principles

1. **It is the droid you already have.** wifedive's face is the Port OS droid window: the Echo VRM
   character (or the fallback eyes), the round call button, the status on that button, the error cards,
   the tones, the **⋯** menu and the tray ([the droid guide](guides/agent-avatar.md)). A Skydive session
   is a call with the droid. We add only what a screen-controlling agent needs and the droid does not
   have: the screen border, the cursor badge, ink, review cards and the Spotlight box.
2. **Awake means connected; asleep means nothing is sent.** With no session the character sleeps
   (Echo's `sleeping` pose, or the half-closed breathing eyes), as it does today. From Talk until the
   session ends it is awake and presenting: it listens, thinks, speaks with its mouth moving to the
   model's voice, and looks toward what the model is doing. (Skydive sends no audio back, so the
   speaking state has no source on a Skydive call; see `skydive-impl-plan-wire.md` Task 24.)
3. **Say what it can do before it does it.** The first run states plainly that the model sees the whole
   display and can click and type anywhere on it.
4. **It is always obvious when the model is acting.** An awake character plus a border around the
   controlled display. No silent sessions.
5. **The user always wins.** Touching the mouse or keyboard interrupts it; End call stops it; nothing
   runs while the screen is locked.
6. **Errors use the droid's error card:** a title, one paragraph of what happened and what to do, a code,
   **Details** and **Try again**. "Nothing more will be typed" is a promise we keep (I9 in the plan).

## 3. First run (OOBE)

### 3.0 Download and install

1. The user downloads `wifedive-<version>-windows-x64.msi` from the GitHub releases page.
2. While releases are unsigned, Windows SmartScreen says "Windows protected your PC". The README shows
   the two clicks ("More info", "Run anyway") and says why (unsigned pre-release).
3. The MSI is the portos-desktop per-user MSI, renamed: no administrator rights, no UAC prompt, no
   wizard pages; it installs under `%LOCALAPPDATA%\Programs\wifedive`, adds a **wifedive** Start-menu
   entry, turns on start at sign-in, and starts the tray, which opens its first window.

The Windows MSI and archive bundle the Wifedive plugin. At startup the tray installs the bundle and
adds the `wifedive` instance if needed. On creation it can select `voice = "wifedive"` for a droid
whose voice has never been chosen. Existing `direct_speech`, `direct_screen` and `codex_service_tier`
settings survive setup. Wifedive handles the call independently of those settings. The worker uses the credential file created by the droid's sign-in
step on the next call, even when the worker started before sign-in. The **Your screen** step writes
the display grant. On upgrade the tray confirms that the pinned worker version is ready before setup
continues. If a previous start stopped before apply, **Try again** applies the saved pin.

### 3.1 The tray's first window, with three more steps

On a fresh profile, the tray asks which voice provider to use before starting the droid.
**Continue with Grok** opens xAI sign-in or key verification. The user can clear **Use Grok for
background tasks** to use voice alone. This path skips the ChatGPT and Skydive steps.
Existing installations keep their provider.

**Continue with ChatGPT** shows Port OS starting, then lets the user choose their agent from a
carousel (each says hello in its voice when you click it; none greets by itself on a first install), check Codex and decide about the camera. wifedive keeps that
window and its look, and adds three steps:

| Step | What the user sees | Reused or new |
|---|---|---|
| 1. Starting | One line, **Starting Port OS Wifedive**: no step list and no Port OS sign-in (Wifedive needs no Port OS account). A real failure still shows its error card. | reused, shortened |
| 2. Choose your agent | The character carousel. The chosen character is the one that wakes for Skydive sessions. | reused |
| 3. Sign in with ChatGPT | The droid shows a code and a link. "Use the ChatGPT account that has Skydive access." If you cancel or the code expires, select **Check again** for a new code. Setup never copies credentials. A droid already signed in for Wifedive skips this step. | reused sign-in card |
| 4. Microphone and speaker | The camera step's layout, for the microphone: picker, live level meter, **Play a test sound**, and an echo check ("We'll play a short sound. Please stay quiet."), which recommends headphones when the speakers leak into the microphone. | new step, existing layout |
| 5. Your screen | "Your agent will see this display and can click and type anywhere on it." A thumbnail of each display, the primary one selected. "It can't see or use the lock screen, admin prompts, or apps running as administrator. Close apps you don't want it to see, such as your password manager." The box "I understand that it can click and type anywhere on this display." is ticked already (the primary display is granted unless another is chosen); unticking it holds Next. **Refuse** saves `display = "off"` with no tick needed and goes to step 6. Setup then ends with "Choose a screen in Settings to start a call" (B6). | stores the display choice (plan §9.2) |
| 6. Usage statistics | "wifedive sends anonymous usage statistics (setup steps, session length, error codes, which kinds of tools were used) to help us fix what goes wrong. Never your screen, voice, text or notes." **Continue** keeps it on; **Turn off** turns it off. **See exactly what is sent** links to the event list. Changeable later in Settings. | new step (plan §9.4) |
| 7. Try it | With a grant, the droid opens asleep. "Click your agent, or press Talk, and say: *Circle the clock on my screen.*" Practice waits for a new nontransparent stroke. `inkDrawn` must increase in the current call or reach at least one in a later call. If the call ends without ink, setup says "Didn't see any ink. Try again?" | real call started by the user, skipped after **Refuse** |

The camera step is skipped: Skydive does not use the camera.

## 4. Everyday use

### 4.1 Starting a session

Exactly as a droid call starts today:

| Way | Notes |
|---|---|
| Click the character, or press **Talk** (the round green phone button, bottom right) | the default |
| Say the wake word | once the user has enrolled one (`portos agent wake-enroll`), as today |
| Tray icon, or **Open droid** | opens the window if it was closed |
| Global hotkey, configurable with **Ctrl+Alt+W** offered by default and disabled until enabled | presses Talk, or End call during a call |
| `portos wifedive say "…"` | starts a session with a typed prompt, for scripts and tests |

The tones are the droid's: the rising two-note tone on the click, the chime when the call connects, the
falling tone when it ends, the low falling tone when it fails.

### 4.2 Awake and asleep

| State | Character | Call button (name and hover status) | The screen |
|---|---|---|---|
| **Asleep** (no session) | sleeping pose, or breathing half-closed eyes; no animation cost | green phone, **Talk** | nothing; nothing is sent |
| **Connecting…** | wakes at once and looks at the user | red, **End call: Connecting…**, pulsing | the border appears when the model can see the screen |
| **Listening** | attentive, idle movement | **End call: Listening** | border |
| **Thinking** | the droid's thinking gesture | **End call: Thinking** | border |
| **Working** (new) | turns toward the screen; the cursor badge shows where the model points | **End call: Working** | brighter border while commands run |
| **Speaking** | mouth moves to the model's voice; subtitles as today, from the model's text when the server sends any. No source on Skydive: the server sends no audio | **End call: Speaking** | border |
| **Paused: you're using the mouse** (new) | glances at the user and waits | **End call: Paused** | border dims until the user stops for a moment |
| **Call ended** | goes back to sleep after 2.5 s | **Call ended**, then **Talk** | border, ink and badges removed |

As today there is no status pill, badge or dot over the window: the state is on the call button, read
aloud by a polite live region, and in the character's pose.

The droid window is excluded from screen capture and from the model's input, so the model never sees
or clicks its own face. The window stays where the user put it, on top, and can be moved by its strip.

### 4.3 What only a Skydive call shows

- **The border** around the controlled display while connected, brighter while commands run.
- **The cursor badge**, a small mark beside the pointer while the model moves it.
- **Ink** on a see-through layer above the apps; it never changes anything in an app and clears when
  the call ends.
- **Review cards** at the point the model names: "About to: *Send the email*. Press **Tab** to go ahead
  now." A countdown runs; when it ends, the model carries on. Any other key or a mouse move interrupts.
- **The Spotlight box.** When the model asks for Spotlight, a small search box shows what it types; on
  Enter wifedive brings that app's window forward, or opens the app. "No results" if nothing matches.
- **The input line.** One rounded line under the droid, for typing and talking alike. At rest it shows a
  grey "Control computer" placeholder and a microphone icon on the right. While the microphone is on, the
  icon gives way to a small four-bar level meter that moves with the user's voice and a round black Stop
  button. Typing works in every state; Enter sends the text into the call. Stop ends the call and
  resets the line. When the call ends for any reason (the server, a failed start or text, the worker gone),
  the line goes back to the microphone; an error card still shows as before.

### 4.4 Ending a session

- **End call** on the window, the hotkey, or the tray;
- the model hangs up;
- the screen locks, the user signs out, the computer sleeps, or the display is unplugged;
- the connection is lost (§5).

Every ending releases any key or button the model was holding, removes the border and the ink, plays
the falling tone and puts the character back to sleep. If the user did not end it, an error card says
why.

### 4.5 The ⋯ menu and the tray

The droid's **⋯** menu and the tray offer Choose agent… (setup is there too), Settings…, Usage… and Start at
sign-in; the display grant is changed or revoked in Settings (owner ruling, 2026-12-17: no separate
**Screen…** or **Setup…** items). wifedive adds **Tasks and notes** (a read-only window of the model's
tasks, active, queued or done, with their notes, from the local store, opened as its own standard Port OS window like Usage) and **Report a problem** (saves a
trace without secrets, §6).

On a Grok-only profile, **Usage…** shows a local estimate of voice minutes and calls for the UTC
month. It explains that Wifedive cannot measure background task charges.

For profiles using ChatGPT, **Usage…** shows the plan windows, percent used, reset times, credits and any limit warning.
It refreshes on open, on focus and every 60 seconds. Wifedive closes its reader after each check.
Live updates take precedence over older reads. If one arrives before a complete snapshot, the
droid reads the plan again. A limit warning stays until Codex confirms recovery or you switch accounts.
Sign in checks the account and shows a device code if signed out or if Codex rejects the credentials,
including an API key that cannot read ChatGPT plan usage.
After a failed check, retry in Usage or with `portos agent usage --json` without restarting the droid.

Tasks and notes loads the saved snapshot in pages. Each encrypted note reads “Saved note unavailable
on this device”. End call stays available in the panel while loading, while reading and on failure.

## 5. Error states

Every error the user sees is a droid error card. The title and code are what the card shows; new codes
go into `docs/reference/errors.md` and `crates/portos/src/exit.rs` in the change that adds them
(AGENTS.md). **Try again** presses Talk.

### 5.1 Install and first run

| # | Situation | Card title (code), or where it shows | What they can do |
|---|---|---|---|
| A1 | Microphone access is off in Windows privacy settings | **Couldn't use the microphone** (`MICROPHONE_UNAVAILABLE`, reused), with **Open settings** (`ms-settings:privacy-microphone`); the step re-checks on focus | turn it on, or type instead |
| A2 | No microphone, or another app holds it | **Couldn't use the microphone** (`MICROPHONE_UNAVAILABLE`, reused) | plug one in, close the other app, or type |
| A3 | Echo check fails | in the microphone step: "Your speakers are leaking into your microphone. Use headphones, or your agent may interrupt itself." | continue anyway or use headphones |
| A4 | Sign-in cancelled or timed out | the droid's sign-in card, as today | retry |
| A5 | The account has no Skydive access (the first session gets 403) | **This account can't use Skydive** (`SKYDIVE_NO_ACCESS`) | sign in with another account; nothing was sent but the sign-in |
| A6 | Screen capture unavailable (no Windows Graphics Capture, some remote sessions) | **Can't see this screen** (`SCREEN_CAPTURE_UNAVAILABLE`) | use a supported Windows edition or a local session |

### 5.2 Starting a session

| # | Situation | Card title (code) | What they can do |
|---|---|---|---|
| B1 | Not signed in, or the token cannot be refreshed | **The droid isn't ready** (`AGENT_NOT_READY`, reused); the sign-in card follows | sign in; then Try again |
| B2 | No network | **Couldn't connect** (`CALL_FAILED`, reused), "You're offline." | retry when online |
| B3 | Signalling works but media cannot connect (UDP blocked by a firewall or VPN) | **Couldn't connect** (`CALL_FAILED`), "A firewall or VPN may be blocking OpenAI's media servers." | try another network |
| B4 | Server busy or rate-limited (429, 503) | **OpenAI is busy** (`SKYDIVE_BUSY`) | try again in a minute |
| B5 | Server rejects this client version | **wifedive needs an update** (`SKYDIVE_CLIENT_OUTDATED`) | update |
| B6 | The display grant was revoked or the display is gone | **Choose a screen** (`DISPLAY_GRANT_REQUIRED`), with a button that opens **Screen…** | pick a display |
| B7 | The screen is locked or the secure desktop is up | nothing: the character stays asleep and Talk does nothing until the user is back | unlock |

### 5.3 During a session

| # | Situation | What the user sees | Was anything done? | What they can do |
|---|---|---|---|---|
| C1 | Connection lost | **Call dropped** (`SKYDIVE_CONNECTION_LOST`): "Your keyboard and mouse were released." The model keeps its tasks and notes. | The last action may or may not have finished; the card says so when one was running. | Try again and check the screen |
| C2 | The server closes the session because of a client error (`protocol_error`) | **Something went wrong** (`SKYDIVE_PROTOCOL_ERROR`), with **Report a problem** | as C1 | report; try again |
| C3 | The server ends the session (time limit, policy) | **Call ended**, with the server's reason under Details | — | try again |
| C4 | The model tries to use an app running as administrator | the character shakes its head once; the call goes on; the log names the app | No. | do it yourself, or run the app normally |
| C5 | A UAC prompt, the lock screen or the sign-in screen appears | the character waits (**End call: Paused**); after 30 s (`secure_desktop_wait_ms`) the call ends with **Windows asked for your permission** (`SECURE_DESKTOP`) | No input reached it. | finish the prompt; try again |
| C6 | Resolution, scale or display layout changes | **End call: Working** stays; commands aimed at the old layout are skipped | No. | — |
| C7 | A window hides its contents from capture | nothing on the card; the model sees black where the window is | — | — |
| C8 | The microphone disconnects (or no microphone works) | **Couldn't use the microphone** (`MICROPHONE_UNAVAILABLE`); the call never ends for it and goes on with text: the text box takes typed input, and nothing is sent upstream while the microphone is gone. When a microphone comes back, or Windows switches the default communications microphone, audio resumes on it by itself and the card clears. | — | plug it back in, pick another microphone in Windows, or type |
| C9 | The wifedive worker crashes | **Couldn't reach the droid** (`DROID_UNREACHABLE`, reused): "Your keyboard and mouse were released." The call does not restart by itself. | as C1 | report; try again |
| C10 | The hardware video encoder fails | nothing; wifedive switches to the software encoder. If that fails too: **Can't see this screen** (`SCREEN_CAPTURE_UNAVAILABLE`) | — | report |
| C11 | Saved tasks and notes can't be read at start | **Your saved tasks couldn't be read** (`SKYDIVE_STORE_UNREADABLE`): starting fresh, the old copy kept | — | report |
| C12 | The speaker or headset disconnects | nothing ends: the droid's speech is dropped while there is no speaker (its words still show as text where the server sends them), and the microphone carries on if it still works. When a speaker comes back, or Windows switches the default communications speaker, the droid's voice resumes on it by itself. | — | plug it back in, or pick another speaker in Windows |

The user never sees stale-context skips, inspect timeouts, batch-order errors or other protocol
details. They go to the log and the trace. The model receives `inspection_timeout` when its
still cannot be written or no fresh server start follows the write within the inspect deadline.
If the encoder refuses the still twice, live video continues and the model can inspect again after the timeout.

## 6. Privacy and data, as the user sees it

- **Local call latency:** Wifedive status and slow-action warnings carry command kinds, timings and counts. Status, traces and recordings include the pixel dimensions of written inspect stills. Call content stays out of these diagnostics. Status groups voice and typed responses by action and reports the first actionable decision, estimated visible change, total time and coverage. Control batches do not set decision time. Batches in one tick keep their original receipt times. Explicit releases count toward input timing. A fresh baseline after a gap can restore timing before input. Interruptions preserve completed outcomes and exclude later captures. Interrupted voice commands retain decision timing once the detector confirms when speech ended. If two successful actions could explain the same change, status marks it as ambiguous for both. Local recordings support offline verification.
- **Sent to OpenAI while a session runs:** video of the controlled display, microphone audio, typed
  text, and the tasks, notes and history the model saved, when the server asks for them. Nothing is sent
  when no session is running.
- **Sent to us through Google Analytics:** one anonymous ping when wifedive is installed or updated,
  with a random id that is never stored. Usage statistics, on unless you turned them off in setup or Settings:
  setup steps, session length, error codes and counts of the kinds of tools used. Never your screen,
  voice, text, notes, window or app names. Settings → **See what is sent** shows the last 100 events;
  turning it off stops everything, and `DO_NOT_TRACK=1` is honoured.
- **Kept on this computer:** Wifedive saves tasks, notes, history and settings in the Port OS home.
  At call start, expired items go. Active and referenced tasks stay. By default, up to 50 other
  done tasks from the last seven days stay. Files owned only by removed tasks go with them.
  **Forget history** beside **Record calls** asks for confirmation, clears only the memory store
  and starts the next call fresh. Recordings, traces, call list, settings and screen grant stay.
  In Droid settings, **Delete my data** asks for confirmation and lists what it removed. It clears
  the store, traces, reports, recordings (including screen, audio and text), Wifedive log entries
  (including the droid's call diagnostics and temporary logs),
  call and crash history and the **See what is sent** list. It replaces the statistics ID when
  statistics are on. Settings, input safety files and the shared sign-in stay. During a call it says
  “End the call first” (`SKYDIVE_BUSY`).
- **Problem reports** contain the protocol trace with no tokens, no screen images and no typed text;
  the user sees the file before sending it anywhere.

## 7. Measures of a good experience

| Measure | Target to start with |
|---|---|
| Install to first successful practice session | under 3 minutes for a user with Skydive access |
| Talk to "Listening" | p50 under 2 s, p95 under 4 s |
| End of speech to first audio back | reported as p50 and p95; target set after the first G3 runs |
| End call (button or hotkey) to all input released | under 100 ms |
| Sessions ended by an error the user saw | tracked per error row above, from `wd_error` and `wd_session_end` (plan §9.4) |

## Changes 2026-12-16 (protocol answers)

- C2 also covers a server confirmation for a different session or history. The call stays
  closed and the droid shows **Something went wrong** without displaying either identifier.

- §3.1: Setup shows **Checking Wifedive setup…** while it waits for the current window's first
  Wifedive snapshot. If Wifedive is configured, the wizard shows the microphone, screen grant
  and usage statistics steps. The camera step is shown when the snapshot confirms no instance.

- **Thinking** (§4.2) starts when the server acknowledges typed text or creates a task from
  microphone speech. It ends at the first command batch, completion of the task for that request,
  a physical-input interrupt, a server error, call closing, or 30 seconds, whichever comes first.
  An acknowledgment for a request that already finished leaves the current turn alone.
  **Working** takes priority while commands run.
- C4 and C8 now follow the Wifedive route's `refused` and `microphone` attributes. The droid
  finishes one head shake for each elevated-target refusal, including a final refusal as the
  call ends. A failed start never replays those shakes. Other gestures wait. The microphone card leaves the input line and call controls
  visible, says the call continues with text and clears when voice input resumes.

- The Windows shortcut (§4.1) is configurable in Droid settings and starts off. Ctrl+Alt+W is the suggested chord. Settings shows the saved choice and keeps checking the Windows result while Settings is open. A shortcut held by another app and other Windows registration errors are shown separately.
- The command is `portos wifedive` (owner ruling): `portos wifedive say "…"` above. A dropped
  call still ends with "Call dropped" until the reconnect lands (plan M5).
- For a local Windows build, [the development setup script](development/TESTING.md#try-wifedive-from-a-build)
  provisions the droid and Wifedive in a separate home. It preserves the spelling and comments of an
  existing trust setting, including escaped TOML keys. Setup's **Your screen** step grants the display.
- Spotlight (§4.3) shows the query on the captured overlay and keeps the keys out of the active app.
  Enter brings a matching window forward on the granted display or opens an installed app by name.
  A miss, refused focus or unconfirmed launch shows **No results** for one second and returns
  `failed` with code `execution_failed`. Escape, physical input, a pointer command, another
  hotkey or ten idle seconds closes the box. Only a batch starting with text or a key press continues it.
- The Windows call captures ink and review cards on the granted display. Hover over a drawing (ink
  in about the same place, see the 2026-12-17 changes) to show a small round **×** at its top-right
  corner and click it to remove just that drawing.
  Strokes are smooth curves through the model's points, and a translucent line drawn in several
  commands is one even colour. Other clicks pass through, and the
  foreground app keeps focus. Signed relative points and timed strokes work. Reviews show the
  action, a point marker and a countdown. Wifedive advertises `confirm`. Pressing Tab alone continues
  only the displayed review. A Tab pressed during replacement cannot approve the next card.
  Settings reserves plain Tab for reviews. A modifier held by automation also prevents approval.
  The foreground app receives Tab, which can move focus. Other keys,
  clicks and mouse movement interrupt the batch. The review itself never clicks or types.
  A display change, screen lock, sleep or the end of a call (stop, hangup, a server close, an error
  or a lost connection) clears both ink and reviews. Drawings still being presented when the display changes, the computer
  locks or it goes to sleep fail.
  If Windows confirms destruction while rendering is stalled, capture stops and the call still
  reports its final status. If Windows cannot confirm removal, the worker exits and the host
  reports `SKYDIVE_OVERLAY_TEARDOWN_FAILED`.
- B4, 503 (owner ruling, wire Task 26): a 503 when a call starts stays `OUTCOME_UNKNOWN` (exit 6),
  since the server may hold a session. The card keeps the busy wording, **OpenAI is busy**, and adds
  that wifedive isn't sure the call started (`SKYDIVE_BUSY_UNSURE`). A 429 is B4 as written.
- **Report a problem** remains pending. C2's card says to start a new call and check the log.
  Droid settings offers **Forget history** and **Delete my data**. The CLI requires
  `portos wifedive forget-history --yes` or `portos wifedive delete-data --yes`.
  The worker requires explicit confirmation. The shared sign-in has explanatory text only.
- The daemon writes `logs/daemon.log` and the app-server writes `logs/app-server.log`.
  `portos wifedive history` shows the last 1,000 calls from
  `instances/wifedive/data/calls.jsonl` in the Port OS home, with times, end reasons and counts. Crash records use the latest saved
  call checkpoint and include the process exit code or signal.
- From the CLI, `start --record` records a call locally with screen, audio and conversation text.
  Settings' **Record calls** (`record`) records every call; a new install starts with it on, and an
  instance without the setting does not record. `trace = true` enables a redacted protocol trace with
  event metadata; it is off by default.
- A stalled encoder can reopen during the same call while capture stays active. The receiver holds
  its last picture until the link accepts a new keyframe with its parameter sets. A full link can
  delay that keyframe, and the next keyframe can reuse the retained parameter sets. Wifedive status
  shows encoder and capture restart counts. If a required queue runs out of room, Wifedive status
  shows the queue label, capacity and fill. A local client overload shows the C2 card. A transport
  queue overflow is reported as a lost connection. An outbound event that exceeds 65,536 bytes
  shows the C2 card, with `outbound_oversized` and the encoded size in status.
- C3: Details shows a fixed label for a server reason this version knows (`idle_timeout` is
  `server_idle_timeout`, `session_expired` is `server_time_limit`, `policy_violation` is
  `server_policy`); any other reason is shown as nothing more than "The server ended the call". The
  server's own text never leaves the worker: no attribute, log line or card carries it.
- C2, C3 (Task 32, plan §8.5 M8): a message from the server that this version cannot read (a
  required field missing or of the wrong type, an id over 64 bytes, a receipt not on the inference
  transport, or a memory update without the body the protocol requires) now ends the call with C2,
  as an unknown message type already did, instead of being skipped. A server close is C3 whatever
  its reason says, even a reason longer than 64 bytes, which Details shows as "The server ended the
  call".
- C11 (amended 2026-12-16, wave 3 Task 41): the tasks, notes and history are saved on disk, in
  wifedive's data folder in the Port OS home (`store/state.json` in the instance's data directory),
  not `%LOCALAPPDATA%\wifedive` as §6 first said. Each update is saved before the server hears it was
  kept. Two cases, both `SKYDIVE_STORE_UNREADABLE`:
  - **Read at start** (the row as written): when the worker keeps an unreadable file beside it as
    `state.json.unreadable-<n>`, the call starts fresh and goes on. Successful status includes the
    `notice` attribute, and the droid shows **Your saved tasks couldn't be read** once for that call.
  - **Save during a call** fails: the call ends with **Your tasks couldn't be saved**, and the last
    good copy stays on disk. The worker checks that the saved file and the next session request
    each fit within 8 MiB. If the store could not open, the first save fails this way.
  Ending a call releases held input and stops capture, audio and transport while queued updates
  drain. If the writer is still saving after the shutdown wait, it keeps the store locked until it
  exits.
  The next call starts with the last saved tasks and notes and serves saved history at the revision
  the server requests. Saved items go newest first. Opening history pages skip tasks and notes
  already sent in the call request. For a later revision, the pages include all tasks and notes
  saved at that revision. Once the server accepts the call, Wifedive saves the new history number
  even if no memory updates follow.
- B6: the **Choose a screen** card has a **Screen…** button, which opens Droid settings at the
  display setting (§4.5).

## Changes 2026-12-17 (owner)

- **Ink in the same place is one drawing** (§4.3). Lines of a note, the words and letters of
  handwriting, an underline and the text it underlines join one drawing, closed by one **×**. Ink a
  few lines away starts another; ink that reaches two drawings joins them.
- **Writing over a label replaces it.** A label written on top of an earlier label, on the same line
  or half a line off, removes the earlier one, as on a whiteboard. Strokes on text (an underline, a
  strike-through, a circle, a highlight) keep the text, and a label over a stroke keeps the stroke.
