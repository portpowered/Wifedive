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
| Queue | None. A press while a step is pending is dropped (`dropped_clicks`). The code assumes a running move cannot be cut off, and the simulator refuses a second one (`MoveInProgress`). The real robot lets a newer move take over (3.1). | `controls.rs`, `skydive-sim/src/robot.rs` |
| Stop | Only `end-session` (leave remote control). `stop-session`, which the robot says halts at once even mid-move, is not sent anywhere. Nothing sends `return-to-dock`: the `Robot` trait has `start_session`, `move_and_wait` and `end_session`. | `robot.rs`, `portos.rs` |
| Arcs | The robot takes velocity and turn rate together, but no button uses both. | `moves.rs` |
| Sounds | Three fixed clips, sent over the call's audio track (`media-player/play-audio` as a fallback). | `sounds.rs`, `portos.rs` |
| Agent audio in | **None.** The facade has no audio input. The engine's audio lanes and Opus build only on Windows and macOS, and system devices open only on Windows: on Linux, so in the container, there is no audio at all. The robot's microphone goes through `MicGate` into a sink that only counts. | `skydive/src/call.rs` (`audio: None`), `mic.rs` |
| Agent audio out | None, and none needed: the model has no voice. | same |
| History | **None.** `StoreStart::memory()`. The engine's disk store (Wifedive's: one `state.json` plus `state.log`, locked by `state.lock`, capped at 64 MiB) is not reachable from the facade. | `skydive/src/call.rs`, `portos-skydive-session/src/edge/store/` |
| CLIs | `skydive-roborock` (robot, simulator). *Update (part 2, track E):* the generic `skydive` CLI (`skydive-cli`) and the `skydive-windows` add-on exist; the facade has no direct `portos-windows-desktop` edge, but still reaches it through the engine until the engine carve (6.1). | `crates/` |
| Linux | `skydive-roborock` builds and its tests pass natively on Linux (checked in WSL, Rust 1.100). CI's Ubuntu and macOS jobs pass on main. Cross-checking from Windows stops at `ring`'s C build. | CI `ci.yml` matrix |
| CI on main | Ubuntu and macOS pass. Windows failed three pushes running: twice on a test that flaked once each (`start_moves_and_stop_go_in_order` timed out waiting for a move's reply; a `portos-agent` card test, which also failed once on macOS), then on the SBOM script, which read `cargo metadata` as cp1252. The SBOM fix is on main (eace7d7e). The two flaky tests are not yet diagnosed. | GitHub Actions |
| Container | `docker/skydive-roborock`: Debian slim, non-root, outbound only, Port OS home and Codex home mounted. Never built yet. | `docker/skydive-roborock/` |
| ChatGPT sign-in | Skydive reads Codex's `auth.json` and re-reads it on a 401. It never refreshes the sign-in itself, so it relies on Codex running somewhere to keep the file fresh. | `portos-skydive-transport/src/credentials.rs` |
| Port OS sign-in | The controller refreshes its own grant and rewrites `private/cloud/grant.json`. Short IDs (`me/ep/...`) are expanded with the link's principal. | `portos-cloud` |
| Timings | Reaction ≈ 0.55–0.93 s, nearly all model time. Startup 16 s (start-session 8 s, camera offer 6.6 s). The camera sends about 11 pictures a second. | live runs, 2026-12-20 |

## 3. The robot's control panel

### 3.1 What the robot takes

From the robot's own remote-control description (read 2026-12-20):

| Message | What it does |
|---|---|
| `start-session` | Enter remote control, driving off the dock. Answers once the robot is standing still. |
| `move {velocity, omega, duration, seqNum}` | Drive at `velocity` (m/s, + forward) and `omega` (rad/s, + left) for `duration` ms. Answers on accept. **A newer move takes over.** |
| `stop-session` | **Halt at once, even mid-move,** and stay in remote control. |
| `end-session` | Leave remote control. The robot stays where it is and does not dock on its own. |
| `robotic-vacuum-cleaner/return-to-dock` | Drive home to the dock. |
| `robotic-vacuum-cleaner/go-to-point` | Drive to a map point by its own path planning (not under remote control). |

Limits on this robot today: ±0.3 m/s, ±0.8 rad/s, 1–5 s in whole seconds. The remote-control session goes
idle after about 30 s without a move, and the next move re-enters it. The robot reports no position
(`spatial/pose` is empty).

**Finer steps come from Port OS (owner).** The Roborock route today reports 1–5 s in whole seconds.
Port OS is ours, so the route is extended to take shorter moves, down to whatever the robot carries
out faithfully: `{"velocity": 0.2, "omega": 0.0, "duration": 500}` becomes an ordinary move, and
shorter ones too if the robot holds up. Milestone R0 tries 500, 250 and 100 ms and measures what the
robot actually does. Port OS then reports the shortest step that works as `minDuration` and
`durationIncrement`. Skydive reads the limits from the endpoint, so nothing in Skydive changes when
the route does.

Two things the code assumes today are wrong for the real robot, and change: that a running move
cannot be cut off (`controls.rs`, the simulator's `MoveInProgress`), and that Stop must wait for a
move to end.

### 3.2 What the model is given (call)

The model makes about one decision a second and sees the robot through a perspective camera. The
simplest controls that still reach the robot's full precision are **buttons for single steps, a typed
move line where each token is one robot move, and saved macros**. The steering pad from the first
draft is dropped: clicking a floor point in a top-down sketch asks the model to turn a perspective
camera picture into floor distances, which is where it is weakest. A typed `F0.6 L45` says the same
thing with no estimate. It can come back later if the model turns out to be good at it.

![The panel while driving: camera, step buttons, Stop and Go home, the macro row with filters and pages, and the move and note lines](skydive-part2/panel-driving.svg)

The pictures in this section are mockups of layout and wording, not final pixels. They are made by
`scripts/skydive-panel-mockups.py`; rerun it after changing them.

Every control is drawn into the picture the model sees, so no new tool types are needed: everything
is a click, a key or typed text. The app writes a short "controls" block into the instructions (the
grammar, the step size, the macro names, "STOP when unsure"), under 600 characters.

### 3.3 The move line, and what each token sends

| Token | Meaning | Moves sent (`velocity`, `omega`, `duration`) |
|---|---|---|
| `F0.6` | forward 0.6 m | (0.3, 0, 2000) |
| `F0.5` | forward 0.5 m | (0.25, 0, 2000): the speed is lowered so it lands exactly |
| `F0.1` | forward 0.1 m | (0.2, 0, 500) |
| `B0.3` | back 0.3 m | (−0.3, 0, 1000) |
| `F2` | forward 2 m | (0.286, 0, 5000) then (0.286, 0, 2000): one move holds at most 5 s |
| `L45`, `R90` | turn on the spot | (0, 0.785, 1000), (0, −0.785, 2000) |
| `AL0.5`, `AR0.5` | quarter-circle arc with that radius | (0.262, ±0.524, 3000): `velocity ÷ omega` = radius |
| `M0.2,0,0.5` | **one raw robot move:** velocity, omega, seconds | (0.2, 0, 500) |
| `W2` | wait 2 s | nothing |
| `@square` | play a saved macro | its moves |

The rule: take the shortest time that fits within the limits, round it up to the route's step, and
lower the speed to land exactly. The table assumes an extended route with 0.5 s steps; a finer route only makes the times closer. On
today's route, with whole seconds, `F0.1` becomes (0.1, 0, 1000) instead: same distance, slower. `M` is the escape hatch
that says exactly what Port OS sends, so anything the robot can do, the model can type. Each move in
a chain is sent 150 ms before the last ends (a newer move takes over), so the robot does not stop
between tokens. Limits are read from the endpoint, so another robot gets other numbers.

A bad token refuses the whole line, and the status line says which token. At most 12 tokens per line.

### 3.4 Macros, and the writer the agent makes them with (call)

A **macro** is a named move or sound the robot remembers. **The agent makes its own macros**, as well
as playing them. It keeps both what was written (so it can be edited) and what it compiles to (exactly
the moves Port OS receives, or the clip the speaker plays):

```json
{ "name": "square", "kind": "moves", "text": "F0.6 L90 F0.6 L90 F0.6 L90 F0.6 L90",
  "moves": [[0.3, 0, 2000], [0, 0.785, 2000], [0.3, 0, 2000], [0, 0.785, 2000],
            [0.3, 0, 2000], [0, 0.785, 2000], [0.3, 0, 2000], [0, 0.785, 2000]] }
```

**The writer.** "✎ New" on the macro row (or a click on a macro with "✎ Edit" lit) opens the writer
in place of the bottom move and note lines. The camera stays in view.

![The writer open on a new move macro, wiggle, with the path preview](skydive-part2/writer-new-moves.svg)

![The writer's Sound tab, with a piano roll preview](skydive-part2/writer-sound.svg)

- **Moves tab:** the text is a move line of any length (the same tokens, `@macro` included). The
  preview draws the path the moves describe, worked out from the moves themselves, with start and end
  marked and the scale shown. It updates on Preview (or Enter). The summary line gives moves, distance,
  time and where it ends, or names the first bad token. This is how the agent sees that its P is a P
  before the robot moves.
- **Sound tab:** the text is a note line (notes, glides, lengths, `droid …`). The preview is a piano
  roll: one bar per note, its pitch up the side, glides as slopes, the length along the bottom. The
  model cannot hear its own sound unless the robot's microphone picks it up, so the roll is what it
  checks.
- **▶ Try on robot:** plays the draft through the normal queue (moves) or the speaker (sound) without
  saving it. Stop clears it like anything else.
- **Save:** stores it under the name (letters, digits and `-`, up to 16), replacing an earlier macro
  of that name only after a second Save click ("replace P?"). It then gets a button on the macro row.
- **Record:** ● Rec still records driving into a new draft in the writer, ready to name and tidy.
- **Delete:** click ✎ Edit (it lights up), click the macro: it opens in the writer instead of
  playing. 🗑 Delete shows only when a saved macro is open, on the summary line, away from Save. Click
  it, and it turns into "Click again to delete"; a second click
  deletes it and closes the writer, and anything else (Cancel, another click) leaves it. A macro that
  other macros play (`PORTOS` plays `@P`) can still be deleted; the status line names what used it,
  and those then refuse to play with "P is missing" until it is made again.
- **One row for both kinds.** Move macros (↝) and sound macros (♪) share the macro row and the same
  New, Edit and Rec buttons. Happy, Sad and Alarm are not separate buttons any more: they are sound
  macros that come built in, like the letter font. Built-in macros cannot be deleted or changed; Edit
  on one opens a copy to save under a new name.

![Edit mode: the saved wiggle open in the writer, Delete waiting for its second click](skydive-part2/writer-edit-delete.svg)

**Finding macros: filters, pages and order (call).** The model works from screenshots, so the macro
row never scrolls: a scrolled list hides buttons without showing that it did. It pages instead,
and every page says where it is.

- **Pages:** 8 buttons a page (two columns of four), with ◀ and ▶ and "page 1 of 3 · 21 macros"
  between them. The page stays put until the model turns it, or a filter changes it back to page 1.
- **Filters:** All · Moves · Sounds · Letters. Letters are the 37 built-in letter and digit macros;
  they show only under their own filter, so they do not bury the rest under All.
- **Order:** pinned macros first, in the order they were pinned, then the rest A to Z. The order does
  not change by itself (no "most recently used"), so a button the model saw on page 2 is still there
  on the next screenshot. ★ Pin in the writer pins or unpins the open macro; happy, sad and alarm start
  pinned. At most 8 pins, so page 1 under All is always the pinned set.
- **By name:** paging is for browsing. `@name` in the move line plays any macro wherever it sits.
  The instructions block (600 characters) names the pinned macros and says how many others there
  are, so the model pages or filters to find the rest, then can type the name from then on.

The writer is plain text and clicks, so the model needs no new tool: it clicks ✎ New, types, clicks
Preview, looks at the drawing, fixes the text and saves. The instructions block says so in one line.

- **Play:** click its button or type `@square` in the move line (it can sit inside: `F0.3 @square B0.3`).
- **Where they live:** with `--session`, in `<store>/<session>/macros.json`, so the same session
  remembers them run after run. `--macros <file>` also loads read-only macros the owner wrote, shared
  by every session; the writer may open them but saves a copy under a new name. Without either, macros
  last for the run only (nothing is written, 5.12).
- **Limits:** 200 macros a session, 8 pins, names up to 16 characters, at
  most 60 s of moves per macro (120 s for one built from other macros), 10 s per sound. A macro is
  played like a line, through the same queue, so Stop clears it like anything else.
- The agent's own notes can say what a macro is for ("peek: turn left 90°, look, turn back"). The
  pinned names are in the instructions block, so a continued session knows them from the start.

### 3.5 Shapes, letters and songs (call)

Macros are how complex things persist: a zig-zag, the letter P, the word "PORT OS", a droid phrase,
a short song. Each is saved once and played by name.

**Batches.** When the endpoint offers `remote-control/move-batch` (being added to Port OS: an ordered
list of `{velocity, omega, duration}` run back to back by the provider), the controller sends a macro
or a line as one batch instead of a chain of moves. That removes the network gap between moves, which
is what makes shapes come out true. Without it, the controller chains moves as above.

**Macros inside macros.** A macro may play other macros (`PORTOS`: `@P @O @R @T @gap @O @S`).
Names are resolved when played; a cycle or more than 4 levels is refused when saved.

**Scale.** `@PORTOS*0.5` plays any macro at half size: distances scale, angles do not, and times are
recomputed within the robot's limits.

**Letters.** The robot has no pen, so a letter is one continuous drive, joined like cursive. A stroke
that needs the pen lifted is driven back over instead. A shipped font, `letters.json`, holds A–Z, 0–9
and `gap`. Each letter is drawn in a box 0.6 m tall and about 0.35 m wide, starts at its bottom-left
facing up, and ends at the next letter's start. The font is generated, not hand-typed: each letter is
written as strokes (lines and arcs in the box), and a small path compiler turns strokes into moves
(turn to the stroke's heading, drive its length, arcs as one arc move). For example P:

```text
F0.6          up the stem
R90 F0.1      along the top
AR0.15 AR0.15 the bowl: a half circle, ending at mid-height facing back
F0.1 L90      back to the stem, facing down
F0.3 L90      down to the bottom, facing right
F0.45 L90     along the bottom to the next letter (0.25 m letter + 0.2 m gap), facing up
```

That is about 2 m of driving and 4 quarter turns, about 15 s at full speed. "PORT OS" is about 90 s and
3.5 m wide at full size, or 1.8 m wide at `*0.5`. A word macro may run up to 120 s.

**Zig-zags and curves** are lines: `zigzag`: `L45 F0.4 R90 F0.4 L90 F0.4 R90 F0.4 L45`;
`s-curve`: `AL0.5 AR0.5`.

**Sounds and songs.** The note line gains:

- glides: `C5~G6` sweeps from one note to the other;
- lengths per note: `C5:2` is twice the tempo's note length, `-:1` is a rest;
- `droid <mood> <seconds> [#seed]`: an original droid-style phrase (sweeps, warbles and blips) made
  from a seed, so the same seed always gives the same sound. Moods: happy, sad, curious, alarm.

A sound is made in the writer's Sound tab like a move macro (`twinkle`: `C5 C5 G5 G5 A5 A5 G5:2
/normal`), played by its button or `♪twinkle`, and kept in the same `macros.json`. A sound is synthesized into one clip of
up to 10 s and sent over the call's audio, as today. Shipped songs are public-domain tunes only.

**Moves and sounds together.** `♪name` inside a move line or macro starts that sound at that point and
does not wait for it: `hello`: `♪droid-happy L30 R60 L30` wiggles while it chirps.

**How it is checked.**

- The simulator draws the robot's trail. A test renders each letter's trail and compares it with the
  letter's strokes (overlap after thickening both lines to 5 cm, at least 0.7). The same test runs
  for "PORT OS" at full and half size.
- The path compiler is tested on its own: the strokes of every letter give moves that end exactly at
  the next letter's start, within the robot's limits.
- On the robot (supervised, after R0): "P" and then "PORT OS" at half size, filmed from above by the
  owner or read off the Roborock app's cleaning map, which shows the path driven.
- Sounds: every note, glide and droid seed renders to the same samples every time (a checksum test),
  and a 10 s cap is enforced.

### 3.6 Stop, Go home, and the queue

- **STOP (Esc):** clears the queue, then sends `stop-session` at once, without waiting for the running
  move's reply. The robot halts and stays in remote control, so the next click drives again.
- **⌂ GO HOME:** clears the queue, then `stop-session`, `end-session`, `return-to-dock`. The status
  line shows the vacuum's state until it reports it is docked. The call can stay up, so the model sees
  the trip home. A click on any drive control while going home re-enters remote control (the robot
  abandons the trip).
- **The queue holds at most 6 s of driving,** counted in move seconds whatever made them. A line or
  macro that would go past it is refused whole and shown as "queue full". Exception: a macro played on
  its own (its button, or a line holding only `@name[*s]`) may run up to its own cap — 60 s, or 120 s for a word built from other macros — because the owner or model saved it on purpose; Stop still clears it.
- **The queue never outlives the model's attention:** if the model makes no action for 10 s while the
  robot drives a line (not a macro), the controller finishes the current move and drops the rest.
- **Idle:** the robot drops remote control after about 30 s without a move. The next move re-enters
  it on its own, and the `seqNum` keeps counting, so the controller needs no keep-alive.
- **Bounds come from the endpoint.** The simulator takes the same bounds and copies the robot's
  rules: a newer move takes over and Stop halts at once.

### 3.7 How it maps onto the library

| Piece | Crate | New or changed |
|---|---|---|
| Panel layout, macro row, text fields | `skydive-roborock::panel` | changed |
| Token → moves, splitting | `skydive-roborock::script` | changed; pure functions |
| Macros: save, record, load, store, nesting, scale | `skydive-roborock::macros` | new |
| The writer: text box, Moves and Sound tabs, path preview, piano roll | `skydive-roborock::panel::writer` | new |
| Letter font and path compiler (strokes → moves) | `skydive-roborock::font` | new; pure functions |
| Sending a line or macro as one `move-batch` when offered | `skydive-roborock::portos` | changed |
| Queue, Stop, Go home, idle drop | `skydive-roborock::controls` | changed |
| `Robot::stop`, `Robot::go_home`, a move that takes over a running one | `skydive-roborock::robot`, `portos.rs`, `skydive-sim` | changed |
| Note synth, glides, droid phrases | `skydive-roborock::sounds` | changed |

**Notes.** notes `C4`–`C7` with `#` and `b`, `-` for a rest, and a tempo suffix
`/slow` (400 ms), `/normal` (250 ms) or `/fast` (150 ms). At most 16 notes and 4 s. The synthesized
square-plus-sine timbre matches the droid sounds. It is our own small synth, not MIDI: MIDI would add
a parser and a dependency for what is a tone list.

No engine change: the facade already delivers clicks, keys and typed text to the host.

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

**(call)** This reuses the engine's existing disk store (`portos-skydive-session/src/edge/store/`), which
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
  opens no down lane (`portos-skydive-session/src/edge/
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

- **Over SSH (call, first; built in G1):** the owner already reaches the VM over SSH to drop in the
  tokens. `skydive-roborock join <vm>` on the desktop runs `ssh <vm> docker exec … skydive-roborock
  <run flags> answer`, and the two sides swap offer and answer over that SSH pipe. Media then flows
  through the relay. No backend work.
  - **`answer` is the run.** It is not a side channel into a run that is already going: `join`
    starts an attended run in an idle container (one started with `sleep` in place of the run, 7.3).
  - **The pipe stays open for the run's life.** The run ends when `join` leaves, through Ctrl-C,
    the window closing or the pipe closing.
  - **A dropped network also stops the run, through the run's own relay watch.** SSH keepalives
    end `join`'s side of SSH within about 15 s, but that alone does not reach the VM: its sshd may
    not notice for a long time. So the run watches the relay for packets from the owner. WebRTC's
    own checks flow every few seconds, so a silent owner does not trip it. The run stops when
    nothing has come for 10 s after connecting, or when media has not connected 30 s after it wrote
    its answer line. The robot then stops and remote control goes off, and its last line on the
    pipe names the reason, so `join` reports it even when the run ends first.
  - **The far run's lines and exit code come back over the pipe**, so `join` reports how it ended.
  - **Open:** joining a run that is already going, such as the unattended run of 7.3, would need a
    local IPC into that run (and a way to authorise it). It is not built.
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
  (a typed error with `data.reason = "PLATFORM_UNSUPPORTED"` and its own exit code). Everything else
  works.
  *Deviation (part 2, track E, controller ruling):* `skydive run --desktop` with the model is refused
  (`UNSUPPORTED` / `DESKTOP_POLICY_MISSING`, exit 2) until Permission and Activity (the policy
  `portos-computer-use` gives Wifedive) stand in front of the desktop input; the message points to
  Wifedive (`portos wifedive`) for policy-backed desktop control. `skydive run --desktop --no-agent`
  (one capture, no input) works on Windows. See open items (section 11).
- **`skydive-roborock` stays the robot's binary (call).** It is an example app with its own panel,
  and the container runs it. Folding it into `skydive` would make the generic CLI carry one robot's
  controls.
- **The facade drops `portos-windows-desktop` (call).** The Windows desktop parts move into
  `skydive-windows`, as the first design's step 4 planned. *As built (part 2, E1):* there is no direct
  Windows edge from the facade now; the dependency rule test (`crates/skydive/tests/dependency_rule.rs`)
  keeps an allowlist of four engine edges (transport → `portos-jsonrpc`, `skydive` → `portos-jsonrpc`,
  `portos-skydive-input` → `portos-windows-desktop`, `skydive` → `portos-skydive`). The allowlist
  reaches empty with the engine carve (library design section 12, steps 1, 3 and 4), a separate
  track.

### 6.2 What "works on Linux and macOS" means, and how we check it

| Level | Linux | macOS | Checked by |
|---|---|---|---|
| Workspace builds and tests pass | yes (CI Ubuntu; also WSL locally) | yes (CI macOS, when green) | CI matrix |
| `skydive-roborock` sim run, scripted, no model | in CI (also checked in WSL) | in CI | a CI step: `--robot sim --no-agent --seconds 10` |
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

A container runs in one of two modes:

- **Unattended (below):** the container is the run. A restart policy and the exit codes decide what
  happens when it stops. No one watches it live.
- **Attended, through `join` (5.4):** the container is idle (`--entrypoint sleep … infinity`, the
  same mounts and limits). `skydive-roborock join <vm>` starts the run in it with `docker exec`.
  The run lives as long as the SSH session and ends when `join` leaves or the connection is lost
  (5.4). Its exit code goes back to `join`, not to a restart policy.

Joining an unattended run that is already going is open: it needs a local IPC into the run (5.4).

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
| 6 | Supervised robot run: one move line, one macro, Stop mid-move, Go home. The owner watches. | yes | the owner confirms the motion; the robot docks; the session is saved |
| 7 | Supervised agent run, 2 minutes, a named session; a second run continues it | yes | the run log shows both runs; the second run knows the first's tasks |

Rungs 6 and 7 need the owner's go-ahead each time, as today.

## 8. Milestones and how each is checked

Each milestone ends with something the owner can see working. Robot runs need the owner's go-ahead
each time, as today.

| # | Milestone | Done when |
|---|---|---|
| **R0** | **Robot facts** (supervised, about 10 min, a script, no model) | the questions below have measured answers |
| **R1** | **Move line, Stop, Go home** in the simulator, then on the robot | the move line drives the robot; Stop halts mid-move; Go home docks |
| **R2** | **Macros**: save, record, play, stored per session; letters, words and songs (3.5); `move-batch` once Port OS has it | a macro saved in one run plays in the next; the robot drives "P", then "PORT OS" at half size |
| **R3** | **Saved sessions**: `--session`, `sessions`, run log | a second run continues the first's tasks and notes |
| **R4** | **The agent hears**: audio input in the facade, mixer, robot mic and owner mic; `--view` | the agent answers something said on the owner's mic while driving |
| **R5** | **One CLI on every OS**: `skydive-cli`, `skydive-windows`, audio lanes on Linux | CI builds and smoke-runs it on Windows, Linux and macOS |
| **R6** | **Azure VM**: tokens injected, `check`, JSON logs, the validation ladder (7.4) | a supervised robot run driven from the VM |
| **R7** | **The owner and the VM over WebRTC** through the relay, offer and answer over SSH | the owner talks to the agent and watches its picture from their desktop |

Order: R0 first (its answers set Port OS's step and the simulator's rules). Then R1 and R3 side by
side (different files). R2 follows R1 and R3. Then R4 → R5 → R6 → R7. CI on main is made reliable
along the way (the two flaky tests in section 2), and a simulator smoke step and the image build
join CI in R5.

### 8.1 R0: what the robot is asked, and how it is measured

The robot reports no position, so **the camera is the measuring tool.** The difference between
consecutive pictures says when the robot starts and stops moving. Comparing a picture with one taken
before a move says whether it came back to the same place and heading. Each check is a short scripted
run that records the camera, the messages and their times.

| Question | Script | Measured |
|---|---|---|
| How fast does a move start? | one 1 s move from standing | time from send to the first changed picture |
| Does Stop halt mid-move? | a 3 s move, `stop-session` after 1 s | time from Stop to the last changed picture |
| Does a newer move take over? | a 3 s forward, then a turn after 1 s | the turn starts within about one move's start time |
| How short a move holds up? | the same 0.1 m forward as 500, 250 and 100 ms moves (on a test route) | distance (tape mark in view) and whether it moves at all |
| How accurate is a turn? | `L360`, and `L90` ×4 | the last picture against the first |
| How accurate is a path? | a 0.6 m square | the last picture against the first; offset from a tape mark |
| Do chained moves run smooth? | `F0.6 F0.6 F0.6` with the 150 ms lead | no still pictures between moves |
| Does idle re-entry work? | a move, 35 s still, a move | the second move runs without `start-session` |
| Does Go home work? | Go home from a metre off the dock | the vacuum reports docked |

The results go into the robot's notes in the guide, and set Port OS's `durationIncrement` and the
simulator's start delay and turn error.

### 8.2 Tests that prove each piece correct

**Without a robot (every push, in CI):**

- **Token → moves:** every row of the 3.3 table as an exact test, on today's whole-second route and on
  a finer one. Splitting at 5 s. Refusing a bad token, and a whole line with it. Rounding never
  exceeds the limits.
- **Macros:** save, record, play, delete; reading back `macros.json` gives the same moves; `@name`
  inside a line; the 12-button and 60 s limits; nothing written without `--session` or `--macros`.
- **Writer:** the path preview of every letter in the font matches its strokes; a bad token is named;
  Save asks before replacing; the piano roll of a note line shows each note's pitch and length.
- **Controller against a fake Port OS:** the exact messages and their order for a chain, a macro,
  Stop (sent at once, while a move is still running, and the queue is empty afterwards) and Go home
  (`stop-session`, `end-session`, `return-to-dock`). The `seqNum` keeps counting across idle
  re-entry. The 6 s queue cap and the 10 s idle drop.
- **Simulator with the robot's rules** (a newer move takes over, Stop halts at once, R0's measured
  start delay): the square comes back within 5 cm and 3°; an S made of `AL0.5 AR0.5` ends where the
  arcs say; Stop mid-move halts within one simulator step; a recorded macro replays to the same pose.

**With the real model, in the simulator (before each robot milestone):**

- "Drive to the red box", "make a square and stop where you started", "back out of the corner":
  success, time and moves per task, against a baseline from the previous milestone.
- Memory: run 1 is told to save a macro called `peek`; run 2, same session, is told only "peek",
  and passes if it plays the macro.
- Making macros: told "write the letter A and save it", the model opens the writer, previews, fixes
  and saves; it passes if the simulator's trail of `@A` reads as an A (the trail test in 3.5). The
  same with "make a happy three-note jingle" (it passes if the saved sound is 3 notes going up).

**On the robot (supervised):** R0's checks again after each milestone that touches moving, so a
change that makes driving worse shows up as a number.

## 9. Decisions from the owner (2026-12-20)

1. ChatGPT on the VM: a short-lived access token per run, never refreshed (7.2).
2. Video from our side: the viewer of the agent's picture, which already holds the robot's feed. No
   picture-in-picture (5.3).
3. The model has no voice: audio goes only toward the model (5.2).
4. Port OS on the VM: an access token with temporary permission, never refreshed (7.2).
5. Cloud: Azure.
6. The owner's link to the VM: one WebRTC session through the relay. The offer and answer go over SSH
   first (5.4).

7. Finer moves: Port OS extends the Roborock route to shorter durations; R0 picks the step (3.1).
8. Stop clears the queue and halts the running move (`stop-session` does halt at once). A Go home
   button docks the robot (3.6).
9. Macros: named, saved moves the robot remembers per session (3.4).
10. Batches: Port OS gains `remote-control/move-batch`; letters, words and songs persist as macros (3.5).

Still open: a Port OS token limited to one robot (backend).

## 10. Left to the builder

- Exact layout pixels, macro button styling, the Rec indicator.
- Arc splitting when a piece is shorter than one second (lower the speed, not the duration).
- The note synth's timbre and envelope.
- Mixer block size and limiter curve.
- The JSON log field names.
- `check`'s timeouts and output format.

## 11. Open items

- **Desktop control with the model in `skydive`.** `skydive run --desktop` without `--no-agent` is
  refused (`DESKTOP_POLICY_MISSING`) until Permission and Activity from `portos-computer-use` are put
  in front of the desktop input (library design step 1 puts `Permission` in front of
  `portos-computer-use`). Then lift the refusal, keep held-input release on drop, and add a test that
  a denied action sends no input.
- **The engine carve** (library design section 12, steps 1, 3 and 4) empties the dependency rule's
  allowlist (6.1); each entry in `crates/skydive/tests/dependency_rule.rs` names the step that removes it.
- **`skydive check`** does not check the ChatGPT sign-in (present, not expired) or STUN reachability yet.
- **The container image build** joins CI as a job on pushes to main; it has not run yet.
