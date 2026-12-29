# Skydive as a library

This guide is for Rust. To write a client in another language, see [the Skydive protocol](skydive-protocol.md).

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

Use `.effort(skydive::Effort::High)` to request more reasoning time.
The standalone CLI accepts `--effort`, `--thinking` and `--reasoning-effort`.
Run `wifedive check --json` for a local report of compiled capabilities.

## The surface

- Each side must be even and between 64 and 4096 pixels.
- `push`, `push_at(frame, captured)` and `push_seen(frame, captured, seen)` all replace the waiting
  picture. A picture of another size is scaled into the surface's. One older than a picture
  already pushed is dropped.
- `seen` is your own input sequence number: the last input whose effect the picture shows.
  `Frames::sent_seen()` says which of those the model has been sent.
- `Frames::wanted()` is true while a call takes pictures, so you can stop drawing between calls.
- Pictures are encoded with OpenH264 at 30 frames a second, with no B-frames and one frame in flight.
  A picture whose `seen` is newer than any the model has been sent does not wait for its slot:
  the next frame goes out as soon as it is pushed (at most one slot early), which takes about
  17 ms off the model's reaction. Push the first picture after each input with its `seen`.
  An early frame carries the RTP time it leaves at, not its slot's later one.
- Where a click's time goes, from the saved session's server timestamps: after the server sends
  a command it starts its next step a fixed ~140 ms later, wherever the client is, and takes
  another ~170 ms to the next command. Moving the client next to the media server (2 ms away)
  did not shorten that, nor did a smaller picture (256×256 to 1024×576), zero playout delay,
  redialling a slow call or more frames a second (15, 30 and 60 fps gave 176, 160 and 169 ms to
  the next step: a fixed wait, not a frame count). A call's speed is set when it is dialled
  (275–390 ms medians at night), and the server is slower in the day (about 200 ms to its next
  step at 1 pm).
- The model gets the surface fitted to a picture budget of about 768 blocks of 32×32 pixels,
  with the aspect kept: `skydive::fitted(size)` gives the size it is sent at, and
  `Surface::picture_size()` gives the same. A 1280×720 surface goes out as 1024×576, so draw
  text large enough to read at that size, or pick a size `fitted` keeps (1024×576 or smaller).
  Input still arrives in surface pixels.
- `ConfigBuilder::effort(Effort::Low)` asks for that reasoning effort in place of the recorded
  app's `Xhigh`. In single click-race runs, low reacted 50–60 ms faster than `Xhigh`, with no more misses.
- `ConfigBuilder::frame_rate(60)` sends the pictures at that many frames a second, 5 to 120, in
  place of 30. The encoder's bit rate scales with it, so each frame keeps the same bits.
- `Status::stages` has every stage the engine timed (count, p50, p90, p99, maximum), for a
  latency report such as `wifedive run --race --report`.
- `ConfigBuilder::on_sent(|unit, keyframe| ..)` gets each H.264 access unit the model is sent,
  for recording. Nothing is written to disk unless you write it.
- `ConfigBuilder::on_label(|text| ..)` gets the text of each label the model draws on the picture
  (its `text1` ink), once it is finished. Labels are shown nowhere else, so a host can read them
  out. One placed outside the picture is not told. It runs on a drawing thread: return quickly.

## The input sink

`InputSink` has five methods: `pointer(x, y)` in surface pixels, `button`, `wheel`, `key` (a
portable `Key` holding a virtual-key code) and `text`. Return an `InputError` to refuse a step;
the model is told that the step failed.

## The desktop (Windows)

The facade builds on Windows, Linux and macOS. Off Windows it does not build the Windows desktop
crate at all; on Windows it still reaches it through the engine until the engine is carved out. The desktop is an add-on, `skydive-windows`: a surface showing the whole screen (every monitor, scaled to fit the
size you ask for) and an input sink that drives the real mouse and keyboard. Pull it in for
Windows only, in your `Cargo.toml`:

```text
[target.'cfg(windows)'.dependencies]
skydive-windows = { path = "../skydive-windows" }
```

```rust
let desktop = skydive_windows::desktop(Size::new(1920, 1080))?;   // fails when the screen cannot be captured
let config = Config::builder().surface(desktop.surface).input(desktop.input).build()?;
let report = skydive::run(&Stop::new(), config)?;
drop(desktop.capture);                                             // stops capturing
```

- The screen is captured about 10 times a second while a call takes pictures.
- The model can click and type anywhere on the screen. There is no policy layer here: close what
  you do not want it to see or use. Keys and buttons it still holds are let go when the sink is
  dropped.

## The desktop (macOS)

`skydive-macos` captures one display with ScreenCaptureKit. It is capture only: there is no input
sink yet, so give the config your own. It is built and checked, but not yet run on a Mac. Pull it in
for macOS only:

```text
[target.'cfg(target_os = "macos")'.dependencies]
skydive-macos = { path = "../skydive-macos" }
```

```rust
let desktop = skydive_macos::desktop(Size::new(1920, 1080))?;     // the main display
let config = Config::builder().surface(desktop.surface).input(my_input).build()?;
```

- Capture needs Screen Recording. Each call checks for it first and does not prompt. Without it,
  the call fails with `CaptureError::NotGranted`, which names the app and the System Settings pane.
  Call `skydive_macos::request_screen_recording()` only when the person asks to share the screen.
- `desktop_on(&display, max)` captures one of `skydive_macos::displays()`. This process's own
  windows are left out of the pictures.
- The display is captured at most 10 times a second, and not at all while nothing changes.
  `Capture::stopped()` says why the system ended the stream, for example a revoked grant.

## The desktop (Linux, X11)

`skydive-linux` is the Linux twin of `skydive-windows`: a surface showing the X11 screen (the
root window, every monitor, scaled to fit the size you ask for), and, if you opt in, an input sink
that drives the real mouse and keyboard through XTEST. It works with an Xorg desktop, with Xwayland
in a Wayland session that sets `DISPLAY`, and with Xvfb. **Wayland is not supported yet**: in a pure
Wayland session `desktop` fails with `io::ErrorKind::Unsupported` ("desktop capture on Wayland is
not supported yet; run under Xorg/Xwayland or set DISPLAY"). Capture through the desktop portal and
PipeWire comes next.

```text
[target.'cfg(target_os = "linux")'.dependencies]
skydive-linux = { path = "../skydive-linux" }                         # capture only
skydive-linux = { path = "../skydive-linux", features = ["input"] }   # and live input
```

```rust
let stop = Stop::new();
let desktop = skydive_linux::desktop(Size::new(1920, 1080))?;     // fails without an X11 display
let input = desktop.input(stop.clone())?;                          // feature `input` only
let config = Config::builder().surface(desktop.surface).input(input).build()?;
let report = skydive::run(&stop, config)?;
drop(desktop.capture);                                             // stops capturing
```

- The screen is captured about 10 times a second while a call takes pictures. With MIT-SHM (a
  local X server) each picture lands in one shared buffer, reused for every picture; otherwise it
  is a plain `GetImage` reply. `skydive_linux::Screen` captures one picture on demand, if you want
  your own pace.
- Live input is opt-in twice: the `input` feature at build time and `Desktop::input` at run time,
  which takes a stop control. Once it is stopped every input is refused and what the model still
  holds is let go (also when the sink is dropped). There is no policy layer here either.
- Keys map from the portable `Key` (virtual-key codes) to X keysyms and then to this keyboard's
  keycodes. Text types each character on its key (with Shift where needed); a character no key
  gives is typed on a spare keycode, borrowed for the moment.
- The `wifedive` command line builds this add-on without `input`: `run --desktop --no-agent` only
  captures.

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
  microphone. The device is the `skydive-sound` package's, which the facade pulls in on Windows
  only.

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
  `protocol_error` close after the history frames went out, within 5 s of the call opening (the
  engine's own rule, `portos_skydive_session::session::RefusalWatch`); any other close keeps the saved
  conversation. `start` waits only briefly for a refusal; one that comes after it returned (the
  live server has taken about 3 s) makes the call again the same way on the next
  `Call::status`, `poll_events` or `is_finished`, says the instructions again, and changes
  `Call::notice()`. The action counts then start again from the new attempt. If the store cannot
  be changed after a refusal, `start` fails with `StoreUnwritable` (after `start`, the call ends). A call started
  again keeps the same input sink and the same `AudioIn`: what the host pushes reaches the new
  attempt.

## Sign-in

By default a call uses Codex's sign-in (`$CODEX_HOME/auth.json` or `~/.codex/auth.json`).
`Credentials::CodexFile(path)` names the file. Real credentials only ever go to
`https://chatgpt.com`.

## Example: a robot panel

`crates/skydive-roborock` is a full host: a simulated robot whose camera arrives over local
WebRTC, a panel with move buttons and macros, a per-action timeline and optional recording.

The panel shows the camera; on the right the drive buttons (Forward, Back, Turn left, Turn
right, Turn around, STOP, GO HOME; a pan-tilt camera has Tilt up and Tilt down in place of Forward
and Back, and no GO HOME) and the macro row; under the camera two text lines:

- **MOVE** takes a move line: click it, type, press Enter (or Go). `F0.6` forward 0.6 m, `B0.3`
  back, `L45`/`R90` turn in degrees, `AL0.5`/`AR0.5` a quarter circle of that radius, `M0.2,0,0.5`
  one raw robot move (m/s, rad/s, s), `W2` wait 2 s, `♪happy` a sound, `U20`/`D20` tilt up or
  down in degrees (a pan-tilt camera only: a robot refuses it). Each token becomes the
  shortest moves within the robot's limits that land exactly. At most 12 tokens and 6 s queued; a
  bad token, or one that would queue more, refuses the whole line and the status line names it
  (`token 1 "X1": ...`). A pan-tilt camera's line may take 60 s: it drives nowhere. A refused line stays in the field to be fixed, and is a `refused` row on
  the timeline (a warning too when a `--script` wrote it). The real robot rounds each move up to
  its step (50 ms on the owner's since December 2026; it was 1 s), so a line of short moves fills the 6 s sooner. A line that is a single
  `@name` (or `@name*0.5`) is a macro played on its own and may queue up to the macro's own cap
  (below); `F0.3 @P` is a line and keeps the 6 s cap.
- **NOTES** plays a note line: `C4` to `C7` with `#` or `b`, `-` for a rest, a glide `C5~G6`, a
  length `C5:2` (twice the tempo's note) or `-:1`, and `/slow` (400 ms a note), `/normal` (250 ms)
  or `/fast` (150 ms). At most 16 notes and 4 s. Or a droid phrase on its own,
  `droid <happy|sad|curious|alarm> <seconds> [#seed]`, up to 10 s: the same seed always gives the
  same sound. A saved sound macro may hold up to 64 notes and 10 s.
- **Macros** are saved move lines and sounds, one button each on the macro row, eight a page
  (`<` and `>` with "page 1 of 3 · 21 macros" between them). Filters: All, Moves, Sounds,
  Letters. Pinned macros come first (`*`), in the order pinned, then the saved ones A to Z,
  then the built-in ones A to Z; `~` marks
  moves and `♪` a sound. Built in: the sounds happy, sad and alarm (pinned), curious and twinkle,
  the gestures below, and the
  letters A to Z, 0 to 9 and `gap` (each a continuous drive 0.6 m tall that ends at the next
  letter's start; shown only under Letters; generated into `assets/letters.json`). Click a macro
  to play it, or type `@name` (`@name*0.5` at half size) or `♪name` in the MOVE line. Keys 1 to 3
  play happy, sad and alarm.
- **Hold** repeats a macro: switch it on and click the macro, which then begins again every 2 s, or, when
  it takes longer, at the next beat after it is over. A second click lets it go: it finishes the pass it is in.
  Keeping a macro's button pressed repeats it too, until the button comes up. One macro is held at a time, and
  another takes over once the pass is over. A move line or another macro that is played ends the hold too, and
  begins when the pass it is in is over; STOP and the move buttons drop the rest of the pass. An error of the
  device's, the end of a camera's range, the end of the run and five minutes without a click or a key also end a
  hold. A command that
  may or may not have worked is not sent again. A macro that is missing, takes over 60 s or cannot be
  done by the device is refused with the reason. **ACTIVE**, below the macros (above the tabs of a droid, on each
  of them), shows what repeats; a click there ends it, and it then says how often it ran and why it ended.
- **Gestures** are built-in move macros that end where they began: `nod` and `shake` (pinned),
  `hello`, `excited`, `confused`, `look-around`, and `thinking` on a camera. A pan-tilt camera nods
  with its head (`U20 D20`); a vacuum has no head and drives 10 cm forward and back, twice. A macro
  already saved under one of these names, or in `--macros`, is kept and takes the gesture's place.
- **The writer** takes the place of MOVE and NOTES. New opens it on an empty draft; Edit, then a
  macro, opens that macro (a built-in or shared one opens as a copy to save under a new name);
  Rec records the steps, lines and macros played until Rec is clicked again, then opens them as
  a draft. New over a draft with unsaved changes asks first: click New again to drop it. Type the
  text (Enter is Preview) and a name; Preview draws the path top-down (start S, end E, the grid's
  size in the title), or the notes as a piano roll (the highest and lowest notes named, the length
  along the bottom), with a summary (`5 moves · 0.2 m · 2.0 s · ends at start`, or the bad token);
  Try on robot plays it without saving; Save keeps it (a name already taken, the open macro's own
  included, asks first: "replace P?", and Save again replaces it); Pin pins or unpins it; Delete,
  for a saved macro of the session, needs a second click and names any macro that played it. At
  most 200 macros, 8 pins, names of 16 letters, digits and `-`, 60 s of moves (120 s for one made
  of other macros, such as a word, at most 4 deep), 10 s of sound. Played from its button or a
  lone `@name`, a macro may queue its own cap: 60 s, or 120 s for one made of other macros.
- **Where macros live:** with `--session`, in `macros.json` in the session's folder, written on
  every change. `--macros FILE` also loads the owner's macros read only, shared by every session.
  Without either, macros last for the run only and nothing is written. A file that cannot be read
  is shown on the panel and left alone until the next save, which first copies it to
  `macros.json.bad` (or `.bad.1`, `.bad.2`... when an earlier copy is there). So does a readable
  file with entries that were skipped (a name `--macros` also has, a name twice, more than 200):
  nothing that was not loaded is lost.
- **STOP** (or Esc, always) clears the queue and halts the robot at once. **GO HOME** clears the
  queue and sends the robot to its dock; the next move enters remote control again.
- A line's moves go out 150 ms before the one running ends, so the robot does not stop between
  them. A move's end is planned from when it was sent, not from its reply, because Port OS
  answers a move anywhere from a quarter of a second to nearly its whole length after it went
  out. If the model does nothing for 10 s, the current move finishes and the rest of the line is
  dropped.
- A pan-tilt camera gets its next step when the last one has had time to finish: it answers while it
  still turns, and ignores a step that comes then. That is 1 s after a step was sent, and 0.9 s more for each
  further 15 degrees of a turn (`U20` 1 s, `L45` 2.8 s), and at least 0.8 s after the step was answered. A STOP
  does not end a larger turn: the next step waits for all of it. Its lines are never dropped for want of an action.

A `--script` for `--no-agent` has one step a line: `click <button>`, `hold <button> <ms>`,
`wait <ms>`, `line <tokens>`, `stop` and `home`.

```sh
skydive-roborock --robot sim --no-agent                      # a scripted demo, no model
skydive-roborock --robot sim --instructions "explore the room" --record ./run
skydive-roborock --robot sim --session kitchen-tour --macros shapes.json
skydive-roborock --robot sim --view                          # watch the panel the model sees
```

`--view` opens a window on this computer with exactly the panel the model gets, the camera feed
included, as it is handed to the call, and the call's status (actions, reaction time) in its
title. It is read-only: clicks and keys in it do nothing, except Space with `--owner-mic hold`.
Closing it closes only the window; the run goes on. Where no window can open (a container), the
run says so (a `view` warning) and goes on without it. With `--owner-mic hold`, push-to-talk ends with the window:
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

- **Shared:** the generic `wifedive` command line ([its guide](cli.md#the-wifedive-command-line)) uses
  the same sessions, through the library's `skydive::sessions`.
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
skydive-roborock --robot portos --endpoint <endpoint-id> --stationary    # the camera only: it never moves
skydive-roborock --robot portos --endpoint <ring-id> --stationary --camera-session shared   # a Ring camera
skydive-roborock --robot portos --endpoint <ring-id> --pan-tilt --camera-session shared     # a Ring that pans
```

- **Shared camera session** (`--camera-session shared`, or `camera_session = "shared"`): the offer
  asks for `sessionMode: SHARED`, and Port OS's relay answers in place of the camera's own peer.
  Use it for a camera whose peer Skydive cannot reach, such as a Ring (its DTLS certificate is RSA,
  and Skydive's DTLS takes ECDSA only). The session lasts while its message request is held: right
  after the answer, the run opens `GET /message-requests/{id}/hold` on its own thread and keeps it
  open until the camera closes. A dropped hold is opened again every second for up to 25 s (Port
  OS detaches the camera 30 s after its last hold). When Port OS ends the hold, the run logs the
  reason and the camera stops; the run then ends as it does when any camera is lost.
- **Pan-tilt camera** (`--pan-tilt`, or `pan_tilt = true`): the endpoint is a camera that turns,
  such as a Ring Stick Up Cam Pan-Tilt, not a robot. The run is camera only, as `--stationary`,
  but the panel's turns pan the camera by their angle (`L45` pans 45° left) through
  `camera/step-ptz` in the run's own RTC session, Tilt up, Tilt down, the up and down arrow keys
  (20° a press) and `U20`/`D20` on the move line tilt it, and STOP
  sends `camera/stop-ptz`. A turn or tilt button, or an arrow key, held for more than 150 ms turns
  the camera without a pause until it is let go: one `camera/move-ptz`, then `camera/stop-ptz`. If
  that stop is lost, the camera goes on to the end of its range. A
  camera that does not offer `move-ptz` and `stop-ptz` repeats turn steps instead, and tilts once. A step reports what the camera did: at the end of its range it moves
  less than asked, and the timeline's `turned_deg`/`tilted_deg` say so. The panel has no Forward,
  Back or GO HOME, and a move line that drives is refused with a reason the model reads ("this camera cannot drive"). Sounds play on the
  camera's speaker over the same session (a camera has no `media-player`, so a session whose
  answer takes no audio refuses them), and the camera's microphone reaches the model, shut while
  a sound plays. The model is told this first. `--pan-tilt` needs `--robot portos`.

- **Stationary run** (`--stationary`, or `stationary = true` in `--config`): only the camera
  session is opened. No `remote-control` message is ever sent (no `start-session`, so a docked
  robot stays on its dock, and no keep-alive), and no sound (`play-audio` or over the session).
  Every move, line, macro, sound and GO HOME is refused before anything is sent, and the panel
  shows `stationary run: moves and sounds are off`. The status line starts with
  `stationary (camera only)`, and the model is told first that the robot will not move. STOP does
  nothing. Ending the run sends only `disconnect-session`. `--robot sim --stationary` behaves the
  same way on the simulator. `measure` drives the robot, so a stationary run refuses it (`USAGE`).

- **Start:** `remote-control/start-session` and the camera session
  (`rtc-session/initiate-session-with-offer`; the offer carries the public address STUN reports,
  because the robot's side has no trickle ICE) go out together, then the first picture, then the
  call. Port OS takes about 8 s for remote control (16–19 s from the dock, which it waits to leave)
  and about 6.5 s for the camera, so the first picture comes after about 8–10 s. If one fails, the
  other is undone.
- **Moves:** a `move` is answered once the robot accepts it, and a newer move takes over the one
  running. A button step is held for its length, so a hold drives without stopping. Released
  after its first step, a hold also sends `stop-session`, so the robot does not drive on for the
  rest of a 1 s step; a shorter press drives one whole step, like a click. Button steps keep to
  whole seconds where the route allows them (`Robot::step_bounds`): Port OS answers a
  whole-second move once the robot accepts it, but a 650 ms one only after it has run and a robot
  stop followed, so held steps would stop between them. Lines and macros use the route's finer
  steps (100 ms and up, in 50 ms steps on the owner's robot) through `move-batch`. A move line's
  moves are chained the same way, or sent as `move-batch` when the route reports its batch limits
  (`maxBatchMoves`, `maxBatchDuration`). A longer line goes as several batches, each sent 150 ms
  before the last one's planned end: a batch answers only after it has run, and STOP never waits
  for it. A batch refused for lack of time (`remote_control_out_of_time`) shows as out of time;
  nothing moved. `seqNum` keeps counting for the robot's whole life. The robot's refusals show on the panel's status line
  (a move that was not carried out, a value out of range, remote control not active). A move
  whose reply is lost is reported as outcome unknown and is never sent again by itself.
- **Keep-alive:** the robot leaves remote control about 30 s after its last move, and entering
  it again takes Port OS 8–14 s. So after 15 s with nothing to drive (no move, line, hold or
  halt under way, and not sent home), the controls send a zero move (no speed, the shortest
  duration). A `stop-session` does not count as a move.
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
- **Ending a run** (Ctrl-C, `SIGTERM`, `--seconds`, or the model hanging up): the queue is cleared
  and `stop-session` is sent at once, before the call winds down, so a long batch or macro does not
  play on; nothing new is taken from the model. Then the call ends, `end-session`, then
  `disconnect-session`. The robot stays where it stopped; one sent home (GO HOME) is left to dock,
  unless go home's own `stop-session` failed. A second Ctrl-C (also during `measure`) sends
  `stop-session` again, waits at most 1 s for it, and exits with 130.
- **IDs:** `--endpoint` and `--route` take the short IDs Port OS shows (`me/ep/...`, `me/r/...`),
  a bare UUID, or the full `port1/principals/...` ID. Short ones are the linked account's.
- **PIN:** usually not needed. A PIN saved on the robot's endpoint in Port OS (its
  `authorization-requirements` status is `CONFIGURED`) is applied by Port OS. Only when none is
  saved and the camera asks for one, put it in a file and name the file with
  `SKYDIVE_ROBOROCK_PIN_FILE` (or `pin_file` in `--config`). The PIN is never an argument or an
  environment value: `SKYDIVE_ROBOROCK_PIN` is refused.
- **Bounds:** read from the endpoint's remote-control configuration; the defaults otherwise.
- **Sign-in:** this computer's link, or `--portos-token-file FILE`: an injected access token
  (`portos cloud token --export`), never refreshed. The token is checked before anything is sent;
  an expired one ends the run at once with the not-signed-in exit code. A link revoked mid-run, or
  a token refused mid-run, ends the run the same way (link revoked has its own code).
- **An injected token's end:** the file is read again on every message, so a fresh one written
  over it (`install` again) is used from the next message on. The run reads the token's expiry
  each second and stops itself 90 s before it, unless a fresh one came: that leaves the 60 s
  in which Port OS still takes the token, so `stop-session`, `end-session` and
  `disconnect-session` still go out. It says so as it starts (`token` line: `the injected Port OS
  token lets this run go on for 28 min`), when a fresh one comes (`a fresh Port OS token was
  injected`), and as it stops (a `token` warning), and exits 11 with `TOKEN_EXPIRED`, end reason
  `token_expired` in the saved session. A token with under 90 s left is refused at start the same
  way. A stationary run sends Port OS nothing after the camera opens, so without this it would
  outlive its token and fail its own `disconnect-session`.

### Checks, settings and exit codes

`skydive-roborock check` tries everything a run needs without moving the robot, in order, and
stops at the first failure (the rest show as `not run`). Each network check prints its round
trip; the sign-ins print how long their tokens have left, read from the token's `exp`.

```text
$ skydive-roborock check --portos-token-file token --endpoint me/ep/... --turn relay.example.net:3478
Port OS sign-in    ok     token file, 2 h 10 min left
ChatGPT sign-in    ok     access token, 6 h 2 min left
robot endpoint     ok     84 ms  bounds -0.3..0.3 m/s, -1.5..1.5 rad/s, 100..3000 ms in steps of 100 ms; move-batch up to 20 moves, 30000 ms
chatgpt.com        ok     21 ms  TCP connect
STUN               ok     35 ms  public address found
TURN relay         ok     40 ms  relay answered (asks for credentials)
```

The TURN relay is checked only when `--turn` (or `turn` in the config) names one. A run uses it
only through `answer` and `join` ([Talking to a run far away](#talking-to-a-run-far-away-join-and-answer)).

`--config robot.toml` holds a run's settings. Every key is optional, and a flag wins over the
file. Relative paths are relative to the file. Secrets are never values in it, only the files
that hold them. Unknown keys are refused, and an error names the line, never its text.

```toml
robot = "portos"                                  # or "sim"
endpoint = "me/ep/..."
route = "me/r/..."                                # optional
instructions = "@instructions.txt"                # text, or @file
session = "kitchen-tour"
store = "/data/sessions"
portos_token_file = "/run/secrets/portos/token"
pin_file = "/run/secrets/pin"                     # only when the camera asks for a PIN
codex_auth = "/run/secrets/codex/auth.json"
stun = ["stun.l.google.com:19302"]
turn = "relay.example.net:3478"                   # for check, answer and join
turn_credentials = "/run/secrets/turn/turn.json"  # the relay's sign-in (answer and join)
log = "json"
macros = "/data/macros.json"                      # the owner's macros, read only (--macros)
stationary = false                                # true: the camera only, the robot never moves (--stationary)
pan_tilt = false          # true for a pan-tilt camera such as a Ring (--pan-tilt)
camera_session = "single"                         # "shared" for a camera behind Port OS's relay, such as a Ring (--camera-session)

[steps]
drive_m = 0.3                                     # Forward and Back, up to 2 m
turn_deg = 30                                     # Turn left and right, up to 180
```

A step longer than one robot move can cover (the robot's longest move at the step speed) is cut
to that move, and the run says so at the start (`warning: a step is longer than one robot move
can go: ...`, or a `warn` line with event `steps`).

`--log json` writes one JSON object a line to stdout instead of text: `t_ms`, `level`, `event`
(`state`, `status`, `session`, `call`, `summary`, `check`, `exit`, ...) and its fields. Tokens,
the ChatGPT account, the PIN, endpoint, route and principal IDs are never in it; where a message
would name one it says `[redacted]` (text lines too). The PIN is redacted wherever it stands as a
whole word, however short. A `--config` that cannot be read or parsed is reported in the format
`--log` asks for (text without it): the file's own `log` key is not known yet. Pass `--log json`
on the command line where a program reads the output, as the container does. The last line of a failed run is
`{"event":"exit","exit":11,"error":{"code":...,"type":"DENIED","reason":"TOKEN_EXPIRED",...}}`.

| Exit | Why | Restart helps? |
|---|---|---|
| 0 | The call ended (Ctrl-C, `SIGTERM`, `--seconds`, the model hung up, the script finished), a stop came before the first camera picture, or `check` passed | - |
| 1 | Anything else: the network, the model's service, a recording that cannot be written, a `measure` check that failed | yes |
| 2 | The command line is wrong (a bad ID, `--new` on an existing name, `SKYDIVE_ROBOROCK_PIN`) | no |
| 3 | `--config`, or a file it names (the PIN file, the TURN credentials), cannot be read or is not valid; the relay refused the credentials | no |
| 6 | A message to the robot may have arrived, but no reply came; check the robot first | no |
| 10 | The robot cannot be reached, refused remote control, or its camera did not start | yes |
| 11 | Not signed in: no Port OS link, an injected token that expired or was refused, no ChatGPT sign-in or an expired one | no: inject a fresh token |
| 12 | Port OS no longer accepts this computer's link | no: `portos cloud link` |
| 13 | The session is in use by another run | no |
| 14 | The session store cannot be made or written | no |
| 15 | The session was saved by a newer version | no |
| 130 | A second Ctrl-C | - |

#### Error reasons

The `exit` line's `error.reason`, its exit code, what it means and what to do.

| Reason | Exit | Means | What to do |
|---|---|---|---|
| `USAGE` | 2 | The command line is wrong: a bad endpoint or route ID, `--robot portos` without `--endpoint`, `SKYDIVE_ROBOROCK_PIN` set, an unreadable `--script`, `--owner-mic` refused here, `measure` in a stationary run, `answer` with `--view`, a `--turn` that is neither `host:port` nor `turn:host:port?transport=tcp`, a `--container` that is not a container name | Fix the command; the message names the flag |
| `SESSION_INVALID` | 2 | A bad session name, `--new` on a name that exists, `--fresh` without `--session` | Pick another name, or drop the flag |
| `SESSION_NOT_FOUND` | 2 | `sessions show` or `rm` names no saved session | `skydive-roborock sessions` lists them |
| `CONFIG_UNREADABLE` | 3 | `--config` cannot be read | Check the path and that the file is readable |
| `CONFIG_INVALID` | 3 | `--config` is not valid TOML, has an unknown key, or a step size out of range | Fix the line the message names |
| `PIN_FILE_UNREADABLE` | 3 | The PIN file cannot be read | Check `SKYDIVE_ROBOROCK_PIN_FILE` or `pin_file` |
| `PIN_FILE_INVALID` | 3 | The PIN file is empty | Put the PIN in it |
| `TURN_CREDENTIALS_UNREADABLE` | 3 | `answer` or `join`: the `--turn-credentials` file cannot be read | Check the path and that the file is readable |
| `TURN_CREDENTIALS_INVALID` | 3 | `answer` or `join`: the credentials file is not `{"username": ..., "password": ...}` | Fix the file; the message names what is missing |
| `TURN_REFUSED` | 3 | `answer` or `join`: the TURN relay refused the credentials | Get fresh credentials from the relay |
| `PORTOS_HOME_INVALID` | 3 | The Port OS home (`--portos-home`, `PORTOS_HOME`) cannot be used | Point it at a Port OS home, or use `--portos-token-file` |
| `INVALID_CONFIG` | 3 | The call's settings are refused, when the engine gives no reason of its own | Check `--codex-auth` and `--instructions` |
| `OUTCOME_UNKNOWN` | 6 | A message to the robot may have arrived but no reply came (or a request timed out) | Look at the robot before starting again |
| `ROBOT_UNAVAILABLE` | 10 | The robot cannot be reached, refused remote control, or sent no camera picture within 30 s | Check the robot is on and online, then start again |
| `NOT_LINKED` | 11 | No Port OS link in the home, or it cannot be read; or the `--portos-token-file` cannot be read | `portos cloud link`, or `--portos-token-file` |
| `TOKEN_EXPIRED` | 11 | The injected Port OS token has expired (or has under a minute left), or Port OS refused it twice; or it expires within 90 s, at start or mid-run with no fresh one injected (the run stops itself while the robot can still be stopped, end reason `token_expired`) | Inject a fresh one: `portos cloud token --export` |
| `NOT_SIGNED_IN` | 11 | A robot message was refused because the sign-in went away | Link again, or inject a fresh token |
| `CHATGPT_NOT_SIGNED_IN` | 11 | No ChatGPT sign-in (no Codex `auth.json`, or no access token in it) | Sign in with Codex, or inject `auth.json` (`scripts/skydive-signin.py`) |
| `CHATGPT_TOKEN_EXPIRED` | 11 | The ChatGPT access token has expired or has under a minute left | Inject a fresh `auth.json` |
| `LINK_REVOKED` | 12 | Port OS no longer accepts this computer's link | `portos cloud link` again |
| `SESSION_IN_USE` | 13 | Another run holds the session | Wait for it to end, or use another session |
| `STORE_UNWRITABLE` | 14 | The session store cannot be made or written | Check `--store` (or `SKYDIVE_STORE`) and its permissions |
| `SESSION_NEWER` | 15 | The session was saved by a newer version | Use that version, or another session |
| `CHATGPT_UNREACHABLE` | 1 | `check`: no TCP connection to chatgpt.com:443 | Check the network and any firewall |
| `STUN_NO_ANSWER` | 1 | `check`: no STUN server gave a public address | Check outbound UDP, or name another `--stun` |
| `TURN_NO_ANSWER` | 1 | `check`: the TURN relay did not answer | Check the `--turn` address, and that this network lets UDP out to it (or TCP, with `transport=tcp`) |
| `RELAY_UNREACHABLE` | 1 | `answer`, `join` or `check`: the `--turn` name does not resolve or has no IPv4 address; or, for `answer` and `join`, the TURN relay gave no allocation (no answer, or an error) | Check the `--turn` address, and that this network lets UDP out to it (or TCP, with `transport=tcp`); `check` tries it |
| `RELAY_SSH_FAILED` | 1 | `join`: the SSH program could not be started | Check `--ssh` and that `ssh` is installed |
| `RELAY_NO_OFFER` | 1 | `answer`: no offer line on standard input within 30 s, or it ended first | Start it through `join`, not on its own |
| `RELAY_NO_ANSWER` | 1 | `join`: the far side ended before it answered (its exit code is in the message, its lines are above; with OpenSSH, 255 is often a prompt `BatchMode` refused), or did not answer within 30 s | Read the far side's lines; check the container name and the far flags after `--` |
| `RELAY_BAD_SDP` | 1 | `answer` or `join`: the other side's line is not text, not an offer or answer of this version, or its SDP cannot be used | Use the same version of `skydive-roborock` on both sides |
| `RELAY_FAILED` | 1 | `answer` or `join`: the WebRTC session could not be set up (a codec or a thread) | Start again |
| `RELAY_LOST` | 1 | `join`: the session connected, then nothing came through the relay for 10 s (the network or the relay went away), seen here or by the far run, which stops itself the same way | Check the network and the relay, then join again |
| `RELAY_NOT_CONNECTED` | 1 | `join`: media had not connected through the relay 30 s after the answer line, seen here or by the far run, or the far run ended before it connected | Check that both sides reach the same relay over UDP |
| `RELAY_REMOTE_FAILED` | 1 | `join`: the far run ended with a non-zero exit code after it answered | Read its last lines (above) and its own reason |
| `OWNER_MIC_FAILED` | 1 | This computer's microphone could not be opened (`--owner-mic on` or `hold`, `join --mic on` or `hold`) | Check the microphone and Windows' privacy setting, or use `--owner-mic off` (`--mic off`) |
| `AUDIO_FAILED` | 1 | The thread that mixes what the model hears (or, in `answer`, the one taking the owner's voice from the relay) could not start | Start again |
| `RECORD_FAILED` | 1 | `--record` cannot be created or written | Check the directory and the free space |
| `IDLE_FAILED` | 1 | `idle`: the signal watch could not be set up | Start the container again |
| `CALL_FAILED` | 1 | The call failed and the engine gave no reason of its own | Start again; `--log json` shows what led to it |
| `MEASURE_FAILED` | 1 | `measure`: the check failed; its partial report was still written, with `error` set | Read the report's `error` and `messages` |
| `REPORT_UNWRITABLE` | 1 | `measure`: the `--out` file cannot be created or written | Check the path and its folder |

A failure of the call itself (exit 1, 3, 6 or 11) carries the engine's own reason, upper-cased,
when it gives one (its `Error::reason`, see [Calls](#calls)); the rows above for `INVALID_CONFIG`,
`CHATGPT_NOT_SIGNED_IN`, `OUTCOME_UNKNOWN` and `CALL_FAILED` are what it says when it does not.

### Measuring the robot: `measure`

`skydive-roborock measure <check>` runs one scripted check of how the robot behaves (spec 8.1)
and prints a JSON report. The robot reports no position, so the camera is the measuring tool:
the difference between consecutive pictures says when it starts and stops moving, and a picture
against one from before says whether it came back.

```sh
skydive-roborock measure stop --robot sim                       # report on standard output
skydive-roborock measure square --robot sim --out square.json   # or into a file you name
skydive-roborock --robot portos --endpoint <endpoint-id> measure start --robot portos
```

| Check | What it does | Reports |
|---|---|---|
| `start` | one 1 s move from standing | `start_ms`: send to the first changed picture |
| `stop` | a 3 s move, Stop after 1 s | `stop_ms`: Stop to the last changed picture |
| `takeover` | a 3 s forward, a turn after 1 s | `turn_started_ms` (simulator only), `longest_still_ms` |
| `short-moves` | 0.1 m forward as 500, 250 and 100 ms moves (`--short-ms` lists others) | per move: accepted, moved, when motion started and how long it showed, the peak picture change, `distance_m` (simulator only) |
| `turn` | `L360`, then `L90` four times | the last picture against the first; heading error (simulator only) |
| `square` | `F0.6 L90` four times | the last picture against the first; offset and heading error (simulator only) |
| `chain` | `F0.6 F0.6 F0.6` | `still_pictures` and `longest_still_ms` between the moves |
| `idle` | a move, `--idle-secs` still (35), a move with no `start-session` | whether the second move was accepted and moved |
| `home` | 1 m out, then Go home | `docked_before`, `docked`, `docked_ms` (null when the robot does not say; asked every 500 ms) |

- **The report** holds `results`, every `messages` entry with its time (`at_ms` since the check
  began, `took_ms`, any error; for line checks each move's `pressed_ms`, `sent_ms` and `done_ms`)
  and `frames`: each picture's time and difference from the one before. It is written only to the
  `--out` path you give, or to standard output; nothing else is saved.
- **Ending:** the check always halts the robot (`stop-session`) and ends remote control
  (`end-session`) before it returns, also after a failed call. Ctrl-C or `SIGTERM` ends the
  check early the same way and writes the report so far with `"stopped": true` (exit 0). A
  failed check writes its partial report with `error` set and exits 1 (`MEASURE_FAILED`). Its
  failures use the run's exit codes and `--log json` (where the report itself is a `measure` line
  when there is no `--out`): a Port OS sign-in that goes away mid-check exits 11 or 12 even though
  it stopped the check, and a message to the robot that got no reply exits 6 (`OUTCOME_UNKNOWN`).
  The report, in the file or on stdout, is redacted as the log is (no token, PIN or ID). A `home` that
  reached the dock sends neither. `noise_floor` is the largest picture difference over the
  second of standing still before the first move. `--out` is created before anything drives, so
  an unwritable path is refused at once. `--robot` may come before or after `measure`, but not
  with two different values.
- **A picture differs** when more than `--threshold` percent of its pixels changed by more than
  a small step per colour channel: by default 0.05 on the simulator, whose still picture does not
  change, and 2 on the real robot, whose standing pictures differ by up to about 1 % (a moving
  one by 15 % and more). If standing pictures in `frames` go over it, raise `--threshold`.
- **Timed from the send:** Port OS may answer a move late (on the real robot from a quarter of a
  second to nearly its whole length), so `stop` and `takeover` send their 3 s move from a thread
  of its own and act 1 s after it went out, not after its reply.
- **On the real robot** these checks drive it, so run them only when you mean to. The checks
  send no sound. `--robot sim` is the default (or the config's `robot`) and never reaches Port OS.
  The connection options (`--endpoint`, `--route`, `--portos-home`, `--portos-token-file`,
  `--config`) go before or after `measure`; the PIN comes from `SKYDIVE_ROBOROCK_PIN_FILE`, as
  for a run.
- The results set Port OS's `durationIncrement` and the simulator's start delay and turn error.

### Talking to a run far away: `join` and `answer`

A run on a VM (`docs/guides/skydive-cloud-vm.md`) has no microphone and no screen. `join`
connects your desktop to it with one WebRTC session whose media goes through a TURN relay (design
5.4): you see the panel the model gets, in a window as with `--view`, and the model hears your
microphone through the far run's mixer (its `owner` source). Both sides dial out to the relay, so
the VM needs no open port.

```sh
skydive-roborock --turn relay.example.net:3478 --turn-credentials turn.json \
  join vm --container robot-kitchen -- --config /config/robot.toml --log json
```

- `join` starts an attended run. `answer` is the run itself, in an idle container. It is not a
  window onto a run that is already going: joining one of those is not built yet (it needs a local
  IPC into the run). The pipe stays open for the run's life.
- `skydive-roborock idle` is the idle container's first process (`docker run ... idle`). It waits
  for `SIGTERM` (or `SIGINT`), reaps the runs `docker exec` started, and on `docker stop` passes the
  `SIGTERM` on to them and waits up to 60 s for them to end. Each run then halts the robot and
  saves its session as it does on Ctrl-C, and `join` exits 0. Give the container a stop timeout
  longer than a run's wind-down (`--stop-timeout 30`). Before `idle`, `docker stop` reached only
  the container's `sleep`, and Docker killed the runs at its timeout: no halt, no saved run line,
  and `join` saw `RELAY_REMOTE_FAILED` (exit code 137). `idle` is for Linux containers only; anywhere
  else it is a usage error.
- `join <target>` runs `ssh -o BatchMode=yes -o ConnectTimeout=15 -o ServerAliveInterval=5 -o
  ServerAliveCountMax=3 -T <target> docker exec -i <container> skydive-roborock <far flags> answer`,
  each word quoted for the VM's shell.
  - The far flags are what comes after `--`. They go before `answer`, as a run's flags do.
  - `--container` defaults to `skydive-roborock` and must be a container name
    (`[a-zA-Z0-9][a-zA-Z0-9_.-]*`).
  - `--ssh` names another SSH program. The `-o` options go only to a program whose name ends in
    `ssh`. Any other program must not prompt, and must end when the network does.
  - With OpenSSH, use key authentication without a prompt (ssh-agent) and a host key already
    accepted: `BatchMode=yes` turns a prompt into a quick failure (`RELAY_NO_ANSWER`).
  - SSH runs in a process group of its own, so Ctrl-C reaches only `join`.
- The two sides swap one line each over that pipe:
  - `join` writes the offer (`{"skydive": "offer", "v": 1, "sdp": ...}`).
  - `answer` writes the answer (`{"skydive": "answer", "v": 1, "sdp": ..., "hears_owner": true|false}`).
  - When its relay watch stops it (below), `answer` writes one last line:
    `{"skydive": "stopped", "v": 1, "reason": "relay_lost"|"relay_not_connected"}`. `join` may see
    the far run end before its own watch does, and still tells why.
  - The lines carry SDP and that reason only: codecs, the session's ICE and DTLS values and the
    relayed addresses. Never a token or the relay's password.
  - Every other line the far run writes on standard output (its JSON log, its summary) is shown by
    `join` as a `remote` event. Its text log comes through SSH's error stream.
- `answer` reads the offer within 30 s, answers, then runs as a run does with the same flags:
  - The panel goes to `join`.
  - The owner's voice goes to the model with `--hear owner` (the default). It says when the voice
    first arrives (`mic`: `the owner's voice from join reaches the model`).
  - Without `owner` in `--hear`, or with `--no-agent`, the answer says `hears_owner: false`. `join`
    then warns `the robot's run does not hand your voice to its model ...` and keeps the
    microphone off.
  - `--owner-mic on|hold` and `--view` are refused (`USAGE`): the VM has no microphone or screen.
- The far run stops, as on Ctrl-C (robot stopped, remote control off, the session saved), when
  either of these happens:
  - its standard input ends: `join` closed the pipe (`relay`: `join closed the pipe: stopping`), or
    the SSH session ended;
  - the relay watch sees no packets from the owner. WebRTC's own checks flow every few seconds,
    so a silent owner does not trip it. This covers a dropped network that the VM's sshd has not
    noticed. The run stops when:
    - nothing has come for 10 s after connecting: `relay` warning `nothing from the owner through
      the relay for 10 s: stopping the run`, end reason `relay_lost` in the saved session;
    - media has not connected 30 s after it wrote its answer line: `no media from the owner
      through the relay within 30 s: stopping the run`, end reason `relay_not_connected`.
- `join --mic on|hold|off`: this computer's microphone goes to the robot's call.
  - `on` is the default on Windows; `hold` sends only while Space is held in the window; `off` is
    the default elsewhere.
  - It tells you: `this computer's microphone is going to the robot's call: the model hears it
    (--mic off to stop)`.
  - `--no-view` opens no window (talk only).
- `join` ends when any of these happens:
  - Ctrl-C (or Ctrl-Break, which a program can send to a `join` it started in its own process
    group on Windows);
  - you close its window;
  - `--seconds N` is up (counted from when media connects);
  - the far run ends;
  - the connection goes quiet for 10 s (`RELAY_LOST`), or media has not connected 30 s after the
    answer line arrived (`RELAY_NOT_CONNECTED`).

  It then closes the pipe and waits up to 30 s for SSH to end (and kills it after). Its exit code
  is then decided like this:
  - `RELAY_LOST` or `RELAY_NOT_CONNECTED` if either side saw that, whichever saw it first (the far
    run's `stopped` line says which);
  - `RELAY_NOT_CONNECTED` too if the far run ended before media ever connected;
  - 0 if the far run exited 0;
  - `RELAY_REMOTE_FAILED` if the far run ended with a failure;
  - `RELAY_NO_ANSWER` if the far run could not answer.

  Its last line counts the pictures received and the seconds of voice sent.
- Both sides need the relay: `--turn host:port` and `--turn-credentials FILE` (or `turn` and
  `turn_credentials` in `--config`).
  - `--turn "turn:host:port?transport=tcp"` reaches the relay over TCP, for a relay or a network
    that takes no UDP. When the connection falls behind, the oldest pictures and sound still waiting
    here are dropped. TLS (`turns:`) is not supported.
  - The relay is reached over IPv4 only for now. A name that does not resolve, or has no IPv4
    address, is `RELAY_UNREACHABLE`.
  - The file holds `{"username": "...", "password": "..."}`. These are long-term static
    credentials: per-session TURN credentials, like the ones Port OS hands out for the camera's
    relay, are not supported yet.
  - The credentials are never an argument, an environment value or a log line.
  - Each side offers only its relayed address, so every packet goes through the relay.

The library pieces are `skydive_roborock::relay`: `Joiner` and `Answerer`, `TurnPath` (a
`skydive_rtc::PacketPath` over `skydive_turn::TurnSocket`) and the line helpers.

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
  without `--view`, and `on` or `hold` elsewhere, are refused before the robot starts (`USAGE`,
  exit 2).
- The microphone opens just before the call starts, and the run tells you (a `mic` event: a line
  on stderr, or a JSON line with `--log json`): `this computer's microphone is on: the model hears
  it (--owner-mic off to stop)`. When it is lost (unplugged, access denied), missing or stopped, a
  `mic` warning says so; when it is back, a `mic` line says that too. A microphone that cannot
  open at all ends the run (`OWNER_MIC_FAILED`).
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
