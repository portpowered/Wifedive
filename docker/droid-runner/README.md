# droid-runner in Docker

`droid-runner serve` is one run of a droid: an AI agent that drives one device until it has nothing
left to do or is ended. The container makes outbound connections only and listens on no port.

It is started and ended by a control plane. Everything it needs comes in environment variables when
it starts; nothing is sent to it later. It reports every two seconds, four times a second while the device
plays, sings or moves, and each answer says what to do: work on tasks, pause while a person drives, answer
somebody who wants to watch, or end.

## Build and test

From the root of a clean checkout:

```sh
docker build -f docker/droid-runner/Dockerfile -t droid-runner:dev .
docker build -f docker/droid-runner/Dockerfile --target mock -t droid-mock:dev .
scripts/droid-runner-container-test.sh droid-runner:dev droid-mock:dev
```

The first build downloads the voice's program (source from PyPI, its crates from crates.io and GitHub)
and its model (68 MB, from Hugging Face). The test starts the
released image next to `droid-mock`: a control plane, a robot in a simulated room
with a WebRTC camera, a scripted model, a TURN relay and a viewer. The two containers share a network
namespace that has only a loopback address, so nothing real can be reached and no key is real.
`--loopback` is what lets the runner use plain HTTP there; `PORTOS_API_URL` and `MODEL_URL` must then be
loopback addresses. A deployment never sets it. `--loopback=ADDRESS` offers the media from that address of
the machine: the test does a second run from a link-local one (169.254.0.0/16), all the address some
hosts give a container, on a network that leads nowhere.

The same run is a Rust test, `cargo test -p droid-runner --test binary`. Each failure, and a whole day
on a clock the test moves, is in `cargo test -p droid-runner --test serve`.

Run `cargo test -p droid-runner --test grok --test talking --test port_os` for the voice and device paths.
They use in-memory providers and loopback WebRTC, including a simulated vacuum behind the Port OS API.
No Grok account, API key or physical device is needed.

## Rehearse a visit

`crates/droid-runner/examples/visit.rs` is a whole visit of a GPT-Live agent with nobody at a door: the real
runner and a real call to OpenAI, at a simulated camera with a visitor who says the lines you give them. It prints the
runner's log and trace, what the agent said (transcribed from what the camera's speaker got), and how often its
voice broke off. A visit costs a few cents. The same input ends differently each time, so compare several runs.

```sh
cargo build --release -p droid-runner --example visit
OPENAI_API_KEY=... VISIT="$(cat visit.json)" target/release/examples/visit
```

The file's first lines say what `VISIT` holds. The media goes over UDP, which a Claude cloud session does not let out:
run it as a Cloud Run job there, with the CPU and memory of the runner's own job.

## Release

The `droid-container` job on main keeps the tested Linux image for one day.
Use only a successful main run for the exact commit you are promoting.
The `droid-runner-<commit>` artifact contains the Docker archive, its image ID
and the instructions printed with networking disabled. To reuse that image
without compiling it again, unpack the artifact in an empty directory.
Verify `sha256sum -c SHA256SUMS` and `docker load -i droid-runner.tar`.
Check that `docker image inspect --format '{{.Id}}' droid-runner:ci` matches
`image-id.txt` and that the `org.opencontainers.image.revision` label is
the commit. Tag the verified image with `main-<commit>` in the runner
registry, push it and deploy by immutable digest. The workflow receives no
registry credentials. Do not reuse an image from a fork or a pull request.

To build and test from a clean checkout instead, use the local script.

```sh
scripts/droid-runner-release.sh          # build and test
scripts/droid-runner-release.sh --push   # and upload, then print the digest to deploy
```

It builds the checked-out commit on the machine it runs on, runs the test above, and only then uploads.
A Claude cloud session can do all of it in about ten minutes, so do not use Cloud Build for a
release: it charges for each minute and starts from nothing every time. The session's environment must
allow `us-west1-docker.pkg.dev` and `deb.debian.org`, and `gcloud` must be signed in (in Port OS's
`infrastructure/README.md`, "Claude key identity"). Deploying the digest is described there too, under
`agent_runner_image`.

## Environment

| Variable | What |
|---|---|
| `RUN_ID`, `RUN_NUMBER` | This run. The number rises with each run of an agent. |
| `SESSION_ID` | The session the run is in. |
| `ENDPOINT_ID` | The device. |
| `RUN_EXPIRES_AT` | When the first of the keys runs out (RFC 3339). |
| `PORTOS_API_URL` | The API for the reports and the device's messages. HTTPS. |
| `MODEL_RUNTIME`, `MODEL_URL` | Choose `SKYDIVE`, [`GPT_LIVE`](#agents-that-talk), [`GROK_VOICE`](#grok-voice) or [`GROK_AGENT`](#grok-agent). Only `SKYDIVE` needs `MODEL_URL`. A ChatGPT sign-in goes to `https://chatgpt.com` only. |
| `RUN_CONFIG` | `{"name", "standingInstructions", "sessionExpiresAt", "askForName", "apps"}`, and what the owner [replaced](#what-the-agent-is-told). `apps` lists the tabs that are on, of `MIDI`, `NOTES`, `MESSAGES`, `DEVICES` and `OWN`: missing or null for the first two, `[]` for none. A name that this version does not know is left out, with a line in the log. `startedByFlow` (true or missing) and `input` (JSON as text): see [Sessions that a flow started](#sessions-that-a-flow-started). `maxSeconds`: how long the agent may work; under ten minutes, it is told 30 seconds before the end and the run leaves 10 seconds before it, in place of 5 minutes and 1. `greeting`: see [Agents that talk](#agents-that-talk). See [Grok Voice](#grok-voice) for `allowTalkback` and [Grok Agent](#grok-agent) for `allowMovement`. Fields that this version does not know are ignored. |
| `AGENT_FOLDER` | The agent's folder, on a disk that outlives the container. |
| `PORTOS_TOKEN` | Secret. For the device's messages. Never refreshed. |
| `PORTOS_REPORT_TOKEN` | Secret. For this run's reports only. |
| `CHATGPT_ACCESS_TOKEN`, `CHATGPT_ACCOUNT_ID` | Secret. The model's sign-in, for `SKYDIVE` only. Never refreshed. |
| `XAI_API_KEY` | Secret. Required for both Grok runtimes with the default `GROK_AUTH=api_key`. Supply it through the container's secret environment. |
| `RELAY_CREDENTIALS` | Optional secret. `{"iceServers": [{"urls", "username", "credential"}]}`. A `turn:` server over TCP is preferred. Without one the run goes on and nobody can watch. |
| `VOICE_FOLDER` | Optional: the image sets it to `/opt/voice`. `off` for a silent droid. |
| `BUILDER_FOLDER` | Optional: the image sets it to `/opt/builder`. `off`: no [own apps](#own-apps) are built. |
| `MICROPHONE` | Optional: `on` (as when unset) or `off`. Whether the model hears the device's microphone. |
| `RECORDING` | Optional. Defaults to `on` for `SKYDIVE`. Always off for `GPT_LIVE` and both Grok runtimes. |

`--stun host:port` names the server that says what the container's public address is, for the camera
(default `stun.cloudflare.com:3478`, then `global.stun.twilio.com:3478`). Give it again for more; they are asked in
turn until one answers. A container that has only a link-local address (169.254.0.0/16) offers 192.0.2.1 in its
place, and its public address. `--log text` writes for people. `RUST_LOG` sets how much is logged.
Keys, IDs and session descriptions are never logged.

## Running it

```sh
docker run --read-only --cap-drop ALL --security-opt no-new-privileges --tmpfs /tmp \
  --env-file run.env -v /srv/agent:/agents/agent droid-runner:dev
```

The image runs as user 10001. `AGENT_FOLDER` (here `/agents/agent`) must be a folder that user may write
in, and so must `/tmp`: without it the run cannot start, and exits with 1 before its first report.

The run leaves the device, the model and the agent's folder alone until the control plane has answered
its first report: until then another container may have been started for the same run. An answer of 503
means that is not settled yet, and the report is sent again two seconds later. A 401 (another container
has taken over) or a 409 (the session has ended) ends the run.

## When it stops the device, and when it ends

The device is stopped at once, and stays stopped, while the control plane has not answered for 5
seconds, the camera shows nothing new for 5 seconds, the model is not connected, or a person has taken
over. A stop the device does not take is sent again. The run then tries
to mend what broke. A camera that stopped may come back by itself for 20 seconds, unless Port OS has ended its session.
Meanwhile the device does not move, but music and speech go on: the picture of a vacuum freezes for some seconds now and
then, while its connection stands. They end when the camera is given up.
Then it is opened again. Not before: a robot vacuum that lost its connection for a moment refused a new session for about
35 seconds more. Music and speech stay off until it shows a picture: a camera that is open but shows nothing may not be
reached at all.

A container that is told to stop (`SIGTERM`) stops the device, saves, reports and leaves within ten
seconds. All shutdown waits count from the first stop request. Before dispatching the final report
the runner reserves three seconds for it. Cleanup shares the eight-second budget with that report.
Pending records can finish through the ninth second. A device on its way to its dock carries on.

A device that a person has taken over is never sent to its dock, and a camera has none. When the person hands
the device back, the agent carries on with its open tasks, and is told that whatever else it was asked before,
also while the person had the device, is off.

A Skydive agent may move without being asked, including taking a robot off its dock. Grok visits
have [separate movement restrictions](#grok-agent).

The panel has an End session button. The agent is told to click it, twice, when it is asked to end the session
or to switch itself off, and not to do so unasked. It may finish what it is saying first, for up to 20 seconds.
Its tasks then count as done, and the run ends with `AGENT_FINISHED`. The button does nothing while a person has the device.

When the model hangs up the call itself, the session ends too, after the same last words: `AGENT_FINISHED`. Nobody
calls it again. When the model's service ends the call, its reason decides: a call that has lasted as long as one
can, or that broke, is made again, and so is an idle one unless a flow started the session. A call that was ended for
a policy, or for a reason that this version does not know, ends the run with `MODEL_REFUSED`. It is the same for a call
that ends as it opens. A call that is made again after an idle one does not start the ten quiet minutes anew,
until the agent does or says something.

The panel has tabs, bottom right. The first, Camera or Drive, has the macros and the typed moves. The others
are a MIDI controller, a notebook, messages, the owner's other devices, the agent's own apps and what the agent is told
(`crates/droid-apps`). All but the first and the last are there when the owner has them on (`apps` in `RUN_CONFIG`): of one
that is off the agent is not told, and its file is neither read nor changed. Messages, Devices and My apps are only for an agent
whose owner has turned them on.

- **MIDI:** pads, a pattern of 16 steps and keys, kept in `apps/midi/state.json`. A key sounds while it is held, for up
  to 4 seconds. A camera takes the sound as it comes, up to 24 keys and sounds at once (one more ends the oldest key; a
  macro and speech play to their end); a robot takes whole sounds only, so there a key is a short note, and a pattern
  plays once, for up to 10 seconds.
- **Notes:** 50 pages of text, drawings and pictures from the camera, 100 pictures at most.
- **Messages:** WhatsApp messages of up to 900 letters to the people in the owner's address book, from the owner's own
  account, each with a picture of the camera or of the notebook, or a film of up to 10 seconds without sound. SEND asks once
  more before it sends. A message that may have got there or not is never sent again by itself, and the agent is told so.
  Port OS lets an agent send 10 messages in 10 minutes. Names in letters that the panel cannot draw are counted, not shown.
  Answers are not shown. The trace has the name and the number of letters, not the text; the recording shows the tab as the
  agent saw it. Whom it wrote to last is kept in `apps/messages/state.json`.
- **Devices:** the owner's devices but the agent's own, what each says of itself, and buttons for what it can do: power,
  light, temperature, music, volume, cleaning, locking and closing. There is none for unlocking, opening or disarming, and
  Port OS refuses these to agents. After a command the device is asked once how it is. The pinned ones are kept in
  `apps/devices/state.json`.
- **My apps:** apps that the agent had made for itself, see [Own apps](#own-apps).
- **Me:** the agent's name, standing instructions, behaviour and effort. It shows what this session runs with
  and what is saved for the next one, and changes only the second. See [Changing itself](#changing-itself).

Under the tabs, on each, are a clock and the volume. The clock says how long the session has been on, also when another
container has taken over: the agent has no other sense of time. The volume is that of all the agent plays and says, 0 to
100% in steps of 10, and is kept for the device. A robot that has been sent a sound plays it as loud as it was sent.

What moves the device, STOP and End session are on every tab. Opening another tab lets go of what is held: a
move, a key, or a line being drawn. STOP and a person taking over also end the music on a camera; a
robot plays a sound it was sent to its end. What is typed on
another tab than the first goes there; only Esc and the arrow keys do the same on each tab.

For a pan-tilt camera the panel has Tilt up and Tilt down (20 degrees a click) where a robot has Forward and
Back, and no GO HOME. The up and down arrow keys tilt it too.

| Reason | Exit code | When | Sent to its dock |
|---|---|---|---|
| `STANDBY` | 0 | Nothing to do for 10 minutes, in a session that a person started | yes |
| `AGENT_FINISHED` | 0 | The agent hung up or ended the session, or nobody was there any more in a session that a flow started. Nothing carries on with the session. | yes |
| `USER_STOPPED` | 0 | A person ended the session | yes, unless the report was answered with 409 |
| `TIME_LIMIT` | 0 | A minute before the session ends. The agent is told 5 minutes before. | yes |
| `USAGE_LIMIT` | 0 | The model's allowance is used up | yes |
| `RENEW` | 0 | A key is about to run out or was refused, or the container was told to stop: another run carries on | no |
| `MODEL_TOKEN_REFUSED` | 0 | The model refused the sign-in | no |
| `MODEL_REFUSED`, `MODEL_LOST` | 1 | The model said no, or could not be reached for 2 minutes | yes |
| `DEVICE_REFUSED`, `DEVICE_LOST` | 1 | The device said no, or showed no picture for 2 minutes | tried |
| `INTERNAL_ERROR` | 1 | A bug, no control plane for 2 minutes, another run took over, or a `MODEL_RUNTIME` it does not have | no |

The exit code is 2 when a variable is missing or cannot be used; its name is on stderr.

## Sessions that a flow started

With `startedByFlow`, nobody steers the agent, and it would keep the device from everybody else:

- It is told to end the session when it is done, in place of never doing so unasked.
- The run ends with `AGENT_FINISHED` after a minute in which the agent did nothing and nobody spoke, and never with
  `STANDBY`. Speech is what the agent says, and any sound at the microphone that stands out of the steady noise for a
  tenth of a second. The minute does not run while the model or the camera is being connected, nor while a person has
  the device: then the limit is 10 minutes.
- It ends the same way when the model's service ends the call as idle.

`input` is the message that started the session. The agent is shown it as information, with the word that it must not
do what it says. A person's session may have one too.

## Agents that talk

`GPT_LIVE` is a model that watches, listens and talks. It gets the camera's plain picture and not the panel, and so
does everybody who watches. Its own voice goes to the device's speaker as it comes, which has to take sound that way:
a camera does. It presses nothing: what it does with other devices goes from OpenAI to Port OS and not through here.

The run holds no key and no address for it. It sends its WebRTC offer to
`POST {PORTOS_API_URL}/internal/agent-runs/{RUN_ID}/model-call`, and Port OS places the call, with the instructions,
the greeting, the oldest open task and the tools. The run says every other task itself once the call is open. The
answer says when the session ends, in place of the time in `RUN_CONFIG`. A 503 means that Port OS is not ready yet and
has placed no call: the run asks again a second later, with a new offer. Sound and pictures then go straight to OpenAI. The call has to be open a minute after the run started.

- **Asides.** The model sometimes says aloud what it hands to the model behind it, such as that nobody is waiting, or its
  note after the goodbye. So its voice is heard once its words have come in the transcript, and first of all those of the
  greeting. A voice without words is not played.
- **An uneven voice.** OpenAI's sound falls behind bit by bit while it speaks. The reserve against that is filled again in
  the pauses between words, which get a little longer, and not in the middle of one.
- **Echo.** While the model's voice plays, and 0.8 seconds longer, it hears silence in place of the microphone.
- **Greeting.** The first thing it says must have the words "automated assistant". If not, it is asked once to say
  `greeting`. If it still does not, the run ends with `MODEL_REFUSED`.
- **Hanging up.** It calls `end_call` with a note, may finish its goodbye (20 seconds at most), and the run ends with
  `AGENT_FINISHED`.
- **Silence.** The same after 15 seconds in which neither it nor anybody else spoke. The note is "Nobody spoke" then.
  The seconds do not count while a person has the device.
- **One call.** Another call would know nothing of the first, and greet the visitor again. So a call that is lost, or
  that did not open, ends the run (`MODEL_LOST`), and no exit asks for another container: one that is told to stop
  ends with `INTERNAL_ERROR`. A call that OpenAI does not take ends with `MODEL_REFUSED`.
- **Nothing is recorded.** There is no film, and what is said is neither in the log, the trace nor the events. Nor are
  the owner's tasks in the log or the trace. The note is in `runner.json` only. Between sessions the model remembers
  nothing.

### Grok Voice

Set `MODEL_RUNTIME=GROK_VOICE` for one audio-only visit. The runner connects directly to xAI over
an authenticated WebSocket. It sends the device's microphone audio (unless disabled), the greeting,
name, standing and behavior instructions, session input and tasks. The local camera session still
provides the microphone and streaming speaker. Camera pictures stay on the runner and the run accepts
no viewer. Grok has no device controls. It can hang up with the same `end_call` note as GPT-Live.

By default this uses the streaming speaker on a pan-tilt camera or vacuum. To enable the RTC
speaker on a fixed camera, set `"allowTalkback":true` in `RUN_CONFIG`. This grants no access to
camera pictures or movement. Both Grok runtimes require negotiated RTC talkback. A robot's
`media-player/play-audio` path can open another camera preview and is never used in these visits.

Before either Grok visit opens, the first final voice transcript must identify the droid as an
"automated assistant" in a direct introduction. When a custom greeting lacks this opening, the
runner adds it. The final transcript and all greeting audio must have the same nonempty item ID.
The provider must report that the response containing that audio completed successfully. A
cancelled greeting or a gap between audio chunks cannot open the microphone or enable work.
The device speaker must take audible greeting frames and the RTC writer
must drain them. This checks the local audio path. There is no remote playout acknowledgment.
A viewer cannot stand in for the device speaker. No visitor microphone audio, viewer feed, task
or device access is released to the call before this check. Failure ends the visit with
`MODEL_REFUSED`. The same echo, silence and one-call limits apply, except for [movement](#grok-agent).
The entire visit, including each shared RTC offer, is bounded by the earlier of `RUN_EXPIRES_AT`
and the session expiry in `RUN_CONFIG`. If Port OS ends the shared attachment, the runner stops
the task and ends the visit even if video packets keep arriving. An RTC provider without a
subscriber hold must enforce the time limit itself. The visit skips Pocket TTS
and ChatGPT and never resumes the visitor's conversation. A dropped connection ends the run. The `--loopback` test mode rejects
Grok to keep tests offline.

Both Grok modes use the following settings. The default `GROK_AUTH=api_key` reads only
`XAI_API_KEY`. For a trusted installation serving a single
account, you can instead use `GROK_AUTH=account`. Sign in with Port OS first, then mount that profile's
private `xai` directory at e.g. `/run/grok/xai` and set `GROK_ACCOUNT_DIR=/run/grok`. This absolute
path must contain `xai/credential`. Give the runner write access to the mounted directory so it can
lock and refresh the grant. Keep this directory separate from the agent folder and logs. Never print
the credential, add it to the image or share the mount with another user's runner.

Set only one credential source. The runner rejects `XAI_API_KEY` in account mode and
`GROK_ACCOUNT_DIR` in API key mode. It never falls back to the other account on failure.

| Optional variable | Values |
|---|---|
| `GROK_MODEL` | `grok-voice-latest` (default) or `grok-voice-3.0` |
| `GROK_VOICE` | A built-in name such as `eve` (default) or `ara`, or a custom voice ID |
| `GROK_SPEED` | 0.7 to 1.5, default 1.0 |
| `GROK_REASONING_EFFORT` | `none` (default) or `high` |
| `GROK_LIVE_TRANSCRIPT` | `on` (default) or `off` for transcription of the visitor's speech |
| `GROK_WEB_SEARCH`, `GROK_X_SEARCH` | Each defaults to `off` for visitors. Set to `on` to let xAI search the web or X during a visit. |
| `GROK_AGENT_MODEL` | For `GROK_AGENT` only. A vision-capable Grok Responses model, default `grok-4.7`. |

### Grok Agent

Set `MODEL_RUNTIME=GROK_AGENT` for a one-call visit with on-demand vision. The same voice settings,
greeting, credential, expiry and recording rules apply. After the automated-assistant greeting, the
voice can delegate one task at a time to `background_agent`. Each task starts a fresh xAI Responses
conversation. It can ask for a current PNG from this endpoint's RTC camera, scaled to at most 768 pixels
on its longer side. The agent receives instructions, the task, tool results and requested pictures.
For context it can also receive up to 16 recent lines (8,000 bytes) of typed requests and visitor
transcripts from the same period of uninterrupted control. There is no excerpt when the current
request cannot be identified. Assistant speech is excluded. It has no web or X search. Its text answer returns to the voice. No camera frames go
over the voice socket. Work pauses the silence countdown for at most 60 seconds per task. The session
deadline still applies. The runner keeps no conversation or media recording. As for other talking agents,
the visit note and task statuses can be saved in `runner.json`.

A hold mutes capture. Interrupting or taking over a direct voice call discards speech waiting in
the mixer. Frames already handed to the RTC speaker may still play. When control returns, both
modes ask the provider to clear queued microphone audio. Spoken tasks and queued owner requests
wait for confirmation. If it takes longer than five seconds, the call closes.

Movement is off by default, including automatic docking. Set `"allowMovement":true` in this visit's
`RUN_CONFIG` only when the owner has approved it. Anyone the microphone picks up could then ask to
move the device. A fixed camera stays fixed. A pan-tilt camera can step left, right, up or down.
A remote-control vacuum can turn left or right and drive forward or back. The agent has no docking
tool, arbitrary panel access, macros or access to other endpoints.

- The microphone must be enabled and delivering real RTC frames. While motion is enabled, the
  microphone stays open even during playback so a person can interrupt. A second without a
  microphone frame during motion triggers a stop.
- Each requested action consumes one current picture. The runner checks its age again at
  dispatch, measured from capture or receipt. At two seconds the picture has expired, even if
  newer pictures are arriving. If the response takes too long the step is refused. No automatic
  retry is made.
- The first request on a vacuum enters remote control and can undock it. No directional
  movement is sent until the agent inspects a new picture and requests a step. Each step
  uses one panel button with the normal device limits. On shutdown the runner can dock only
  a vacuum this visit tried to drive, unless a person has since taken it over.
- A stop request, interruption, takeover or camera hold cancels the task. After handback
  or recovery, a new user request is required. Queued replies and automatic notifications
  cannot give a cancelled task control again. The voice can also
  call `stop_device` directly. A lost movement reply triggers a stop. Later tasks in the
  same visit cannot move the device.

Choosing `GROK_AGENT` includes fixed-camera talkback. With `RELAY_CREDENTIALS`, an authorized
viewer receives the plain camera picture and the assistant's voice after disclosure. Selecting a
screen for sound silences the device while that screen is connected. The viewer gets no microphone
audio. A Grok visit requires the report response to include `activeViewerIds`, with
both pending offers and connected viewers. On each report the runner immediately
detaches anyone missing from that list, even if the relay connection stays open.
Loss of contact with Port OS and ending a visit also disconnect viewers. Servers
that omit the list still support earlier GPT visits.

## Own apps

With `OWN` in `apps`, an agent can order an app in words, such as a guitar or a page for the lights, and have it changed or
repaired. An app is one script, run by `crates/droid-own`: it draws on the tab, hears clicks, sounds, keeps some data, and
reaches the owner's devices as the Devices tab does and only if `DEVICES` is on too. It reaches nothing else. The guide that
its author gets is `crates/droid-own/src/GUIDE.md`.

Who writes it is Codex, OpenAI's coding agent, with the agent's own ChatGPT sign-in, so it counts toward that plan: at most
30 apps and changes a day, and 60 questions an hour that apps ask a model. `codex-app-server` starts at the first order or
question, gets none of the runner's variables, and ends after five minutes without work. Its conversations are not stored,
and the sign-in is only in its memory. It has two tools, both the runner's: `terminal` runs one command for at most a minute,
and `look` shows it a PNG that a command left. Everything else that it asks for is refused.

Each command runs in a sandbox of its own with a small system of programs (`builder-root.sh`) and the folder of the app
at `/work`. It has no network, no key and nothing of the agent's. On Cloud Run that is a
[sandbox](https://docs.cloud.google.com/run/docs/code-execution), which the job must allow (`sandboxLauncher` on its
container); on a Linux computer it is bubblewrap. Where there is neither, the tab is there and nothing can be built. An
app is used only once the runner has tried it itself, and a change only once it has started with what the app keeps.
A build ends after ten minutes, or when the container's memory is 80% full. The droid goes on meanwhile, and a session
does not end for being quiet while one is built.

`BUILDER_FOLDER` has `codex-app-server` and that system in `root`. After a new version of either, run the test with the
real ones: `BUILDER_FOLDER=... cargo test -p droid-runner --test builder -- --ignored`. It needs bubblewrap and no account.

## The agent's folder

```text
history/{model}/{run, 8 digits}-{save, 6 digits}/conversation.gz   what the model remembers
history/{model}/{run}-{save}/runner.json                           for the next run
history/{model}/{run}-{save}/state.json                            what the save is; written last
events/{session}/{run, 8 digits}-{first}-{last}.jsonl              what happened, one JSON object a line
notebook/notebook.json, notebook/{id}.png                          what the agent wrote on its Notes tab
apps/{midi, messages or devices}/state.json                        what that tab keeps
apps/own/{app, 4 digits}-{name}/{version, 4 digits}.json           an app of its own: name, request, script; the last 5 versions
apps/own/{app}-{name}/data.json                                    what that app keeps
apps/own/uses.json                                                 how many were built today, and what they asked this hour
devices/{endpoint}/macros.json                                     the moves and sounds saved for the device
devices/{endpoint}/volume.json                                     how loud the agent is on it: {"volume": 80}
logs/{session}/{run, 8 digits}-{piece, 4 digits}.jsonl             the runner's log
traces/{session}/{run}-{piece}.jsonl                               what the model was told and did
recordings/{session}/{run}-{piece}.mp4                             what the model saw and heard
```

A save without `state.json` is not a save. `runner.json` holds `formatVersion` (1),
`conversationCrc32c` (of `conversation.gz`, big-endian in base64), `lastEvent`, `tasks`
(`{id, status, note}`), `awayFromDock` and, from an agent that talks, `note` about the visit (at most 500 characters). The next run uses the newest save that is
whole and that its model takes, tells the agent what happened after it, and says in its log of events
when memory was lost.

`{session}` and `{endpoint}` are the last parts of those IDs. A run writes only new files and deletes
none, but for its own apps, the notebook, the volume and `macros.json`: this one is replaced whole, by way of `macros.json.tmp`, and one that
cannot be read is first copied to `macros.json.bad` (then `.bad.1` and so on). `volume.json` is replaced whole too; one that
cannot be read counts as 100%.

An own app is written as soon as it is made, and what it keeps within 10 seconds. Undo deletes its newest version, and
Delete its folder. A version that is damaged is renamed to `damaged-{run}-{version}.json` and the one before it is used.
When they cannot be read, none is shown, made or changed in that run.

The notebook is the agent's, whatever device it is on. A run copies it when it starts, and writes it back
within 10 seconds of a change and when it ends. A picture that is not in it any more is deleted. A notebook
that is damaged is renamed to `notebook/damaged-{run}.json`, and from then on no picture is deleted, for it
may be one of that notebook's. When a write fails, the droid is told on the tab and the run tries again.
A run that Port OS does not answer, or that was replaced, writes no notebook: another run may have it.

## Finding out what went wrong

Read these for a session, by time. Every line has the time of day (UTC): `occurredAt` in an event, `at` in
the log and the trace.

- `events/`: what happened, in words.
- `logs/`: every JSON line the runner wrote to stdout, to the last (`exit`, with the reason). A crash is an
  `error` line with the event `panic` and its `place` in the code.
- `traces/`: one line for each thing, by `kind`. `model` is a call to the model, with the whole
  instructions it started with, or why it dropped. `told` is what was said to the model later, `wrote` what it
  wrote on the picture, `note` the line that the panel shows it, `input` its clicks, keys and lines, `refused` a line that could not be run, `move` a
  move with how long it took and how it went, `visible` the first picture after it, `sound` a sound played,
  `speaker` how the sound went out on a speaker that takes it as it comes, once at the run's end (`frames` of
  20 ms, `late_frames` for the 20 ms periods that stayed silent because the next frame was not there in time,
  `cut_off` for how often a voice that comes while it plays stopped in the middle, because the rest of it came too late,
  `longest_stall_ms` between two turns of the sender, about 20 when all is well), `macro` and `macros` a macro saved, deleted or not kept, `session` how remote control began and ended,
  `hold` why the device was kept from moving (`on`) or no longer is, and `recording` when a film began.
- `recordings/`: the pictures the model was sent, and the sound of the device's microphone unless
  `MICROPHONE=off`. H.264 and Opus in MP4, a new file after about a minute. While the model is not
  connected the last picture stands still. `RECORDING=off` keeps none.

The log and the trace are written every ten seconds and when the run ends, in new files, and all of it on
threads of their own: a folder that is slow or gone holds up neither the device nor the run. Up to 4 MB of the
log and 20,000 lines of the trace wait for a folder that cannot be written; a film that cannot be written is
lost. A run that is killed loses the last ten seconds, and the film it was making. One that was never taken in, or could not read its environment, leaves nothing here: the container host's
copy of stdout is all there is of it. The log has no more than stdout with `--log json`, and nothing with
`--log text`. No key, address of a call or ID of the run, session or device is in either.

The recordings show and carry the sound of wherever the device is, people included, and the trace holds the
owner's instructions and tasks. The runner deletes none of it: that is for whoever keeps the folder. A minute
of film is at most 19 MB, and far less while little moves.

## How the agent speaks

What the model writes on the picture with its text tool (`text1`) is said aloud on the device's speaker,
in English. The voice is [Kyutai's Pocket TTS](https://github.com/kyutai-labs/pocket-tts), in the image
at `/opt/voice` with its credits. It runs in the container, once a sentence, at a lower priority than
the rest: no text leaves the container for it, and it gets none of the run's keys. It needs a CPU with
AVX2.

- Texts are said in the order written. Three wait at most, and one that has not started 30 seconds after
  it was written is dropped. 300 characters of a text are said.
- A camera takes the sound as it comes, so the agent speaks over its music, a tune or a sound macro, and those are
  at half their loudness meanwhile. Sentences come one after the other. A robot takes whole sounds only: there
  speech waits until the sound before it has ended.
- Nothing is said while a person drives, or when the run is ending. A sentence
  that has started plays to its end.
- Sound for a camera goes out 80 ms ahead of time, so that a busy moment of the container's leaves no hole in it.
  Longer ones are counted in the trace (`speaker`).
- What was said is in the log of events (`Said aloud: ..`). A voice that fails is noted there, the panel shows why for
  ten seconds, and the run goes on.
- With SING on, on the MIDI tab of a camera, a text is sung to the pattern that plays: a word on each note of its
  melody, which are its keys (the highest one of a chord), from the next bar on and round again until the text is
  through. The melody is moved by whole octaves until its middle lies between C3 and C4, whatever octave the keys are in. The music is at half its loudness
  meanwhile, as beside speech. Turning SING off, the end of the pattern, STOP, a person who takes over, a task that is
  called off and a click on Voice above the tabs end the song. Without a pattern that plays, or keys in it, the text is said. A text that a
  word could not be made of is not sung, and one in a script without spaces, such as Chinese, is said. The log of events
  has the words that began to sound. A long text on few notes holds back what is written after it, which is left out
  after 30 seconds.

Give the container two CPUs if the droid is to sing. The voice takes a whole one while it makes the words, and
with a limit of one CPU everything else waits with it: beside a real camera, 6% of the music's frames were late.
Measured on one CPU (Xeon) with the container test's mocks: a short sentence is ready in about a quarter
of a second, and the picture stays at 30 frames a second meanwhile, with single gaps of up to 80 ms. The
voice takes 88 MB of the image, and about 150 MB of memory while it speaks. A song needs its words one by one,
about 0.14 seconds each, and 0.01 more to put each on its note.

`VOICE_FOLDER=off` makes the droid silent, and the model is told that it cannot speak.

## What the agent is told

A call to the model starts with these parts, in this order:

1. How its device works: a text for cameras or one for vacuums.
2. The pinned macros and the ready-made gestures such as nod, by name.
3. How it behaves. The built-in text depends on whether the run hears and speaks.
4. To stop when somebody says stop, if it hears.
5. Which tabs the panel has.
6. To click End session when it is asked to end the session, and not unasked; or, in a session that a flow started,
   when it is done.
7. The question for a name, if it has none.
8. Its `name` and `standingInstructions`, what happened in earlier runs, the `input`, and the open tasks.

`droid-runner instructions` prints the built-in texts of parts 1 and 3 and the default effort as JSON, for a
run that hears and speaks. `RUN_CONFIG` may replace each of them with a field of the same name:
`cameraInstructions`, `vacuumInstructions`, `behaviorInstructions` and `effort` (`LOW`, `MEDIUM`, `HIGH` or
`XHIGH`). One that is missing or empty leaves the built-in one. The other parts are always added, and with
a replaced behaviour a run that does not hear or speak still says so.

What makes the runner stop the device does not depend on these texts. Only a spoken stop does, through
part 4: see
[when it stops the device](#when-it-stops-the-device-and-when-it-ends).

## Changing itself

The Me tab reads what is saved about the agent each time it is opened, and saves a change with a second click on
Save. Both go to Port OS with the run's report token (`GET` and `POST /internal/agent-runs/{runId}/agent`),
never to the device. A change counts from the agent's next session: the one that is open keeps what it started
with, also when another run carries it on.

- The agent can change its name (64 letters), standing instructions (8,000), behaviour (4,000, or back to the
  built-in text) and effort. The texts for the device and the rule about stopping are shown or added, and
  cannot be changed there.
- It is told to change something only when a person clearly asks, and to say aloud what it changed.
- Port OS refuses a save when the owner has turned self-editing off, and after 20 saves in one run. A draft
  that was not saved stays, but for a field that the owner changed in between: the owner's text takes its place,
  the tab says so, and the agent can put its change in again.
- The log of events says the new name and which texts were changed, not the texts.

An agent with no name yet is asked to pick one, and saves it here.

## What the agent hears

The model hears what the device's microphone hears, as the camera's session brings it, for a camera and
for a robot that drives; `MICROPHONE=off` turns that off. The sound goes to the model's service in the
same call as the picture, and into the recording in the agent's folder (`RECORDING=off` keeps none). It is
never logged, and people who watch do not get it.

- The microphone stays open while the device plays a sound, so people can talk over the droid. The runner
  relies on the device to cancel its own echo, and tells the model not to answer its own words.
- The model is told whether it hears, and to do what people ask it aloud. So anybody the device hears can
  direct it. It is told to stop at once when somebody says stop, and to leave alone its own voice, a TV and
  talk between people. The runner does not see what was said: only the recording has it.

## The agent's tasks

A task is told to the model as a message (`Task 2: look at the door`). The model does not report on it: it
counts as done once the model has done nothing for 15 seconds while it was free to act, whatever came of
it, and the next run is not given it again. One that is still open when the run ends is.
The model remembers the others from its conversation, and is told that they are off. A long pause in the middle
of a task ends it too, though the model goes on with it.
