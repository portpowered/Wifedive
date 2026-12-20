# Skydive as a library

The `skydive` crate lets a program of yours give the model a screen and a pair of hands. You draw
pictures into a **surface**; the model watches them and acts through an **input sink** you write.
Nothing is written to disk unless you give the call a [store](#saved-stores), and nothing is sent
anywhere but the model's server.

```rust
use skydive::{Config, Frame, Size, Stop};

let (surface, frames) = skydive::surface(Size::new(1280, 720));
// Draw on your own thread, as often as you like: the newest picture wins.
frames.push(Frame::Rgba { width: 1280, height: 720, stride: 1280 * 4, pixels: &pixels });

let config = Config::builder()
    .surface(surface)
    .input(MyGame::new())                 // implements skydive::InputSink
    .instructions("Walk to the red door.")
    .build()?;
let report = skydive::run(&Stop::new(), config)?; // or skydive::start(config) for a Call handle
```

## The surface

- Each side must be even and between 64 and 4096 pixels.
- `push`, `push_at(frame, captured)` and `push_seen(frame, captured, seen)` all replace the waiting
  picture. A picture of another size is scaled into the surface's. One older than a picture
  already pushed is dropped.
- `seen` is your own input sequence number: the last input whose effect the picture shows.
  `Frames::sent_seen()` says which of those the model has been sent.
- `Frames::wanted()` is true while a call takes pictures, so you can stop drawing between calls.
- Pictures are encoded with OpenH264 at 30 frames a second, with no B-frames and one frame in flight.
- The model gets the surface fitted to a picture budget of about 768 blocks of 32×32 pixels,
  with the aspect kept: `skydive::fitted(size)` gives the size it is sent at, and
  `Surface::picture_size()` gives the same. A 1280×720 surface goes out as 1024×576, so draw
  text large enough to read at that size, or pick a size `fitted` keeps (1024×576 or smaller).
  Input still arrives in surface pixels.
- `ConfigBuilder::on_sent(|unit, keyframe| ..)` gets each H.264 access unit the model is sent,
  for recording. Nothing is written to disk unless you write it.

## The input sink

`InputSink` has five methods: `pointer(x, y)` in surface pixels, `button`, `wheel`, `key` (a
portable `Key` holding a virtual-key code) and `text`. Return an `InputError` to refuse a step;
the model is told that the step failed.

## What the model hears

The model can hear samples you push; it has no voice, so nothing comes back down.

```rust
let (mic, samples) = skydive::audio_in(16_000);   // your rate, mono
let config = Config::builder().surface(surface).input(MyGame::new()).audio_in(samples).build()?;
// On your own thread, as the audio comes:
mic.push(&block);                                   // &[i16], about 20 ms at a time
```

- Samples are resampled to 48 kHz and sent as Opus, 20 ms a packet, on Windows, macOS and Linux
  (no sound device is needed, so this works in a container). Elsewhere the call has no audio.
- Push at the audio's own pace, a block as its time goes by, not in a loop as fast as you can.
- Nothing pushed means nothing sent: the server would take silence for a quiet user. A pause
  (nothing for more than 60 ms) is kept as time, so what comes after it is placed when it was
  captured. A backlog after a stall (in one push or in pieces) counts as audio, not as a pause.
  To tell the two apart, the first 60 ms after a pause go up that much late.
- At most one second waits to be sent; past that the oldest samples go (`AudioIn::dropped`
  counts them). What is pushed before the call connects is dropped.
- Without `audio_in` the model hears nothing. No audio is kept or logged.
- On Windows, `skydive::microphone(|block| ...)` opens the default microphone (the communications
  category, with Windows' echo cancellation) and hands you 48 kHz mono blocks of 20 ms from a
  thread of its own, to mix with your other sources before `push`. Dropping it closes the
  microphone.

## Calls

- `skydive::start(config)` connects the call and waits until it is open. It sends the
  instructions as the first message and returns a `Call`.
- `Call::say` sends more text. `Call::status` and `Call::poll_events` show what the call is doing
  (open, thinking, actions run). `Call::end` closes the call gracefully and returns a `Report`.
- `skydive::run(&stop, config)` does all of this and returns when the server ends the call or
  `stop.stop()` is called.
- `Status::timing` splits the reaction time (picture to input landed) into the model's part,
  the network round trip (`network_ms`, from the ICE round trip), the model's own estimated
  part (`model_ms`, agent minus network) and ours (`action_ms`).
- Errors have a kind: `InvalidConfig`, `NotSignedIn`, `Unavailable` (safe to retry),
  `OutcomeUnknown` (the offer may have reached the server), `Transport`, `Ended`, `StoreInUse`,
  `StoreUnwritable` or `Internal`.

## Saved stores

By default a call keeps the agent's tasks, notes and conversation in memory, and they are gone
when it ends. To keep them between calls, give the call a store:

```rust
let mut store = skydive::Store::on(Path::new("sessions/kitchen-tour"))?; // dir/store/state.json
println!("{:?}", store.summary()); // tasks_open, tasks_done, notes, items, last_saved
// store.fresh_start()?;           // keep the tasks and notes, forget the conversation
let config = Config::builder().surface(surface).input(game).store(store).build()?;
```

- `Store::on(dir)` opens the engine's own disk store in `dir/store` (`state.json`, its append log
  `state.log`, at most 64 MiB) and takes its lock, `state.lock`. While one run holds it, a second
  `Store::on` on the same folder fails with `StoreInUse` ("in use by another run"). A folder that
  cannot be made or written fails with `StoreUnwritable`. Both happen before any call starts.
- The call continues what the store holds and saves what the agent writes. The lock passes to
  the call, without being let go in between, and is let go when the call ends.
- `skydive::store::list(dir)` lists every session folder under `dir` with its summary, and
  `skydive::store::contents(dir)` gives one folder's tasks and note titles. Neither takes a lock.
- Only the agent writes tasks and history into a store. The server checks an offered state
  against the states its own updates produced, so it refuses a store that was edited. To steer a
  session, use the instructions.
- When the server refuses the saved conversation, the call starts again without it, keeping the
  tasks and notes; `Call::notice()` is then `StoreNotice::HistoryDropped`. If it refuses that too,
  the call starts fresh, the old file is kept aside as `state.json.refused-<n>`, and the notice is
  `StartedFresh`. A store that cannot be read is kept aside as `state.json.unreadable-<n>`, and the
  notice is `Unreadable`; `Store::notice()` says so before any call. The server refuses with a
  `protocol_error` close soon after the history frames went out (the engine's own rule,
  `portos_skydive::worker::RefusalWatch`); any other close keeps the saved conversation. If the
  store cannot be changed after a refusal, `start` fails with `StoreUnwritable`. A call started
  again keeps the same input sink and the same `AudioIn`: what the host pushes reaches the new
  attempt.

## Sign-in

By default a call uses Codex's sign-in (`$CODEX_HOME/auth.json` or `~/.codex/auth.json`).
`Credentials::CodexFile(path)` names the file. Real credentials only ever go to
`https://chatgpt.com`.

## Example: a robot panel

`crates/skydive-roborock` is a full host: a simulated robot whose camera arrives over local
WebRTC, a panel with move and sound buttons, a per-action timeline and optional recording.

The panel shows the camera, two columns of buttons (Forward, Back, Turn left, Turn right, Turn
around, STOP, GO HOME and the sounds), and under the camera two text lines:

- **MOVE** takes a move line: click it, type, press Enter (or Go). `F0.6` forward 0.6 m, `B0.3`
  back, `L45`/`R90` turn in degrees, `AL0.5`/`AR0.5` a quarter circle of that radius, `M0.2,0,0.5`
  one raw robot move (m/s, rad/s, s), `W2` wait 2 s, `♪happy` a sound. Each token becomes the
  shortest moves within the robot's limits that land exactly. At most 12 tokens and 6 s queued; a
  bad token, or one that would queue more, refuses the whole line and the status line names it
  (`token 1 "X1": ...`). A refused line stays in the field to be fixed.
- **NOTES** plays a note line: `C4` to `C7` with `#` or `b`, `-` for a rest, `/slow`, `/normal` or
  `/fast`. At most 16 notes and 4 s.
- **STOP** (or Esc, always) clears the queue and halts the robot at once. **GO HOME** clears the
  queue and sends the robot to its dock; the next move enters remote control again.
- A line's moves go out 150 ms before the one running ends, so the robot does not stop between
  them. If the model does nothing for 10 s, the current move finishes and the rest of the line is
  dropped.

A `--script` for `--no-agent` has one step a line: `click <button>`, `hold <button> <ms>`,
`wait <ms>`, `line <tokens>`, `stop` and `home`.

```sh
skydive-roborock --robot sim --no-agent                      # a scripted demo, no model
skydive-roborock --robot sim --instructions "explore the room" --record ./run
skydive-roborock --robot sim --view                          # watch the panel the model sees
```

`--view` opens a window on this computer with exactly the panel the model gets, the camera feed
included, as it is handed to the call, and the call's status (actions, reaction time) in its
title. It is read-only: clicks and keys in it do nothing, except Space with `--owner-mic hold`.
Closing it closes only the window; the run goes on. Where no window can open (a container), the
run says so and goes on without it. With `--owner-mic hold`, push-to-talk ends with the window:
the run says so, and the model no longer hears you. `App::on_frame` is the tap it uses.

`--record DIR` writes `timeline.jsonl`, `camera.h264`, `camera-audio.jsonl` and `sent.h264`
(what the model saw), all on one clock. Without it, and without `--session`, nothing is written.

### Saved sessions

A **session** is one named, saved agent: its tasks, its notes and the conversation so far. A
**run** is one invocation. `--session` is the opt-in to save. Without it nothing is read or
written.

```sh
skydive-roborock --robot sim --session kitchen-tour            # start, or continue, a session
  ✓ continuing "kitchen-tour": 3 runs, last 2026-12-20 09:14 UTC, 2 open tasks
skydive-roborock --robot sim --session hallway --new           # a new one; refused if the name exists
skydive-roborock --robot sim --new                             # a new one named run-YYYYMMDD-HHMM (UTC)
skydive-roborock --robot sim --session kitchen-tour --fresh    # keep tasks and notes, forget the conversation
skydive-roborock sessions                                      # list: runs, last run, tasks, notes, items
skydive-roborock sessions show kitchen-tour                    # tasks, notes and the run log
skydive-roborock sessions rm kitchen-tour                      # asks first; --yes does not
```

- **Names** are 1 to 40 lower-case letters, digits and `-`, unique within the store.
- **Where:** `%LOCALAPPDATA%\Skydive\sessions` on Windows, `~/.local/share/skydive/sessions` on
  Linux, `~/Library/Application Support/Skydive/sessions` on macOS. `--store DIR` or
  `SKYDIVE_STORE` puts sessions elsewhere (as the container does). Neither writes anything
  without `--session`.
- **One run at a time:** the engine's `state.lock` holds a session while a run has it. A second
  run on the same session, or a store that cannot be written, is refused before the robot starts
  ("in use by another run").
- **On disk:** `<store>/<name>/store/` is the engine's (`state.json`, `state.log`, `state.lock`; see
  [Saved stores](#saved-stores)). `session.json` (`name`, `created`, `runs`, `format`) and
  `runs.jsonl` (one line a run: `start`, `seconds`, `end_reason`, `moves`, `reaction_ms` and the
  `recording` path) are the CLI's. `moves` counts the moves the robot answered. A recording stays
  where `--record` put it; the run log only notes its path. A new session whose run never got the
  robot started is not kept, so `--new` with the same name works next time.
- **Steering:** only the agent writes tasks and history into a session, and the server refuses
  an edited one. Seed a session with `--instructions`.
- When the server refuses the saved conversation, the run says "the saved conversation was
  dropped; tasks and notes kept" and goes on without it. A session that cannot be read is kept
  aside and the run says so at the start, with or without `--no-agent`.

### The real robot through Port OS

`--robot portos` drives the owner's Roborock through Port OS Cloud with this computer's Port OS
link (`portos cloud link`). The same panel, controls and timeline run; only the robot changes.

```sh
skydive-roborock --robot portos --endpoint <endpoint-id>                 # Port OS picks the route
skydive-roborock --robot portos --endpoint <endpoint-id> --route <route-id> --record ./run
```

- **Start:** `remote-control/start-session`, then the camera session
  (`rtc-session/initiate-session-with-offer`; the offer carries the public address STUN reports,
  because the robot's side has no trickle ICE), the first picture, then the call.
- **Moves:** a `move` is answered once the robot accepts it, and a newer move takes over the one
  running. A button step is held for its length, so a hold drives without stopping; a move line's
  moves are chained the same way, or sent as `move-batch` when the route reports its batch limits
  (`maxBatchMoves`, `maxBatchDuration`). A longer line goes as several batches, each sent 150 ms
  before the last one's planned end: a batch answers only after it has run, and STOP never waits
  for it. A batch refused for lack of time (`remote_control_out_of_time`) shows as out of time;
  nothing moved. `seqNum` keeps counting for the robot's whole life. The robot's refusals show on the panel's status line
  (a move that was not carried out, a value out of range, remote control not active). A move
  whose reply is lost is reported as outcome unknown and is never sent again by itself.
- **STOP** sends `stop-session` at once, without waiting for a move's reply; remote control stays
  on. **GO HOME** sends `stop-session`, `end-session` and `robotic-vacuum-cleaner/return-to-dock`,
  each even if one before it failed. Both go out from their own thread, so the panel never waits
  on the network, and no new move is sent until they are answered. A held button's step ends on
  STOP. A move that was out when STOP or GO HOME came gets the same halt again, unless a newer
  move went out since.
- A move token that would drive longer than a minute (`F1e9`) is refused before it is fitted.
- **Sounds:** over the camera session when the robot takes its audio, otherwise as a WAV through
  `media-player/play-audio`. One sound at a time. The robot's microphone is shut while it plays.
- **What the model hears:** the robot's microphone (shut while the robot plays a sound) and this
  computer's microphone, mixed (see [Hearing](#hearing)).
- **Ending a run** (Ctrl-C, `SIGTERM` or `--seconds`): the call ends, no new move is sent (a running move
  finishes), `end-session`, then `disconnect-session`. The robot stays where it stopped.
- **IDs:** `--endpoint` and `--route` take the short IDs Port OS shows (`me/ep/...`, `me/r/...`),
  a bare UUID, or the full `port1/principals/...` ID. Short ones are the linked account's.
- **PIN:** usually not needed. A PIN saved on the robot's endpoint in Port OS (its
  `authorization-requirements` status is `CONFIGURED`) is applied by Port OS. Only when none is
  saved and the camera asks for one, set `SKYDIVE_ROBOROCK_PIN` (or `--pin`).
- **Bounds:** read from the endpoint's remote-control configuration; the defaults otherwise.

### Hearing

The model hears one mixed stream: each source has its own queue, gain and mute, and every 20 ms
one block of each is summed, through a soft limiter (unchanged up to 3/4 of full scale, then bent
smoothly towards it, never past), into the call's `audio_in`. When no source has anything, nothing
is sent.

```sh
skydive-roborock --robot portos --endpoint <id>                          # robot and owner (the default)
skydive-roborock --robot portos --endpoint <id> --hear robot             # the robot's microphone only
skydive-roborock --robot sim --hear owner,ours                           # this computer's microphone and our sounds
skydive-roborock --robot portos --endpoint <id> --robot-mic-gate 4000    # only robot sound over the motors' level
```

- `--hear robot,owner,ours` names the sources (default `robot,owner`): `robot` is the robot's
  microphone (`--robot portos`; the simulator has none), `owner` this computer's microphone,
  `ours` the sounds and note lines we play, as we play them.
- `--owner-mic on|hold|off`: this computer's default microphone, with Windows' echo
  cancellation. `on` (the default on Windows) always; `hold` only while Space is held in the
  `--view` window (no feedback while you hear the robot; needs `--view`); `off` (the default
  elsewhere and with `--test-server`) does not open it. Only Windows can open it for now; `hold`
  without `--view`, and `on` or `hold` elsewhere, are refused before the robot starts.
- The microphone opens just before the call starts, and the run tells you on stderr: `this
  computer's microphone is on: the model hears it (--owner-mic off to stop)`. When it is lost
  (unplugged, access denied), missing or stopped, and when it is back, stderr says so too.
- `--robot-mic-gate <level>` (1 to 32767, off by default): a block of the robot's microphone
  reaches the model only when its peak is at least `level`, and for 200 ms after; otherwise it is
  silent. Motor noise was about 4000 in the 2026-12-20 recording. The microphone is still shut
  while the robot plays a sound.
- A live source keeps at most 100 ms queued; past that the oldest samples go. Less than a 20 ms
  block waits for the rest rather than being filled with silence mid-stream. The run's timeline
  gets an `audio` row at the end: blocks mixed and, per source, samples pushed, dropped and gated.
- `--no-agent` has no call, so nothing is mixed and no microphone is opened. No audio is written
  unless `--record` asks for the robot's microphone (`camera-audio.jsonl`).

The library pieces are `skydive_roborock::portos`: `PortOsRig` (start and stop in that order),
`PortOsRobot`, `PortOsCamera` and `PortOsSpeaker` over a `Messenger` (one message and its reply;
`EndpointMessenger` is the real one). `docker/skydive-roborock` builds a container that runs it
with the link and Codex's `auth.json` mounted.
