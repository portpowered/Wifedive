# Changelog

All notable changes to Port OS Desktop are recorded here, in the [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) format. Versions follow the rules in the [release plan](docs/release-plan.md#7-versioning-and-compatibility-rules). Release notes are drafted from this file.

Each release also calls out every change to permissions, data retention, network behaviour or cloud sharing, under **Security and privacy**.

## [Unreleased]

### Added

- [Grok Voice](docs/guides/agent-avatar.md#grok-voice) in setup and Droid settings. Choose the model,
  voice, speed, background agent, instructions and search options. `wifedive grok` opens
  the desktop droid. Its Grok delegate can run a typed task from **Ask Grok** or `--ask`, operate connected
  devices and use explicitly permitted apps without a ChatGPT account.
- New desktop profiles can choose Grok before signing in to ChatGPT and use a voice-only account.
  Usage shows the local voice estimate on Grok-only profiles. Grok Voice can pass recent words and
  corrections to the chosen background agent on the desktop and during an authorized device visit.
- `portos agent computer-access` and the Computer access panel grant or revoke individual
  applications for local MCP clients. macOS can open named apps and web pages within the grant.
  The panel can take you to missing Mac privacy permissions and show the verified helper in Finder.
- The headless runner shares the same voice and agent implementations. `GROK_VOICE` uses
  duplex audio. `GROK_AGENT` adds observations and guarded movement during one RTC visit.
- **Computer use: lists of actions.** `computer-use/perform-actions` does up to 50 mouse and keyboard actions in order
  in an observed window: clicks, double clicks, held clicks, button and key down and up, timed moves and drags,
  scrolling, key presses, text and pauses. `observeAfter` returns the window once it has settled, and `keepHeldMs`
  leaves input down for the next list. The answer says how many actions were done and why a list ended early. See
  [the actions](docs/how-it-works/computer-use.md#the-actions).
- `computer-use/stop-actions` stops a running list at once, and so does `end-session`: neither waits behind it any more.
- Computer use on macOS opens applications by name or bundle ID, and web pages, with `open`.
- `wifedive stream` serves a Ring camera's live picture as an HLS stream on the local network, for a player that takes
  no WebRTC, such as a Chromecast. It opens a port on this computer while it runs, plain HTTP, answers only the one
  address given with `--to`, and stops after an hour at most. `--max-size` scales the
  picture down for a player that takes no more than 720p, for example. The Google Cast plugin's `play-uri` plays it with
  `allow_local_http = true`, off by default, which lets it take plain HTTP from a private IPv4 address. See
  [Show a camera](docs/guides/google-cast.md#show-a-camera).
- The Google Cast plugin can show a live WebRTC stream, such as a droid's view, on a Chromecast or a TV with
  Chromecast built in (`rtc-viewer`, with the device making the offer). It opens a page of ours on the device, which
  you host and register with Google once: set `viewer_app_id`. The page loads Google's Cast library, and asks the STUN
  servers in `viewer_stun`, none by default, for the network's public address. See
  [Show a live stream](docs/guides/google-cast.md#show-a-live-stream).
- The Skydive protocol is written down for clients in other languages: `api/skydive/` has an OpenAPI file for the
  call that creates or re-establishes a session, an AsyncAPI file for every message on the data channel, and a
  profile of the WebRTC connection, with a description of every field. There is a
  [guide](docs/guides/skydive-protocol.md) and a [reference](docs/reference/skydive-protocol.md), and the client's own
  types are generated from the same files (`skydive-protocol`). What the client sends does not change.
- `skydive-roborock` reaches a TURN relay over TCP: `--turn "turn:host:port?transport=tcp"` for
  `join`, `answer` and `check`.
- `droid-runner serve`: runs an agent that drives one device from a container, with nobody at the
  screen. It reports, pauses while a person drives, lets people join and leave as viewers, saves what it
  remembers and ends by itself. It asks Cloudflare's STUN server for its public address, or Twilio's
  when that one does not answer (`--stun`). It is not part of a release yet.
- A droid speaks: what its model writes on the picture is said aloud on the device's speaker, with
  Kyutai's Pocket TTS inside the container. `VOICE_FOLDER=off` keeps it silent.
- A droid speaks while its music or a sound macro plays on a camera, and those are quieter
  meanwhile. The sound to a camera rides out short stalls, holds up to 24 keys at once, and is sent at
  96 kbit/s instead of 64. The desktop panel (`wifedive`) sends its sound to a camera the same way: a key that
  is let go and STOP are heard up to about 80 ms later than before, and one key more than 24 ends the oldest
  one, where it was refused. `skydive-roborock` streams the sounds of its panel to a robot that takes a stream.
- A droid can run on GPT-Live (`MODEL_RUNTIME=GPT_LIVE`): it watches a camera, listens, and talks with its own voice
  through the camera's speaker, for a visit of some minutes. It leaves a note when it hangs up. Port OS places the
  call and keeps the key.
- Somebody can listen to a droid on GPT-Live, not only watch it: a viewer whose offer has audio gets the droid's voice
  through the same relay as the picture, and never the visitor's. With `voice` set to `SCREEN` in the offer, the
  camera stays silent while that viewer is connected, and speaks again within five seconds of it going away. A viewer
  that takes no pictures costs no video encoder.
- A droid whose session may last less than ten minutes (`maxSeconds`) is told 30 seconds before the end, not five
  minutes.
- A droid that hangs up ends its session (`AGENT_FINISHED`). Until now it was called again. One that clicks End session
  ends with `AGENT_FINISHED` too, where it was `USER_STOPPED`. A call that Skydive ends for
  a policy, or for a reason that is not known, ends the run with an error, also where it was made again until now.
  `skydive` tells these ends apart: `Status::reason` is `server_idle_timeout`, `server_time_limit` or `server_policy`
  where it was `server`.
- `skydive` says a text of more than 8,192 bytes in several messages. Until now it was dropped without an error, so a
  droid with that much to be told heard nothing.
- A droid that a flow started (`startedByFlow` in `RUN_CONFIG`) is told to end the session when it is done, and the
  session ends after a minute without an action or a word. It is shown the message that started it (`input`).
- A droid hears: the sound of its device's microphone, a camera's or a robot's, goes to the model, also
  while the droid speaks. `MICROPHONE=off` turns that off.
- `droid-runner instructions` prints what a droid is told by default, and `RUN_CONFIG` can replace those
  texts and set how hard the model thinks before each step (`effort`).
- `droid-runner` keeps its log, crashes included, a trace of what its model was told and did, and a
  recording of what the model saw and heard in the agent's folder, for finding out what went wrong in a
  session. `RECORDING=off` keeps no recording.
- A droid can end its session when it is asked to: its panel has an End session button, which takes two clicks.
- The panel of a droid and of `skydive-roborock` has ready-made gestures from the Ring panel: nod, shake,
  hello, excited, confused and look-around, thinking on a camera, and the sound curious. Nod and shake start
  pinned, and a droid is told of every gesture by name, whatever it has pinned. A saved macro of the same name is kept,
  and saved macros are listed before the built-in ones.
- A droid has a tab for notes, as the desktop panel does, and its notebook is there in its next session, on any
  device. A page takes 1,000 lines of 4,000 points at most, on the desktop too.
- A droid has a MIDI tab: 16 pads that play drums, its saved sounds and its moves, eight patterns of 16 steps, a
  recorder, encoders for tempo, swing, pitch and more, and two octaves of keys. A pattern and the pads that are
  held play on, on the beat, while the droid uses another tab, speaks, or nods to them; they show above the tabs,
  where a click ends them, and end as a held macro does. A move in a pattern is left out while the device does
  something else, is on its way home or is docked. On a speaker that takes whole sounds only, a pattern plays
  once, as a song of 10 s at most. The pads and patterns are there in its next session, on any device: they are
  kept in the agent's folder, in `apps/midi/state.json`.
- A droid's music ends when the camera's speaker breaks off, also when another sound is played at that moment.
- A droid sings: with SING on, on its MIDI tab, what it writes is sung to the keys of the pattern that plays, a word a
  note, over the music and while it nods. A click on Voice above the tabs or STOP ends the song. Only on a speaker that
  takes sound as it comes.
- The owner of a droid chooses which of the MIDI and Notes tabs it has, with `apps` in `RUN_CONFIG`. A droid is not
  told of one that is off, and what it kept there stays as it is.
- A Me tab, for a droid and on the desktop panel, where the agent sees what it is told and changes its name,
  standing instructions, behaviour and effort, from its next session on. A droid's are saved by Port OS, which
  its owner can turn off; on the desktop they are in the session's folder, in `memories/me.json`. A droid
  without a name picks it there, not on the MOVE line.
- A droid can have apps made for itself, when its owner turns them on (`OWN` in `apps`): a My apps tab where it
  orders one in words, opens it, and has it changed, undone or deleted. They are written on the ChatGPT account that
  the droid runs on, by OpenAI's Codex in the droid's container, whose commands run in sandboxes without network. See
  [Own apps](docker/droid-runner/README.md#own-apps).
- A droid's task counts as done once its model has come to rest: the model no longer reports on tasks.
- A macro can be held, on the panel of a droid and of `skydive-roborock`: with Hold on, a click repeats it every
  2 s and a second one lets it go; keeping its button pressed repeats it too, until it comes up. What repeats shows
  above the tabs, on each of them, and a click there ends it; then it says why it ended. Another move, STOP, an
  error, the end of a camera's range, a person who takes over and five minutes without a click or a key end it.
  For a droid's run it is work, with one line at its start and one at its end in the agent's log, and the next run
  is told of it.

### Changed

- **Computer use: one interface for input (breaking for development builds).** `perform-actions` replaces `click`,
  `move-pointer`, `drag`, `scroll`, `type-text`, `press-key` and `wait`, which are refused with
  `UNSUPPORTED_OPERATION`. `list-applications`, `launch-application` (use `open`), `perform-element-action`,
  `set-element-value` and accessibility elements are gone. `observe` and `focus-window` take a `windowId` instead of a
  `target`, and `observe` answers with an `observation`. The helper protocol is version 3, so the worker and helper must
  be of the same version.
- The desktop panel (`wifedive run`) has the MIDI tab of a droid in the place of its piano: drums, the sound macros of
  the session, patterns and two octaves of keys, on this computer, the camera or both. A beat goes on only on the
  camera; this computer plays a pattern once, up to 10 s. Its pads do not move a device. They are kept in the
  session's folder, in `memories/midi.json`. `--application piano` opens it too.
- `skydive-roborock check` names a bad `--turn` as `join` does: `RELAY_UNREACHABLE` when the name
  does not resolve or has no IPv4 address, and `USAGE` (exit code 2) when it is not `host:port`. Both
  were `TURN_NO_ANSWER` (exit code 1).
- The panel for a pan-tilt camera (`skydive-roborock --pan-tilt`, `droid-runner`) has Tilt up and Tilt
  down in place of Forward and Back, which it always refused, and no GO HOME. Its up and down arrow keys
  tilt, and its help line and the model's guide name what a camera can do.
- A held turn or tilt button (or arrow key) of a pan-tilt camera turns it smoothly until it is let go, with
  one `camera/move-ptz` and one `camera/stop-ptz`. It used to repeat 30° steps with a pause after each, and
  tilted once. A press shorter than 150 ms is still one step.

### Removed

- The piano of the desktop panel, and with it **Record performance**, **Replay** and **Save as macro**. The tunes
  saved with it still play, from the Ring tab and on a pad. REC on the MIDI tab records keys into a pattern, on its steps.

### Fixed

- Grok account renewal has a separate timeout from the voice connection. The droid
  shows progress while it checks the account. You can cancel before Wifedive sends
  microphone audio to xAI.
- Replacing the active Grok key or account in settings checks both the saved
  configuration and the proposed changes before overwriting credentials.
- Revoking desktop access can interrupt a busy worker even when all four sessions
  are open. An unconfirmed stop or input release reports `OUTCOME_UNKNOWN`. A
  worker that cannot stop a revoked session shuts down along with its other sessions.
- A droid runner stopping during a slow device command or save shares one shutdown
  deadline across all steps and reserves time to report the end of its visit.
- On macOS, the computer-use helper's own typing and clicks no longer
  interrupt a list of actions with `USER_ACTIVE`.
- Archive updates and rollbacks keep the Windows and macOS tray in sync with Wifedive.
  Restart the tray to use the updated settings.

- The Google Cast plugin plays DASH streams (`.mpd`) with `play-uri`: they were loaded as MP3 audio. HLS streams
  (`.m3u8`) get the same type whatever Python and system the plugin runs on.
- On macOS, a command or window that reaches for a Port OS program just as that program quits finds that nobody is
  there, after a second. It could wait for ever: macOS can report such a connection as made when nobody is behind it.
- `wifedive` in the Linux package (`portos-*-linux-amd64.tar.gz` and the `.deb`) encodes the pictures it sends the
  model about three times faster, as the separate Skydive bundle does: 0.9.0's package was built without NASM,
  so its H.264 encoder had no x86 assembly.
- A pan-tilt camera ends where it began after nodding. It answers a step while it still turns and ignores one
  that comes meanwhile, so a line lost some: each step now goes out a second after the one before it, and later
  after a turn of several steps. A line for a camera may take a minute, not 6 s, and is not dropped after 10 s
  without a click; the lengths shown count its turns. `shake` on a camera is `L15 R30 L15`: a Ring turns in steps
  of 15 degrees, and stayed one off.
- A camera and a Skydive call connect from a container whose only address is link-local
  (169.254.0.0/16), as some hosts give it. They failed with `the packet path has no ICE candidate` and
  `ICE bad candidate: invalid ip`.
- A tilt counts in the panel's `last done`, and a good one clears the last error, as a move does.
- A droid that a person hands back carries on with its open tasks only. It is told that whatever else it was
  asked before, also while the person had it, is off, also when it was reconnecting at that moment.
- A droid hears that a task was called off also when it was reconnecting at that moment.
- A droid's next run no longer goes on with a task that was called off when the last one was stopped, and is
  no longer told to look around first, which turned a camera unasked.
- A droid does what it is asked aloud. It was told to act on typed tasks only, and could neither move nor speak
  before the first one.
- The panel's error about a refused move line goes away with the next line or macro that is taken, or the line
  that gives the droid a name. It stayed until the next move. A line that is too long says "moves and waits", not "driving".
- A camera is no longer sent to a dock when its run ends, so its exit does not say that this failed.

### Security and privacy

- A droid's own apps are off unless its owner turns them on. What the droid asks for, the app's script and what the app
  saved then go to OpenAI on the droid's own ChatGPT sign-in, and so does the camera's picture when an app asks a question
  about it. What is built sees no key, no network and no other file of the droid, and an app reaches devices only when
  the Devices tab is on.

- The macOS input helper checks that its worker is still running before posting new
  input. A revoked session cannot hand held keys to a later task.

- Selecting Grok authorizes direct connections to xAI for credential checks, speech and agent tasks. The agent
  plugin uses either the instance secret `xai-api-key` or a refreshable device authorization
  grant stored in `private/xai/credential`. Account sign-in contacts `auth.x.ai` and requires
  a configured public client. Grok receives microphone audio, typed prompts,
  instructions and tool results. Authorized app windows and explicitly enabled camera snapshots
  can be sent to the selected agent. First-time computer access is scoped to the computer-use
  instance for all local MCP clients. Turning it off closes MCP desktop access even when another
  instance prevents a full config reload. Web and X search and
  conversation resumption are enabled by default on Desktop. Resumption allows up to 30 minutes
  of server-side context retention. The shared Rust provider uses the workspace's existing HTTPS,
  TLS, WebSocket and audio encoding dependencies. The desktop agent uses the existing local MCP
  library to enforce tool permissions, plus `time` and `tempfile` to update local UTC monthly
  connection totals atomically. No usage data is sent to Port OS. No cloud link is required.
- **Computer use stops when you use the computer.** While a session is open, Port OS watches for your own mouse and
  keyboard, and keeps only when they were last used. Using them stops a running list of actions, and a new one waits
  until you have been still for 1.5 seconds.
- **Computer use is offered to Port OS Cloud** when its instance is published. As before, nothing is accepted from
  there unless `[device_client] enabled`, the publication and `[desktop] remote_control` are all on.
- `wifedive stream` opens a port on the local network while it runs, and sends a camera's picture over it as plain,
  unencrypted HTTP. It answers only the one address you name, on a path with a random part. The Google Cast plugin
  still refuses plain HTTP unless `allow_local_http` is set.
- With `transport=tcp`, `skydive-roborock` opens a TCP connection to the TURN relay you name. It is
  not TLS: the media in it is encrypted end to end as before (DTLS-SRTP), and the relay's password
  is never sent, only a hash made with it. The relay's username is readable on the way, as it is over
  UDP.
- `droid-runner` connects only to the API, the model, the STUN server and the relay it is given, and to
  the device's camera. It takes its keys from environment variables, never refreshes them and keeps
  them out of its log. It writes the conversation, a log of what happened, its own log and
  a trace of what the model was told and did to the agent's folder. Those two hold the owner's
  instructions and tasks, and no key or ID.
- `droid-runner` sends the sound of the device's microphone to the model's service, in the same call as its
  pictures, unless `MICROPHONE=off`.
- `droid-runner` records the pictures the model is sent and that sound to the agent's folder, unless
  `RECORDING=off`, and logs neither. It deletes no recording: whoever keeps the folder does.
- A droid on GPT-Live sends the camera's pictures and sound to OpenAI, over a call that Port OS places: the container
  has no key for it. OpenAI's answers can reach the owner's other devices through Port OS. Nothing of the visit is
  recorded or logged; the agent's note about it is kept in the agent's folder.
- A droid's pads and patterns are kept in the agent's folder until whoever keeps the folder deletes them, like its
  notebook.
- The droid's voice runs in its container, without its keys: no text is sent anywhere to be spoken. What
  was said is in the log of what happened.
- Anybody a droid's device can hear can direct the droid, unless `MICROPHONE=off`, and a droid may move
  without being asked.

## [0.9.0] - 2026-12-24

### Added

- The standalone Wifedive CLI ships in Port OS archives, installers and the separate
  Skydive bundles. The Mac build includes a window control helper. See the
  [quickstart](https://github.com/portpowered/Wifedive/blob/v0.9.0/docs/guides/wifedive-quickstart.md).
- Open Ring or Roborock alongside Lights, Piano, Clicker and Notes. The model sees
  the active application panel. Sessions save images, recordings and multi-page
  boards. Drag images, erase items, delete pages and undo the last change.
- Ring has a paged macro editor for movement and sound, optional device-wide
  macros, bounded hold-to-pan and estimated return to origin. Piano uses the
  connected speaker when available. Camera output uses a 64 kbps Opus audio
  profile with mixing headroom and a short drain after each cue.
- Ring accepts arrow-key holds and one-click two-second sweeps. Interactive
  sessions stop motion and stay open after a recoverable error. Happy, Sad
  and Curious use distinct recorded effects.

### Security and privacy

- Live devices use the linked Port OS account or the local Port CLI session.
  Camera connections use STUN and WebRTC. Ring plays startup and shutdown
  cues by default. Each can be muted. Agent runs send the active panel and
  incoming camera audio to Skydive, including while another tab is selected.
  The separate Mac computer-use command needs Accessibility and Screen
  Recording for the applications you allow.
- Optional `--record-voice` saves incoming camera sound to a local WAV and
  enables diagnostic timings. Timings include panel coordinates, gesture
  durations, camera receipts and audio health. They exclude raw media.
- Local media, boards and optional timings are unencrypted in the named
  session. Shared camera macros and cue settings persist across session
  deletion. Small histories travel in the opening snapshot. If the server
  refuses a paged history, the client keeps a local recovery copy and offers
  new items on later calls. Use `--fresh` to clear the conversation and
  recovery copies.

### Upgrade notes

- Change standalone `skydive` commands to `wifedive`. The previous command
  is no longer shipped. Existing session locations and `skydive-roborock`
  stay the same. Keep the Mac helper next to the executable.

### Fixed

- **The Windows Skydive bundle's `.sha256` file** has plain line endings, so `sha256sum -c` accepts it. In
  0.8.5 the check fails, though the checksum in the file is right.
- **A wedged Codex leaves nothing running (Windows):** when the droid restarts a Codex that stopped
  answering, it now ends Codex first and then what Codex had started. Before, a program Codex was
  just starting, or any program of a Codex that had already exited, could keep running.

## [0.8.5] - 2026-12-23

The first release since 0.8.3: 0.8.4 was tagged but never published, because its macOS Skydive
bundle got no runner. This release builds no macOS files (see Upgrade notes).


**Latency: where a Skydive hit's time goes.**

We timed the whole round trip, from a new target appearing to the model's click landing, with
`skydive run --race` and the server's own timestamps in saved sessions: 88 runs, about 10,000 hits.
OpenAI's server works in a loop of two steps, and both happen inside OpenAI:

- **~176 ms thinking per step** (195–245 ms in the afternoon): from the model starting to reason
  about the new picture to it sending the next command.
- **~145 ms wait between steps** (160–210 ms in the afternoon): from a command going out to the
  model starting to reason again. It is the same from home (43 ms network) as next to OpenAI's
  media server (5 ms), and at 15, 30 or 60 frames a second.

Our part (capturing and encoding the picture, sending it, and the click coming back) happens inside
that wait. So once the new picture reaches the server within the wait, a faster client or a closer
server mostly does not shorten a hit: the saved time becomes more waiting. The exception is right
beside the server, where about one hit in five skips part of it. What is left to cut is on
OpenAI's side, or in choosing when and how to call. The best runs come in near 275–310 ms (OpenAI
says 270 ms); the release-build median is 314–334 ms at night and 366–465 ms in the afternoon.

| Variable | Effect size | What we saw | Tried | Verdict |
| --- | --- | --- | --- | --- |
| Time of day | +60 to +150 ms in the afternoon | 3 am: 309 ms median, ~140 ms wait. 1–3 pm: 366–465 ms, 159–212 ms wait, and thinking 198–246 ms | The same setup twice every 2 hours for a day (still running) | Biggest lever we do not control: OpenAI's load |
| Distance to server | Median ~0 ms, mean about 15 ms faster beside the server | Network 33–41 ms from home, 2 ms on an Azure VM beside the media server. Medians are close (319 ms at home, 312 beside the server), but 19% of hits beside the server finish in under 250 ms against 3% at home | Home, Azure West US 2 (Quincy) and West US | Helps some hits: on most, the time saved becomes waiting |
| Effort | 50–60 ms | Debug build: low 340 ms against high 356–384 and xhigh 389–436, with no more misses. `minimal` is refused | low, medium, high, xhigh | Use `low` |
| Picture size | ~0 ms (within ±20 ms noise) | 384×384 and 512×512 both 316 ms; 1024×576 296–307; 256×256 is too small to read the target (14–17 misses a run) | 256×256 to 1920×1080 | Keep 512×512 |
| Frame rate | ~0 ms | 15, 30 and 60 fps waited 176, 160 and 169 ms: a fixed wait, not a frame count | 15, 30, 60 fps | Keep 30 (`--fps` stays, for tests) |
| Which call you get | ±60 ms | Call medians ranged 275–390 ms with nothing changed; a call's first 15 hits predict the rest | Redialling slow calls | Real, but 12 hits are too few to judge a call |
| Sending a changed picture at once | −47 ms at home | Change to send 24.6 → 7.2 ms; home median 369 → 322 ms | Now the default | Shipped in this release |

### Added

- **The `skydive` command line**, in its own bundle per OS and CPU beside the `portos` archives:
  `run --grid` (a game the model walks), `run --race` (measures the model's reaction, with
  `--report FILE`), `run --desktop` (Linux under X11, with a display grant and guarded input; refused
  on Windows and macOS for now), `--effort`, `--fps`, `--size`, saved `--session`s, `check` and `test`.
  See [the CLI guide](docs/guides/cli.md#the-wifedive-command-line).
- **`skydive-roborock`**, a robot vacuum driven by the model through Port OS: a move line, macros
  (letters, words, songs and sounds), Stop and Go home, the robot's camera and microphone, the owner's
  microphone, a panel (`--view`), saved sessions, `measure`, and a pan-tilt camera such as a Ring
  (`--pan-tilt`). It runs on a computer or in its container image on a cloud VM, joined through a TURN
  relay. See [Skydive on a cloud VM](docs/guides/skydive-cloud-vm.md).
- **The Skydive library** (`skydive` crate) for embedding the model in another program. See
  [the library guide](docs/guides/skydive-library.md).
- **`portos cloud token --export`** prints the Port OS Cloud access token alone, for a machine that
  must not hold the refresh token.
- **Linux desktop under X11**: the computer-use plugin's `native` backend (top-level windows,
  screenshots and XTEST input) and Skydive's desktop capture. macOS gets one-display capture through
  ScreenCaptureKit (capture only).

### Changed

- **A changed picture goes out at once.** Skydive sends a picture as soon as it changes rather than
  at the next 30 fps slot, stamped with the time it actually leaves (see the table above).
- Wifedive's engine moved into its own package (`portos-skydive-session`) with the Windows desktop
  parts in `skydive-windows`. The tray app works as before.

### Fixed

- A saved conversation the server refuses while the call connects, or soon after, now starts the
  call again without it instead of ending the run.
- A stop (time up, Ctrl-C, or the other side hanging up) while the call is still connecting ends the
  run normally (exit 0) instead of a handshake timeout.

### Security and privacy

- `skydive` and `skydive-roborock` call OpenAI's realtime service with the ChatGPT sign-in, as
  Wifedive does. `skydive-roborock` also talks to Port OS Cloud for the robot and camera, and to a
  TURN relay when it runs on a cloud VM.
- A cloud VM gets only a short-lived access token (`portos cloud token --export`, or the two-field
  ChatGPT sign-in from `scripts/skydive-signin.py`), never a refresh token.
- Saved sessions and race reports are written only when asked (`--session`, `--report`), on that
  computer. `run --desktop` on Linux needs an explicit display grant before it sends any input.
- No analytics.

### Upgrade notes

- None for the Wifedive tray app on Windows.
- **No macOS build in this release.** GitHub has not had macOS arm64 runners free, so the macOS
  archive, PKG and Skydive bundle are paused; use 0.8.3 on macOS until they come back.
- Code that embedded the engine from `portos-skydive` now finds it in `portos-skydive-session`.

## [0.8.3] - 2026-12-19

- **Call timings.** A new tray window (**Call timings…** in the tray menu, or **Call timings** in
  Droid settings) lists the recorded calls with their start, length, number of actions and build,
  and shows for one call, per action kind, where each response cycle went (Us, App / OS, Network,
  Server (agent)) and our own time by stage, as thin stacked bars and tables (n, avg, p50, p90, p99,
  max). **Open full timeline** opens the call's timeline page. The numbers come from
  `portos wifedive timeline --json`, which now prints both breakdowns under stable keys, the
  recording's length and the build that made it. The tray keeps the pages and numbers in its own
  cache folder, never beside a recording, reuses them after a restart, and removes them with
  **Delete my data**.
- **A server-requested sleep is the server's time.** When an action waited out the agent's own sleep
  or wait command (`waits.sleep_ns`), the timeline used to count it in our client time. It now moves to
  Server (agent), renamed from Server (residual), and shows as its own "server-requested sleep" row,
  not stacked in our stages or in our measured whole. Our other waits (an earlier command still
  running, the outbox, the guard waiting for your input to go quiet) stay ours.

- **Each build says which commit it came from.** Droid settings has one quiet line under Save and
  Cancel, `Port OS Wifedive 0.8.2 · 3b84efb · built 2026-12-19 08:24` (local time, `+dirty` when the
  tree had uncommitted changes), so a locally built installer can be told apart from the last one.
  `portos --version` prints the same stamp (`-V` the version alone), and each new call recording
  notes it in its first row (`data.client` of the `signalling` row). Builds without git say
  `unknown`. The packaging scripts now read the version from `portos -V`. A release build is
  incremental again unless `PORTOS_BUILD_ID` is set (the release workflow sets it, so its binaries
  are always stamped afresh), and `SOURCE_DATE_EPOCH`, when set, is the build time.
- **A click's result no longer waits for the slot its pointer move took.** The server moves the
  pointer onto its target a few ms before it clicks, and the picture with the moved pointer went out
  first, so the click's result waited for the next 1/30 s slot (7 to 9 ms a click in recordings).
  The new `video_hold_early_changes` setting (default `true`) holds a change that cannot show a
  pending click or key press yet, at most `video_hold_steady_ms`, until a picture that can show it
  arrives. Offline, on a simulated 60 Hz call at 30 fps, the wait of a click's result after a move
  falls from 6.8 ms average to 1.7 ms with the avatar hidden (7.8 to 3.7 ms with it shown, where
  the result waits for its 2 ms change reading). Set it to `false` for the old pacing.

- **Clicks are no longer held while the call captures the screen.** The call now captures the
  display with DXGI Desktop Duplication instead of Windows Graphics Capture. While a Graphics
  Capture session runs, Windows holds each mouse button press until the next display refresh, about
  10 ms a click at 60 Hz; Desktop Duplication does not. The pointer is drawn into the pictures (a
  move alone still gives a new one), at most 240 a second, and the droid's windows stay out of them.
  The new `video_capture` setting (`"duplication"`, the default, or `"graphics_capture"`) picks the
  method; when Desktop Duplication cannot start (a rotated display, a picture format it can neither
  copy nor convert such as 10-bit, a display on another GPU, or Windows refusing it) the call uses
  Graphics Capture, and `media.setup.capture` in `portos wifedive status --json`, `calls.jsonl` and
  the log says which method ran and why.
  - A desktop Windows composes in 16-bit float, even on an SDR display, is duplicated too (it fell back with "the duplicated picture is not 8-bit BGRA"): a pointer-only picture reuses the last desktop picture and is stamped at the next refresh after the move (at its arrival if that comes first), and on SDR the first picture is converted to 8-bit sRGB. On an HDR display the call waits up to 1 s for a picture Windows converted, else uses Graphics Capture.
  - The screen video's encode no longer waits for the next screen refresh under Desktop Duplication. The capture thread waited for each picture inside Windows, which held the GPU device the encoder shares, so an encode waited for the next composite. It now asks without waiting and asks again 1 ms later: a picture arrives about 0.5 ms later on average, and a still desktop costs about 1000 short wakeups a second. In a live capture test, a picture's take to encoded fell from 31 to 54 ms p50 (85 to 94 ms p95) to 1.6 to 1.8 ms p50 (3.1 to 3.4 ms p95); in a recorded call the encode averaged 9.0 ms (p90 16.7 ms), against 2.2 ms under Graphics Capture.

- **A click's change no longer waits behind a steady frame.** The screen video stays at 30 fps
  by default, but for `video_hold_steady_ms` (default 100) after the executor injects input no
  steady frame goes out, so the change the input brings goes out the moment it arrives once 1/30 s
  has passed since the last frame. A held steady frame goes out just after the first composite
  once the hold ends. Setting `video_after_action_ms` (default 0, off) lets the first picture
  composed after an input skip its up-to-2 ms change reading; it is off because a picture where
  only the avatar redrew would then take the slot. Set `video_hold_steady_ms` to `0` for the old
  pacing. The encoders' H.264 level follows `video_max_fps`, so raising it
  keeps the stream in spec. Recorded `send_reason` is now `change`, `after_action`, `steady` or
  `keyframe`, and `portos wifedive timeline` shows composition → send and the send-slot wait
  (`arrived_to_encoder_us`) for each. Offline, on a simulated 60 Hz call at 30 fps, the wait
  from an input's first changed picture arriving to its encode falls from 9.5 ms average to
  4.6 ms on a quiet screen with the avatar hidden; on a busy screen, or with the avatar redrawing
  on every composite, the gain is small (about 9 to 10 ms either way). The wait of all changed
  frames is unchanged at 30 fps; at `video_max_fps` 60 it falls to under 0.5 ms average.

- **Recording a call no longer works on the call's threads.** The transport thread now hands the
  recording the frame and microphone samples it sends instead of copying them, the writer no longer
  has to be woken for each packet, and the files are written in batches about once a second instead
  of a write per row and file (four per media packet). Offline, on fakes, a recorded call's tick
  times, `SendInput` steps, frame send times and command round trips match an unrecorded one's
  within noise (`tests/trace_overhead.rs`), and the writer keeps up where it used to drop rows. The
  files' contents are unchanged; a call in progress has its files up to a second behind.
- **The screen video encodes faster.** The H.264 encoder now favours speed over quality
  (`encoder_quality_vs_speed`, default `0`, the fastest), the device that captures, scales and
  encodes asks Windows for the highest GPU priority (`video_gpu_priority`, default `7`), the
  encoder's events are handled on Windows's "Games" multimedia work queue, and the media thread
  runs above normal priority without power throttling. On an RTX 4090 the local encode bench
  measured the hardware encoder at 1080p down from 4.5 ms to 3.6 ms on average when the GPU is
  idle, and from 2.8 ms to 1.8 ms (p99 3.7 ms to 2.7 ms) when it is busy; nearly all of it comes
  from the speed setting. A setting the
  encoder or Windows refuses is skipped. `portos wifedive status --json` and each call history
  entry give what took effect as `media.setup`: each encoder's name, the settings it took and
  refused, the GPU priority and the thread's priority. A local-only bench
  (`local_only_encode_bench_1080p`) runs the real encoder on synthetic frames.

- **The character's avatar no longer counts as the screen changing.** Its window is still
  captured and sent, but change detection now leaves out the tiles it covers. A picture in which
  only the avatar redrew goes out as a steady frame, does not end a click's wait for the expected
  picture, and is not taken for an action's visible effect. Recorded `e2e.frame_sample` rows give
  the number of tiles left out as `masked`. A picture counts as a change only when a tile outside
  the avatar changed: small differences below the detector's threshold (scaling noise, the cursor)
  no longer make it one, the pacer now waits for the picture's change reading (up to 2 ms) also
  when it arrives after the gap, and the reading is handed to the GPU at once instead of with the
  next encode. Before this every picture went out as `change` while the avatar was shown.
- **Frame composition times are no longer after the frame arrived.** Windows stamps a captured
  picture with the display refresh it will be shown at, about 12 ms after the picture reaches us at
  60 Hz. The composition time is now the refresh before that, never after the picture's arrival, so
  `composed_to_arrived_us` is no longer negative and recorded `e2e.action_stages` rows are
  `stages_version` 4. `video_predict_refreshes` now defaults to 1, the same picture the old
  default of 2 named on the old stamps.
- **The timeline's charts take an action's own change only when it is the action's.** An
  app-specific change counts for an action only before the next action's input and the next
  command; otherwise the action is measured on the first new composite after its input, and each
  chart says how many actions used each basis and why. A response cycle whose server residual is
  negative is left out under its own reason, and an older recording's composition stamp after the
  picture's arrival counts as the arrival. The guide notes that the 64 × 32 change detector cannot
  see small UI changes, so most clicks show no app-specific change.

- **The timeline shows where a command's time goes.** `portos wifedive timeline` adds two charts
  above its tables, each switchable by action kind: the response cycle split into our client, the
  app and Windows, the network round trip and the server's residual, and our own time for one action
  split into decode, queueing, dispatch, each `SendInput`, the app's change, capture, the encoder's
  wait, encode and hand-off. Each shows average, p90, p99 and max with the measured whole, n, a
  tooltip per segment and a table. A cycle counts only while the model's next command is part of the
  same turn: one that crosses user speech, an interruption, a spoken summary, a task change or
  another batch's command is left out and counted by reason. Older recordings take the queue,
  dispatch and button down → up from the stamps they have, show the frame as one combined stage and
  count actions whose stamps are out of order as invalid; what they lack shows as not recorded.
- **A large memory update no longer holds up the call.** The chunks of a big update from the
  model are now decoded off the call's loop as they arrive, so a command sent right behind an
  8 MiB update starts within two loop steps instead of waiting about 0.7 s, and the loop's step
  stays well under a millisecond while the update comes in.
- **The call's loop shows its tick times.** `portos wifedive status --json` and each
  `portos wifedive history` entry now give the loop's tick time (`tickP50Us`, `tickP99Us`,
  `tickMaxUs`, `ticksOver2ms`, `ticksOver5ms`), how late it woke (`wakeLateP99Us`,
  `wakeLateMaxUs`, `wakesLateOver1ms`) and `timerFallbacks`; the daemon log's call-end lines have
  them too, and a recorded call gets an `e2e.slow_tick` row for each tick over 2 ms.
- **The call's loop keeps its 5 ms step on a busy computer.** On Windows its thread now joins the
  "Games" multimedia (MMCSS) task, or runs at the highest normal priority if it cannot, and opts
  out of power throttling (EcoQoS), so Windows does not slow it down as background work.

### Security and privacy

- Calls capture the same screen as before, now through DXGI Desktop Duplication (Windows Graphics
  Capture when it cannot start). Nothing new is captured or sent.
- **Call timings** keeps each call's numbers and pages in the tray's own cache folder on this
  computer, and **Delete my data** removes them. Nothing from it leaves the computer.
- `portos --version`, Droid settings and each new call recording name the commit that built the
  app. Recordings stay on this computer.
- No new network access, permissions or analytics.

### Upgrade notes

- None.

## [0.8.2] - 2026-12-18

- **No ChatGPT sign-in card for someone signed in to Codex.** With the Skydive voice, the character
  no longer shows the device-code card when you are signed in to Codex already
  (`~/.codex/auth.json`, or `CODEX_HOME`): it reads your plan from that sign-in, as calls do. 0.8.1
  fixed this for setup and calls, but not for the character.
- **Setup's microphone step works on a first run.** "Windows default microphone" opened no
  microphone before Windows had granted the setup window the microphone, so the step showed
  "Couldn't use the microphone" (`MICROPHONE_UNAVAILABLE`) and Try again failed the same way. It now
  opens the default microphone, asks for the permission, and switches to a microphone picked by name
  once names show. The card's Details now say which step failed and why.

### Security and privacy

- The character's Codex sign-in check, plan reading and any sign-in now use your own Codex home
  (`~/.codex`, or `CODEX_HOME`) when you are signed in there, with the Skydive voice only. The
  credentials still go only to `https://chatgpt.com`. No new network access, permissions or data
  kept.

### Upgrade notes

- None.

## [0.8.1] - 2026-12-18

- **No second Codex sign-in.** With the Skydive voice, setup skips its Codex sign-in when you are
  signed in to Codex already (`~/.codex/auth.json`, or `CODEX_HOME`), and calls use that sign-in.
  You are asked for a device code only with no Codex sign-in at all, or with the GPT Live voice.
- **A README that says what WifeDive is:** the launch video, a click race against Skydive and a
  person, known issues, a components diagram by kind of data, its architecture (lag compensation,
  the 5 ms tick, threads, history, testing, safety and privacy) and click timing diagrams.
- **Steadier tests.** Seven timing tests that failed now and then on slow CI runners wait for what
  they test instead of racing it.

### Security and privacy

- A Skydive call's sign-in is now read from your own Codex home (`~/.codex/auth.json`, or
  `CODEX_HOME`) when that file exists, before the droid's private copy. The credentials still go
  only to `https://chatgpt.com`. No new network access, permissions or data kept.

### Upgrade notes

- None. If you signed in through setup before, calls now use your own Codex sign-in when you have
  one; the droid's copy stays and is used when you do not.

## [0.8.0] - 2026-12-17

The first public beta of Port OS Wifedive on Windows.

- **Smoother video to the agent.** Frames are sent in step with the screen's own refreshes, at any
  refresh rate, instead of on a fixed 33 ms clock. A changed screen reaches the agent sooner. New
  settings: `video_base_fps` and `video_max_fps` (1–240, default 30) and `video_predict_refreshes`
  (default 2, 0 turns prediction off). Status and recordings show the pacing, NACK/PLI and loss counts,
  the connection round trip and the remote candidate type.
- **A resting hand no longer interrupts the agent.** Mouse moves under `pointer_deadzone_px` (default 8
  logical pixels, scaled by display DPI; 0 turns it off) are not counted as you taking over. Clicks, the
  wheel, drags and keys always count. Status reports physical, injected and ignored events.
- **Labels write themselves in.** The agent's text labels appear left to right on a rounded background
  that grows with the text, and appear at once when Windows' **Show animations** is off.
- **Performance stats under the droid.** Turn on **Show performance stats** in Droid settings, Ease of
  use, to see clicks per second, clicks per minute and average reaction time during a call.
  `portos wifedive status --json` reports the same in `perf`. Changing the setting restarts the worker
  and ends a call in progress.
- **The droid shows in screen recordings.** OBS and other capture tools now see the droid's window, as
  they already saw the ink.
- **Downloads.** Each release also carries `portos-windows-x64.msi`, a fixed-name copy of the installer,
  so `releases/latest/download/portos-windows-x64.msi` always serves the newest build.

- The Windows app is now Port OS Wifedive, and the repository is `portpowered/portos-wifedive` (the old
  `portos-desktop` links redirect). The installer is `portos-wifedive-<version>-windows-x64.msi`; it
  upgrades an existing install in place. The `portos` command, program names, the `%LOCALAPPDATA%\portos`
  folder, plugin ids and the upgrade code keep their names.

- The Windows app is called Port OS Wifedive: the installer's product name, the Start-menu shortcut
  (the MSI also removes an old `Port OS.lnk`), the tray tooltip, the tray windows' titles and the
  messages that name the app. The `portos` command, program names, folders, registry keys, the
  upgrade code, Port OS Cloud and your Port OS account keep their names.
- Port OS starts faster. Plugin file digests are cached between starts, so the 450 MB droid
  release is not hashed on every launch. A release is hashed again only when a file's size or
  modification time changes.
- After an install, the tray now also replaces an outdated droid release of the same version,
  so call controls and menus match the installed build.
- When the Skydive server refuses a call's saved history, later calls start without earlier
  items instead of failing the same way each time. Tasks, files and revision are kept.

- Open **Usage…** in the droid menu or tray, or run `portos agent usage [--json]`, to check
  ChatGPT plan usage, resets, credits and limit warnings. **Sign in** checks the account
  and shows a device code when you need to reconnect. Refreshes keep newer live
  updates and wait for Codex to confirm that a limit has cleared. You can retry
  after a failed account check without restarting the droid. If Codex has only an
  API key, **Sign in** can now start ChatGPT login. Switching accounts clears
  the previous plan’s warning. Early updates no longer leave out reset times or credits.

- Wifedive status groups request-to-decision, decision-to-visible and total response times by input source and action, with sample counts and exclusions. It separates overlapping submissions within a tick, ignores control batches for decision timing and tracks input timing for explicit releases. A fresh baseline before input restores visual timing after a capture gap. Interrupted voice commands retain decision timing after speech confirmation. Two actions that could explain the same change now report it as ambiguous even after an interruption.
- Fixed a Wifedive history reply that could cause the server to close later calls with
  `protocol_error`. Opening history pages skip tasks and files already sent in the call request.
  Pages for a later revision include newly saved tasks and files. Saved items go newest first.
  Existing saved history stays in place.
- Wifedive now refuses to open a call if the server confirms a different session or history.
- Wifedive now advertises review prompts. Press Tab alone to continue immediately or let the
  countdown finish. Tab only continues the card on screen. Modifiers held by automation prevent
  approval, and Settings reserves plain Tab for reviews. The foreground app also receives Tab
  and may move focus.

- Wifedive Spotlight now shows the agent's query on the shared display, brings a matching window
  forward or opens an installed app by name. The query stays out of Windows Search and the focused app.
  Enter reports a failure if the app is missing or Wifedive cannot confirm focus or launch.

- Wifedive waits for a successful inspect keyframe write and a fresh server start before reporting success. An encoder that repeatedly omits parameter sets no longer blocks live video. Status, traces and recordings show the written picture’s dimensions.

- Wifedive status shows per-stage call latency and the ten slowest actions, with separate scheduler waits, capture stalls and encoder timings. The local daemon log
  records a rate-limited timing breakdown above the configured threshold (250 ms by default). Capture stalls include repeated or dropped frames and use the current turn for an immediately due inspect. Inspect preparation starts at still selection. Warnings distinguish a refused result enqueue from a pending str0m write and account for visual feedback already sent.

### Added

- **Wifedive Tasks and notes.** Open the droid's **⋯** menu to read saved tasks and plaintext notes during or after a call. Encrypted notes appear as **Saved note unavailable on this device**. Large snapshots load in pages, and **End call** stays available in the panel.
- **Configurable Wifedive shortcut on Windows.** Droid settings starts with **Ctrl+Alt+W** in the shortcut field and the shortcut off. When enabled, the shortcut starts or ends a call while the droid window is open. Settings keeps checking activation while it is open and shows whether Windows granted the shortcut, another app holds it, or Windows returned another error. Repeated presses can share a held modifier without interrupting the model.

- **Ink in Windows Wifedive calls.** The model's annotations appear on the granted display and in its capture. Hover near painted pixels to close just that group. Labels keep their background colors. Missing selections or clipboard contents now produce a failed command result. Other clicks pass through to the app underneath. Ink supports signed relative points and timed strokes. Review cards and their countdown appear in the same capture. Ink clears when the display changes, the computer locks or sleeps, or the call ends.
- **Wifedive is set up when the Windows tray starts.** The tray installs the bundled release and sets the first-run voice for a droid whose voice was never chosen. A bundle upgrade preserves instance settings and custom release pins. The tray checks that the worker is ready before showing setup. See [the tray launcher](docs/guides/cli.md#the-tray-launcher-portos-tray).

- **Try Wifedive from a Windows build.** `scripts/wifedive-dev.ps1` installs the built agent and Wifedive plugins in a separate home and opens tray setup. Reruns preserve the droid's other settings and pick up changed builds. The trust edit supports quoted and escaped TOML keys, preserves line endings, and waits for any other trust edit in the same home to finish. With `-Msi`, the script builds the same per-user installer as the release, installs the local build and opens tray setup. See [Try wifedive from a build](docs/guides/cli.md#try-wifedive-from-a-build).
- **Thinking during wifedive calls.** The droid shows **End call: Thinking** after the server accepts a typed or microphone request and **End call: Working** while desktop commands run. Interrupting with the mouse or keyboard clears Thinking. The open call's status includes a `thinking` flag.
- **Try Wifedive from a Windows build.** `scripts/wifedive-dev.ps1` installs the built agent and Wifedive plugins in a separate home and opens tray setup. Reruns preserve the droid's other settings and pick up changed builds. The trust edit supports quoted and escaped TOML keys, preserves line endings, and waits for any other trust edit in the same home to finish. See [Try wifedive from a build](docs/development/TESTING.md#try-wifedive-from-a-build).
- `portos instances update --merge` changes selected instance settings and keeps the existing values for all other settings.
- **Computer use: act and see in one message.** Every input message (`click`, `drag`, `scroll`, `type-text`, `press-key` and the element actions) takes `"observe": true`, or `{include?, responseFormat?, settleMs?}`, and its result then has `observation`: the window once it stops changing (two captures 80 ms apart match, or `settleMs`, default 1500, has passed). An agent needs one tool call per step instead of two. A capture that fails after the input is `observationError`, and the input still ran. The droid is told to use it. See [observe, act, observe](docs/how-it-works/computer-use.md#observe-act-observe).
- **Droid: faster brain and direct speech (prototype).** `codex_service_tier` (`default`, `priority`, `flex` or `ultrafast`) sets Codex's `service_tier`; `priority` took a see-and-click step on `gpt-6.1-terra` from about 1.7 s to 1.2 s. With `direct_speech = true` on a GPT-Live call, the brain hears each line you say itself, as a new turn or, while it works, before its next step without being stopped; GPT-Live only listens and says the brain's messages. The droid's own `model`, effort and tier now win over a personal `~/.codex/config.toml` that Codex loads as a project layer. A wrong tier is the new [`SERVICE_TIER_INVALID`](docs/reference/errors.md#service_tier_invalid).
- **Computer use: shorter steps.** Session and observation IDs are short (`s1a2b3c`, `o4`), an input with no `target` acts on its observation's window, and `focus-window` takes `target: {appId}` alone (the application's first window) and `"observe"`, so an agent starts work in one call. With the droid's new instructions, drawing six lines in Paint went from 20 steps to 11. `observe` with no `target` captures the allowed window in front, `list-windows` with no `appId` lists every allowed window (front first), and an observation names its window's `title`.
- **Droid: "what's on my screen?" in about a second.** With `direct_screen = true` on a direct call, each line you say reaches the brain with a picture of the allowed window in front and the IDs to act on it, so it answers in one step instead of looking first: about 1.2 s from the end of the question, down from 2 to 4 s. When GPT-Live hands a line over before its transcript arrives (often by 2 to 6 s), the droid takes whichever comes first and drops the other, so each line is answered once; GPT-Live no longer says its own "let me check". The brain is told not to say what it is about to do, only answers and results.
- **Droid: drawing by voice.** The droid draws a path with a pencil or the app's shape tools, uses one drag per segment with a line tool, and checks and fixes what it drew. A line GPT-Live hands over and then transcribes up to 90 seconds later is answered once.
- **Droid: the first sentence is heard sooner.** On a direct call, each sentence of the brain's reply is spoken as soon as it is written, instead of after the whole reply.
- **Droid: a gesture no longer delays the answer.** The droid was told to call `gesture` before answering. That cost a whole model step, about 2 seconds, before the first word. It now answers first and gestures in the same reply. On Terra, the first word of a reply with a gesture now comes after 0.9 s instead of 3.2 s.
- **Computer use: captures are JPEG and always fit.** A busy window used to come out as a PNG over the 512 KiB inline limit. When that happened, `observe` failed and the droid could not see the screen. Windows captures are now JPEG, three to five times smaller, made by a built-in encoder with no new dependency. A capture still too big is sent at a lower quality, then smaller. `mimeType` says `image/jpeg`.
- **Droid: a call stays up.** A voice call no longer ends after `session_idle_seconds` of quiet: it lasts until you hang up, or the droid does when you say goodbye. `hang_up_when_quiet = true` brings back the old behaviour. A session whose call is not up yet still ends after `session_idle_seconds`.
- **Droid: `call_wav`.** On Windows, the droid window's microphone can play a WAV file during a call instead of the real microphone, for tests and demos of a voice call.
- **Sign in to Port OS in setup.** The setup window has a required **Sign in to Port OS** step after Port OS starts: **Sign in** opens the Port OS sign-in page with the code already in it, you approve this computer, and the window goes on to your agent by itself. The code is shown small for signing in on another device. A failed sign-in (no network, too slow, declined) is an error card with **Try again**. A computer already linked skips the step. The command line and the daemon still work without signing in.
- **Readings over Chinese, Japanese and Korean subtitles.** A subtitle line in Chinese, Japanese or Korean shows its reading above the text as ruby, as Echo does: furigana over kanji, pinyin with tone marks over Chinese characters, and romanization over hangul; none over kana or Latin text. The droid's worker reads the line from dictionaries built into it, with no network (Echo's `echo-ruby`, vendored as `crates/portos-ruby`; its data is from IPADIC, Unicode's Unihan and `phrase-pinyin-data`, whose licences ship in `plugins/agent/licenses/`), and the window asks it for each line (`POST /v1/readings`). The droid's plugin grows by about 1.9 MB. See [Subtitles](docs/guides/agent-avatar.md#subtitles).
- **Computer use opens applications and web pages by name.** The new `computer-use/open` message starts an installed application by the name a person would use (`chrome`, `Google Chrome`, `notepad`), a web page in the default browser, or a page in a named browser, in one step and without observing or clicking. The application it finds, the default browser included, must be in the instance's `allowed_apps` ([`TARGET_NOT_ALLOWED`](docs/reference/errors.md#target_not_allowed) otherwise); one that is not installed is the new [`UNKNOWN_APPLICATION`](docs/reference/errors.md#unknown_application) (exit code 7). It takes only a name and an `http`/`https` address, never a path, a command line or another kind of link. On Windows it finds programs through App Paths and the search path. See [opening applications and pages](docs/how-it-works/computer-use.md#opening-applications-and-pages).
- **Sonos plays a URL.** The Sonos plugin now has `media-player/play-uri`, with the body Google Cast's takes (`{"uri": "https://...", "title"?, "sourceType"?: "FILE" | "LIVE_STREAM", "offsetInMilliseconds"?}`), so the droid can put music on a Sonos player. A `FILE` is loaded with UPnP `SetAVTransportURI` and played; a `LIVE_STREAM` (an MP3 stream such as internet radio) is sent as Sonos radio, `x-rincon-mp3radio://` before the whole https URL. As for Cast, the URL must be `https://` with no user name or password. It goes to the coordinator of the player's group, as `play` does, and leaves the volume alone. A refusal is `UNAVAILABLE` (`UPNP_ERROR_714` when the player does not take that kind of file or stream); a lost answer is `OUTCOME_UNKNOWN`. See [the Sonos guide](docs/guides/sonos.md#3-control-your-players).
- **`portos cloud link --no-wait`** asks the running daemon to start the link and prints its code and sign-in page at once; the daemon waits for approval, and `portos cloud status` follows it. A link that could not start is now reported by `cloud status` too (`lastLinkError`).

### Changed

- Droid settings opens with **Talk to**: Skydive or GPT Live (the droid's `voice`). With Skydive, GPT Live's own settings are hidden and the Skydive section shows, now with **Record calls on this computer** (wifedive's `record`).
- Wifedive's on-screen text (`text1`) is drawn in Manrope semibold, plain in the command's colour (black by default) with no outline, the same on every computer. It replaces the Segoe UI GDI text.
- The daemon log names the code the Skydive server gave when it ends a call (`server said …`), when it is a plain code.
- With `voice = "wifedive"`, the droid's input line runs the full width of the window and is the only call control. Its microphone starts a call and its Stop ends one, so the separate green Talk button is gone. The droid's **⋯** menu and the tray menu no longer have **Screen…** or **Setup…**: the screen a call may see is set in Droid settings, and setup is part of Choose agent.

- **Wifedive calls show when the microphone is unavailable.** The card leaves room to type even in a short window and clears when voice input resumes. The droid finishes one head shake for each refused step targeting an app running as administrator, even as the call ends. A failed start no longer repeats the previous call's head shakes.
- **A Wifedive call ends when the server sends what it cannot read.** A message from the server with a required field missing or of the wrong type, an id over 64 bytes, a receipt not on the inference transport, or a memory update without the body the protocol requires now ends the call with `protocol_error` (**Something went wrong**), as an unknown message already did, instead of being skipped. A malformed command fails only itself (`invalid_command`), even when it is also stale, and a hotkey is accepted when it follows the keymap's grammar: a whole name or modifiers joined to one key (`cmd+space`, `cmd+left`), of any length; a name outside it, such as an `fn` chord with no meaning (`fn+a`), is an invalid command. A chord the keymap refuses as policy, such as force quit, is accepted and refused when it runs. A server close with any reason ends the call; one this version does not know, or longer than 64 bytes, shows as `server`. See [`portos wifedive`](docs/guides/cli.md#commands) and [the Skydive core spec](docs/skydive-core-spec.md).
- **The droid ships its own Codex.** On Windows and macOS the agent plugin now carries OpenAI's Codex 0.175.0 (`codex` and `codex-code-mode-host`, with Codex's licence and notice) beside its worker, and the droid uses it ahead of any Codex on your `PATH`, so it runs the version Port OS was tested with and you no longer install Codex yourself. `codex_path` (`portos agent setup --codex`) still overrides it, for example with the patched Codex `voice = "realtime"` needs; the shipped one is the stock release. `portos agent doctor` says which Codex is in use (`(bundled with Port OS)`, `(codex_path)` or `(from PATH)`; `--json` adds `codex.source` and `bundled_codex`) and advises when it is not the shipped one. The version and the SHA-256 of every release asset are pinned in `codex.release`; packaging downloads them from GitHub and refuses any that differ, and `scripts/codex_bump.py` moves the pin. The download grows by about 155 MB on Windows and 133–144 MB on macOS (447 MB and 340–361 MB unpacked). The release SBOM lists Codex. See [Set it up](docs/guides/agent-avatar.md#1-set-it-up).
- **The droid's window opens where you expect it.** The first time ever (setting Port OS up) it opens in the middle of the main screen; after that in the bottom-right corner, above the taskbar; and once you have moved it, where you left it, as long as a screen still shows that spot. Before, the system placed it. See [Resizing the window](docs/guides/agent-avatar.md#resizing-the-window).
- **The droid's captions sit beside the call button.** Its captions and notes such as **Starting Codex** are now on the call button's row, to its left, as the subtitles are, instead of above it.
- **`start-session` starts the droid's call, and the call says the answer.** An agent's `start-session` (Claude's Stop hook, an MCP client, Port OS Cloud) now starts the session a click on **Talk** starts for the `voice`: the window opens if it was closed, the page plays Talk's sound and makes the call, and `initialText` goes into it as the user's words. On GPT-Live the droid's Codex answers the text first, and once the call is up the text and the answer go into it, which GPT-Live says at once (given in the call's start, it took GPT-Live some 17 seconds to say it); on the Realtime API the page sends the text into the call and the voice answers it; with `voice = "off"` the answer is a caption, as before. With a call already up there is no second call: on GPT-Live the text and the answer go into it (`thread/realtime/appendText`, then `thread/realtime/appendSpeech`), so the answer is heard instead of only running a turn nobody heard; on the Realtime API the page sends the text when the droid stops speaking. A text still waiting for its call is [`AGENT_BUSY`](docs/reference/errors.md#agent_busy) for another. The page no longer reads answers in the computer's own voice. See [The droid and other agents](docs/guides/agent-avatar.md#6-the-droid-and-other-agents).
- **Droid settings offers every voice Codex has.** The Voice menu listed ten GPT-Live voices written into Port OS; it now lists the voices the droid's Codex lists (`thread/realtime/listVoices`), so the Japanese, Korean and other languages' voices are there too (26 on Codex 0.171, such as Himari, Miko, Hanul and Leher), and the Realtime API's on `voice = "realtime"`. The droid asks Codex as it starts and keeps the list (`voices.json` in its data folder); opening the window with a list older than 10 minutes asks the running droid again, with the new local-only `list-voices` message. When Codex cannot be asked, the window offers Codex 0.171's lists and says so. A chosen voice goes to Codex unchanged, and a Realtime API voice Codex lists is no longer replaced by `marin`. On GPT-Live a voice Codex does not list is left out, so the account's voice speaks instead of the call failing. `portos agent settings --json` adds `voicesFrom` (`codex` or `fallback`). New internal error `CODEX_VOICES_UNEXPECTED`. See [the voices offered](docs/guides/agent-avatar.md#5-settings).
- **A calmer setup window.** The header of the setup window and Choose agent... is the Port OS logo and the window's title alone: the line under it (**Starting up. This takes a few seconds.**, **Something went wrong while starting.**) is gone. While Port OS starts, the window shows only the steps (**Starting Port OS**, **Setting up your agent**, **Ready**), with the error card under them when the start fails: the second, larger logo and the heading over them (**Starting Port OS**, **Port OS did not start**, **Port OS is ready**) are gone, and the steps no longer float in an empty card. A screen reader still hears the step, or that the start failed and why. See [the tray launcher](docs/guides/cli.md#the-tray-launcher-portos-tray).
- **Error cards read as one message.** The title is bold at the top, with no **!**; what happened and what to do are one paragraph, with where to look if it keeps happening last. The code is no longer a **Code: X** line under the title: it is small, in the code face, at the bottom left beside **Details** (which opens the original message), on the line of the buttons, and can still be selected and copied. In the droid's window the **Dismiss** button is now an **×** at the card's top right, and Escape dismisses the card too. The same in the setup window, Choose agent..., the Codex step and Droid settings. See [the droid](docs/guides/agent-avatar.md#2-talk-to-it).
- **A tidier Droid settings window.** Less text and aligned rows: the subtitle under **Droid settings** and the descriptions and hints under the fields are gone; where a setting needs explaining, an ⓘ beside its name shows it on hover or keyboard focus. Every setting is a row of one height, its name on the left and its control on the right, like the Behaviour switches: **Character** shows the character's name and a small button that opens Choose agent… (the big **Choose agent…** button is gone), and **Voice** has its menu and ▶. The menus have their own caret with room on its right. **End a conversation after this many seconds of quiet** is a row like the others with a − / + number field; a number out of range is made 5 or 3600 when you leave the field or save, instead of being refused, and empty shows the default, 30. The live voice's instructions are now **Voice agent instructions** (under Character & voice; the Live voice section is gone) and the Codex instructions **Delegate agent instructions** (in the **Delegate agent** section, formerly Codex subagent), each with a **Prompting guide ↗** link to OpenAI's Realtime or Codex prompting guide, opened in your browser (the window opens only those two pages). See [the tray](docs/guides/cli.md#the-tray-launcher-portos-tray).
- **The Droid settings and setup windows can be maximized.** Both have the usual minimize, maximize and close buttons (on macOS, the green button makes them full screen), and the setup and Choose agent window can now be made bigger too, never smaller than its 520 × 720. Their content stays centred, at most 640 px (settings) or 720 px (setup) wide, with Save and Cancel at the bottom.
- **Droid window: the subtitles sit beside the call button.** They are on the call button's row, to its left and centred in the room there, instead of above it, and never cover it; a line of two rows grows upward from the bottom of the window. In the narrowest windows the type gets smaller, down to 14 px, so the line still fits. See [Subtitles](docs/guides/agent-avatar.md#subtitles).
- **Droid window: no status pill.** The pill with a dot at the top of the window (**Connecting…**, **Listening**, **Call ended**) is gone, with its dots and badges. The call button says where a call is instead: hover it for the status, and it pulses while the call connects. Screen readers still hear each change. See [Talk to it](docs/guides/agent-avatar.md#2-talk-to-it).
- **Droid window: a VRM character has no outline.** The thin dark outline and white rim VRoid gives its models no longer fade in while the pointer is over the character: they are never drawn in the droid's window. The tray's Choose agent... still shows them on hover.
- **Droid window: the call button sits in the bottom-right corner.** It was centred at the bottom, where it covered the character's mouth (Claudia's, or a VRM character cropped to the head). It stays clear of the corner's resize grip.
- **Every error card says what went wrong and what to do.** The setup window's start, Choose agent..., the Codex step, Droid settings and the droid's own window show one card for a failure: a short title, **Code: X**, what happened and what to do in plain words, the original message under **Details**, and **Try again** at its bottom right (the droid's window adds **Dismiss**). For example, a Port OS without the droid's plugin now says **Couldn't set up the droid** / **Port OS couldn't find the droid's plugin that comes with it.** / **Reinstall Port OS, then try again.** instead of the `portos agent setup` command's words. A code the window does not know shows **Error** and **Something went wrong.**, with `portos doctor` and `logs\daemon.log` to look at. In the droid's window the card replaces the 8-second **Couldn't connect: …** pill and the microphone notices, and stays until you dismiss it or try again; the droid's error state gets it too, with the droid's code (the frame's new `reason`). The card is `assets/brand/error-card.css` and `errors.js`. See [the droid](docs/guides/agent-avatar.md#2-talk-to-it).

### Fixed

- Tests that drive the avatar page in headless Chrome or Edge no longer play sound on the computer's speakers.
- Direct GPT-Live calls discard late answers from earlier calls. If Codex disconnects after receiving a request, the droid keeps the `OUTCOME_UNKNOWN` warning visible through restart. Windows rejects clicks based on an outdated JPEG scale.
- Installing a rebuilt Port OS package with the same Wifedive version no longer fails setup with WIFEDIVE_SETUP_FAILED. While no daemon runs, setup replaces the Wifedive copy it installed itself. A release in use, or one changed by hand, is still never replaced.

- **Wifedive setup after an upgrade.** Installing a newer build over one with the same droid version no longer stops setup with **Could not set the droid's voice to wifedive**. Setup brings in the bundled droid release before it sets the voice, and leaves the voice for a later start if the droid is still running the old files.
- Wifedive setup preserves both choices when microphone and display saves overlap. The screen step waits for its display grant to finish saving.
- **Wifedive annotation shutdown.** A stalled presenter no longer delays call cleanup after Windows destroys its window. If Windows cannot confirm removal, the host reports `SKYDIVE_OVERLAY_TEARDOWN_FAILED` even when a slow call history write is still in progress.

- Wifedive clears visible ink before ending a call on lock or sleep, even if the renderer stalls. Drawings still in progress when their display changes now fail.

- Setup waits for the initial link status before enabling Port OS sign-in. It keeps following the link through approval until the daemon has stored it.
- **Wifedive tolerates bursts of mouse motion and ready commands.** A stalled Media Foundation
  encoder can reopen during the call while capture stays active. The receiver holds its last
  decoded picture until the link accepts a new keyframe. If the link is full, the next keyframe
  can reuse the parameter sets from the refused one. Transport bursts leave room for physical
  input and capture reports. `portos wifedive status` shows encoder and capture restart counts and
  gives the queue name, capacity and fill if a required queue overflow ends the call, even if the
  transport disconnects in the same tick.
- The Windows tray verifies the pinned Wifedive worker version on startup and recovers interrupted upgrades. Setup preserves concurrent droid voice edits and reports unconfirmed instance creation with exit code 6.
- **Wifedive setup waits for the current configuration.** It shows a checking message until accepted saves finish and the current snapshot arrives, ignores outdated snapshots, and shows the right steps. Tray quit discards waiting changes and confirms any active setup command has exited before reporting success.
- **Wifedive stops call resources while saved tasks finish writing.** Ending a call releases held input and stops capture, audio and the connection before waiting for queued saves. A stalled writer keeps exclusive access to the store until it exits.

- **Computer use opens the apps the Start menu lists.** `computer-use/open` found only programs under App Paths or on the search path, so "open Settings", "open Teams", "set a timer in Clock" and "open Discord" failed with `UNKNOWN_APPLICATION` though they were installed. On Windows it now also looks the name up in the Start menu's apps, store apps and per-user installs included (`Teams` finds Microsoft Teams), and opens the one it finds as the Start menu does. The application ID is the program its windows have (`systemsettings.exe`, `time.exe`, `ms-teams.exe`, `discord.exe`), so that is the name to put in `allowed_apps`. Still only a name comes from the caller, never a path or arguments. See [opening by name](docs/how-it-works/computer-use.md#the-windows-backend).
- **The droid can open Calculator.** "Open Calculator" was refused even with Calculator allowed: it was checked as `calc.exe`, the program that starts it, not `calculatorapp.exe`, the one its windows belong to. Now it is opened and allowed as `calculatorapp.exe`.
- **The droid can see busy web pages.** A screenshot of a window full of pictures (Google Maps, Amazon) was too large to send, so `observe` failed and the droid worked blind. Such screenshots are now made smaller until they fit.
- **The droid wastes fewer steps in apps.** Its instructions now say how to list a window, take a screenshot and click or type in it, so it no longer guesses the shape of each call.

- **The droid recovers when Codex stops.** On a busy computer a call's Codex stopped answering, the fresh one the droid started did not answer in time either, and the droid stayed broken (**Codex isn't ready**, instance `degraded`) until it was restarted by hand. Now it starts Codex again by itself, as it does when it starts, and is ready once Codex is. See [when Codex does not start](docs/guides/agent-avatar.md#troubleshooting).
- **The droid does what you ask it in a call again.** With no `model` set, Codex 0.171 started the droid's threads on a model a ChatGPT account does not have, and every task the voice handed it ("open Chrome") failed at once. The droid now uses the default of the models Codex lists for your account, and the daemon log says why a task failed.
- **A call no longer ends while Codex is still working on what you asked.** A quiet call ended after `session_idle_seconds` even with a task running; it now stays up until the task ends (at most 15 minutes), and the quiet time counts from then.
- **An open `portos mcp` session no longer keeps Port OS from starting.** A session that began while the daemon was stopped (during an update, say) held Port OS's home for as long as the editor ran, and the daemon, the tray and the droid could not start. The daemon now asks for the home, and the session hands it over and uses the daemon.
- **Port OS starts in about 4 seconds instead of 20.** The daemon started its plugins one after another, and the ones that look for devices as they start (AirPlay, Google Cast, IPP printers, Roku, Sonos) take 3 to 4 seconds each, so the daemon, and the tray's "Starting Port OS", took some 20 seconds. They now start at the same time. The tray's log (`tray.log`) also says how long its start took and how long each step of opening Droid settings took (`settings: ... after N ms`), to find what is slow.
- **The droid's window says "Loading…" while its character loads.** It showed the fallback eyes until the character was ready, which looked like a different droid on the first start; the eyes now show only when there is no character to show.
- **Port OS's windows have its icon.** Droid settings, the setup window and the droid's window showed Windows' blank icon in the title bar and taskbar; they now show the Port OS icon. Droid settings no longer repeats its title and the logo under the title bar.
- **"Open Chrome" works for the droid.** Asked to open Chrome or YouTube in Chrome, the droid's Codex ran `Start-Process chrome -ArgumentList <url>`, which Codex refuses on Windows ("blocked by policy", even with full access), then clicked around the desktop a dozen times. Its instructions now send it to computer use's `open` (a session, `open`, the end of the session), and tell it what `TARGET_NOT_ALLOWED` and `UNKNOWN_APPLICATION` mean, so it can say that Chrome is not allowed or not installed. Opening Chrome needs `chrome.exe` in the computer-use instance's `allowed_apps` and `[mcp] allow_computer_use = true`. The shell policy is unchanged.
- **Computer-use sessions nobody ended no longer block new ones.** An expired session counted against the limit of four until something used it again, so a client that never called `end-session` got `OVERLOADED` for good. Expired sessions are now dropped when a new one starts.
- **The droid's window no longer runs out of memory.** After about three and a half hours with Claudia, the window showed WebView2's **Out of Memory** page. Her renderer tracked each frame's transforms on a canvas it never drew, and a canvas keeps every call made on it until it is drawn, so her page grew by 40 to 50 MB a minute while she talked (and more slowly while she idled) until it crashed. It now resets that canvas each frame: talking for five minutes, her page's renderer stays at about 300 MB, where it went from 350 to 560 MB before. The window also watches the page's memory: the page reports its heap and element count every 30 seconds, the daemon's log gets the figures (with the renderer's memory on Windows) when the page loads and every ten minutes, a page over a soft ceiling drops its caches, one over a hard ceiling reloads (after the call), and a page that stops reporting (its renderer crashed or hangs) reloads, so the droid comes back by itself. See [Troubleshooting](docs/guides/agent-avatar.md#troubleshooting).
- **The droid's window closes when the droid stops.** After `portos stop`, the droid's `portos-avatar` window and its WebView2 processes could stay open once their worker was gone: the worker closed the window only when it stopped cleanly, not when it was killed outright, as the daemon does to a worker that does not stop in time. The window now ends when its stdin, a pipe the worker holds, closes, which the system does however the worker ends. The same on macOS. See [the droid's window](docs/guides/agent-avatar.md).
- **A Codex the droid gives up on no longer leaves what it started running.** On Windows, killing a Codex that did not start, with the processes it started, took about 6 seconds instead of a fraction of one: plugin workers ran without the `SystemDrive` environment variable, which `taskkill` needs to be quick. The droid gave up after 5 seconds and killed only Codex, so its children ran on for a while. Plugin workers now get `SystemDrive` too.
- **The droid no longer stays stuck starting Codex after a restart.** On a busy machine Codex can take 10 to 14 seconds to answer its first request, `initialize`; the droid gave every attempt 10 seconds, so it killed each Codex just before it answered and started another just as slow, and the droid stayed on **Codex is starting (attempt N)** for minutes. Now the first attempt waits 20 seconds, the second 40 and each later one 60. A Codex that does not answer at all is still killed and started again. See [the agent guide](docs/guides/agent-avatar.md).
- **Claudia's still in Choose agent... is her, as she is drawn.** While her live character loads, her slide showed her raw portrait art, which her renderer redraws (another face, hair and colours, upright instead of listening), so she visibly changed when the live character took over. It now shows her poster, `agents/claudia/poster.png`: a frame of her own renderer in the listening pose she rests in, placed where her live character draws, and her first live frame is that pose, so nothing moves at the switch. A character pack may list a `poster.png` of its own (see [Poster](docs/reference/character-pack.md#poster)); a pack without one still shows its art, and so does Port OS 0.7.0 with Claudia's new pack. `node scripts/character_poster.mjs` draws the poster again when her renderer changes. Releases for Windows and macOS grow by about 3.3 MB.
- **The droid no longer stays "speaking" after a short last reply.** The droid's window sends its speaking flag to the worker one at a time, in order. A one-word reply on a busy computer sent "on" and "off" a millisecond apart, on two connections; when "off" arrived first, the worker thought the droid still talked, and waited for it (up to 2 minutes) before listening again.

### Security and privacy

- **New installs no longer record calls.** The Wifedive instance a new install creates has `record = false`,
  so **Record calls on this computer** starts off. An existing instance keeps its saved value, and
  `portos wifedive start --record` still records one call. Nothing about screen, audio or call text
  is saved on a new install until you turn recording on.

- Plugin integrity checks at start now trust a cached digest while each file keeps its size and
  modification time. Someone able to write the plugin folder could change a file without
  changing either and go unnoticed until `cache/plugin-statements` is cleared. This trades
  that check for start-up speed for now.
- The droid checks plan usage through Codex in the background after startup or sign-in,
  when a limit changes and when Usage refreshes. Wifedive closes its reader after each
  check. The snapshot stays in memory and is available only to local clients. Cloud and
  MCP clients cannot read it or start sign-in.

- **Forget history** in Droid settings or `portos wifedive forget-history --yes` clears saved tasks,
  notes and conversation history between calls. Recordings, traces, the call list and settings stay.
  Wifedive now drops expired items at call start and keeps up to 50 unreferenced completed tasks
  from the last seven days by default. Configure `task_retention_days` and `done_tasks_max` to change those limits.
  Opening either deletion confirmation clears the previous action’s result.

- Opt-in Wifedive recordings and traces now include local timing events, audio sample anchors, coarse change masks and action outcomes. These diagnostics stay on this computer.

- Wifedive setup uses the droid's sign-in card and never copies credentials. You can refuse
  screen access and finish setup without a call. With access granted, practice waits for a new
  pen or highlighter stroke and ignores fully transparent ink.
- If the daemon loses a restart reply, the CLI reports `OUTCOME_UNKNOWN` (exit 6). Check
  `portos instances list` before repeating the restart.
- The Wifedive task snapshot is readable through the local API. MCP and Cloud callers receive `LOCAL_ONLY`. With usage statistics enabled, opening the panel records the menu name `tasks_and_notes` once without task or note content. The droid rejects `HEAD /v1/tasks` without counting an opening or using up a page cursor.
- The droid discards Codex stderr so credentials and session IDs in worker diagnostics stay out of daemon logs.
- **Delete my data** in Droid settings clears local Wifedive call data, recordings, diagnostics and usage events after confirmation. The CLI requires `portos wifedive delete-data --yes`, and the worker checks confirmation before clearing anything. Deletion includes interrupted writes and the droid's Wifedive call diagnostics. It resets the statistics ID and keeps settings, input safety state and the shared ChatGPT sign-in.

- Direct screen sharing is off by default. With `direct_speech` and `direct_screen` enabled, each spoken request on a GPT-Live call can send a picture of the frontmost allowed window to Codex. Selecting Wifedive preserves those settings and uses only the Wifedive display grant for the call.
- **Local daemon logs and Wifedive call history.** The daemon and app-server write rotating logs in the Port OS home. `portos wifedive history` reads the last 1,000 local call summaries, including unexpected worker exits during startup or graceful shutdown, even when a worker pipe is stuck. Crash records recover the last saved call state and measurements. The runtime stays available when disk logging fails, and the host redacts known worker credentials from stderr. A macOS LaunchAgent keeps running if Port OS cannot save its replacement. [CLI guide](docs/guides/cli.md#logs)
- The Windows tray uses the release history compiled into the CLI when upgrading older Wifedive bundles. A catalog placed beside the bundle cannot change a development pin.

- **Wifedive uses the droid's ChatGPT sign-in.** Setup shows the existing Codex device-code flow when credentials are missing. The bundled worker reads the droid's private credential file when a call starts.
- **Unsigned plugins are allowed by default for now.** This temporary default applies to new homes and homes that omit `allow_unsigned`. Written values stay in effect. See [plugin signatures](docs/guides/cli.md#plugin-signatures).

- **Wifedive sends anonymous usage statistics, on by default.** Release builds of the wifedive plugin send counts to Google Analytics 4 (`www.google-analytics.com`, the Measurement Protocol, with `non_personalized_ads`): setup steps finished, how long calls lasted, error codes, which kinds of tools were used, and install and update pings. Never your screen, voice, text, notes, account or a session id; times and counts go as buckets, and the client id is random, kept in the instance's data folder and deleted when you turn statistics off. At most one request a minute, none from the moment a call is asked for until it ends, and the last 100 events sent are shown by `portos wifedive analytics` and Settings' **See what is sent**. To opt out: **Turn off** in the setup window or Settings, `portos wifedive analytics off`, `DO_NOT_TRACK=1` or `WIFEDIVE_NO_ANALYTICS=1` in the daemon's environment, or install with `msiexec /i portos.msi ANALYTICS=0`. A build from source has no sender and no address to send to. See [Usage statistics](docs/guides/cli.md#usage-statistics).
- Inspect base64 payloads before saving Wifedive recordings, and keep metadata for unsupported payloads.

- **Wifedive recording fidelity.** Replay uses original packet times and redacted history and memory payloads. Recordings include media accepted by the transport and retain complete entries after a write failure.
- **Wifedive piano replay.** Recordings include the captured display's size, origin and DPI so clicks can be scored on the same layout used during the call.
- **Opt-in Wifedive recordings.** `portos wifedive start --record` saves screen, audio and conversation text locally. Recording defaults to off and the call continues if the files reach 2 GiB. The existing `trace` setting saves protocol diagnostics without conversation text or media. See [Recording a Wifedive call](docs/guides/cli.md#recording-a-wifedive-call).
- **Wifedive saves tasks, notes and files locally.** A saved revision is acknowledged after it reaches `store/state.json` in the instance's private data directory. New calls continue from the last saved snapshot. Wifedive checks that updates fit the next session request before saving them. History replies use the requested revision and split large legacy pages into JSON chunks. Unreadable snapshots are kept separately and the droid tells you when a call starts fresh.
- **Packaging downloads Codex.** Building a Windows or macOS release now fetches the pinned Codex release assets from github.com and raw.githubusercontent.com and checks them against the SHA-256 in `codex.release`. Port OS itself makes no new network requests; the shipped Codex talks to OpenAI as an installed Codex did.
- A Sonos player given a `play-uri` fetches that https URL itself, from wherever it is; the computer sends only the URL to the player, on the local network.
- Computer use can now open web pages: `computer-use/open` with a `url` starts a browser with that `http`/`https` address as its only argument. It needs the browser in `allowed_apps`, as any application does, and, for local MCP clients such as the droid's Codex, `[mcp] allow_computer_use = true`. The desktop helper's protocol is now version 2; a worker and helper of different versions refuse each other, as before.

### Upgrade notes

- The installer upgrades Port OS 0.7.0 in place and keeps your home, settings and saved history.
- The repository moved to `portpowered/portos-wifedive`; old `portos-desktop` links redirect.
- The release is not code-signed yet, so Windows SmartScreen may warn before installing.

## [0.7.0] - 2026-12-12

### Added

- **The droid's window can be resized.** Grips in its bottom-left and bottom-right corners scale it, keeping its shape, so the character gets bigger or smaller with the same framing; a handle in the middle of its bottom edge changes only its height, showing more or less of the character, from the head (never less than the face) down to where the figure ends. Ctrl+scroll or a pinch, and Ctrl+= / Ctrl+-, scale it too, and Ctrl+0 puts back the first size, 360 × 480. The window is 240 to 900 wide and 200 to 1600 tall, within its monitor, and remembers its size in `window.json` in its data folder. The status pill, buttons and subtitles stay in place at any size, the fallback eyes scale with the window, and a card the droid shows scrolls when the window is short. See [Resizing the window](docs/guides/agent-avatar.md#resizing-the-window).
- **Character packs frame themselves.** A pack's `frame.framing` names its `chin` (the lowest line every window height shows) and its `bottom` (where its figure ends), as fractions of the art's height; both are optional. The page gives a pack's renderer `options.fit(width, height)`, which places the art for the window: the width sets the scale and the height how much of the body shows. Claudia has both. Port OS 0.6 and earlier refuse a manifest with `framing` as an unknown field. See [Framing](docs/reference/character-pack.md#framing).
- **Claudia, the droid's new default character.** A 2D character by anabology ([claudia.gallery](https://claudia.gallery)), included with the rights holder's permission (see `agents/NOTICE.md`; her art is not under the code licence). She sleeps and wakes, listens, thinks, speaks with her mouth following the voice, and plays her own animations for the droid's gestures, with WebGL or a 2D canvas fallback. On Windows and macOS `portos agent setup` makes a new droid Claudia, with the `vale` voice, and she is first in the tray's Choose agent...; an existing droid keeps its character. Releases for Windows and macOS (the archives and the MSI) grow by about 2.2 MB, the size of her art. See [Use your own character](docs/guides/agent-avatar.md#3-use-your-own-character).
- **Character packs.** A character can now be a pack: a folder with a `character.json` manifest (format 1) that lists its files with their sizes and SHA-256, its art's frame, and the animations for the droid's states and gestures, drawn by its own script through a small interface (`mount`, `setState`, `setMouth`, `gesture`, `resize`, `setReducedMotion`, `destroy`). `portos agent avatar` takes a pack folder as well as a `.vrm`, checks it and copies it into the droid's data folder; the droid's config has a new `character` key. A broken or missing pack falls back to the VRM model, then the eyes. The `layered` and `live2d` kinds are reserved. New error reasons: `CHARACTER_NOT_FOUND`, `CHARACTER_INVALID`, `CHARACTER_TOO_LARGE` (exit code 3), `CHARACTER_UNSUPPORTED` (1) and `CHARACTER_UNTRUSTED` (8). See [character packs](docs/reference/character-pack.md).
- **A call button in the droid's window.** A round button at the bottom of the window says **Talk** (green, with a phone) while the droid sleeps and **End call** (red) from the click until the session ends, including while it is **Connecting…**. End call hangs up at once, even while the droid is thinking or speaking: the pill says **Call ended** and the droid sleeps. It is a real button, reachable with Tab and pressed with Enter or Space, with a focus ring and a name screen readers read. The page tells the worker with `POST /v1/ended` and the body `hang-up`. See [Talk to it](docs/guides/agent-avatar.md#2-talk-to-it).
- **The droid hangs up when you say goodbye.** Its Codex brain has a new `end_call` tool, offered only with a voice (`live` or `realtime`). GPT-Live is told to hand hanging up to it. The worker waits for the droid's goodbye to finish (a second of silence, at most 6 seconds), then ends the session as End call does. In a text request the tool hangs nothing up and says so. See [Hanging up](docs/guides/agent-avatar.md#hanging-up).
- **Sounds when a call starts and ends.** Like Echo, the droid's window plays a rising tone when you click or say the wake word, a chime when the call connects, and a falling tone when it ends; a failed call plays a lower falling tone. The chime fades out once the droid starts talking. They are made in the page, quiet, and never sent into the call. The new `sounds` setting (default `true`) turns them off. See [Talk to it](docs/guides/agent-avatar.md#2-talk-to-it).
- **Droid settings.** The tray has a **Droid settings…** window, and the CLI `portos agent settings` and `portos agent settings set KEY=VALUE...`, for the droid's character and voice, a persona and instructions for its live voice, more instructions for its Codex brain, Codex's model and reasoning effort, the camera, the call sounds and the idle time. Three new `[config]` keys: `live_instructions` (at most 4,000 characters; the first thing GPT-Live is told on each call, before Port OS's own rules), `codex_instructions` (at most 8,000; added to the end of the droid's `AGENTS.md`) and `codex_reasoning_effort` (`minimal` to `ultra`; `model_reasoning_effort` in its Codex `config.toml`). Saving restarts the droid, so changes apply from the next call. A wrong value is refused before anything is saved: exit code 2 with `data.type` `INVALID_PARAMS`, `data.reason` (`SETTING_UNKNOWN`, `SETTING_TYPE_INVALID`, `LIVE_INSTRUCTIONS_TOO_LONG`, `CODEX_INSTRUCTIONS_TOO_LONG`, `MODEL_INVALID`, `REASONING_EFFORT_INVALID` and others) and `data.key`. See [Settings](docs/guides/agent-avatar.md#5-settings).
- **Settings… in the droid's window.** The window's **⋯** menu has **Settings…** between **Choose agent…** and **Setup…**, which opens the tray's Droid settings window, as `portos-tray --settings` does. Like Choose agent and Setup, it needs the tray to be running; without one it is greyed out and the menu says why. It is labelled and usable from the keyboard like the other items.

### Changed

- **One type scale for every Port OS window.** The setup and Choose agent window, Droid settings and the droid's own window share six text levels (`assets/brand/type.css`, served as `/type.css`, built on the Port OS tokens): display (48 px, **Done!** and a card's timer), title (20 px, each window's header and a sign-in code), heading (16 px, sections, setup steps, an agent's name, the sign-in card's title and the droid's speech bubble), body (14 px), label (14 px semibold, buttons and field labels) and caption (12 px, hints, counts, badges, errors and the status pill). Headings at the same level now look the same in every window; the odd sizes are gone (13 px notes, a 10 px badge, an 18 px agent name and Codex line, a 30 px sign-in code in the droid's window, 15 px bubble text), and no text is smaller than 12 px. The droid's ⋯ menu is in Manrope, like the rest, instead of the system font. The subtitles still fit their line, from 1.5 times the title's size (30 px) down to the title's (20 px).
- **The setup window's steps say less.** The subtitle under **Set up Port OS** is gone from every step. With Codex installed and signed in, the Codex step is the one line **You've already logged in! Using Codex.**, with no status light, version or buttons; when it is not, it still shows what is wrong, the sign-in code and **Check again**. The camera step is the switch **Grant permissions to camera** alone, and the last step a large **Done!** with **Finish**. See [the tray launcher](docs/guides/cli.md#the-tray-launcher-portos-tray).
- **A VRM character's outline shows only while the pointer is over it.** Vita, Shibu, Shino and your own VRM characters are drawn without VRoid's thin dark outline and white rim (MToon's outline width and rim matcap, set to 0 when the model loads; the file is not changed), in the droid's window and in Choose agent.... They fade in, in about 150 ms, while the pointer is over the character (in Choose agent..., also while it has the keyboard focus), and out when it leaves; with reduced motion, at once. In Choose agent... only the dark outline comes back: the white rim stays off there, as before. Claudia, drawn by her pack, is unchanged.
- **Each agent has its own pose in Choose agent.** Vita stands with her arms crossed, Shibu holds a peace sign by her face, Shino has her hands behind her back and Claudia rests listening, instead of all standing the same. Each still breathes and blinks, and goes back to its pose after a click's gesture; with reduced motion the pose holds still. The poses are in `crates/portos-tray/assets/poses.js`.
- **Choose agent... is a carousel of the characters themselves.** Each agent fills the window, one slide at a time, with one row of dots under it, its name, a line about it and a **Your agent** badge for the current one; swipe, drag, the arrow keys, the dots or the arrows at its sides move it. The subtitle and the list of lines are gone: an agent's first line pops up as a speech bubble under its face and plays when it comes into view (a play button where the window may not play sound by itself), and a click on the agent says its next line with a gesture (a VRM agent's emote, Claudia's own animations). The bubble closes with its ×, after its line, and is read to screen readers; reduced motion turns the slide and bubble animations off. The tray's window may now play sound without a click first.
- **Choose agent... opens faster.** The agent shown is drawn first: Claudia's still shows about 1.4 s after the window opens (her live drawing took about 4.9 s before, with Port OS running) and her live drawing comes about 1.2 s sooner; the other characters are made ready one at a time while you look, kept once drawn, and each model is fetched once, so moving between agents is instant (from 0.6–0.7 s, and 2–4 s back to Claudia).

### Fixed

- **The droid's character no longer flickers while its window is resized, and a VRM character can be cut down to its head.** Dragging the bottom edge, a corner grip or a zoom shortcut cleared the character's canvas at each step, and it stayed blank until its next frame: up to 50 ms for a VRM character (Vita, Shibu, Shino), which draws 20 frames a second when idle, and up to 70 ms for Claudia while she sleeps. Both now draw again as the canvas changes size, before the window shows it. The bottom edge also stopped at a VRM character's upper torso and zoomed her out below that; she is now cropped from the bottom like Claudia, down to her chin, and the window's shortest height is 200 instead of 240. See [Resizing the window](docs/guides/agent-avatar.md#resizing-the-window).
- **Choose agent... shows each character down to the dots, without a white edge.** A VRM character (Vita, Shibu, Shino) was cut off with a hard edge at her waist, with an empty band between her and the dots: her box kept a 6:5 shape, so in the 520 × 720 window it ended about 90 px above them. Each character's box is now as tall as the space, at any window width. A VRM character shows from the top of her head to mid-thigh (more of her in a narrower window), fading out at the bottom and at her hands; Claudia keeps her framing. The white line along a VRM character's outline is gone too: it was VRoid's rim matcap (MToon `_SphereAdd`), white where the surface turns away, drawn without antialiasing on the white page. The picker's copy of each model goes without it, and the character is drawn at twice the size and shown at half, so its thin outline is smooth instead of dotted. The droid's own window is unchanged.
- **The droid starts Codex again when it does not start.** Under heavy load, the droid's `codex app-server` once did not answer its first request (`initialize`) in time; the droid said Codex was not available and stayed `degraded` until `portos instances restart agent`, which then started Codex in 3 seconds. Now a Codex that does not answer `initialize` within 10 seconds, or exits as it starts, is killed with what it started and tried again after 1, 2, 5, then every 30 seconds, each attempt logged. Meanwhile the instance is `degraded` with **Codex is starting (attempt N)** and the reason, and it is healthy again by itself once Codex starts. A click meanwhile shows **Connecting… (Codex is starting)** and goes through once Codex is up, or says **Codex is still starting** after 8 seconds. See [Troubleshooting](docs/guides/agent-avatar.md#troubleshooting).
- **The droid's subtitles keep up with its voice on GPT-Live.** A line showed only once its last word had arrived, and a sentence's end waited for the next word, so on a real call each line appeared 2.4 to 5.4 seconds after its first word was said. Now a line appears when the droid starts saying it (the voice going on after a pause), within about 0.25 seconds on recorded calls, and grows word by word as it is said. The line before it then stays at least 0.833 seconds instead of its reading time. A lone `.` no longer pushes a line's last word onto a line of its own, and a sentence run on with no space after the full stop starts its own line. See [Subtitles](docs/guides/agent-avatar.md#subtitles).
- **A click on the droid connects again when Codex has stopped answering.** After hours on a busy machine, the droid's `codex app-server` could stop answering while still running, and every click showed **Connecting…**, then "the agent couldn't answer in time" 30 seconds later, until the instance was restarted. The droid now restarts a Codex that does not answer: when starting a conversation takes more than 10 seconds (a working Codex takes about one), or another request more than 30, it kills that Codex with any process it started, starts a fresh one and logs `agent: codex did not answer <method>; restarting it`. A call waits for this and starts on the fresh Codex; only when that one does not answer either does it fail with `CODEX_TIMEOUT`. A turn already sent is never sent again. The pill says **Connecting… (Codex is slow)** when a call has not been answered after 5 seconds. See [Troubleshooting](docs/guides/agent-avatar.md#troubleshooting).

### Security and privacy

- The droid's window page can now also ask the agent worker to run the `portos-tray` beside `portos` with `--settings` (besides `--status`, `--choose-agent`, `--setup` and `--start-at-sign-in on|off`), which opens the running tray's Droid settings window. No other argument is allowed.
- A character pack's script runs in the droid's window with the window page's access. The droid loads a pack only from the characters installed with Port OS or its own data folder, and `portos agent avatar` installs one there only with `--trust`; a `character` setting pointing anywhere else is not loaded. The droid's page server serves only the files a pack's manifest lists. Nothing leaves the computer.

### Upgrade notes

- **Close the droid's window before upgrading** (quit the tray, or run `portos-tray --quit`), as for 0.6.0: an open window locks the droid's installed plugin while `portos agent setup` replaces it.
- **MSI:** the tray replaces the bundled droid plugin in your home when it starts, as before. Your droid's settings and character are kept.
- **Archive:** reinstall the bundled plugins from the release (`portos agent setup`, and `portos plugin install --from <the release's plugins/computer-use>`); until then the old home copies no longer match the bundle and are refused unless `allow_unsigned` is set.
- **Claudia's voice:** a droid already set up as Claudia keeps the `ember` voice it was given; choose Claudia again in Choose agent... (or set `voice_name = "vale"`) for her new voice.
- **Character packs:** a pack whose `character.json` has `frame.framing` (Claudia's does now) is refused by Port OS 0.6 and earlier, so don't copy a 0.7 home's characters back to an older install.
- **Droid settings:** the new keys are optional; without them the droid behaves as in 0.6.0. Saving settings restarts the droid, which ends a call in progress.

## [0.6.0] - 2026-12-11

### Added

- **The droid's window shows where the call is.** After a click on the character, nothing on screen said the droid was connecting, listening, or that the call had ended or failed. A small status pill under the window strip now says **Connecting…** from the click until the voice call is up, then **Listening**, **Thinking** or **Speaking**, briefly **Call ended** when the session ends, and why when it fails: **Couldn't connect: …** with the reason, or the reason a click was refused, such as **Codex isn't ready**. It is read by screen readers (a polite live region). See [Talk to it](docs/guides/agent-avatar.md#2-talk-to-it).
- **The droid sleeps when idle.** With no session, the pill says **Sleeping · click to talk**, or **Waiting · say the wake word or click** while a wake word listens. The fallback eyes half close, dim and breathe slowly, and a VRM character takes Echo's resting `sleeping` pose (head down, eyes closed); a click, the wake word or a session wakes it at once. The breathing animates opacity only, and stops with reduce motion. See [Talk to it](docs/guides/agent-avatar.md#2-talk-to-it).
- **The tray's actions in the droid's window.** The window's top bar has a **⋯** menu with **Choose agent…**, **Setup…** and **Start at sign-in**, labelled and usable from the keyboard. The droid runs the `portos-tray` beside `portos` for them, which hands Choose agent and Setup to the running tray; with no tray installed or running the items are greyed out and the menu says why. `portos-tray` has two new options for this, `--choose-agent` and `--status`, and a running tray's menu now follows `--start-at-sign-in`. See [the tray launcher](docs/guides/cli.md#the-tray-launcher-portos-tray).
- **The droid's window can be closed and minimized.** The frameless window had only an invisible strip to drag it by, and no way to close it. The strip along its top now shows a faint grip, and on hover (or Tab) a bar with **–** (minimize) and **✕** (close) buttons, labelled for screen readers. Closing ends only the window: the droid keeps running and the tray's **Open droid** opens it again. The strip covers the top 22 pixels only, so clicking the character still wakes the droid. See [Talk to it](docs/guides/agent-avatar.md#2-talk-to-it).

- **`portos agent doctor` checks for the code mode host.** With `voice = "realtime"`, the patched Codex needs `codex-code-mode-host` (`codex-code-mode-host.exe` on Windows) beside it for code mode, which the droid's brain tools use; without it they failed at run time and the doctor said nothing. The doctor now prints `Code mode: missing (...)` with a hint to copy it from the same patched build or set `voice = "live"` (`--json`: `codex.code_mode_host`, only with `voice = "realtime"`). Like a refused realtime call, it is advice and does not change the exit code. Not checked with `voice = "live"`, where the stock Codex has what it needs.
- **Google Cast: `close_when_done`.** When a clip started with `play-uri` ends, the Default Media Receiver stays on its idle screen until something stops it. With the new instance option `close_when_done = true` (default `false`), the plugin keeps a connection to the device while the clip plays and, when the clip plays to its end, stops the receiver as `stop` does, so a TV goes back to its home screen. It stops only a receiver it launched and only for the clip it loaded; a clip that is cancelled or fails, another app or cast taking over, a `pause`, `stop` or new `play-uri` through the plugin, the device going away or a time limit (the clip's length plus ten minutes, or an hour) end the watch without stopping anything. See [Going back to the home screen](docs/guides/google-cast.md#going-back-to-the-home-screen).
- **Signed releases, once signing is set up.** For a pushed tag, the release workflow can sign the Windows executables and the MSI with Azure Trusted Signing, and sign the macOS executables and the PKG with Developer ID, notarize them and staple the PKG, in the protected `release-signing` environment. It signs only when that environment has the signing secrets; until then releases are built as before, unsigned and drafted as pre-releases. `evidence.json` records whether each file is signed, notarized and stapled and how that was checked, and the draft is a full release only when every Windows and macOS file is. Setup: [RELEASING.md](docs/development/RELEASING.md#4-sign).

### Security and privacy

- The droid's window page (served on loopback and guarded by its random token) can now ask the agent worker to run the `portos-tray` beside `portos`, with only `--status`, `--choose-agent`, `--setup` or `--start-at-sign-in on|off`. So the window's menu can turn start at sign-in on or off, as the tray's own menu can. Nothing else is run, and nothing leaves the computer.
- Google Cast with `close_when_done = true` keeps a connection open to the Cast device, on the local network, while a `play-uri` clip plays (and answers the device's heartbeat on it). It is off by default; without it nothing changes.
- On Windows, the droid's window and the tray's window keep their WebView2 data (cache and site storage of their own local pages) in the Port OS home, `<home>/instances/agent/data/webview` and `<home>/state/tray-webview`, instead of beside their executables. A folder left beside them by 0.5.0 is not moved; `portos agent setup` deletes the droid's.
- Signed macOS executables run with the hardened runtime. Only the agent worker (the microphone, for the wake word) and the avatar window (the microphone, and the camera with the agent's `camera` setting) have entitlements, in `packaging/macos/entitlements`.

### Fixed

- **The droid answers clicks after Codex loses a call.** When Codex lost a GPT-Live call on its side (its realtime connection reset, `thread/realtime/closed`), the droid kept the call's Codex thread, which Codex can leave taking no more calls until it is reloaded, so every later click opened a session whose call failed at once, with nothing on screen, until the instance was restarted. The next call now starts on a new thread. Codex closing an earlier call on the thread as a new one starts (the window reloaded mid-call) no longer ends the new session. A click the droid cannot take is answered with why (`POST /v1/wake` returns 409 with the reason) and shown in the window, and the worker logs refused clicks, wake words and calls (`agent: wake ignored: …`, `agent: voice call refused: …`).
- **The droid says why the microphone did not open.** Any failure to open it showed "Microphone blocked", even when access was allowed and another app held the microphone. The window now says **Microphone blocked** (access denied), **No microphone**, **Microphone in use by another app**, or **Microphone unavailable** for anything else, and logs the error's name to the page's console.
- **The droid's window no longer writes into the installed plugin release.** The agent plugin started `portos-avatar` without `--data`, so on Windows WebView2 created its user data folder beside the executable, `plugins/agent/<version>/bin/portos-avatar.exe.WebView2`. The release then no longer matched the bundled copy: `portos agent doctor` showed it as `allow-unsigned` instead of `bundled` (refused without `allow_unsigned = true`), and `portos agent setup` (also with `--copy-codex-auth`) and `portos plugin install --force` tried to reinstall it and failed with "Access is denied (os error 5)" while the window was open. The window now keeps its webview data in the droid's data folder, `<home>/instances/agent/data/webview`, and `portos-avatar` started without `--data` uses the temp folder, never its own. The tray's setup and Choose agent window had the same problem beside `portos-tray.exe`; it now uses `<home>/state/tray-webview`. `portos agent setup` removes the folder 0.5.0 left in the installed release (close the droid's window first). See [the droid's window](docs/guides/agent-avatar.md#2-talk-to-it).
- **The daemon answers while it applies a configuration change.** Loading the configuration checks a bundled plugin by hashing all its files, and it did that on the daemon's async threads, as did the second check before a worker starts and the worker's process start. On a busy machine that took longer than 10 seconds, and the daemon answered nothing meanwhile: after an upgrade, the tray's `portos agent setup` could fail with `DROID_SETUP_FAILED` ("daemon did not answer: request timed out") while the daemon set the new droid plugin up. These steps now run off the async threads.
- **Google Cast: `play-uri` keeps playing.** The command answered `completed` and the Default Media Receiver started, but about a second later nothing played and the device showed no app. When the plugin disconnected, it closed its virtual connection to the receiver app with a `CLOSE`, and the receiver quits when its last sender leaves that way. Reading the device's state (`portos devices show`, and each poll) did the same, so it also stopped anything playing in the receiver. The plugin now closes only its connection to the device itself and leaves an app's to end with the socket, as other Cast senders do. `stop` on the Default Media Receiver now closes it explicitly; on other apps it is unchanged.

### Upgrade notes

- **Close the droid's window before upgrading from 0.5.0** (its ✕ is new in this release, so quit the tray, or run `portos-tray --quit`). 0.5.0's window kept its WebView2 data inside the installed agent plugin, and an open window locks it. `portos agent setup` (which the tray runs) then removes that folder and installs the new plugin; with the window open it fails with "Access is denied".
- **MSI:** upgrading replaces the bundled droid plugin in your home when the tray starts, as before. Your droid's settings are kept.
- **Archive:** reinstall the bundled plugins from the release (`portos agent setup`, and `portos plugin install --from <the release's plugins/computer-use>`); until then the old home copies no longer match the bundle and are refused unless `allow_unsigned` is set.
- **Google Cast:** nothing changes unless you set `close_when_done = true` on a Cast instance. Reinstall the plugin to get the `play-uri` fix.
- **`POST /v1/wake`** on the avatar page's local server can now answer 409 with the reason the droid cannot take the click, instead of 204 and nothing happening.

## [0.5.0] - 2026-12-11

### Added

- **Choose your agent.** The tray's first window, and its new **Choose agent…** menu item, show a carousel of the agents the droid can be: three VRM characters that now come with Port OS (Vita, Shibu and Shino, pixiv's CC0 VRoid samples) and the droid's own face. Each is drawn live, as the droid will draw it, with three sample lines you can play in its own voice. Choosing one sets the droid's `vrm` and its new `voice_name`, restarts it and brings it forward. Keyboard and screen-reader accessible. See [the tray launcher](docs/guides/cli.md#the-tray-launcher-portos-tray).
- **Port OS starting, step by step.** The tray's window shows Starting Port OS, Setting up your agent and Ready while Port OS starts; when the start fails it says which step and why, with the error code and Try again. A droid that the daemon could not start is reported as `DROID_NOT_STARTED`.
- **`voice_name`**, the droid's voice: a GPT-Live voice (such as `juniper`) on `live`, or a Realtime API voice (such as `cedar`) on `realtime`, where an unknown name falls back to `marin`. Invalid names are refused with `VOICE_NAME_INVALID`. New tray reasons: `AGENT_UNKNOWN`, `AGENT_NOT_INSTALLED`, `AGENT_NOT_SAVED`.
- The MSI and the Windows and macOS archives install the agents' models under `agents/`, with their notices in `agents/NOTICE.md`. The release build checks each model against `assets/agents/agents.json` (size and SHA-256).
- **The droid's gestures.** The droid's Codex brain has a `gesture` tool that plays a gesture on its window: `wave`, `nod`, `shake_head`, `thumbs_up`, `happy`, `sad`, `surprised` and `thinking`, on the droid's face and on a VRM character. Ask it to wave or nod and it does. Your own gestures go in an `emotes` folder beside your `vrm` file. An unknown name fails with `UNKNOWN_GESTURE`, and no open window with `NO_AVATAR_PAGE`. See [gestures](docs/guides/agent-avatar.md#gestures).
- **The droid makes the gestures it says it makes.** In a voice call, the voice model often answers "can you wave?" in words ("Sure, waving now", "Hi there!") without passing the request on, so the droid did not move. The droid now reads the call's transcript and plays what it says it does (`wave`, `nod`, "shake my head", "thumbs up"), or what you asked for when its reply does not refuse. Each gesture plays at most once a reply, and a gesture already playing is not started again.
- **`REALTIME_NEEDS_PATCHED_CODEX`.** With `voice = "realtime"` and the stock Codex, a call fails with this reason and a message that says to set `voice = "live"` or install the patched Codex, instead of only Codex's "AVAS realtime calls require realtime v1 or v3"; the droid's status names the problem from then on. `portos agent doctor` no longer calls a Codex `(patched)` by a `-portos` version, which Echo's patched build does not have: with `voice = "realtime"` it shows `Realtime: works`, `refused by this Codex (...)` or `unknown until a realtime call is tried`, from the droid's last call with that Codex (`--json`: `realtime: {state, refusal?}`; `codex.patched` is gone).
- **The droid shows cards in its window (`generative-ui`).** The droid's route has the canonical `generative-ui` interface 1.0: `show-surface`, `update-surface`, `close-surface`, `get-surface` and `get-components`, with the A2UI 1.0 basic catalog (Text, Image, Icon, Row, Column, List, Card, Divider; Timer with the TV catalog) drawn in Port OS colours and type, over the face in the narrow window and beside it in a wide one. Its Codex brain has `show_surface`, `update_surface` and `close_surface` tools, so you can ask it for a card. Button is the droid's own addition (interface 1.0 has no interactive components): a click becomes a turn for the droid, "Screen action ...", as on Port OS Echo. New error reasons: `A2UI_INVALID`, `UNSUPPORTED_COMPONENT`, `A2UI_TOO_LARGE`, `SURFACE_NOT_HELD` and `SURFACE_TOO_LARGE`. See [surfaces](docs/guides/agent-avatar.md#surfaces).

### Fixed

- **`portos mcp` outlives a daemon restart.** An MCP session that used a daemon kept failing with `peer closed` after the daemon stopped, even once a new one ran, until the MCP client restarted it (for example after `portos update` restarted the service). Now each call while no daemon runs fails with `UNAVAILABLE` and the new reason `DAEMON_STOPPED` (nothing was sent), and the first call after a daemon starts again uses it. A command that was running when the daemon stopped is still `OUTCOME_UNKNOWN`.
- **A slow voice call no longer ends the session.** The session's idle time (`session_idle_seconds`) ran while the window set its call up, so a slow machine (the window slow to ask for its call, or Codex slow to answer it) could close the session first; the window then hung up and the droid never listened. The session now stays open while the call is being answered and counts its idle time from when the call is up.
- **A VRM character's emote definitions load.** The VRM runtime asks for a definition by its bare name (`/v1/emotes/wave`); the droid's window served only exact file names, so every emote failed with 404.
- **`portos update` on Windows waits out an antivirus scan.** Moving the running `portos.exe` aside could fail with "being used by another process" (os error 32) while a scanner held the file open for a moment. Each rename in an update or rollback now waits up to two seconds for the file to be let go.
- **The droid's camera works reliably on GPT-Live (`live`).** Asked "what colour do you see?", it named the colour in 7 of 15 tries, often after a wrong guess; now it does in 15 of 15, in about 10 seconds. The Codex brain runs its tools from JavaScript, where the picture came back as text it could not see; the `camera` tool now answers with the picture alone, and the brain is told to look at it with `image()`. GPT-Live now starts the call knowing it has no vision and must hand every question about the camera to the brain, instead of guessing a colour or saying it was looking without asking. Its rules for the camera and the gestures are given when the call starts, not sent by the window once the call is up, where GPT-Live sometimes answered them aloud ("Can you wave?") over your question.

### Security and privacy

- **Bundled VRM models.** Port OS now installs three VRM files (about 45 MB together) from pixiv's VRoid sample models, released under CC0 1.0; see `agents/NOTICE.md`. They are read only by the tray (to show them) and the droid (when chosen). Nothing is downloaded: the models and the voice samples come with Port OS, and the carousel plays the samples offline.
- **Choosing an agent changes only the droid's own settings** (`vrm` and `voice_name`, through `portos instances update agent`), never your ChatGPT account's voice. The voice is chosen per call, in the realtime call Codex already makes.
- **Cards draw only the catalog's components.** Every text is shown as text, never HTML, nothing in a card runs code, and images load only from `https://` addresses (with no referrer), so a card that shows an image makes the droid's window fetch it. The page reaches cards and clicks through the droid's local page server with its token. Cards are held in memory only. As a canonical interface, `generative-ui` is not local-only: any client allowed to send the droid messages (`portos devices control`, `portos mcp`, and Port OS Cloud wherever it can reach the droid's route) can show a card, under the same policy as `assistant-session`.

### Upgrade notes

- **MSI:** upgrading replaces the bundled droid plugin in your home when the tray starts (`portos agent setup`), so the gestures, cards and `voice_name` come with it. Your droid's settings are kept.
- **Archive:** reinstall the agent plugin from the release (`portos plugin install --from <the release's plugins/agent>`) or run `portos agent setup`; until then the old home copy no longer matches the bundle and is refused unless `allow_unsigned` is set.
- **`portos agent doctor --json`:** `codex.patched` is gone; with `voice = "realtime"`, read `realtime.state` (`works`, `refused` or `unknown`) and `realtime.refusal` instead. The text output no longer says `(patched)`.
- **`voice = "realtime"` with the stock Codex** now fails with `REALTIME_NEEDS_PATCHED_CODEX`, and the droid's status says so. Set `voice = "live"`, or point `codex_path` at a patched Codex (with `codex-code-mode-host` beside it).

## [0.4.0] - 2026-12-11

### Added

- **The tray launcher, `portos-tray`, on Windows and macOS.** An icon in the notification area (the menu bar on macOS) that starts Port OS: it starts the daemon if none is running (on Windows with no console window), sets up the droid if there is none, and opens the droid when you click it. Its menu has Open droid, Setup…, Start at sign-in and Quit; Quit closes the tray and the droid's window and leaves the daemon running. A first-run setup window checks that Codex is installed and signed in and has a switch for the droid's camera, off by default. `--check`, `--setup`, `--quit` and `--start-at-sign-in on|off` are for scripts and the installer. See [the tray launcher](docs/guides/cli.md#the-tray-launcher-portos-tray).
- **The Windows installer (MSI) is built and install-tested by the release workflow.** It installs per user, to `%LOCALAPPDATA%\Programs\PortOS`, with no administrator prompt and no wizard pages: `portos`, `portosw`, `portos-tray` and the bundled plugins, the folder on your `PATH`, a **Port OS** Start-menu shortcut and the tray's start at sign-in. It starts the tray when it finishes, unless it ran silently (`msiexec /qn`; add `LAUNCH=1` to start it anyway).
- **`show-avatar` and `close-avatar`** on the droid's `assistant-session` interface open (and bring forward) or close its window. They are Port OS Desktop's own; Port OS Cloud does not send them. A new error reason, `AVATAR_WINDOW_FAILED`, says the window could not start.
- The Windows `portos-tray.exe` and `portos-avatar.exe` carry the Port OS icon.
- **Subtitles for the droid's voice.** During a voice call, what the droid says shows at the bottom of its window, a line at a time in time with its voice, from the realtime call's own transcript, on both GPT-Live (`live`) and the Realtime API (`realtime`). Only the droid's words are shown.
- **Interrupting the droid.** When the realtime model cuts the droid off because you talked over it, the droid stops at once: its mouth closes, the rest of the cut reply never shows, and it goes back to listening. A noise the model does not take as an interruption cuts nothing.
- **The droid can see you (`camera`, off by default).** With `camera = true`, during a voice call the droid's Codex brain has a `camera` tool: ask "what colour is this?" and it looks through the camera and answers. This works with the stock Codex on GPT-Live (`live`). On the Realtime API (`realtime`) a camera frame also goes to the realtime model each time you start speaking (at most every 3 seconds). With no window or no camera the tool fails with `NO_AVATAR_PAGE`, `NO_CAMERA` or `CAMERA_TIMEOUT`. See [the droid](docs/guides/agent-avatar.md#the-camera).

### Fixed

- **The droid no longer stays in `speaking`.** A reply shown during a voice call, or a page that stopped reporting its voice, could leave the droid's state at `speaking` until the session ended. It now returns to `listening` when the voice stops, or after two minutes with no news of the voice (the page repeats the flag while a long reply plays).

### Security and privacy

- **Start at sign-in.** The tray's Start at sign-in item, which the MSI turns on after a first install, adds the value `PortOS` under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` (on macOS the tray writes `~/Library/LaunchAgents/com.portoperatingsystem.portos-tray.plist`), so the tray, and through it the daemon and the droid, start when you sign in. It affects only your account. Turn it off from the tray menu; an upgrade or repair keeps it off, and uninstalling removes it.
- **Per-user install.** The MSI no longer asks for administrator rights: everything goes under your profile and your own `PATH`, and other accounts on the computer do not get Port OS. The daemon runs as you, as with the archive.
- **The camera stays off until you turn it on** in the setup window; the setting is the droid's own `camera` and nothing else changes.
- **Plugins bundled with the installation load without `allow_unsigned`; third-party plugins still need a trusted signature.** A plugin release whose files (every file, by SHA-256) are the same as the copy in the `plugins` folder beside the running `portos` (or `../lib/portos/plugins`) is trusted like the binary itself, so a fresh MSI install's droid starts with no change to `config/portos.toml`. A release that only shares a bundled plugin's id is refused as before. `portos plugin list`, `plugins/list` and `portos agent doctor` show the new trust state `bundled`.
- **`show-avatar` and `close-avatar` are for this computer only.** From Port OS Cloud (for a droid you shared) or an MCP client they are refused with `LOCAL_ONLY`.
- The tray answers only its own user, through the same named pipe (Windows) or owner-only socket (macOS) protection as the local API. Its setup window loads only its own built-in page and opens only `https` links in your browser.
- **With `camera = true`, camera frames are sent to OpenAI during voice calls.** When the droid's brain calls its `camera` tool (you asked what it sees), the window takes one still frame (a JPEG of at most 640 px and 64 KiB) and the brain's Codex turn sends it to OpenAI's model. The frame goes from the window to the worker over the window's local, token-gated connection, only in answer to a request the worker made, and is kept in memory only. With `voice = "realtime"`, one frame also goes to the realtime model when you start speaking (at most every 3 seconds); the two newest stay in the call's conversation. Frames are never stored or logged by Port OS. It is off by default; with it off, or with `voice = "off"`, the camera is never opened.

### Upgrade notes

- The earlier per-machine MSI (under `Program Files`) was never published, so nothing upgrades from it. If you built and installed one yourself, uninstall it first: the per-user MSI installs beside it, not over it.
- Installing or upgrading the MSI quits a running tray and stops the daemon before it changes files, and starts the tray again afterwards (not with `/qn`). Your home in `%LOCALAPPDATA%\PortOS` and its configuration are not touched.
- The droid's camera switch writes the agent plugin's `camera` setting; with an agent plugin that does not have that setting yet, the switch reports `CAMERA_NOT_SAVED` and changes nothing.
- **From 0.3.0:** reinstall the agent plugin from the release (`portos plugin install --from <the release's plugins/agent>`) to get the new page and the `camera` setting. Nothing else changes; the camera stays off until you set `camera = true`.

## [0.3.0] - 2026-12-11

### Changed

- **The droid's Codex client now comes from the shared portos-rs `portos-codex` crate.** The agent plugin starts `codex app-server` and makes its calls (sign-in, threads, turns, voice calls) through the same client as Echo, instead of a copy of its own. It is a git dependency pinned to a portos-rs commit.
- **Hanging up stops the droid's text request.** Ending the voice call or the session while the droid works on a text request now interrupts that turn (`TURN_CANCELLED`) instead of letting it run on; a hang-up mid-turn ends the session. When Codex refuses a request, the error is `CODEX_REFUSED` with Codex's own message.
- **The droid comes forward for other agents.** When another agent starts a session (`assistant-session/start-session`, for example from a Claude Code Stop hook saying "your code just finished"), the droid's window comes to the front and the reply is said aloud with the computer's own speech voice (shown only with `voice = "off"`). Sessions you start by voice or a click are unchanged.

### Upgrade notes

- **From 0.2.0:** `portos update` replaces the agent plugin's files. An installed droid picks them up after `portos plugin install --from <the release's plugins/agent>`, as with any bundled plugin; its configuration and Codex home are unchanged.
- Nothing in configuration, data or the local API changes. Two new error reasons may appear from the droid: `TURN_CANCELLED` (a hang-up stopped a text request) and `CODEX_REFUSED` (Codex refused it).

### Security and privacy

- **Another agent can now make the droid speak and come to the front.** A session started with `assistant-session/start-session`, by any local client allowed to control the droid (for example through `portos mcp`), brings its window forward and says the reply with the computer's own speech voice. Nothing new is sent off the computer: the speech is made locally, and the reply comes from the same Codex as before.

## [0.2.0] - 2026-12-10

### Added

- **The droid (`agent` plugin), on Windows and macOS.** A small animated character on the desktop that you wake with your own wake word or a click and talk to. Its brain is a `codex app-server` child process with its own Codex home, which controls devices through `portos mcp` and can hand coding work to `codex exec` and `claude -p`. Voice is GPT-Live (`voice = "live"`, stock Codex), the Realtime API (`realtime`, patched Codex) or captions only (`off`). `portos agent setup`, `doctor` (exit code 69 when Codex is missing), `avatar` (a custom VRM model) and `wake-enroll` (a wake word learned on this computer from a few recordings). Other agents reach it with `assistant-session/start-session`, for example Claude Code through `portos mcp`. See [the droid](docs/guides/agent-avatar.md).
- **The agent plugin ships in the Windows and macOS packages.** The archives, the MSI and the macOS package carry `plugins/agent/` (its manifest, schema, `bin/portos-agent-worker` and the avatar window `bin/portos-avatar` beside it), for `portos agent setup` to install. Linux packages leave it out: the avatar window and the wake word's microphone exist only on Windows and macOS. The SBOM of those targets lists `portos-agent`.

### Changed

- **The macOS package installs the RTC receiver too.** It now takes its plugins from the same list as the archive, so `/usr/local/lib/portos/plugins/` has computer-use, rtc-receiver and agent.

### Fixed

- **Discovery no longer stalls on a slow resolver.** The AirPlay, Google Cast, IPP printer, Philips Hue, Roku and Sonos plugins look up this computer's addresses to send discovery out of every interface. Resolving its own host name could hang for minutes (seen on macOS). The lookup now runs on its own thread and discovery waits at most half a second for it, then sends by the default interface (or the addresses last found) and uses the answer when it comes.

### Upgrade notes

- **From 0.1.0:** `portos update` adds the droid's files under `plugins/agent/` on Windows and macOS, but adds no instance and starts nothing. To use it, install Codex, then run `portos agent setup` (check with `portos agent doctor`).
- **Computer use:** `allowed_apps` now accepts `"*"` for any application. Existing lists keep working unchanged.
- Nothing else in configuration, data or the local API changes; downgrading to 0.1.0 leaves an installed `agent` plugin unused.

### Security and privacy

- **The droid runs Codex with safeguards off by default.** With `unattended = true` its Codex has full access and never asks for approval, and its plugin is not a desktop plugin, so local MCP clients can send it work without `[mcp] allow_computer_use`. Its Codex home (including a ChatGPT sign-in, or a copy of yours with `--copy-codex-auth`) is stored in `<home>/instances/agent/data/codex`. Wake word audio stays on this computer; a session's voice call goes to OpenAI through Codex.
- Bundling the agent plugin installs files only. Nothing runs, and nothing gets the plugin's `local_network` permission, until you install it into a home and add an instance.

## [0.1.0] - 2026-12-07

The first pre-release. Archives and packages are unsigned; see the [release plan](docs/release-plan.md).

### Added

- **A quick start.** [Install, link with a device code and share a device](docs/guides/quick-start.md) in six steps. The README now describes what exists today.

- **The `portos` binary.** One executable is the daemon (`portos daemon`), the administration CLI, an embedded app-server for host programs (`portos app-server --listen stdio://`) and a local MCP server for AI coding tools (`portos mcp`). Without a daemon, commands start a temporary runtime. See the [CLI guide](docs/guides/cli.md).
- **Configuration.** `portos.toml` and one file per instance, with `config validate`, `config plan` and `config apply`. The daemon applies valid changes as files change and keeps running its last valid configuration otherwise.
- **Plugins.** Native and Python plugins speak JSON-RPC over stdio, one worker per instance. `portos plugin install`, `list`, `keygen` and `sign` manage them. Signed plugins load only from trusted keys; unsigned ones need `allow_unsigned`.
- **Python plugin SDK** (`sdk/python`, Python 3.9+, standard library only), with a tested [plugin-authoring guide](docs/guides/plugin-authoring.md). Python plugins run with the system Python until the managed runtime (M6).
- **Computer use (M2 groundwork).** A computer-use plugin with session-based consent, an application allowlist, stale-observation checks and no replay of uncertain input. It also has a user-session broker and helper protocol. Backends: the deterministic `fake`, and on Windows the `native` one (see below). It implements the baseline operations: click (including double-click and other buttons), move-pointer, drag, scroll, press-key, type-text, wait, perform-element-action and set-element-value, plus launch-application and focus-window for allowed apps.
- **Computer use on Windows.** With `backend = "native"` (the default), the computer-use plugin lists the visible windows of the programs in `allowed_apps` (by executable name, such as `notepad.exe`), captures them (from the screen when fully in view, so the image is current), and sends clicks, drags, scrolling, typing and key chords. Microsoft Store apps are listed under their own executable, such as `calculatorapp.exe`. Typing goes at a steady pace, as real keys where the keyboard layout has them, so programs such as the Windows 11 Notepad receive it exactly; text that cannot go in within 25 seconds stops part way with `OUTCOME_UNKNOWN`. Images are scaled to fit 1280×800, and PNGs are now compressed. It has no accessibility tree yet, so element actions are not offered. An instance that names a backend this system lacks now fails to start with [`BACKEND_UNAVAILABLE`](docs/reference/errors.md#backend_unavailable). See [the Windows backend](docs/how-it-works/computer-use.md#the-windows-backend).
- **Philips Hue plugin.** It controls lights on a Hue bridge over the local network: power, brightness, color and color temperature. It polls for changes made elsewhere and finds bridges with mDNS when pairing. See the [Hue guide](docs/guides/philips-hue.md).
- **Google Cast plugin.** Chromecasts, TVs with Chromecast built in and Cast speakers on the local network become `speaker` and `media-player` devices: volume, mute, play, pause, stop and playing an `https://` URL on the Default Media Receiver. It finds devices with mDNS (or uses configured `hosts`) and polls for changes made with a remote or a phone. See the [Google Cast guide](docs/guides/google-cast.md).
- **AirPlay plugin.** AirPlay receivers on the local network (Apple TV, HomePod, AirPlay speakers such as Sonos, TVs with AirPlay, Fire TV, Macs) become `connectivity` devices that report whether they can be reached (`reachability`), with their name, manufacturer, model and kind. It finds receivers with mDNS (or uses configured `hosts`), reads each one's `GET /info` (falling back to its mDNS TXT record when `/info` is refused), and polls for receivers becoming unreachable. Discovery only: controlling AirPlay 2 needs HomeKit pairing and an encrypted session, which the plugin does not do. See the [AirPlay guide](docs/guides/airplay.md).
- **Printing with the IPP printer plugin.** With `allow_print = true` in an instance's `[config]` (off by default), its printers accept the `printer` interface's `print-document`, which prints a JPEG or another format the printer takes as it is, and draws a PNG as a PWG raster page fitted to the media; `get-job` and `cancel-job` follow and cancel the jobs that instance sent, and while one prints the printer is read every 2 seconds so its state shows it. Each job is checked with IPP Validate-Job before Print-Job, a job whose answer is lost fails with `OUTCOME_UNKNOWN` and is never sent again, and documents are at most 512 KiB, inline. A published printer is declared to Port OS Cloud with the `printer` interface, its state, supplies and what it takes, so Port OS Cloud can print too. See [Print](docs/guides/ipp-printer.md#4-print).
- **Two new guides.** [Getting started](docs/guides/getting-started.md) covers running the daemon, using the CLI, and installing and configuring plugins, in one tested path. [Adding an integration](docs/guides/add-an-integration.md) covers adding a new device integration to the runtime: a template plugin, the catalog, tests against a fake device, and sharing with Port OS Cloud.
- **`portos devices control --body-file PATH`** reads the message body from a file, for bodies too large for a command line.
- **MAC addresses on routes.** A plugin can report a device's hardware addresses (`macAddresses` in the plugin protocol, `mac_addresses` in the Python SDK's `route()`), so two routes for one device can be recognized as one. The runtime keeps only real hardware addresses (no all-zero, group or locally administered ones), each once, in one form. The Python SDK's `neighbor_mac(host)` reads a host's address from this computer's neighbor (ARP) table. The Sonos, Roku, Google Cast, AirPlay and IPP printer plugins report them: from the neighbor table, and also from a Sonos player's UUID, a Roku's device-info and an AirPlay device ID that is a real MAC. They are not declared to Port OS Cloud yet.
- **IPP printer plugin.** Network printers that speak IPP (driverless printers advertising `_ipp._tcp`) become devices that report `connectivity` reachability, the `printer` interface's `printer-state` (state, whether it takes jobs, and why it needs attention) and `supplies` (name, type, color, level in percent), and their own `state-reasons`, `state-message` and `location`. It finds printers with mDNS (or uses configured `hosts`), polls for changes, and sends only IPP Get-Printer-Attributes unless printing is allowed. See the [IPP printer guide](docs/guides/ipp-printer.md).
- **Route interfaces can name some messages and carry a configuration.** A plugin's route interface may list `messages` (only those it implements) and a `configuration` object; both reach Port OS Cloud with a published route. See the [plugin protocol](docs/reference/plugin-protocol.md).
- **Sonos plugin.** Each Sonos player on the local network becomes a `speaker` (volume and mute) and `media-player` (play, pause, stop, next and previous) device. Players are found with SSDP (or configured `hosts`) and controlled over their local UPnP API on port 1400; transport commands go to the coordinator of the player's group, and bonded satellites such as a Sub are hidden. Nothing leaves the local network. See the [Sonos guide](docs/guides/sonos.md).
- **Roku plugin.** Roku TVs, streaming sticks and boxes, and Roku soundbars on the local network become `application-launcher` and `media-player` devices, controlled locally over Roku's External Control Protocol: launching and leaving apps (with deep-link parameters), play, pause, rewind and fast-forward. Roku TVs and soundbars are also `speaker` devices (volume up and down by key presses), and Roku TVs also have `power`. It finds devices with SSDP (or uses configured `hosts`) and polls for changes made with the remote or a phone. A Roku whose "Control by mobile apps" setting is Limited answers `DENIED` (`ECP_LIMITED`). See the [Roku guide](docs/guides/roku.md).
- **`portos secrets set`** stores a plugin secret read from stdin, without echoing it. **`portos doctor`** checks the configuration, the installation identity, missing secrets, plugin errors and whether a daemon is running, without network access and without printing secrets.
- **Port OS Cloud link (M3, first part).** `portos cloud link` links this computer with a code you approve in the browser, `portos cloud status` shows the link without tokens, and `portos cloud unlink` revokes it at Port OS Cloud and removes it. `portos cloud publish` and `unpublish` choose which instances Port OS Cloud may reach. Apps link through the local API's `cloud/link`. The connection Port OS Cloud uses to reach this computer is not included yet. See [connecting to Port OS Cloud](docs/guides/connect-to-port-os.md).
- **Port OS device gateway connection (M3).** The daemon, and programs embedding `app-server`, hold a WebSocket connection to the Port OS device gateway for a linked home with `[device_client] enabled = true`, run commands for shared devices through the same local rules, and send replies back. It reconnects on its own and follows configuration changes and unlinking; `portos cloud status` shows the `connection`. Before its first connection it pairs the link with Port OS Cloud's Port OS Device plugin.
- **`portos service install|uninstall`** runs the daemon as a per-user service: a systemd user unit on Linux, a LaunchAgent on macOS, and a Task Scheduler logon task on Windows that runs it through `portosw.exe` without a console window. See [running as a daemon or service](docs/guides/run-as-daemon.md).
- **`portos doctor` checks the cloud link** offline: the `[device_client]` addresses, an unreadable stored link, and a link that can reach nothing.
- **Typed errors.** Every failure has a documented `data.type`, and where useful a `data.reason`, and a stable exit code; see the [error reference](docs/reference/errors.md).
- **Standalone archive.** `scripts/package.py` builds the unsigned `portos-<version>-<platform>` archive and its `SHA256SUMS` line.
- **Debian package.** `scripts/package_deb.py` builds an unsigned `portos_<version>_<arch>.deb` for amd64 and arm64 that runs the daemon at boot as a systemd service. See [running as a daemon or service](docs/guides/run-as-daemon.md#from-the-debian-package-linux). It is not published yet.
- **macOS package and Windows installer source.** `scripts/package_pkg.py` builds an unsigned `.pkg` that installs `portos` and runs the daemon at boot as a LaunchDaemon under the `_portos` user, with an uninstaller; `packaging/windows/portos.wxs` is the WiX source for a per-machine MSI that puts `portos` on the system `PATH` (built by `scripts/package_msi.py` where WiX is installed). See [running as a daemon or service](docs/guides/run-as-daemon.md#from-the-macos-package).
- **Homebrew and winget manifests.** `scripts/package_managers.py` writes a Homebrew formula and the winget manifests from a release directory's checksummed archives. Nothing is submitted to a package repository yet.
- **`portos update` replaces the archive's companions.** The bundled `plugins` folder and, on Windows, `portosw.exe` are updated with the binary and kept as `.old` for `--rollback`; a failed swap changes nothing.
- **Installer-owned installs.** `portos update` and `--rollback` refuse a binary that an installer or package manager, including winget, installed (`UPDATE_MANAGED_INSTALL`) and say how to update it; `portos update check` reports `managedBy`.
- **Media store.** Plugins can hand the host large images instead of sending them inline: a `URL` snapshot from the computer-use plugin is stored under the home's `private/media/` and read with the local API's `media/get`. Plugins use `Context::store_media` in the Rust SDK and `ctx.store_media` in the Python SDK.
- **`portos update --from <dir>`** updates an archive install from a signed release directory and keeps the previous binary as `portos.old` for rollback. `scripts/release.py metadata` writes the `release.json` it verifies. `portos update --url <url>` (or `[update] url`) downloads the same signed release from a release channel, and `portos update check` says whether the channel has a newer one. `portos update --rollback` puts the previous binary back. Release signing and hosted channels are not set up yet, so release builds cannot update until they are.
- **Separate configuration and cache directories.** A `layout.toml` in the home can put the configuration and the cache elsewhere. The Debian package uses it for `/etc/portos` and `/var/cache/portos`, with state in `/var/lib/portos`.
- **Build provenance.** `scripts/release.py provenance` writes an unsigned SLSA v1 provenance statement for every file in a release; the release workflow writes one and the evidence manifest checks it against the files and the commit.
- **SBOM.** `scripts/sbom.py` writes a CycloneDX 1.5 SBOM per release target, `portos-<version>-<platform>.cdx.json`: every crate the shipped binaries contain, with its package URL, license and the SHA-256 `Cargo.lock` pins. The release workflow builds one per target, and the evidence manifest names it.
- **Release docs check.** `scripts/release.py docs-snapshot` writes the versioned snapshot of the user docs, and the evidence manifest fails a release without its notes, its upgrade notes, the snapshot or a document of the docs inventory that is not listed as not written yet.
- **Release workflow.** A `v*` tag builds and tests the archive on each target, writes an evidence manifest that fails on any skipped or failed gate, and creates a draft pre-release with these notes (`scripts/release.py`, `.github/workflows/release.yml`). Nothing is published without a person.
- **Guides and explainers.** Installing the CLI archive, upgrading, troubleshooting, embedding `portos app-server` (with a tested minimal host), local MCP with Codex and Claude Code, five how-it-works explainers in `docs/how-it-works/`, and the release runbook in `docs/development/RELEASING.md`.
- **References.** [CLI](docs/reference/cli.md), [configuration](docs/reference/config.md), [errors](docs/reference/errors.md), the [local API](docs/reference/local-api.md) and the [plugin protocol](docs/reference/plugin-protocol.md), each checked against the code in CI. The guides' tagged walkthroughs and every configuration example are run or validated in CI.
- **`request/cancel`** in the plugin protocol: when a request to a worker times out, the host cancels it, and both SDKs stop the handler and answer `TIMEOUT`. See the [plugin protocol](docs/reference/plugin-protocol.md#requestcancel).
- **`plugins/install`** in the local API, as `portos plugin install`. A plugin whose `version` is not usable as a directory name (such as `../x`) is now refused; before, install could write outside `plugins/`. A forced replace moves the old release aside first, so a failure leaves it intact.
- **`portos devices commands`** and the local API's `messages/status`: the daemon's recent commands with their state (running, completed, failed, outcome unknown), error and the plugin's progress, so a caller can find out how a command it lost track of went. See the [local API reference](docs/reference/local-api.md#methods).
- **Plugin checks, descriptions and progress.** Before starting an instance the runtime asks the plugin to check its settings (`config/validate`, `validate_config` in both SDKs), so a plugin can refuse what its schema cannot express. What a worker says about itself (`plugin/describe`) is listed as `pluginDescription` in `instances/list`. A plugin can report how a slow command is going (`request/progress`, `progress` in both SDKs), which reaches `portos events` as a `progress` event. See the [plugin protocol](docs/reference/plugin-protocol.md#configvalidate).
- **`portos logs`** and the local API's `logs/subscribe`: follow a running daemon's log lines without access to its stderr or service log.
- **`portos events`** and the local API's `events/subscribe`: instance status changes, finished applies and attribute changes as they happen, with sequence numbers and an explicit `gap` when a slow reader missed some. See the [local API reference](docs/reference/local-api.md#events).
- **`portos instances create`, `update` and `delete`** (and the local API's `instances/create`, `instances/update`, `instances/delete`) write, change and remove instance files after checking them as an apply would, so an invalid file is never written. See the [CLI guide](docs/guides/cli.md#commands).
- **Local API `plugins/list`, `plugins/versions`, `plugins/remove`, `config/get` and `daemon/diagnostics`**: the installed releases (and which instances use each), removing one, the configuration the runtime applied last and the `portos doctor` checks with the runtime's view of failing instances, for a host program that does not read the home itself. See the [local API reference](docs/reference/local-api.md).
- **`portos plugin remove <id> <version>`** removes an installed release that no instance file names. See the [CLI guide](docs/guides/cli.md#commands).
- **`portos instances enable`, `disable` and `restart`.** Enabling or disabling an instance edits its file, keeping comments, and a running daemon applies it at once. A restart starts a new worker, also for a `manual` instance or one that stopped restarting after repeated crashes. See the [CLI guide](docs/guides/cli.md#commands).
- **`portos app-server --listen unix://<path>` and `pipe://<name>`** serve the local API on a socket or named pipe the host program names, to any number of connections, and stop on `shutdown` or when stdin closes. See [embedding Port OS](docs/guides/embed-app-server.md#listen-on-a-socket-or-pipe).
- **Last known good configuration.** Each accepted configuration is copied to `state/last-known-good/`. A daemon or app-server that starts with an invalid configuration runs that copy until it is fixed, and `portos status` says so. The steps of the last apply, with their errors, are kept in `state/last-apply.json` and shown by `portos status`. See [when a bad edit lands](docs/how-it-works/configuration.md#when-a-bad-edit-lands).
- **On-demand instances.** `lifecycle.mode = "on-demand"` starts an instance for a command and stops it after 5 minutes without one (`lifecycle.idle_timeout_seconds` changes that); its devices stay listed from a cache in the meantime. See [plugins](docs/how-it-works/plugins.md#on-demand-instances).
- **Plugin events for Port OS Cloud.** A plugin can publish an event that must not be lost, such as a doorbell press, with `message/publish` (`ctx.publish_event` in the Python SDK, `Context::publish_event` in Rust). The runtime stores it in the cloud outbox before it answers, and sends it when connected. See the [plugin protocol](docs/reference/plugin-protocol.md#messagepublish).
- **Health checks.** The runtime asks each running plugin worker for its health every 30 seconds (`instance/health`) and shows a plugin's own problem report, or a worker that stops answering, as a `degraded` instance with the reason. The Hue plugin reports a bridge it cannot poll.
- **Sharing without a restart.** `portos cloud publish` and `unpublish` (`[cloud] publish`) no longer replace the instance's worker; the change applies to the next command, and a newly shared instance's current state goes to Port OS Cloud at once.
- **Shared devices in Port OS Cloud's device-declared routes contract.** The connection now declares the shared routes to Port OS Cloud (a route-discovery report on every connect and on change, in the `computer` or `media` profile of the Port OS Device plugin), reports their state as attribute reports of the Port OS catalog's attributes, with the time of each change, and replies to commands with the plugin's response, the resulting state of the command's interface (as an attribute report), or `error-dispatch`, carrying the command's correlation token. Route IDs Port OS Cloud does not take, such as a Cast device's, are sent as a stable digest, and at most 32 routes are declared. Routes can say what kind of device they are (`ontologicalTypes` in `routes/enumerate`, `ontological_types` in the Python SDK's `route()`); the Cast plugin reports TVs, streaming devices and speakers, and the Hue plugin lights. Lights fit no Port OS Cloud profile yet, so they are not shared. See [replies and events](docs/how-it-works/cloud-connection.md#replies-and-events).
- **`portos cloud status`** says `"state": "linked-online"` while the daemon's connection is online; it said `linked-offline` even then.
- **`sampledAt` on every attribute sent to Port OS Cloud.** Values sent on connect and in command replies now carry the time the computer read them, as changes already did.
- **Manufacturer and model.** A plugin can report a route's `manufacturer` and `model` (plugin protocol, and `route()` in the Python SDK), and shared routes declare them to Port OS Cloud. The Google Cast plugin reports the model mDNS gives.
- **Pairing with Port OS Cloud.** Before its first connection, a new link is paired with Port OS Cloud's Port OS Device plugin (`[device_client] device_plugin_id`), sending the installation ID, the computer's name and the model, and the token is refreshed for the auth link the device gateway needs. Errors `PAIRING_REFUSED` and `PAIRING_INCOMPLETE`. See [pairing](docs/how-it-works/cloud-connection.md#pairing).
- **Plugin restarts** wait a random part of each backoff step, so plugins that crash together do not restart together, and stop after ten quick crashes in a row. The instance then stays `degraded` until `portos config apply`.
- **RTC receiver plugin.** This computer becomes an `rtc-session` device a caller can connect to like a camera: it answers a full SDP offer, shows the caller's H.264 video in a window (Media Foundation on Windows, VideoToolbox on macOS, OpenH264 on Linux), plays the caller's Opus audio and, with `microphone = true`, sends the microphone back (audio on Windows and macOS only). A published instance is declared to Port OS Cloud in the `computer` profile, which now takes `rtc-session`. It ships in the Windows and macOS archives and the MSI (`plugins/rtc-receiver`) and is built from source on Linux, since OpenH264 built from source is not covered by Cisco's H.264 patent licence; see the [RTC receiver guide](docs/guides/rtc-receiver.md).

### Security and privacy

- The RTC receiver plugin opens a UDP socket per session and exchanges media directly with the caller whose offer it answered (WebRTC, encrypted with DTLS-SRTP). It captures the microphone only when an instance sets `microphone = true`, and only while a session is live. `debug_dump_dir` writes received video and audio, and the microphone, to disk; it is off by default.
- The Sonos, Roku, Google Cast, AirPlay and IPP printer plugins read this computer's neighbor (ARP) table for the devices they reach: `/proc/net/arp` on Linux, and `arp` run with the device's address on Windows and macOS. This reads only and sends nothing on the network. The MAC addresses found are listed with the routes in the local API and are not sent to Port OS Cloud.
- On Linux and macOS the daemon and `app-server --listen unix://...` check each local connection's peer credentials and close, unread, a connection from a user other than the socket's owner or root, even if the socket's 0600 mode is loosened.
- On Windows, a computer-use instance with the native backend can capture and control the allowed programs' windows on the desktop of the user who runs the daemon, with that user's rights. It captures only on `observe` (or a display snapshot when `allow_display_capture` is on) and keeps no image.
- On Windows the daemon's pipes (the local API, the computer-use broker and `app-server --listen pipe://...`) are owned by the current user and grant only that user. The default access list they replaced also let administrators and SYSTEM connect and every user read. Clients refuse a pipe of the daemon's name that another user created first.
- A plugin release is verified again (signature and `[artifacts]` digests) before every worker start, including restarts after a crash, so files changed after loading never run.
- Desktop computer use is off for MCP clients until `[mcp] allow_computer_use = true`. Cloud control needs `[desktop] remote_control = true`. Both default to off.
- The Hue plugin declares `local_network` and talks only to the configured `bridge_host`, never to the Hue cloud. Discovery sends mDNS queries only when you run `pair.py`.
- The Google Cast plugin declares `local_network`. It sends mDNS queries for `_googlecast._tcp.local` out of every local IPv4 interface, and talks only to the Cast devices it finds (or the configured `hosts`) on port 8009 over TLS without verifying the device's certificate, as every Cast sender does. It never contacts a Google service; a device fetches a `play-uri` URL itself.
- The Sonos plugin declares `local_network`. It sends SSDP searches for Sonos players out of every local IPv4 interface, and talks only to the players it finds (or the configured `hosts`) over plain HTTP on port 1400 (their local UPnP API). It never contacts a Sonos service.
- The Roku plugin declares `local_network`. It sends SSDP searches for `roku:ecp` out of every local IPv4 interface, and talks only to the Rokus it finds (or the configured `hosts`) over plain HTTP on port 8060 (ECP). It never contacts a Roku service.
- The AirPlay plugin declares `local_network`. It sends mDNS queries for `_airplay._tcp.local` out of every local IPv4 interface (and, for a configured receiver that refuses `/info`, one to that receiver's own address). It talks only to the receivers it finds or the configured `hosts`: `GET /info` over plain HTTP, and TCP connections to the AirPlay port. It sends no commands and never contacts an Apple service.
- The IPP printer plugin declares `local_network`. It sends mDNS queries for `_ipp._tcp.local` out of every local IPv4 interface, and sends IPP over plain HTTP to the printers it finds (or the configured `hosts`): only Get-Printer-Attributes, unless the instance has `allow_print = true`. Then it also sends Validate-Job, Print-Job with the document, and Get-Job-Attributes and Cancel-Job for the jobs it sent. IPP over HTTP is not encrypted, so a document printed this way can be read by others on the network, as with any driverless printing. It never contacts a vendor service.
- Plugin secrets, such as the Hue application key, are stored as files under `private/secrets/` in the Port OS home until operating-system key stores are supported. Anyone who can read the home can read them.
- No telemetry. The only network access besides what plugins declare is the update channel, only when you run `portos update check` or `portos update --url` (below), and the Port OS Cloud link: `portos cloud link` and `unlink` (and `cloud/link`, `cloud/unlink` in the local API) contact the token service at `[device_client] auth_url` over HTTPS. A running daemon or app-server with a link and `[device_client] enabled = true` also keeps a WebSocket connection to `[device_client] gateway_url` and posts command replies to `[device_client] api_url`, along with the shared devices: their name, kind and capability interfaces, under this computer's installation ID, and the state of their declared interfaces (each route's last known values when the connection opens, then every change, with the time of the change). One-shot commands never connect.
- Images a plugin stores for `URL` media stay under `private/media/` in the home, expire after 15 minutes, count against a 256 MiB quota per instance, and are removed with their instance and whenever the runtime starts on the home. They are never uploaded.
- The macOS package creates a hidden `_portos` system user and runs the daemon as it on `/Library/Application Support/PortOS` (mode 0750); removing the package keeps that directory unless `uninstall.sh --purge`. The MSI changes the system `PATH`, and uninstalling it reverts that; it leaves the per-user logon task from `portos service install` in place.
- `portos update --from` reads only the directory you give it and makes no network requests. `portos update check` and `portos update --url` make HTTPS GET requests to the release channel you configure (`--url` or `[update] url`; none is built in), and nothing else: no identifiers are sent beyond the `portos/<version>` user agent. Plain HTTP is refused except on a loopback address, and redirects must stay on HTTPS. Downloads are capped (1 MiB for the metadata, 1 GiB for an archive) and the archive is fetched only after its signed metadata verifies. `portos update` replaces nothing unless `release.json` is signed by a release key built into the binary, has not expired, names a version no older than the running one, and this platform's archive matches its signed SHA-256. Development builds trust only a test key from `PORTOS_UPDATE_TEST_PUBLIC_KEY`.
- The Debian package runs the daemon as a dedicated `portos` system user with no login shell, on the home `/var/lib/portos` (mode 0750, files created with umask 027), with `NoNewPrivileges`, `ProtectSystem=full` and `PrivateTmp`. `apt remove` keeps that home, including the Port OS Cloud link; `apt purge` deletes it without revoking the link, so unlink first.
- The Port OS Cloud link is stored under `private/cloud/` in the home, like plugin secrets, until operating-system key stores are supported. Unlinking revokes it at Port OS Cloud when reachable and always removes it locally.
- Port OS Cloud can reach only instances you share with `portos cloud publish` (`[cloud] publish`), and only while `[device_client] enabled = true`; desktop control also needs `[desktop] remote_control = true`. All three default to off. The attribute values of shared devices, such as a light being on, are sent to Port OS Cloud while connected; attributes of instances that are not shared never leave the computer. So do the events plugins of shared instances publish (`message/publish`); a plugin of an instance that is not shared is refused (`NOT_SHARED`). A daemon running its last known good configuration, because the configuration was invalid at start, shares nothing: it runs as if the device client, every `[cloud] publish`, remote desktop control and MCP desktop control were off.
