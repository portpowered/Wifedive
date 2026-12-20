# Skydive, part 2: the robot's controls, saved sessions, mixed audio and video, and the cloud host

Status: draft for the owner's review. Extends
[2026-12-19-skydive-embeddable-library-design.md](2026-12-19-skydive-embeddable-library-design.md)
("the first design"); section numbers like "5.6" point there. Marks: **(owner)** decided by the owner,
**(call)** my proposal, open to correction, **(open)** needs the owner.

## 1. Intent

Milestones M1–M4 work. Skydive drove the simulated robot and the real Roborock: camera over WebRTC,
moves, droid sounds, timing. The first live runs exposed four gaps, and this document plans them:

1. **The controls are too coarse.** The model presses one button per decision (0.5–1 s), and each
   press is one straight step or one turn. It cannot drive a curve, an S or a smooth path.
2. **Nothing is remembered.** Every run starts a new agent with no tasks, notes or history, and runs
   have no name to come back to.
3. **The agent hears nothing.** The robot's microphone reaches us and is thrown away, and the owner
   cannot talk to the agent during a robot call. The owner also wants to see what the agent sees, and
   possibly to add their own camera.
4. **It runs only on the owner's Windows desktop.** It should run the same way on a small Linux cloud
   VM in Docker, with Port OS and ChatGPT secrets injected, and be checked end to end there.

**Why:** the robot is the proof that Skydive is a generic library. If the agent can drive it well,
remember what it did and run unattended next to the services it talks to, the same pieces serve any
"screen plus controls" product.

### Goals

- The model can drive curves and multi-step paths with one or two actions per second.
- Named sessions the owner can list, continue or restart from the CLI.
- The agent hears a mix of the robot's microphone and the owner's microphone. The owner sees the
  agent's picture live.
- One CLI, `skydive`, builds on Windows, Linux and macOS and pulls in that OS's desktop add-on.
  Robot, simulator and game targets work everywhere.
- A documented, repeatable deployment of the robot app to a cloud VM, with a validation ladder that
  ends in a supervised robot run.

### Non-goals

- Desktop control on Linux and macOS (the `skydive-linux` and `skydive-macos` add-ons). The CLI is
  wired for them. Building them is its own project (first design, section 10).
- Echo cancellation in the engine. **(owner)** It stays the host's job. The robot's beeps and motors
  reach the agent, which is acceptable for a full-duplex call.
- A web UI for the owner. The local viewer is a plain window, and the cloud viewer is read-only.

### Anti-goals (a failure even if it technically works)

- A path controller that can drive the robot when the model has stopped asking. Every move is still
  started by a model action or a human click, and Stop always wins.
- Secrets in the image, in logs, in recordings, in process arguments or in committed docs.
- Two holders of one refresh token: the desktop and the VM sharing a Port OS link or a ChatGPT sign-in.
  A spent refresh token can get the link revoked.
- A disk write the user did not ask for (5.12). Saved sessions are opt-in.

## 2. What exists today (findings)

| Area | Today | Where |
|---|---|---|
| Panel | Camera on the left; a column of 8 buttons on the right (Forward, Back, Turn left, Turn right, Turn around, Happy, Sad, Alarm); a status line. Designed at 1280×720, sent at 1024×576. | `skydive-roborock/src/panel.rs` |
| A step | 0.3 m, 30° or 180°, as one `remote-control/move` of 1 s. The live robot's endpoint reports ±0.3 m/s, ±0.8 rad/s and 1–5 s in whole seconds. The simulator's defaults are wider (±1.57 rad/s, 0.1–10 s in 0.1 s steps). | `moves.rs`, `skydive-sim/src/robot.rs` `Bounds::default`, the endpoint's remote-control configuration |
| Holding | A held button sends back-to-back steps, each sent 150 ms before the last ends. | `controls.rs`, `portos.rs` |
| Queue | None. A press while a step is pending is dropped (`dropped_clicks`). The code assumes a running move cannot be cut off: the simulator refuses a second one (`MoveInProgress`). | `controls.rs`, `skydive-sim/src/robot.rs` |
| Stop | Only `end-session` (leave remote control). `stop-session` is not sent anywhere: the `Robot` trait has `start_session`, `move_and_wait` and `end_session`. | `robot.rs`, `portos.rs` |
| Arcs | The robot takes velocity and turn rate together, but no button uses both. | `moves.rs` |
| Sounds | Three fixed clips, sent over the call's audio track (`media-player/play-audio` as a fallback). | `sounds.rs`, `portos.rs` |
| Agent audio in | **None.** The facade has no audio input. The engine's audio lanes and Opus build only on Windows and macOS, and system devices open only on Windows: on Linux, so in the container, there is no audio at all. The robot's microphone goes through `MicGate` into a sink that only counts. | `skydive/src/call.rs` (`audio: None`), `mic.rs` |
| Agent audio out | None, and none needed: the model has no voice. | same |
| History | **None.** `StoreStart::memory()`. The engine's disk store (Wifedive's: one `state.json` plus `state.log`, locked by `state.lock`, capped at 64 MiB) is not reachable from the facade. | `skydive/src/call.rs`, `portos-skydive/src/edge/store/` |
| CLIs | `skydive-roborock` (robot, simulator). No generic `skydive` CLI, no `skydive-windows` add-on yet: the facade still depends on `portos-windows-desktop`, which compiles to nothing off Windows. | `crates/` |
| Linux | `skydive-roborock` builds and its tests pass natively on Linux (checked in WSL, Rust 1.100). CI's Ubuntu and macOS jobs pass on main. Cross-checking from Windows stops at `ring`'s C build. | CI `ci.yml` matrix |
| CI on main | Ubuntu and macOS pass. Windows failed three pushes running: twice on a test that flaked once each (`start_moves_and_stop_go_in_order` timed out waiting for a move's reply; a `portos-agent` card test, which also failed once on macOS), then on the SBOM script, which read `cargo metadata` as cp1252. The SBOM fix is on main (eace7d7e). The two flaky tests are not yet diagnosed. | GitHub Actions |
| Container | `docker/skydive-roborock`: Debian slim, non-root, outbound only, Port OS home and Codex home mounted. Never built yet. | `docker/skydive-roborock/` |
| ChatGPT sign-in | Skydive reads Codex's `auth.json` and re-reads it on a 401. It never refreshes the sign-in itself, so it relies on Codex running somewhere to keep the file fresh. | `portos-skydive-transport/src/credentials.rs` |
| Port OS sign-in | The controller refreshes its own grant and rewrites `private/cloud/grant.json`. Short IDs (`me/ep/...`) are expanded with the link's principal. | `portos-cloud` |
| Timings | Reaction ≈ 0.55–0.93 s, nearly all model time. Startup 16 s (start-session 8 s, camera offer 6.6 s). The camera sends about 11 pictures a second. | live runs, 2026-12-20 |

## 3. The robot's control panel

### 3.1 The problem, in numbers

The model makes about one decision per second. A press is one 1-second step, so a path of ten pieces
takes ten decisions and stops between each. A curve is impossible: there is no button for driving and
turning at once. Holding a button drives smoothly, but only straight or on the spot.

The fix moves the fine timing from the model to our controller. The model says *where*, once. The
controller turns that into a chain of robot moves and sends each just before the last one ends. That
is the same split games use: the player clicks a destination and the unit's controller steers.

### 3.2 The new panel

Designed at 1280×720 and scaled as today. The camera area shrinks from 960 to 880 px wide, so the
right column can hold the pad.

```text
┌──────────────────────────────────────────────┬───────────────────────────┐
│                                              │  STEERING PAD  (top-down) │
│                                              │   · · · · · · · · · · ·   │
│                                              │   · · · · ·1.5m · · · ·   │
│              CAMERA (880×495)                │   · · ·  ╭──╮ · · · · ·   │
│                                              │   · · ·  │  ◌ ghost path  │
│                                              │   · · ·  ╰╮ · · · · · ·   │
│                                              │   · · · · ▲ robot · · ·   │
│                                              │  [Slow|Normal]   [STOP]   │
├──────────────────────────────────────────────┤  ▲ Fwd  ▼ Back  ↶ L ↷ R  ↻│
│ MOVE  [ F0.6 L45 AR0.5                   ][Go]│  ♪ Happy  Sad  Alarm      │
│ NOTES [ C5 E5 G5 C6 /fast                ][▶] │  ♪ C D E F G A B C        │
├──────────────────────────────────────────────┴───────────────────────────┤
│ move #14 running · queued 2 · last done #13 · slow · reaction 0.61 s      │
└──────────────────────────────────────────────────────────────────────────┘
```

**(call)** Every control is drawn into the picture the model sees, so it learns them from the screen
and the instructions. No new tool types are needed: everything is a click, a key or typed text.

### 3.3 Each control, and what it turns into

| Control | Model's action | What the controller does | What reaches the robot |
|---|---|---|---|
| **Steering pad** | One click on a point of floor (top-down, robot at the bottom middle, 2 m ahead, ±1.5 m to the sides, 0.25 m grid) | Fits one arc from the robot to the point (curvature `κ = 2y / (x² + y²)` for a point `x` ahead and `y` to the left). Splits it into whole-second pieces at ≤0.3 m/s and ≤0.8 rad/s. A point behind the robot turns on the spot first. | 1–7 `move`s, each with `velocity` and `omega` together, sequential `seqNum`, each sent 150 ms before the last ends |
| **Second pad click while driving** | Another click | Appended to the queue as the next arc, starting from where the first ends. Two clicks make an S. | More moves in the same chain |
| **Ghost path** | (none: drawn) | Draws the queued path on the pad so the model sees what it asked for | nothing |
| **Drive buttons** | Click (one step) or hold | As today, but a click joins the queue instead of being dropped when one is pending | 1 `move` per step |
| **Move line** | Click the field, type `F0.6 L45 AR0.5`, click Go (or Enter) | Parses up to 8 tokens into the queue. A bad token refuses the whole line and the status line says which. | The moves for each token, chained |
| **Slow / Normal** | Click | Slow halves every speed, so 1-second pieces cover half the distance | Lower `velocity` and `omega` |
| **STOP** | Click (or Esc) | Clears the queue and sends `remote-control/stop-session` without waiting for the running move's reply. A new robot operation, `Robot::stop`. | `stop-session` |
| **Sound buttons** | Click | As today | Audio on the call (or `play-audio`) |
| **Note keys** | Click | Plays one 250 ms note | A short synthesized clip |
| **Note line** | Type `C5 E5 G5 C6 /fast`, click ▶ | Synthesizes the phrase (up to 4 s) and plays it as one clip | One clip |

**Move line grammar (call):**

| Token | Meaning | Default |
|---|---|---|
| `F<m>`, `B<m>` | forward or back by metres | `F` alone = 0.3 m |
| `L<deg>`, `R<deg>` | turn on the spot | `L` alone = 30° |
| `AL<m>`, `AR<m>` | a quarter-circle arc left or right with that radius | 0.5 m |
| `W<s>` | wait (the queue pauses) | 1 s |

**How a token becomes Roborock moves.** The robot takes one message, `remote-control/move` with
`velocity` (m/s, + is forward), `omega` (rad/s, + is left), `duration` (ms) and `seqNum`. The live
robot allows ±0.3 m/s, ±0.8 rad/s and 1–5 s in whole seconds. Speed is continuous and only the time
is stepped, so the controller picks the shortest whole-second time that fits, then lowers the speed
to land exactly. No token is rounded.

| Token | Moves sent (`velocity`, `omega`, `duration`) | Why |
|---|---|---|
| `F0.6` | (0.3, 0, 2000) | 0.6 m at full speed is exactly 2 s |
| `F0.5` | (0.25, 0, 2000) | 0.5 m needs 1.67 s at full speed, so 2 s at a lower speed |
| `B0.3` | (−0.3, 0, 1000) | |
| `F2` | (0.286, 0, 5000) then (0.286, 0, 2000) | 6.7 s rounds up to 7 s, more than one move's 5 s cap, so it is split |
| `L45` | (0, 0.785, 1000) | 0.785 rad in 1 s is within ±0.8 |
| `R90` | (0, −0.785, 2000) | |
| `L180` | (0, 0.785, 4000) | today's Turn around |
| `AR0.5` | (0.262, −0.524, 3000) | a quarter circle of radius 0.5 m is 0.785 m and 1.571 rad; `velocity ÷ omega` = radius |
| `AL0.2` | (0.157, 0.785, 2000) | at a tight radius the turn-rate limit sets the time, not the speed |
| `W1` | nothing for 1 s | the robot stays in remote control and does not move |
| pad click | one arc move (up to 5 s) or a split arc, after a turn on the spot when the point is behind | the same arc formula |

Each move in a chain is sent 150 ms before the last ends, as a held button is today, so the robot
does not stop between tokens. The `seqNum` counts up across the whole chain. The robot's limits are
read from the endpoint, not hard-coded, so another robot with other limits gets other numbers.

**Note line grammar (call):** notes `C4`–`C7` with `#` and `b`, `-` for a rest, and a tempo suffix
`/slow` (400 ms), `/normal` (250 ms) or `/fast` (150 ms). At most 16 notes and 4 s. The synthesized
square-plus-sine timbre matches the droid sounds. It is our own small synth, not MIDI: MIDI would add
a parser and a dependency for what is a tone list.

### 3.4 Rules the controller keeps

- **The queue holds at most 6 s of driving (call),** counted in move seconds, whatever made them (pad
  clicks, buttons, the move line). A piece that would go past 6 s is refused whole and shown as
  "queue full". At about one model decision a second, that keeps the robot within one or two pictures
  of what the model last saw.
- **Stop always wins, as far as the robot lets it.** STOP, `end-session`, a call ending, a stop signal
  or an error clears the queue before anything else is sent. Stop is sent at once, from outside the
  thread that waits on the running move.
- **The queue never outlives the model's attention (call).** If the model has made no action for 10 s
  while the robot drives, the controller finishes the current move and drops the rest.
- **One move in flight.** The controller sends the next move only after the last is accepted, timed to
  start 150 ms before the last ends, as today.
- **Bounds come from the endpoint.** Speeds, turn rates and durations are clamped to the robot's
  remote-control configuration, as today. The simulator is started with the same bounds the robot
  reports (today it uses its own wider defaults), so tests see whole-second moves.
- **Unknown, settle first (rung 6, section 7.4):** whether `stop-session` cuts off a running move and
  whether moves can follow it without a new `start-session`, and whether a move sent while one runs
  replaces it or is refused. The 150 ms lead already relies on overlap being accepted. If Stop cannot
  cut a move off, every piece the controller sends is capped at 1 s, so Stop takes effect within
  about 1 s. The simulator then copies whatever the robot does.
- The simulated robot runs the same controller, so every rule is tested in the simulator first.

### 3.5 What the model is told (call)

The instructions gain a short "controls" block that the app writes, not the user: the pad's scale, the
grammar of both lines, "STOP when unsure", and the size of a step. This is the host-declared actions
idea from 5.14. The block is under 600 characters, so it costs little of the context.

### 3.6 How it maps onto the library

| Piece | Crate | New or changed |
|---|---|---|
| Panel layout, pad, text fields, ghost path | `skydive-roborock::panel` | changed |
| Path fitting (point → arcs → moves) | `skydive-roborock::path` | new, pure functions, unit tested |
| Queue, Stop, idle drop | `skydive-roborock::controls` | changed |
| Move and note line parsers | `skydive-roborock::script` (shares the token code) | changed |
| Note synth | `skydive-roborock::sounds` | changed |
| Typed text reaching the panel | `skydive` `InputSink` (text and key events already arrive) | none |

No engine change. The facade already delivers clicks, keys and typed text to the host.

## 4. Saved sessions and history

### 4.1 What a session is

A **session** is one named, saved agent: its tasks, its notes ("files", the agent's memory), the
conversation so far (encrypted by the server, opaque to us) and which conversation it continues. A
**run** is one CLI invocation that opens a session, makes one call and closes it. A session has many
runs.

Today nothing is saved: every run is a new agent in memory.

### 4.2 The CLI experience

```text
# start or continue a named session (the name is the handle)
skydive-roborock --robot portos --endpoint me/ep/… --session kitchen-tour
  ✓ continuing "kitchen-tour": 3 runs, last 2026-12-20 09:14, 2 open tasks

# start fresh under a new name; refused if the name exists
skydive-roborock … --session hallway --new

# keep the tasks and notes, forget the conversation
skydive-roborock … --session kitchen-tour --fresh

# list, inspect, delete
skydive-roborock sessions
  NAME           RUNS  LAST RUN          TASKS (open/done)  NOTES  ITEMS
  kitchen-tour      3  2026-12-20 09:14  2/5                3      148
  hallway           1  2026-12-20 10:02  0/1                0       22

skydive-roborock sessions show kitchen-tour     # tasks, notes, run log (time, length, moves, reaction)
skydive-roborock sessions rm kitchen-tour       # asks first; --yes skips the question
```

- **Names (call):** lower case letters, digits and `-`, 1–40 characters, unique within the store. The
  user picks them. There are no generated IDs to remember. `--new` without `--session` makes
  `run-YYYYMMDD-HHMM`.
- **Where (call):** `--session` alone is the opt-in to write. It saves under the platform's data
  folder (`%LOCALAPPDATA%\Skydive\sessions`, `~/.local/share/skydive/sessions`,
  `~/Library/Application Support/Skydive/sessions`). `--store <dir>` or `SKYDIVE_STORE` puts it
  elsewhere, as the container does. Without `--session`, nothing is written, as today (5.12).
- **One run at a time:** the engine's store lock holds a session while a run has it open. A second run
  on the same name is refused (section 4.3).
- **Recordings stay separate:** `--record` still writes where it is told. A session's run log only
  notes the recording's path.

### 4.3 What is stored

```text
<store>/kitchen-tour/
  store/state.json   the engine's state: tasks, notes ("files"), conversation items
                     (server-encrypted, opaque), continuation pointer. One file, 64 MiB cap.
  store/state.log    the engine's append log
  store/state.lock   the engine's own lock: one run per session
  session.json       the CLI's: name, created, runs, store format version
  runs.jsonl         the CLI's: one line per run (start, length, end reason, moves, reaction,
                     recording path)
```

**(call)** This reuses the engine's existing disk store (`portos-skydive/src/edge/store/`), which
Wifedive already uses, as it is. The facade gains the `Store` from 7.1 over it: `Store::on(dir)`,
`store.summary()`, `skydive::store::list(dir)` and `store.fresh_start()`. The CLI relies on the
engine's `state.lock` and adds no second lock. A second run on a locked session is refused with
"in use by another run". `session.json` and `runs.jsonl` are the CLI's own.

Rules kept from 7.1:

- **Nobody writes tasks or history into a store but the agent.** The server checks an uploaded state
  against the states its own updates produced, so an edited store is refused. Seeding comes from
  `--instructions`.
- **When the server refuses the saved history,** the engine retries without the items, then fresh. The
  CLI says so ("the saved conversation was dropped; tasks and notes kept").
- **A store from another account or machine:** unverified. Expected: the items fail and fall back, and
  tasks and notes survive.

### 4.4 In the cloud

The store is a directory on a mounted volume (`/data/sessions`). The run log is how the owner sees what
the agent did overnight: `docker exec … skydive-roborock sessions show <name>`.

## 5. Mixed audio and video

### 5.1 What the owner wants

- Talk to the agent during a robot call, and have it hear **both** the owner's voice and the robot's
  microphone.
- See the picture the agent sees, live, on their own screen. That picture already holds the robot's
  camera feed (owner: no second picture is needed).
- The model has no voice (owner): audio flows only toward the model.

### 5.2 Audio: one mixed input

The model takes one audio input. Muxing therefore means **mixing**: several sources summed into one
48 kHz mono stream before the engine's up lane.

```text
robot microphone (Opus from the camera session) ─▶ decode ─▶ gain ─┐
owner microphone (OS device, or a WebRTC peer)  ─▶ resample ─▶ gain ─┼─▶ mixer ─▶ skydive audio_in ─▶ model
droid sounds and notes (what we play) ──────────────────────────────┘  (optional: off by default)
```

- **The facade gains audio input (call):** `audio_in(rate) -> (AudioIn, Samples)` as sketched in 5.6,
  wired to the engine's existing up lane. The model has no voice, so this design adds no `AudioOut` and
  opens no down lane (`portos-skydive/src/edge/
  audio.rs`). Today the lanes and their Opus coder build only on Windows and macOS, and open system
  devices only on Windows. They gain a "host pushes samples" source, and the up lane and Opus are
  built on Linux too: the container needs them.
- **The mixer lives in the robot app (call),** as the first design placed the mixer: `skydive-roborock::
  mixer`. Per-source gain and mute, a soft limiter, and 20 ms blocks.
- **Motor noise and the model's turn-taking (call):** the robot's microphone carries motor noise
  during every move. The server may hear that as someone talking and answer or stop mid-reply. Before
  choosing a fix, replay the robot microphone recorded on 2026-12-20 into the simulator with the real
  model and count spurious turns. If there are any, the robot's microphone gets a level gate in the
  mixer (it passes only sound above the motors' level, about 4000 of 32767 in that recording). That is
  a level gate on one source, not the sound-playback gate the owner declined.
- **Owner microphone, by place:**
  - on the desktop, the OS's default microphone (WASAPI today; CoreAudio and PipeWire with their
    add-ons), with the OS's echo cancellation where it has one;
  - in the cloud, the container has no sound devices, so the owner's voice arrives over a WebRTC
    session through the relay (5.4).
- **Push-to-talk (call):** off by default. `--owner-mic hold` sends the owner's microphone only while a
  key is held, which avoids feedback when the owner hears the robot.
- **Echo (owner):** no echo canceller in the engine. The robot hears its own beeps and motors and the
  agent hears that, which is fine for full duplex.
- **The microphone gate stays as it is (owner).** It shuts only while we play a sound.

### 5.3 Video: see what the agent sees

- **Viewer:** `--view` opens a window on the desktop with exactly the panel the agent gets, the
  robot's camera feed included, plus the status line. It is a read-only copy of the frames the call
  already encodes. From the VM, the same picture goes to the owner over WebRTC (5.4).
- No picture-in-picture (owner): the robot's feed is the picture.

### 5.4 The owner and the VM: one WebRTC session through the relay

The owner's voice goes to the VM and the agent's picture comes back over **one WebRTC session**,
with media through the TURN relay. The relay already works for the robot's camera, and both sides
dial out to it, so the container keeps "outbound only".

WebRTC needs one more thing before media flows: the two sides swap a short offer and answer (each
side's codecs and relay addresses). The relay carries media, not this swap, and the VM has no open
port for the owner to send it to. Two ways to carry it:

- **Over SSH (call, first):** the owner already reaches the VM over SSH to drop in the tokens.
  `skydive-roborock join <vm>` on the desktop runs `ssh <vm> docker exec … skydive-roborock answer`,
  swaps offer and answer over that SSH pipe, then closes it. Media then flows through the relay. No
  backend work.
- **Through Port OS Cloud (later):** the VM shows up as an endpoint, and the desktop asks it for a
  session the way Port OS asks the robot for its camera. This needs backend work and is not planned
  here.

This is the `skydive-relay` add-on from the first design. It comes after mixing and the viewer work
on the desktop.

## 6. Packages per OS, and the CLI that uses them

### 6.1 Target layout

```mermaid
flowchart BT
  skydive["skydive (facade, every OS)"]
  win["skydive-windows (desktop surface, input, WASAPI)"]
  mac["skydive-macos (later)"]
  linux["skydive-linux (later)"]
  relay["skydive-relay (WebRTC peer, every OS)"]
  cli["skydive-cli: binary `skydive`"]
  robo["skydive-roborock (robot app + binary)"]
  sim["skydive-sim"]
  win & mac & linux & relay --> skydive
  cli --> skydive & relay & sim
  cli -. "cfg(windows)" .-> win
  cli -. "cfg(macos)" .-> mac
  cli -. "cfg(linux)" .-> linux
  robo --> skydive & sim
```

- **`skydive-cli` (call)** is the generic CLI: `skydive run --desktop`, `skydive run --grid` (the toy
  game), `skydive check`, `skydive sessions`. It depends on each OS add-on through
  `[target.'cfg(...)'.dependencies]`, so one `cargo build` on each OS pulls in the right one. Where an
  add-on is not built yet, `--desktop` exits with "desktop control is not available on Linux yet"
  (a typed error with `data.reason = "platform_unsupported"` and its own exit code). Everything else
  works.
- **`skydive-roborock` stays the robot's binary (call).** It is an example app with its own panel,
  and the container runs it. Folding it into `skydive` would make the generic CLI carry one robot's
  controls.
- **The facade drops `portos-windows-desktop` (call).** The Windows desktop parts move into
  `skydive-windows`, as the first design's step 4 planned. The dependency rule test (4.1) then has an
  empty allowlist.

### 6.2 What "works on Linux and macOS" means, and how we check it

| Level | Linux | macOS | Checked by |
|---|---|---|---|
| Workspace builds and tests pass | yes (CI Ubuntu; also WSL locally) | yes (CI macOS, when green) | CI matrix |
| `skydive-roborock` sim run, scripted, no model | to do | to do | a CI step: `--robot sim --no-agent --seconds 10` |
| `skydive-roborock` sim run with the real model | to do | to do | manual, in the container |
| Robot through Port OS | to do (container) | not planned | the validation ladder (7.4) |
| Desktop control | later (`skydive-linux`) | later (`skydive-macos`) | their own projects |
| Audio, host-pushed (mixer, robot mic, cloud) | to do: lanes and Opus are not built on Linux today | builds | section 5.2 |
| Audio devices | later (PipeWire add-on) | partial (Opus, no device I/O) | their own projects |

**(call)** A CI job builds the container image on every push to main (no push to a registry), so the
Linux image never silently breaks. First, fix the red Windows job on main (section 2).

## 7. Deploying on the cloud VM

### 7.1 Shape

One small Azure Linux VM (owner) (2 vCPUs, general purpose, not burstable: 11.1) running Docker, with one container
per robot session:

```text
VM (Ubuntu LTS, Docker)
└─ container skydive-roborock (non-root, read-only root filesystem, outbound only)
   ├─ /run/secrets/portos  read-only secret: a short-lived Port OS access token (7.2)
   ├─ /run/secrets/codex   read-only secret: a short-lived ChatGPT access token (7.2)
   ├─ /data      volume: sessions and optional recordings
   └─ /config    read-only: robot.toml (endpoint, instructions, step sizes, session name)
```

### 7.2 The two secrets

**(owner)** Both secrets are short-lived access tokens with temporary permission, injected per run and
never refreshed. No refresh token reaches the VM, so nothing there can rotate or spend one (anti-goal).

**Port OS (owner): an access token with temporary permission.**

- **What is injected:** the access token from the desktop's Port OS link, alone: no refresh token
  and no DPoP key. The controller already calls Port OS with a plain bearer token, so the token alone
  works. Its lifetime is whatever Port OS gives it (`expires_at` in the grant). The short-ID support
  keeps working, because the principal comes from the token itself.
- **How (call):** `portos cloud token --export` (new) prints the current access token, refreshing it
  on the desktop first if it is close to expiring. It goes to the VM the same way as the ChatGPT token.
  The container reads it from `/run/secrets/portos/token`. The controller gains a "token only" source
  that never refreshes: when the token expires, calls fail with "not signed in" and the run ends with
  that exit code.
- **Narrower permission (open, backend):** today's token carries everything the desktop's link may do.
  Better would be a token limited to one robot and a short lifetime (for example 2 hours), minted on
  request. Port OS's API has no such exchange today. Until it has, the token is the desktop's own and
  the lifetime is the limit.

**ChatGPT (owner): pulled in for a short time, never refreshed.** Skydive already never refreshes
the sign-in, and on the VM nothing else does either. For a run, the owner injects a sign-in made on
their desktop, and the run lasts as long as its access token does (usually some hours).

- **What is injected:** a trimmed `auth.json` with only `access_token` and `account_id` (Skydive
  reads both from the top level; nothing else is needed). **No refresh token reaches the VM.** If the
  VM leaks, the leak expires with the access token, and the desktop's Codex keeps the only refresh
  token. That keeps the anti-goal: one holder per refresh token.
- **How (call):** a small script on the desktop, `scripts/skydive-signin.py`, reads the desktop's
  Codex `auth.json`, writes the two fields to stdout, and prints nothing else. The owner pipes it
  into the VM's secret: `docker secret create`, or `ssh vm 'cat > /run/skydive/auth.json'` on a
  tmpfs. The container reads it read-only at `/run/secrets/codex/auth.json` (`CODEX_HOME` points
  there). It is never in the image, an argument, an environment variable or a log.
- **When it expires:** the server answers 401. Skydive re-reads the file once (so re-injecting a fresh
  one mid-run works) and otherwise ends the run with "not signed in" and its own exit code. The
  restart policy does not restart on that code.
- **`check` (rung 2)** prints how long the injected token has left, from its `exp` claim (read
  locally, not verified), so a long run is not started on a token about to expire.
- **Later, not now:** an unattended VM needs a sign-in that renews: Codex running beside Skydive, or
  Skydive refreshing a sign-in it owns. Both are out of scope for this design.

Real credentials still go only to chatgpt.com.

**The camera PIN** needs nothing when it is saved on the endpoint (it is for the owner's robot). Only
when it is not saved, `SKYDIVE_ROBOROCK_PIN` comes from the secret store as a file
(`SKYDIVE_ROBOROCK_PIN_FILE`), never an argument.

### 7.3 Running it

```sh
docker run -d --name robot-kitchen --restart on-failure:3 \
  --read-only --cap-drop ALL --security-opt no-new-privileges \
  --cpus 2 --memory 1g \
  -v /run/skydive/portos:/run/secrets/portos:ro -v skydive-data:/data \
  -v /run/skydive/auth.json:/run/secrets/codex/auth.json:ro -e CODEX_HOME=/run/secrets/codex \
  -v /etc/skydive/robot.toml:/config/robot.toml:ro \
  skydive-roborock:<tag> --config /config/robot.toml
```

- **Logs** go to stdout as JSON lines (`--log json`): timings, states and errors, never bodies, IDs,
  tokens or audio. `docker logs` is the operator's view.
- **Exit codes** say why it stopped (call ended, robot unavailable, not signed in, link revoked), so a
  restart policy does not spin on an expired sign-in: exit codes for sign-in problems do not restart.
- **Updates:** pull a new tag and recreate the container. The data volume keeps the sessions. Tokens
  are injected again for each run.

### 7.4 The validation ladder

Each rung must pass before the next. Rungs 1–5 run on the desktop's Docker first, then again on the VM.

| # | Check | Moves the robot? | Passes when |
|---|---|---|---|
| 1 | The image builds (`docker build`) and `skydive-roborock --version` runs | no | exit 0, image under 150 MB |
| 2 | `skydive-roborock check` (new): reads the link, reads the endpoint's bounds, reaches chatgpt.com, gets a public address from STUN, reaches the TURN relay. Prints each round trip. | no | every check OK; the times are logged as a baseline |
| 3 | Scripted simulator run (`--robot sim --no-agent`) | no | the script's moves are carried out |
| 4 | Simulator with the real model, 60 s, the act-fast instructions | no | reaction within 20% of the desktop's (0.55 s) |
| 5 | Robot camera only: start, first picture, end; no moves, no sounds | no | first picture under 20 s, about 10 pictures a second |
| 6 | Supervised robot run: one pad click, one sound, Stop mid-move, then one move sent while another runs. The owner watches. | yes | the owner confirms the motion; the log answers the two unknowns in section 3.4; the session is saved |
| 7 | Supervised agent run, 2 minutes, a named session; a second run continues it | yes | the run log shows both runs; the second run knows the first's tasks |

Rungs 6 and 7 need the owner's go-ahead each time, as today.

## 8. Order of work

1. **Make CI on main reliable:** find the cause of the two flaky tests (section 2). Add the sim smoke
   step and the image build to CI.
2. **Panel v2:** path fitting, queue, Stop, pad, move line, notes. In the simulator first, then one
   supervised robot run.
3. **Saved sessions:** the facade's `Store`, the CLI's `--session`, `sessions` and the run log.
4. **Audio in and out in the facade,** the mixer, the robot's microphone to the agent, the owner's
   microphone on the desktop. Then `--view`.
5. **`skydive-cli` and `skydive-windows`:** split the Windows parts out of the facade and empty the
   dependency allowlist.
6. **Cloud:** the `check` command, JSON logs, exit codes, the token export commands, the VM runbook,
   and the validation ladder.
7. **Remote owner audio and viewer** over Port OS signalling and TURN (`skydive-relay`).

Steps 2 and 3 can run side by side (different files). Step 4 touches the facade, and so does step 3,
so they go one after the other.

## 9. Decisions from the owner (2026-12-20)

1. ChatGPT on the VM: a short-lived access token per run, never refreshed (7.2).
2. Video from our side: the viewer of the agent's picture, which already holds the robot's feed. No
   picture-in-picture (5.3).
3. The model has no voice: audio goes only toward the model (5.2).
4. Port OS on the VM: an access token with temporary permission, never refreshed (7.2).
5. Cloud: Azure.
6. The owner's link to the VM: one WebRTC session through the relay. The offer and answer go over SSH
   first (5.4).

Still open: a Port OS token limited to one robot (backend), and the two robot unknowns in 3.4.

## 10. Left to the builder

- Pad scale and grid, ghost-path drawing, exact layout pixels.
- Arc splitting when a piece is shorter than one second (lower the speed, not the duration).
- The note synth's timbre and envelope.
- Mixer block size and limiter curve.
- The JSON log field names.
- `check`'s timeouts and output format.
