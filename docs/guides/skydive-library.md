# Skydive as a library

The `skydive` crate lets a program of yours give the model a screen and a pair of hands. You draw
pictures into a **surface**; the model watches them and acts through an **input sink** you write.
Nothing is written to disk and nothing is sent anywhere but the model's server.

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
  `OutcomeUnknown` (the offer may have reached the server), `Transport`, `Ended` or `Internal`.

## Sign-in

By default a call uses Codex's sign-in (`$CODEX_HOME/auth.json` or `~/.codex/auth.json`).
`Credentials::CodexFile(path)` names the file. Real credentials only ever go to
`https://chatgpt.com`.

## Example: a robot panel

`crates/skydive-roborock` is a full host: a simulated robot whose camera arrives over local
WebRTC, a panel with move and sound buttons, a per-action timeline and optional recording.

```sh
skydive-roborock --robot sim --no-agent                      # a scripted demo, no model
skydive-roborock --robot sim --instructions "explore the room" --record ./run
```

`--record DIR` writes `timeline.jsonl`, `camera.h264`, `camera-audio.jsonl` and `sent.h264`
(what the model saw), all on one clock. Without it nothing is written.
