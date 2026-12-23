# Skydive as an embeddable library: design

Status: draft for owner review (2026-12-19)
Owner decisions are marked **(owner)**. Calls made in this document that the owner can override are
marked **(call)**.

## 1. Intent

Wifedive works today, but only as a Port OS plugin that drives the Windows desktop. The owner wants the
engine pulled out into a generic package that customers can embed in anything: an app, a small local
server, a CLI, a game. A customer should be able to write the equivalent of `Skydive.Run(ctx, Config)`
and have a call work, with no Port OS daemon, no telemetry and no Windows-desktop tools unless they ask
for them.

The motivating cases, in the owner's words and examples:

- **Screen-space control of things that are not a desktop.** A game engine's render target, a small
  window that runs a mini game, a "screen" the customer draws themselves. The agent walks around in it or
  presses on-screen buttons.
- **Separate audio.** Plug in my microphone, or any other audio stream, independently of the screen.
- **Relay.** A remote WebRTC peer (a robot, a phone) supplies the screen and audio, and this computer is
  a small relay between it and OpenAI.
- **First proof of concept (owner): a Roborock controller.** The robot's camera over a Port OS
  camera session, composed with on-screen buttons (forward, back, left, right, spin, and droid sounds)
  that turn into Port OS `remote-control` moves, running in a small Docker container and reaching the
  robot through Port OS Cloud from Rust with the owner's Port OS link (section 11).

### Goals

1. A stable, versioned public API, owned by us, that does not change when OpenAI renames or adds tools.
2. The engine runs with no OS-specific code: every OS touch point is a slot in the config, with optional
   add-ons that fill the slots.
3. Embeddable from any host: sync, thread-safe handles, no async runtime required or exposed.
4. Wifedive (the Port OS plugin) keeps working unchanged, as one consumer of the library.
5. A toy game and the Roborock POC prove the API is generic.

### Non-goals (for this project)

- Working macOS or Linux desktop backends. The API must allow them; building them is one project per
  OS, later.
- A C ABI, or bindings for other languages. Built on top of the Rust API later.
- Moving the crates to their own repository. Later, once the boundary has held.
- Gamepad or custom named actions. Keyboard and mouse only for now **(owner)**.

### Anti-goals (a failure even if it technically works)

- The library sends anything anywhere on its own (usage statistics, crash reports). Telemetry is the
  host's business, built from events. **(call)** The protocol's own `telemetry.report` messages
  (`core/src/systems/lifecycle.rs`), which go to OpenAI over the call's data channel as part of the
  Skydive protocol, are not covered by this rule and stay: they go only to the server the call is made
  with, and dropping them risks the server's behaviour.
- An embedder has to run tokio, or any particular executor, to use it.
- Safety rules (back off when the human touches the controls, release held keys, display permission)
  can be skipped by writing a backend. They stay in the engine.
- Wifedive regresses: any existing test fails, or a user-visible behaviour changes.

## 2. How it works today (findings)

About 70k lines across seven crates:

| Crate | Lines | What it is | OS-specific |
|---|---|---|---|
| `portos-skydive-core` | 18k | Pure decision core: fixed-timestep loop, systems, wire protocol, tool catalog. No I/O, no clock. | none |
| `portos-skydive-transport` | 4.7k | WebRTC (str0m), signalling POST to chatgpt.com, Codex credentials. | none |
| `portos-skydive-media` | 6.8k | Capture (WGC), H.264 encode (Media Foundation), frame pacing. | mostly Windows |
| `portos-skydive-input` | 4.8k | Executor, coordinate mapping, keymap, `SendInput` sink, fake sink. | partly Windows |
| `portos-skydive-audio` | 4.4k | Mic/speaker lanes, Opus, resampling. | Windows and macOS |
| `portos-skydive-overlay` | 4.0k | Ink/spotlight scene and raster; window. | window is Windows |
| `portos-skydive` | 29.7k | The plugin, call library (`worker::Session`), session assembly, edges (lanes), analytics, hotkey, perf. | 56 cfg(windows) sites |

What matters for the split:

- **The seam exists.** `session::SessionDeps` is already dependency injection: overlay, profile,
  credentials, transport, init, store, media, input, hooks, desktop watch, audio, output. Each is a
  `*Start` trait (`MediaStart`, `InputStart`, `AudioStart`, `HookStart`, `DesktopStart`, `OverlayStart`)
  with fakes, and process tests run whole calls against them.
- **Port OS glue is a thin top layer** in `portos-skydive/src/lib.rs` (`SkydivePlugin`, route,
  attributes, messages), plus `analytics/`, `hotkey.rs`, `perf/publish.rs`.
- **Telemetry reaches in twice:** the transport sink counts tool use by `analytics::event::Tool`
  (`edge/transport/tools.rs`, `sink.rs`), and the store view imports `Analytics` and `Feature`
  (`edge/store/view.rs`). Everything else in analytics sits outside the session.
- **Ties to Port OS and Windows inside the engine:**
  1. Errors are `portos_jsonrpc::RpcError` throughout, not only `session::Refusal`
     (`session/handle.rs`, `session/run.rs`, `worker/retry.rs`, `edge/store/history.rs`, `trace.rs`,
     `config.rs`), and `portos-skydive-transport` uses it too (`transport/src/error.rs`).
  2. Display permission, elevation and window info come from `portos-computer-use`
     (`DisplayGrant`, `grant::*`), and `CallHistory` from `portos_computer_use::call_history`.
  3. Credentials read the Codex sign-in file (`deps/sign_in.rs`).
  4. Windows key types and desktop calls from `portos-windows-desktop` sit in engine modules
     (`edge/veto.rs`, `edge/hint.rs`, `ledger_file.rs`, `worker.rs`), and `portos-skydive-input`
     depends on `portos-windows-desktop` on every OS, for keys, chords, the keymap, the hotkey monitor
     and input timing (`chord.rs`, `keymap.rs`, `monitor.rs`).
- **The input seam is already close to what we want:** `portos_skydive_input::sink::InputSink` has
  `move_to`, `button`, `wheel`, `key`, `char_key`, `text`, `pause`. Its `Key` is a Windows virtual key and
  `char_key` goes through the Windows keyboard layout, so it needs a portable key type.
- **Threads, not tasks.** A call runs on about 15 named `skydive-*` OS threads (loop, pump, str0m,
  capture, encode, audio, executor, hooks, desktop watch, overlay, store, job, clock, latency, trace),
  each counted and joined (`session/threads.rs`).
- **Tokio appears in three internal places only** (section 9).
- **Memory is already disciplined on the hot path:** fixed-capacity rings (`core::bounded`), a bump
  arena, a 64 MiB history frame pool, and counting-allocator tests (`tests/alloc.rs`,
  `core/tests/budgets.rs`) that prove the loop's sinks allocate nothing after warm-up.
- **One call per `worker::Session`.** Process-global state is mostly test hooks (`veto`,
  `shutdown_trace`, `panic_knob`). The panic hook registry (`session/release.rs`) already holds many
  sessions. Windows low-level hooks are per process.
- **The model's vocabulary is fixed by OpenAI's server** (`core/catalog/tools.toml`): move, click, drag,
  scroll, press, hotkey, hold/release, text, plus non-input tools (inspect, wait, sleep, confirm, task,
  ink, hangup).
- **Picture sizes are computed, not fixed** (`media/src/geom.rs`). The picture keeps the source's
  aspect ratio (no bars, no crop): the long side goes down to 1024, then a 32×32-block budget and a
  floor in points (pixels ÷ DPI scale) adjust it. 1920×1080 → 1024×576; the recorded Mac → 1024×660.
  Nothing is ever scaled up, so a 320×240 source goes out at 320×240. The inspect budget (which gives
  1376×890 on the recorded Mac) is provisional until the owner's G3 run.

## 3. Approaches considered

1. **Rust library first, add-ons beside it (chosen, owner).** A new public crate holds the stable API
   over the existing engine crates. OS backends, relay and on-screen controls are separate add-on crates.
   Wifedive and a `skydive` CLI are consumers. Incremental; tests stay green at each step; other
   languages and a server come on top.
2. **Local server API first** (WebSocket, JSON actions, binary frames). Any language can drive it, but
   embedding means a sidecar process, and frames cross a process boundary. Kept as a consumer (section 6).
3. **C ABI first.** Loadable from C#, C++, Go, Python and game engines, but the most work, on an unproven
   API. Later, on top of approach 1.

Also rejected: shipping the existing worker binary as-is (customers get a wire protocol, no library), and
moving to a separate repository now (churn before the boundary is proven).

## 4. Package structure

> **Update (owner, 2026-12-22).** Two parts of this section changed; the rest stands.
>
> - The engine moves into its own package, `portos-skydive-session`, not into `skydive`. The facade and
>   the Wifedive worker both depend on it, so overlays, input hooks and grants stay out of the public API.
> - Each OS gets one desktop package behind a small shared contract, `portos-desktop-contract` (keys and
>   input timing so far). `portos-skydive-input` takes `Key` from it, and depends on
>   `portos-windows-desktop` on Windows only.
>
> Where the tree, the graph and section 12 below put the engine in `skydive`, read
> `portos-skydive-session`.
>
> **Done (2026-12-22, platform plan P1 step 4).** The engine now lives in `crates/portos-skydive-session`
> (session, edge, run loop, rings, clock, latency, recording, trace, perf), with its tests. `skydive`
> depends on it and not on `portos-skydive`; the worker keeps the overlay window and the perf publisher.
>
> **In code (platform plan P1 step 5).** `skydive-windows` is the Windows desktop package: it implements
> the engine's traits on this computer (the capture lane on the media pipeline and the avatar's windows,
> the overlay window, the hooks, the `SendInput` sink and display list, the session watch, the window
> probe with spotlight's open, and the system audio edge), and the worker wires them in. WASAPI is its
> own package, `skydive-sound`. `portos-skydive-input` and `portos-skydive-audio` no longer build Win32
> code. Not moved: MF encode and the DXGI/WGC capture stay inside `portos-skydive-media`, and the grant
> stays the engine's through `portos-computer-use` until step 1 of section 12.

```text
crates/
  skydive/                 NEW  public facade: the stable API (Config, run/start, Call, Surface,
                                InputSink, input channels, audio handles, Events, Error, Memory and
                                allocators). Engine assembly moved here from portos-skydive
                                (session/, worker/, edge/ minus Windows bits, run_loop, rings, clock,
                                latency, recording, trace).
  portos-skydive-core/          unchanged: pure decision core
  portos-skydive-transport/     own error type instead of RpcError, plus a Signaller trait (section 9)
  portos-skydive-media/         + a CPU-frame source and scaler beside the WGC capture; + the H.264
                                decoder moved out of portos-rtc-receiver (shared with the relay)
  portos-skydive-input/         + portable Key; portos-windows-desktop becomes a Windows-only
                                dependency; VK mapping, chords' OS side and the hotkey monitor move
                                behind cfg(windows) or into skydive-windows
  portos-skydive-audio/         unchanged; push/pull sample handles added in `skydive`
  portos-skydive-overlay/       unchanged (scene/raster portable; window Windows)
  skydive-windows/         NEW  add-on: the Windows desktop as a surface + input + overlay window +
                                desktop watch + hooks + permission (portos-computer-use) + WASAPI
  skydive-macos/          LATER add-on: the macOS desktop (section 10)
  skydive-linux/          LATER add-on: the Linux desktop, X11 and Wayland (section 10)
  skydive-relay/           NEW  add-on: a remote WebRTC peer as surface + input + audio
  skydive-cli/             NEW  binary `skydive`: `run` (one call) and `serve` (local server)
  portos-skydive/               SHRINKS to the Wifedive Port OS plugin: route, messages, JSON-RPC
                                error mapping, attributes, analytics, hotkey, perf publishing,
                                Codex sign-in from the daemon's CODEX_HOME
examples/
  grid-game/               NEW  toy 320×240 grid world drawn in-process (example and test)
  roborock/                NEW  the POC: the robot's camera and moves through Port OS, its on-screen
                                controls and droid sounds, and its container image (section 11)
```

**(owner)** On-screen controls, the mixer and the droid sounds live in the Roborock example, not in a
generic add-on. They have one user; if a second one appears, they move out then.

### 4.1 Dependency graph (target)

```mermaid
flowchart BT
  subgraph engine["Engine (no Port OS crates)"]
    core["portos-skydive-core"]
    transport["portos-skydive-transport"]
    media["portos-skydive-media"]
    input["portos-skydive-input"]
    audio["portos-skydive-audio"]
    overlay["portos-skydive-overlay"]
    skydive["skydive (public API)"]
  end
  subgraph addons["Add-ons"]
    win["skydive-windows"]
    mac["skydive-macos (later)"]
    linux["skydive-linux (later)"]
    relay["skydive-relay"]
  end
  subgraph consumers["Consumers"]
    cli["skydive-cli"]
    plugin["portos-skydive (Wifedive plugin)"]
    grid["examples/grid-game"]
    robo["examples/roborock"]
  end
  subgraph portos["Port OS crates"]
    cu["portos-computer-use"]
    wd["portos-windows-desktop"]
    rpc["portos-jsonrpc / portos-domain / portos-plugin-sdk"]
  end

  input --> media
  skydive --> core & transport & media & input & audio & overlay
  win --> skydive
  win --> cu & wd
  mac --> skydive
  linux --> skydive
  relay --> skydive
  cli --> skydive & win & relay
  plugin --> skydive & win & rpc
  grid --> skydive
  robo --> skydive
  cu --> rpc
```

Arrows point from a crate to what it depends on. Today's extra edges that this project removes:
`portos-skydive-transport → portos-jsonrpc`, `portos-skydive-input → portos-windows-desktop` (on every
OS), and the engine modules of `portos-skydive` → `portos-jsonrpc`, `portos-computer-use`,
`portos-windows-desktop`. The `portos` daemon and CLI keep depending on `portos-testkit` (the fake
Skydive server) for the `portos wifedive` tests, and the installer keeps bundling the plugin worker.

**Dependency rule** (checked by a test that reads `cargo metadata`): nothing in the "Engine" box
depends on anything in the "Port OS crates" box. **(call)** The test lands in step 1 with an allowlist
of today's offending edges, and each later step removes entries; the list must be empty by the end of
step 4.

The docs test that checks reason codes against `errors.md` scans only crates whose names start with
`portos-skydive` (`crates/portos/tests/docs.rs`); it is extended to `skydive*` in step 1, so moved
reason codes stay checked.

**(call)** Internal crates keep their `portos-skydive-*` names during this project; renaming them is
churn that can wait for the repository move.

**Open (owner): the public name.** "Skydive" is OpenAI's product name. A public crate called `skydive`
may read as official and may collide on crates.io. This document uses `skydive` as a placeholder.
Candidates: `wifedive`, `portos-dive`.

## 5. Interfaces

All public types live in `skydive`. Enums are `#[non_exhaustive]`; `Config` is built with a builder,
so fields can be added without breaking anyone **(call)**. The API is synchronous; every handle is
`Send + Sync` where it is shared.

The shape is one rule **(owner)**: everything that goes into a call is a channel set up in the config,
which the host pushes into (frames, audio, text, human activity); everything that comes out is a sink
or callback set up in the config (input, audio out, events). The call handle only controls the
call's lifetime.

```text
             host pushes                                        host receives
  Frames  ──▶ surface      ┐                             ┌──▶ InputSink   (mouse/keyboard steps)
  Samples ──▶ audio_in     ├──▶  skydive engine  ◀──▶ OpenAI  ├──▶ AudioOut   (the agent's voice)
  Text    ──▶ text_in      │                             └──▶ on_event   (status, actions, timings)
  Activity──▶ activity     ┘
```

### 5.1 Entry points

```rust
/// Starts a call and returns at once with its handle.
pub fn start(config: Config) -> Result<Call, Error>;

/// Starts a call and blocks until it ends or `cancel` fires. The Go-style form.
pub fn run(cancel: &Cancel, config: Config) -> Result<Report, Error>;

pub struct Cancel; // cloneable; cancel() ends the call gracefully

impl Call {
    pub fn status(&self) -> Status;   // state (idle|connecting|open|closing), busy, thinking, paused, mic, notice, memory
    pub fn is_done(&self) -> bool;
    pub fn end(self) -> Result<Report, Error>;   // graceful
}
```

### 5.2 Config

```rust
let (surface, frames)   = skydive::surface(Size::new(320, 240));
let (text_in, text)     = skydive::text_in();
let (activity_in, activity) = skydive::activity();

let config = Config::builder()
    .credentials(Credentials::codex()?)       // or ::codex_file, ::token, ::from_source (section 13)
    .instructions("You walk around a grid world. Arrow keys move you.")  // setup text, in the session context
    .surface(surface)                         // required
    .input(my_input_sink)                     // required
    .text_in(text_in)                         // optional: what the user types or says as text
    .activity(activity_in)                    // optional: "a human touched the controls"
    .audio_in(skydive::audio::default_mic()?) // optional; no audio in if absent
    .audio_out(my_speaker)                    // optional
    .overlay(my_overlay)                      // optional; ink/spotlight are drawn by the engine's scene if absent
    .permission(Permission::whole_surface())  // default for virtual surfaces
    .store(Store::memory())                   // default; Store::dir(path) keeps tasks and memory
    .memory(Memory::default())                // section 8: budgets and allocators
    .signaller(Signaller::default())          // section 9
    .spawner(Spawner::default())              // section 9
    .on_event(|e: &Event| { /* telemetry, UI */ })
    .tuning(Tuning::default())                // quiet periods, bitrates, fps, deadzone ... from SkydiveConfig
    .build()?;
```

`Tuning` carries today's `SkydiveConfig` knobs that are not Port OS-specific (quiet periods, deadzone,
bitrates, fps, prediction, drag pace, task retention). `display`, `hotkey`, `analytics*`, `auth_file`
and `endpoint` stay in the plugin's config; `endpoint` becomes a test-only builder method.

### 5.3 Surface (frames in)

```rust
pub fn surface(size: Size) -> (Surface, Frames);
pub fn surface_with_dpi(size: Size, scale: f32) -> (Surface, Frames);   // DPI scale for the point floor; default 1.0

impl Frames {                         // Send + Sync + Clone
    pub fn wanted(&self) -> bool;     // the engine wants a frame now (send rate, or a close look)
    pub fn push(&self, frame: Frame<'_>);  // copies into a preallocated slot; newest wins; no allocation
    pub fn push_at(&self, frame: Frame<'_>, captured: Instant);  // the host's own capture time
    pub fn presented(&self);          // "the frame after my last input is on screen" (optional settle signal)
}

pub enum Frame<'a> {
    Bgra { width: u32, height: u32, stride: u32, pixels: &'a [u8] },
    Rgba { .. },
    // later, Windows: D3d11(texture) for zero-copy into the hardware encoder
}
```

- The engine sizes pictures with the existing `geom.rs` rules (aspect kept, block budgets) and maps
  model coordinates back to surface pixels. Hosts never see protocol coordinates.
- **(call)** A virtual surface whose long side is under 1024 is scaled up so its long side is 1024
  (a 320×240 game goes out at 1024×768, within the block budget), because the model is used to
  desktop-sized pictures and a tiny one would make its clicks coarse. `Surface::native_size()` turns
  this off. The desktop path is unchanged, so Wifedive's sizes do not move.
- A GPU renderer checks `wanted()` and reads back only then (one staging buffer, about 1 ms at
  1024×660), so it reads back at the send rate (about 5–30 per second), not the render rate.
- If `presented()` is never called, the engine settles on the next pushed frame after an input.
- **Timestamps (owner).** Every frame carries one capture time, and the engine uses it everywhere: settle
  timing, the video timestamps and the inspect picture (invariant I8). `push` stamps the frame when it
  is called; a game that knows when it rendered the frame uses `push_at`. A time older than the last
  pushed frame is refused with `Event::Dropped { reason: "frame_out_of_order" }`.
- **Every frame says which input it reflects** (the sequence-number lesson from networked games,
  15.3). The engine numbers each input step it sends. A host tells the engine which step a frame
  shows with `Frames::push_seen(frame, captured, seen: Seq)`; `push` and `push_at` assume the newest
  step the host's sink has acknowledged. The engine settles on the first frame whose `seen` reaches
  the step it waits for, never on a frame captured earlier, so the model is not shown a picture taken
  before its last action took effect. A host whose actions take a long time (a robot's move) also
  draws "move #N running" or "done" into the picture itself (section 11), because the model reads
  pictures, not metadata.
- **Resize (owner).** The picture size is fixed for the whole call, because it goes into the request when
  the call opens. A surface that changes size mid-call is scaled into that size with its aspect kept,
  using bars where they no longer match; the next call picks up the new size.
- **One surface per session.** The model sees one picture stream, so a split-screen game combines its
  views into one frame.
- Encoding: on Windows, CPU frames are uploaded and go through the existing Media Foundation encoder
  **(call; builder verifies the pipeline accepts a non-WGC source)**. Elsewhere a portable encoder is
  needed: openh264, which `portos-rtc-receiver` already uses on Linux, so the workspace has it. The
  Roborock container (section 11) needs it for both decode and encode, so it comes in with the
  Roborock, not later.
- **Encoder settings are latency settings** (15.3). Every encoder runs in its low-latency mode: no
  B-frames, no lookahead, one frame in flight, a rate control that caps each frame's size, and no
  large keyframes after the first (a keyframe only when the server asks for one, or periodic intra
  refresh where the encoder has it). The queues between capture, scale, encode and send hold one
  frame each and newest wins. Today's Media Foundation settings are checked against this list as part
  of the budget table (15.2).

### 5.4 Text and human activity (inputs, set up in the config)

These replace the earlier `Call::say` and `Call::user_input` **(owner: inputs are channels the user
pushes into, set up at configuration time)**.

```rust
pub fn text_in() -> (TextIn, Text);
impl Text {                                        // Send + Sync + Clone
    pub fn push(&self, text: &str) -> Result<(), TextError>;   // Empty | TooLong { max_bytes } | Full
}

pub fn activity() -> (ActivityIn, Activity);
impl Activity {                                    // Send + Sync + Clone
    pub fn touched(&self);                         // a human used the controls just now
}
```

- `instructions(..)` is fixed setup text that goes into the session context when the call opens.
  `Text::push` is what the user says to the agent during the call, as text.
- Text pushed before the call is open is held in a bounded queue and sent once the server is ready
  (today the core drops text that arrives before `session.created`, and `say` waits instead). Each
  item keeps today's limits (`TEXT_EMPTY`, `TEXT_TOO_LONG` with `maxBytes`). Delivery is reported as
  `Event::Text { delivered | dropped }`.
- `Activity::touched` makes the agent back off, exactly as physical input on the desktop does (the
  input epoch bump and the quiet periods). The Windows add-on feeds it from its hooks; a game feeds it
  when the player touches the controls. With no activity channel there is no back-off.
- The Wifedive plugin's `say` message keeps its behaviour (start a call if none runs, wait for it to
  open, then say): the plugin starts a call and pushes into its `Text`.

### 5.5 Input (actions out)

```rust
pub trait InputSink: Send + 'static {
    fn send(&mut self, input: Input) -> Result<(), InputError>;
    /// Steps meant to land together (on one game tick). The default sends them one by one.
    fn send_batch(&mut self, inputs: &[Input]) -> Result<(), InputError> {
        inputs.iter().cloned().try_for_each(|i| self.send(i))
    }
    /// Let go of everything held: on interrupt, call end, panic, and at the next start after a crash.
    fn release_all(&mut self);
}

#[non_exhaustive]
pub enum Input {
    PointerMove { to: Point },              // surface pixels
    ButtonDown(Button), ButtonUp(Button),   // Left, Right, Middle
    Wheel { dx: i32, dy: i32 },             // 120 per notch
    KeyDown(Key), KeyUp(Key),
    Text(String),                           // at most 16 characters per call; the engine splits
}

#[non_exhaustive]
pub enum Key { Char(char), Enter, Tab, Escape, Backspace, Delete, Space,
               Up, Down, Left, Right, Home, End, PageUp, PageDown,
               Shift, Control, Alt, Meta, F(u8), /* ... */ }
```

- The host only receives primitive steps. The engine keeps everything that turns a model command into
  steps (double clicks, drag paths and pacing, text chunking, chords, hold/release) and every non-input
  tool (inspect, wait, sleep, confirm, task, memory, ink). This is the stable layer: a protocol change
  edits the engine's translation, not hosts **(owner: stable API, mapped to whatever OpenAI uses)**.
- `send` must not block for long. A host whose action takes seconds (a robot move) returns at once and
  shows its busy state on the surface.
- **Compared with a game's command buffer:** the stream is edge-based. `KeyDown` and `KeyUp` are separate
  steps and held state persists, so "hold W and Shift while moving the mouse" is downs, moves, then ups.
  Steps one model command means to happen together (a hotkey chord's downs, the downs of a `hold`) go
  out as one `send_batch`, so a game can apply them on the same tick. The interrupt check runs between
  batches, never inside one, and `release_all` still lets go of everything. The model itself issues
  commands one after another, so two independent commands never arrive at the same instant.
- The engine checks the interrupt epoch between every `send` or `send_batch`, so "released within 100 ms" holds for any
  sink. The existing internal `InputSink` becomes an adapter: the public trait is wrapped, and the
  Windows sink implements the internal one directly (keeping layout-aware `char_key` and native timing).

### 5.6 Audio

```rust
pub fn audio_in(rate: u32) -> (AudioIn, Samples);   // host pushes f32 mono: samples.push(&[f32])
pub trait AudioOut: Send + 'static { fn play(&mut self, samples: &[f32], rate: u32); }

pub mod audio {
    pub fn default_mic() -> Result<AudioIn, Error>;        // Windows today (WASAPI); macOS/Linux with their add-ons
    pub fn default_speaker() -> Result<impl AudioOut, Error>;
    pub fn wav(path: &Path) -> Result<AudioIn, Error>;
}
```

Audio in and out are independent of the surface. A relay or robot supplies its own pair. (Today's
macOS build has Opus but no device I/O: `portos-skydive-audio` opens devices only through WASAPI.)

**Echo cancellation is the host's job (owner).** `default_mic` on Windows keeps the OS echo
cancellation it has today. A host that feeds its own microphone and speaker must cancel echo itself,
or the agent hears its own voice; the docs say so, and the engine does not ship an echo canceller.

### 5.7 Events, report, errors

```rust
#[non_exhaustive]
pub enum Event { State(State), Speaking(bool), Thinking(bool), Text(TextDelivery),
                 Action { kind: ActionKind, outcome: Outcome }, Task(TaskEvent),
                 Timings(Timings), Ended { reason: EndReason } }

#[non_exhaustive]
pub enum ErrorKind { NotSignedIn, AlreadyRunning, NotInteractive, ConnectFailed, NotOpen,
                     SurfaceGone, Unavailable, OutcomeUnknown, ... }
pub struct Error { kind: ErrorKind, reason: &'static str, message: String }
```

- `reason` keeps today's codes (`SKYDIVE_ALREADY_RUNNING`, `SKYDIVE_NOT_OPEN`, ...), so the plugin maps
  `ErrorKind` to the JSON-RPC code and keeps its wire behaviour byte for byte.
- `OutcomeUnknown` is returned whenever a side effect may have happened (repo rule).
- Events are delivered on an engine thread through a bounded queue; a slow handler drops events and
  counts the drops, and never stalls the loop **(call)**.
- **Poll mode** (the Steamworks `RunCallbacks` lesson): instead of a handler, a host may drain events on
  its own thread, `call.poll_events(&mut buf) -> usize`, once per frame. A game engine then never runs
  its code on a foreign thread. Same queue, same drop accounting.
- Tool-use counts move from `analytics::event::Tool` into `Report` and `Event::Action`, so the plugin's
  analytics read them from there.
- **Logging (owner: ship a filter layer).** The library logs through `tracing` and never installs a
  global subscriber; that is the host's. At debug level str0m and its ICE and DTLS crates print ICE
  credentials, which must never reach a log (invariant I13). The library ships
  `skydive::log::filter()`, a `tracing-subscriber` layer that holds `str0m`, `is`, `dimpl` and
  `sctp_proto` at `info` whatever `RUST_LOG` says (today's worker filter, moved). The CLI and
  `skydive serve` install it; the README and the `Config` docs tell library hosts to add it to their
  subscriber. A test turns on debug logging with the layer and checks no ICE credential appears.

### 5.8 Permission

```rust
pub trait Permission: Send + Sync {
    fn may_act(&self, at: Point) -> Result<(), Refusal>;      // before every pointer step
    fn may_type(&self) -> Result<(), Refusal>;                // before every key/text step
}
Permission::whole_surface()   // inside the bounds: allowed
```

The engine calls it; backends cannot skip it. `skydive-windows` implements it with
`portos_computer_use::DisplayGrant` (display selection, elevated-target refusal), so the desktop's
policy is unchanged and still lives in the computer-use engine (repo rule).

### 5.9 Add-ons fill the same slots

```rust
// Windows desktop: surface, input, activity (from hooks), overlay window, desktop watch, permission, WASAPI
let desk = skydive_windows::desktop(Display::Primary)?;
let config = Config::builder().desktop(desk) /* sets the slots it owns */ .build()?;

// Relay: a remote peer over WebRTC
let relay = skydive_relay::accept(&offer_sdp)?;          // relay.answer() goes back to the peer
Config::builder().surface(relay.surface()).input(relay.input())
    .audio_in(relay.mic()).audio_out(relay.speaker());
```

`skydive::platform::desktop(Display::Primary)` picks the add-on for the OS it is built for, when that
add-on's feature is on.

**The relay's input protocol** borrows the layout of Unreal Pixel Streaming's data-channel input and
fixes its weak spots. A Pixel Streaming player adapter (driving an Unreal app as-is) is later **(owner)**.

- Taken: one ordered, reliable data channel; a one-byte message id, ids grouped by kind (control,
  text, keyboard, mouse, touch, gamepad) with room left in each; fixed little-endian fields; a message
  table the peer sends at connect, so it says which steps it supports and can add its own messages;
  pointer coordinates scaled to 0–65535 across the surface; a text message that feeds `Text`, a
  "human has control" message that feeds `Activity::touched`, and a latency probe that feeds `Timings`.
- Changed: keys are the portable `Key` code (u16) and characters are full `char`s, never a truncated
  byte; strings are UTF-8 with a u16 byte length; only primitive steps travel (the engine already
  expands double clicks and text); one message carries a whole `send_batch`; every step has a sequence
  number the peer acknowledges, so steps unacknowledged when the link drops end as `OutcomeUnknown`;
  an explicit `ReleaseAll`, and the peer lets go of everything when the channel closes.

### 5.10 Filters and subsystems (extending the engine from outside)

An outside developer extends the engine at three levels, the same split Unreal makes:

| Level | What it does | Unreal's equivalent |
|---|---|---|
| Slots | replace a whole module (surface, input, audio, permission) | a custom audio device, an RHI |
| Filters | sit in a pipeline and change what passes | input pre-processors, scene view extensions, submix effects |
| Subsystems | the host's own code, with a lifetime the engine manages | `UEngineSubsystem`, `UGameInstanceSubsystem` |

**Filters (owner: fine).**

```rust
pub trait FrameFilter: Send + 'static { fn apply(&mut self, frame: &mut FrameMut<'_>); }  // in place, before scaling
pub trait InputFilter: Send + 'static { fn apply(&mut self, input: &Input) -> Verdict; }  // Pass | Replace(Input) | Block(reason)
pub trait AudioFilter: Send + 'static { fn apply(&mut self, samples: &mut [f32]); }       // in place

Config::builder()
    .frame_filter(BlurRegions::new(rects))     // e.g. hide private areas before they are encoded
    .input_filter(NoTypingInto::new(..))       // generalises today's test-only veto (edge/veto.rs)
    .audio_filter(Direction::In, Denoise::new())
```

- Filters run on the engine's threads and must not allocate or block; they run in the order added.
- The safety rules come after the filters, so a filter cannot skip them: `Permission`, the interrupt
  check and `release_all` see the filtered step, and `release_all` is never filtered. A blocked step
  is reported to the model as a refused action with the filter's reason.

**Subsystems.** Each one declares up front what it reads, what it writes and what it needs, and the
engine checks the declaration when the config is built:

```rust
pub trait Subsystem: Send + Sized + 'static {
    type Config: Send + 'static;
    fn declare(config: &Self::Config) -> Declaration;          // what it reads, writes and needs
    fn start(config: Self::Config, ctx: SubsystemCtx) -> Result<Self, Error>;  // gets only what it declared
    fn on_event(&mut self, event: &Event) {}
    fn stop(&mut self) {}
}

impl Subsystem for Coach {
    type Config = CoachConfig;
    fn declare(c: &CoachConfig) -> Declaration {
        Declaration::new("coach")
            .scope(Scope::Call)                                    // or Scope::Session
            .reads(Reads::ACTIONS | Reads::STATUS | Reads::TASKS)  // only these events reach it
            .frames(FrameTap::every(c.interval, Size::new(320, 200)))  // small copies, from its own pool
            .writes(Writes::TEXT)                                  // may push text; nothing else
            .after("metrics")                                      // start order and event order
            .queue(64)                                             // its event queue; overflow is counted
            .memory(2 << 20)                                       // its pool budget, from the session allocator
    }
    // ...
}

Config::builder().subsystem::<Coach>(CoachConfig { interval: Duration::from_millis(500) })
```

- **It gets only what it declared.** `ctx.text()` exists only with `Writes::TEXT`; only the declared
  event kinds are queued for it. A subsystem that reads nothing costs nothing.
- **Mistakes fail `build()`**, not a call: a missing `after` name, a cycle, a second producer of frames,
  or memory over the session budget.
- **Readable:** the engine's published views only: events by kind, status, timings, tasks, call
  history, small frame copies, audio levels, and the input steps sent (for audit). Never core state.
- **Writable:** the host's own channels only: text, activity, and frames when it is the surface's
  producer.
- **Never on the decision loop.** The loop is a deterministic fixed timestep with no allocation.
  Subsystems run on their own thread and get events through their bounded queue; they act only by
  pushing into channels, like any host.
- **Lifetime.** `Scope::Session` subsystems live as long as the session; `Scope::Call` ones are started
  when a call opens and stopped when it ends. Their memory is a pool (`Pool::Subsystem(name)`) from
  the session's allocator, allocated at start and checked by the leak test.
- **Not swappable:** guard, lifecycle, batches and memory accounting are the protocol. Changing them
  means changing the engine, as in Unreal you extend the renderer through its interfaces.
- The proof that it works: Wifedive's analytics, perf publishing and attribute watcher become three
  subsystems that read events and status and write nothing.

### 5.11 Wrappers (one decorator pattern for every slot)

Every slot is a trait, and every trait can be wrapped by a generic type that implements the same trait
**(owner: wrappers)**. Wrappers nest, are zero-cost when unused, and need nothing from the engine:

```rust
struct Timed<S> { inner: S, stats: Arc<Stats> }
impl<S: Subsystem> Subsystem for Timed<S> {
    type Config = S::Config;
    fn declare(c: &S::Config) -> Declaration { S::declare(c) }
    fn start(c: S::Config, ctx: SubsystemCtx) -> Result<Self, Error> { /* time S::start, wrap */ }
    fn on_event(&mut self, e: &Event) { let t = Instant::now(); self.inner.on_event(e); self.stats.add(t.elapsed()); }
}

Config::builder()
    .subsystem::<Timed<Coach>>(coach_config)
    .input(Logged::new(Timed::new(my_sink)))          // InputSink wrappers
    .storage(Counting::new(storage::Dir::new(path)?)) // Storage wrappers (5.12)
    .memory(Memory::builder().allocator(alloc::Counting::new(alloc::System)))  // already a wrapper (8.1)
```

- The library ships `Timed<T>` (call count, time, worst), `Counting<T>` (bytes and operations) and
  `Logged<T>` (a `tracing` event per call, no payloads) for the slot traits: `InputSink`, `AudioOut`,
  `Storage`, `Signaller`, `PoolAllocator`, `Subsystem` and the three filters.
- **The engine also times every subsystem and filter it dispatches**, so "which one costs the most"
  needs no wrapper (5.15). Wrappers are for the host's own measuring, logging, retries or policy.
- A wrapper cannot get around the safety rules: they apply outside every slot (5.10).

### 5.12 Storage: no disk writes unless the config passes storage in

**(owner)** The engine writes nothing to disk, and reads nothing but what the config names, unless the
host passes a `Storage` in. A CLI run with no storage leaves the disk exactly as it was.

```rust
pub trait Storage: Send + Sync + 'static {
    fn read(&self, key: &str) -> Result<Option<Vec<u8>>, StorageError>;
    fn replace(&self, key: &str, bytes: &[u8]) -> Result<(), StorageError>;   // atomic: old or new, never half
    fn append(&self, key: &str, bytes: &[u8]) -> Result<(), StorageError>;    // durable when it returns
    fn stream(&self, key: &str) -> Result<Box<dyn Write + Send>, StorageError>; // large, write-once (recordings)
    fn remove(&self, key: &str) -> Result<(), StorageError>;
    fn list(&self, prefix: &str) -> Result<Vec<String>, StorageError>;
}

storage::Dir::new(path)?   // today's behaviour: atomic replace with write-through, retried on sharing errors
storage::Memory::new()     // in RAM; gone when dropped
// wrappers: Counting, Timed, Logged, ReadOnly, Quota(bytes); a host may add Encrypted, Remote, ...

Config::builder()
    .store(Store::on(storage.scoped("store")))           // tasks, memory, history (default: in memory)
    .held_input_log(storage.scoped("held"))              // crash recovery of held keys (default: off)
    .recording(Recorder::to(storage.scoped("rec")))      // traces, media, memory dumps (default: off)
    .storage_all(storage)                                // shorthand: all three, under those prefixes
```

Every disk write today, and where it goes:

| Written today | Module | After |
|---|---|---|
| `store/state.json`, `state.log`, temp and refused markers | `edge/store/{disk,log,fallback}.rs` | `Store` on the host's `Storage`; default `Memory` (today's no-data-dir behaviour) |
| `skydive-held.json` and its write probe | `ledger_file.rs` | `held_input_log`; default off |
| recordings and traces (JSON lines, history, memory, WAV) | `trace/files.rs`, `trace/files/media.rs` | `Recorder`; default off |
| `skydive-own.json` (the droid's windows) | `own_file.rs` | the Wifedive plugin (Port OS-specific) |
| analytics files | `analytics/files.rs` | the Wifedive plugin |
| call summaries (JSON lines and a lock) | `portos-computer-use::call_history` | the plugin, from `Report` |
| Delete my data | `delete.rs` | `Store::clear`, `Recorder::clear`; the plugin's delete calls them |

- The only read outside `Storage` is the credentials file, and only when the host picks
  `Credentials::codex()` or `codex_file(path)`.
- **Without a held-input log**, a process that is killed (where no `Drop` or panic hook runs) cannot
  release desktop keys at the next start. Virtual surfaces lose nothing; `skydive-windows` documents
  it, and the CLI's desktop mode passes a log when it has `--data-dir`. `Status` reports
  `held_input_recovery: off`.
- **Enforced by two tests.** A source scan (beside the dependency-rule test) fails on any `std::fs`
  write, rename, remove or create outside `skydive::storage`. A process test runs a whole fake-server
  call with no storage in an empty working directory and an empty temp and home, and checks that no
  file appeared anywhere under them.
- The Perfetto exporter (5.15) writes through a `Storage` too.

### 5.13 Speed and settings

```rust
Config::builder()
    .speed(Speed::Fastest)                    // Fastest | Default | Careful
    .tuning(|t| t.video_max_fps(15))          // single overrides on top of the preset
```

- Settings layer like Steam's per-game properties: built-in defaults, then the `Speed` preset, then
  the session's settings, then the call's.
- `Speed` sets the server's `session.computer.reasoning_effort` (the recorded template sends `xhigh`,
  and nothing changes it today) and the local knobs: frame rate, bitrates, inspect size, settle wait
  and prediction. `Default` is exactly today's behaviour.
- The effort goes into the request that opens a call, so a change applies from the next call.
- **Unverified:** which effort values the server accepts, and whether a request that differs from the
  recorded app's is refused. A live check comes before `Fastest` ships.

### 5.14 Actions the host declares (the Steam Input lesson)

```rust
Config::builder().actions(ActionSet::new("drive")
    .action("forward", "Move forward 30 cm", Key::Char('w'))
    .action("rotate_left", "Turn left 45°", Key::Char('a'))
    .action("happy", "Play the happy sound", Key::Char('1')))
```

- Games publish named actions grouped in sets that switch with context, the way Steam Input does; the
  model still uses only keyboard and mouse. The engine writes "how to drive this" into the
  instructions from the set, so hosts do not hand-write key legends.
- `call.set_actions("menu")` switches sets during a call: the engine tells the agent as text.
- Names resolve to handles when the config is built (Steam's action handles), so nothing is looked up
  per frame.

### 5.15 Performance and tracing

Much of this exists already: per-call latency lanes with stage timings and percentiles, the slowest
actions, a stall histogram, a local trace with a bounded queue, and perf publishing. Three layers:

1. **Always-on counters**, cheap and allocation-free: the stages (capture, scale, encode, send, model,
   decode, execute, settle), every filter (latency it adds: median, 99th percentile, worst), every
   subsystem (handler time, queue lag, drops, memory) and every pool. Read through `call.status()`,
   `Report` and `Event::Timings`; they answer "where did this 840 ms action go".
2. **Spans through `tracing`** with fixed names (`skydive.encode`, `skydive.subsystem{name}`, ...) and
   the action id as a field, so one action can be followed end to end. The decision loop does not
   open spans: it writes records into the existing trace ring and a lane thread turns them into spans,
   keeping the core free of I/O. The host picks exporters (Perfetto, Tracy, OpenTelemetry) through its
   own subscriber; anything sent over a network is the host's choice, never the library's.
3. **A local exporter**, `skydive::trace::perfetto(storage)`, writing a Chrome-trace file that opens in
   Perfetto (serde_json, already a dependency). On top, a perf display with levels (Off, Fps, Stages,
   Full), like the Steam Deck's performance overlay, for the CLI and the toy game.

Filters sit in the frame, input or audio path, so their time is added latency. Subsystems run off
the loop and cannot delay it; their cost is CPU time and queue lag. The counters report them that way.

### 5.16 Self-check (the Steam Deck Verified lesson)

`skydive check` (and `skydive::check(&config)`) rates an integration Verified, Playable or Unsupported:
text readable at the picture size, input landing where it should, held keys released on `release_all`,
latency the host adds per frame and per step, and storage working when one is passed.

## 6. How a library user and a server integrate

### 6.1 As a library (the toy game)

```rust
let (surface, frames) = skydive::surface(Size::new(320, 240));
let (text_in, text) = skydive::text_in();
let call = skydive::start(Config::builder()
    .credentials(Credentials::codex()?)
    .instructions("You walk around a grid world. Arrow keys move you.")
    .surface(surface).input(GridInput::new(world.clone()))
    .text_in(text_in)
    .audio_in(skydive::audio::default_mic()?)
    .build()?)?;
text.push("walk to the red door")?;
while !call.is_done() {
    world.tick();
    if frames.wanted() { frames.push(world.frame()); }
}
let report = call.end()?;
```

The toy game also runs in CI against the fake server in `portos-testkit`, so it is the integration
test for the public API.

### 6.2 As the Wifedive plugin

`SkydivePlugin` keeps its route and messages. `start-call` builds a `Config` with
`skydive_windows::desktop(..)`, the Codex file from the daemon's `CODEX_HOME`, `Store::dir(instance
data)`, a `Text` that `say` pushes into, and an `on_event` that feeds the attribute watcher, perf
publishing and analytics. Errors map `ErrorKind` to `portos_jsonrpc::error_codes` and exit codes as
today. No user-visible change.

### 6.3 As a server (`skydive serve`)

A local server in `skydive-cli`, loopback only by default:

| Method | Path | What |
|---|---|---|
| POST | `/sessions` | create a session: surface kind (`desktop`, `relay`, `remote-frames`), audio, store, instructions |
| POST | `/sessions/{id}/text` | push text into the session's `Text` |
| POST | `/sessions/{id}/activity` | a human touched the controls |
| GET | `/sessions/{id}` | status |
| DELETE | `/sessions/{id}` | end gracefully |
| WS | `/sessions/{id}/events` | the event stream (JSON) |
| WS | `/sessions/{id}/surface` | for `remote-frames`: binary frames in, input JSON out |

The server is a consumer: it may use any HTTP stack, tokio included, because the engine does not care
(section 9). Auth: loopback plus a per-start token file, like the daemon's local API **(call)**.

## 7. Sessions and multiplexing over time

Two levels, which today's `worker::Session` already half-has:

- **Session:** long-lived and named. Owns the surface binding, its input channels, the store (tasks,
  memory, history), credentials, the retry policy and the call history. Hosts at most one live call at
  a time.
- **Call:** one OpenAI realtime connection. Calls come and go inside a session: the user ends one, the
  server ends one, the network drops and the retry policy reconnects. Tasks and memory carry across
  calls through the store, as they do today. The session's `Frames`, `Text` and `Activity` handles stay
  valid across calls, so a host never re-wires them.

```text
server
 ├─ session "desk"     (desktop surface, lease: desktop+mic)  ── call #3 open
 ├─ session "robot"    (relay surface)                         ── idle (call #1 ended)
 └─ session "grid-7"   (remote-frames)                         ── call #12 connecting
```

How several sessions share one process:

- **Threads, not a scheduler.** Each live call has its own ~15 OS threads, so sessions are isolated by
  construction: a slow call cannot delay another's 20 ms audio frame. The server's own threads only
  route commands and events. At about 15 threads a call, tens of concurrent calls are fine; the
  `Spawner` hook (section 9) lets an embedder pin or cap threads if they need hundreds.
- **Memory is per session.** Each session gets its own budgets and allocators (section 8), so a server
  can give each session a fixed slab and see exactly what each holds.
- **Exclusive resources are leased.** The real desktop, the default mic and speaker, and the global
  hotkey can belong to one session at a time; a second request fails with `Unavailable`
  (`reason: RESOURCE_IN_USE`). Virtual surfaces and pushed audio need no lease.
- **Limits.** `max_sessions` and `max_live_calls` in the server config; idle sessions with no store are
  dropped after a timeout; a session with `Store::dir` survives server restarts.
- **Process globals to fix** before two calls may run in one process: the test hooks (`veto`,
  `shutdown_trace`, `panic_knob`) become per-session or stay test-only behind a one-call guard; the
  panic hook stays process-wide (it already handles many sessions) and is installed only if the host
  opts in (`skydive::install_panic_release()`), because a library must not take over a host's panic
  hook silently **(call)**.
- **Unknown:** whether OpenAI limits concurrent realtime sessions per account. To check before the
  server promises concurrency.

### 7.1 Resuming a saved session

The store holds the tasks, the files (memory), the conversation items (encrypted by the server, opaque
to us) and which conversation it continues. Resuming is opening the same storage again:

```rust
let store = Store::on(storage::Dir::new("~/.skydive/robot")?);   // what's there, or empty
store.summary();     // tasks, notes, item count, last call time: enough for a "Continue" picker
skydive::store::list(&storage::Dir::new("~/.skydive")?)?;        // every saved session under it
store.tasks(); store.files();                                    // read-only views
store.fresh_start(storage)                                       // same tasks and files, no conversation items
Config::builder().store(store)                                   // the next call continues it
```

- **A host cannot write tasks or history into a store.** The server checks an uploaded state against
  the states its own updates produced, so an edited store is refused. Seeding comes from
  `instructions(..)` or pushed text; the agent makes its own tasks.
- **When the server refuses the saved history**, the engine's existing fallback retries without the
  items, then fresh. That becomes `Event::StoreFallback { without_items | fresh }`, so a host can say
  the history was dropped.
- **Unverified:** whether a store loads under another account or on another machine. The guess is the
  items do not and the fallback keeps tasks and files.

## 8. Memory: budgets and allocators

**What Rust allows.** Zig passes an allocator to everything. In Rust that needs the `allocator_api`
feature, which is still unstable: on the pinned toolchain (1.100.0) `#![feature(allocator_api)]` is
rejected (checked). Passing an allocator to every `Vec` would mean nightly, or rewriting collections over
`allocator-api2` (a new dependency), across 70k lines. Rejected.

**What we do instead (owner: the pools are allocatable resources the user sets the allocators for).**
Every session pool takes its memory from an allocator the host passes in at start, Zig-style: one for
all pools, or one per pool. Counting, fixed-slab, arena or pinned allocators all plug in the same way.

### 8.1 The allocator interface

```rust
/// Memory for a session's pools. Safe Rust: an allocation is an owned block, and dropping it gives
/// the memory back to the allocator that made it.
pub trait PoolAllocator: Send + Sync + 'static {
    fn alloc(&self, pool: Pool, bytes: usize, align: usize) -> Result<Block, OutOfMemory>;
}

/// Owned bytes from a `PoolAllocator`. Drop returns them.
pub struct Block { /* Box<dyn BlockMem> */ }
pub trait BlockMem: Send { fn bytes(&mut self) -> &mut [u8]; }

#[non_exhaustive]
pub enum Pool {
    Frames,      // the surface's frame slots (pushed frames land here)
    Pictures,    // scaled pictures waiting for the encoder
    Encoded,     // encoded video packets waiting to be sent
    History,     // the history frame pool (64 MiB today)
    Jobs,        // large-payload decode slots (memory.update chunks)
    Arena,       // the decision loop's bump arena
    AudioIn,     // mic sample rings
    AudioOut,    // speaker sample rings
    Text,        // held text queue
    Events,      // the event queue to the host
    Subsystem(&'static str),  // one per subsystem: its event queue and frame copies (5.10)
}
```

```rust
let counting = Arc::new(skydive::alloc::Counting::new(skydive::alloc::System));
let config = Config::builder()
    .memory(Memory::builder()
        .allocator(counting.clone())                              // every pool
        .pool(Pool::History, Arc::new(Fixed::slab(64 << 20)))     // this one from its own slab
        .budget(Pool::Frames, 3 * 1024 * 768 * 4)
        .build())
    /* ... */;
// later: counting.live(Pool::History), counting.peak(Pool::Frames), counting.allocs(Pool::Encoded)
```

The library ships three allocators **(call)**:

- `alloc::System`: the global allocator (the default).
- `alloc::Counting<A>`: wraps any allocator and counts live bytes, peak bytes and allocations per pool.
- `alloc::Fixed`: one slab taken up front; allocations past it fail.

### 8.2 Rules

1. **Everything is allocated at call start.** Every pool takes its blocks when the call starts, sized by
   its budget (defaults equal today's constants). If any allocation fails, the start fails with
   `Unavailable` (`reason: MEMORY_BUDGET`). Nothing is allocated from a pool mid-call; pools recycle
   their blocks.
2. **No allocation on the hot path after warm-up**, as today. `Frames::push`, `Samples::push` and
   `Text::push` copy into blocks that already exist. The counting-allocator tests cover them.
3. **Leak check.** A test runs a call with `Counting`, ends it, and asserts every pool is back to zero
   live bytes. This also gives a tool for the untracked memory issue (README, known issue 1).
4. **Accounting.** `Status` and `Report` carry live and peak bytes per pool, whatever the allocator.
5. **The process allocator stays the host's choice.** The library never sets `#[global_allocator]`.

### 8.3 What does not go through a pool allocator

Said plainly so nobody expects otherwise:

- Memory owned by the OS or a codec: Media Foundation samples, WGC textures, WASAPI buffers, and later
  VideoToolbox and PipeWire buffers.
- str0m's internal buffers (it allocates on its own).
- The decision core's fixed-capacity state (const-generic rings, allocated once with the session), small
  per-call structures, and thread stacks (their size can be set through the `Spawner`).

These use the process allocator. `Status` reports the core state's size so the total is still visible.

## 9. Agnostic to the coordinator (executor)

**What is true today.** The engine does not run on tokio. It is a pure core on one decision thread,
with I/O on its own named OS threads. Tokio appears in three internal places:

1. **The SDP offer POST** (`session.rs::signal`): reqwest is async, so it runs on a private
   current-thread runtime on its own thread (built that way so `start` can be called from inside a
   host's runtime without panicking). `connect.rs` uses `spawn_blocking` around it.
2. **`spotlight` (Windows)**: `DisplayGrant::open_application` from `portos-computer-use` is async, run on
   a private current-thread runtime.
3. **The plugin layer**: `portos_plugin_sdk::run_stdio`, the attribute watcher, store-view reads, perf
   publishing and analytics. This is the app, not the engine.

**The design:**

- The public API has no `async` and no runtime types. Every method is blocking or non-blocking and is
  safe to call from any thread, including from inside a tokio, async-std or game-engine task.
  `start`, `run` and `Call::end` block (a connect, a graceful stop) and say so; every push and
  `wanted()` never blocks.
- **`Signaller` trait** in `portos-skydive-transport`:
  ```rust
  pub trait Signaller: Send + Sync {
      fn post_offer(&self, endpoint: &Url, credentials: &Credentials, sdp: &[u8]) -> Result<Answer, SkydiveError>;
  }
  ```
  The default implementation keeps today's reqwest-on-a-private-runtime, behind a default feature
  `reqwest-signaller`. A host that wants no tokio in its build turns the feature off and supplies its
  own HTTP. The endpoint check (real credentials go only to chatgpt.com) stays in the engine, outside
  the trait.
- **`spotlight` moves to `skydive-windows`** with its private runtime. The core never sees it.
- **`Spawner` hook** (optional): `fn spawn(name: &str, stack: usize, f: Box<dyn FnOnce() + Send>) ->
  JoinHandle`; default `std::thread::Builder`. Lets a host name, pin, prioritise, size or count threads.
  Threads stay threads; this is not an executor abstraction.
- A test builds `skydive` with `--no-default-features` and checks that `tokio` is not in its
  dependency tree.

## 10. The macOS and Linux add-ons (later projects)

They fill the same slots as `skydive-windows`: surface, input, activity, overlay, desktop watch,
permission and audio. None is built in this project; this section is so the interfaces are checked
against them now.

| Slot | Windows (today) | macOS | Linux, X11 | Linux, Wayland |
|---|---|---|---|---|
| Screen capture | Windows Graphics Capture | ScreenCaptureKit (`SCStream`) | XShm / XComposite | xdg-desktop-portal ScreenCast → PipeWire |
| H.264 encode | Media Foundation (hardware) | VideoToolbox (hardware) | VA-API or NVENC; openh264 fallback | same as X11 |
| Input injection | `SendInput` | `CGEventPost` (mouse, keys, Unicode text) | XTest | portal RemoteDesktop (libei) |
| Human activity (back-off) | low-level hooks | listen-only `CGEventTap` | XInput2 raw events | **no global input events** (see below) |
| Overlay | layered topmost window | borderless click-through `NSWindow`, excluded from capture | override-redirect ARGB window, empty input shape | wlr-layer-shell (KDE, wlroots); **none on GNOME** |
| Desktop watch | session notifications, secure desktop | screen-lock notifications, secure input (`IsSecureEventInputEnabled`) | logind over D-Bus | logind over D-Bus |
| Permission refusals | UAC / elevated windows (`portos-computer-use`) | system dialogs (SecurityAgent), secure input fields | polkit agent windows | not visible to clients |
| Audio | WASAPI with OS echo cancellation | CoreAudio, VoiceProcessingIO for echo cancellation | PipeWire / PulseAudio, echo-cancel module | same |
| User consent | none | TCC: Screen Recording, Accessibility, Input Monitoring, Microphone | none | portal dialogs (restore token to skip next time) |

What would bite:

- **macOS permissions are tied to the code signature.** Unsigned or re-signed builds lose their
  Screen Recording and Accessibility grants and prompt again. Release signing is deferred today, so a
  macOS add-on needs signing first.
- **Wayland cannot see the human's input globally.** That breaks the "back off when a human touches the
  controls" rule unless the process can read `/dev/input` (the `input` group) through libinput. Options:
  require the `input` group, or refuse desktop control on Wayland without it. It must not silently run
  without back-off (anti-goal).
- **GNOME has no overlay protocol for clients**, so ink and spotlight cannot be drawn over the desktop
  there. The call still works; drawing tools fail with a clear reason.
- **Linux needs a software encoder fallback** (openh264, the same new dependency as portable virtual
  surfaces), because hardware encoders vary by GPU and driver.
- Window and elevation info for `Permission` comes from `CGWindowListCopyWindowInfo` on macOS and from
  EWMH properties on X11; Wayland exposes neither, so permission there is "the granted display" only.

Virtual surfaces (games, relay) need none of this on macOS or Linux: only the portable encoder.

## 11. The Roborock POC

```text
┌────────────────────────────┬───────────┐
│                            │ [ ▲ Fwd ] │
│   live camera              │ [◀] [▶]   │
│   (held camera session)    │ [ ▼ Back ]│
│                            │ [⟲ Spin ] │
│                            │ [☺][☹][!] │
├────────────────────────────┴───────────┤
│ move #12 running · last done #11 · 14:02:07.31 │
└────────────────────────────────────────┘
```

**The robot (checked 2026-12-19).** The owner's Roborock S8 MaxV Ultra is a Port OS Cloud route from
the Roborock provider. It takes `remote-control` (`start-session`, `move`, `stop-session`,
`end-session`), `rtc-session` (`initiate-session-with-offer`, `disconnect-session`),
`media-player/play-audio`, `snapshot/get-snapshot` and `spatial` (pose). So the camera, the moves
and the sounds are all there. The route and endpoint IDs go in the container's config, not in this
document.

**Port OS from Rust, with the `port` CLI as the reference (owner).** The controller talks to Port OS
Cloud itself, in Rust; the backend's Go `port` CLI is read for the wire format, not run.

- **Messages.** A small controller client (new, in `portos-cloud`) sends one capability message to a
  route and waits for its reply: `remote-control/start-session`, `move`, `end-session`,
  `rtc-session/initiate-session-with-offer`, `disconnect-session`, `media-player/play-audio`. It
  signs in with this computer's existing Port OS link (the owner confirmed the link may send messages
  to the owner's devices). The token stays `Secret` and is never logged.
- **Camera directly.** The controller is the WebRTC offerer to the robot's `rtc-session` (str0m). The
  Roborock plugin's answer carries the TURN server and credentials Roborock gives it, because the
  robot is behind the house's NAT. str0m has no TURN client, so a small sans-IO TURN client
  (allocate, permission, refresh, send and data indications; no new dependency) sits in front of str0m
  and adds a relayed candidate **(owner: TURN is fine)**. The camera's H.264 is decoded with openh264
  (Linux) or Media Foundation (Windows).
- **Audio both ways.** The camera session's audio is sendrecv (the plugin's robot voice chat). The
  robot's microphone becomes the agent's audio in; the agent's voice and the droid sounds are mixed
  into the robot's speaker. Echo is the host's job, so the example gates the robot's microphone while
  it plays anything.
- **Moves.** One move at a time with `waitForResult`; a move during another is refused
  (`remote_control_move_in_progress`); a running move cannot be preempted; the device drops remote
  control after about 30 s without a move and the next move re-enters it.

**One robot interface, two robots.** `examples/roborock` talks to a `Robot` trait with exactly those
messages and that camera session. The simulated robot (milestone 2) implements the same messages with
the same rules (one move at a time, no preemption, a busy sound) and answers the same SDP offer with a
real local WebRTC session streaming its rendered view, so moving from the simulator to the real robot
changes only which robot is configured.

**What the model sees and does.** The surface is the panel above: the camera picture, the buttons and
a status line, composed by the example into one frame and pushed with `push_seen` (5.3).

- **Click moves:** a click on a drive button, or a tap of an arrow key, is one short move (about
  0.3 m, or 30° for a turn) **(call: step sizes)**.
- **Hold moves:** a button held down with the mouse, or an arrow key held with the model's hold
  tool, drives continuously: the example sends the next short move as soon as the last one replies,
  until the release. A running move cannot be stopped, so the robot stops at most one move after the
  release. `release_all` sends no new move.
- **Sounds:** the three buttons, or keys `1`–`3`, play the clips. The buttons grey out while a clip
  plays.
- **Stale pictures:** the status line names the move running and the last one done, and the example
  passes the last move whose reply has come as the frame's `seen`, so the engine settles only on a
  picture taken after the move finished (5.3, 15.3).
- **Instructions:** a short text from the config tells the model what the panel is, what each button
  and key does, that a move cannot be stopped once sent, and to look at the status line before acting.
- **Text in:** the CLI reads lines from standard input into the session's `Text` channel.
- **Voice:** off for the POC: the container has no speaker, and the agent's replies are printed. Voice
  through the robot comes with way 2, which carries audio back **(call)**.

**Droid sounds (owner: three):** `Happy` (rising chirps), `Sad` (falling whistle), `Alarm` (fast
warble), generated in code from sweeps and warbles and mixed into the camera session's outgoing audio.
`media-player/play-audio` is the fallback when a session has no audio. No film audio is bundled.

**Start and stop.** On start the example starts the robot's remote-control session, opens the camera
session, waits for the first picture, then opens the call. On stop (the CLI's stop, Ctrl-C or a
`SIGTERM` from Docker) it ends the call, sends no new move, ends the remote-control session and
disconnects the camera **(call: the robot stays where it is; a setting sends it to the dock)**.

**Latency.** About a second per round trip (camera → OpenAI → click → Port OS → robot), click-to-step.
The example measures it end to end (15.3): from the frame the model acted on (its capture time), to the
move sent, to the move's reply, to the first pose change the hold reports, to the first frame captured
after it.

### 11.1 Where it runs: a small container

**(owner: a cheap Docker container.)** The same image runs in Docker Desktop on the owner's computer
and on a small cloud VM.

- **Image:** a slim Debian base with the `skydive-roborock` binary (Linux, openh264 for decode and
  encode). No GPU, no display, no sound devices, no ffmpeg, no `port`.
- **Mounts:** the config (robot endpoint, instructions, step sizes) read-only; the Codex `auth.json`
  read-only (`Credentials::codex_file`); the Port OS link read-write and shared with the desktop,
  never copied: a token refresh rewrites the grant, and two holders of a spent refresh token can get
  the link revoked (found while building M4). Skydive itself writes nothing
  unless a recording or store directory is mounted and named in the config (5.12).
- **Network:** outbound only: chatgpt.com over HTTPS and OpenAI's WebRTC media over UDP; Port OS Cloud
  over HTTPS; the robot's camera through Roborock's TURN server. No inbound port.
- **Secrets:** neither token is baked into the image or printed; real Codex credentials still go only
  to chatgpt.com.
- **Licence:** openh264 built from source is not covered by Cisco's H.264 patent licence (the same
  reason the Linux packages leave out the rtc-receiver plugin). The image is for the owner's own use
  until that is settled.

**On a VM.**

- **Size:** a small general-purpose size with 2 vCPUs, not the burstable B-series: a B-series VM
  spends CPU credits above its baseline and is throttled to the baseline when they run out [20], which
  shows as sudden latency in the middle of a call. Whether 2 vCPUs are enough (decode, compose, encode
  at the send rate) is settled by the budget table.
- **Region:** chosen by measurement, not by guess. `skydive check --net` reports the round trip to
  chatgpt.com's signalling, to OpenAI's media candidate, to Port OS Cloud and to the relay. Where
  OpenAI's media servers are is not published.
- **Scheduling (15.3):** pin the container to its cores (`--cpuset-cpus`), let the `Spawner` give the
  decision loop and audio threads real-time priority (`--cap-add SYS_NICE`), raise the memlock limit,
  and touch every pool's pages at call start so the first frames take no page faults.

## 12. Order of work

Each step ships with build, test, clippy and fmt green, and Wifedive unchanged.

**Milestones (owner, 2026-12-19).** The work ships as four milestones, each merged to main when its
gate is green. Recording and timing come in at milestone 2, not at the end, so every later milestone
is measured from its first run.

| # | Milestone | Done when |
|---|---|---|
| M1 | **The abstraction, everything still working.** The `skydive` crate with the public API (`Config`, surface and `Frames` with `push_seen`, `InputSink` and portable `Key`, `Text`, events, `Storage`, `Credentials`), built over today's engine through its existing `SessionDeps` seam. Wifedive unchanged. | build, test, clippy and fmt green; Wifedive's full suite passes; the fake-server test runs a call through the facade |
| M2 | **A simulated robot in a simulated world, with the controls and video.** The simulated robot answers the robot messages with the real rules and streams its first-person view over local WebRTC; `examples/roborock` composes it with the panel; recording (video and audio as received, the picture sent, the timeline) and the per-action timeline. | the panel drives the simulated robot by hand and by script; a recording plays back; timings are reported |
| M3 | **The agent driving in the simulator.** A real Skydive call drives the simulated robot through the panel, with click and hold moves, sounds, the status line and `seen`. | the agent reaches a target in the simulated room; the timeline splits network, model (estimated) and action time |
| M4 | **The agent driving the real robot.** The Port OS controller client, the TURN client, the robot's camera and audio over WebRTC, the robot's microphone to the agent, and the container image. | the agent drives the Roborock from the container, with recordings and timings |

The steps below are the engine-side work; M1 is steps 1 and 2 done as a facade over the engine
(files move later, once nothing else is changing in them), plus the parts of step 4 the robot needs.

1. **Carve the engine.** Create `skydive`; move the engine modules out of `portos-skydive` (git mv).
   Replace `RpcError`, `Refusal` and `error_codes` in the engine and transport with `skydive::Error`
   (same reason strings); the plugin maps them. Move tool counts and the store view's analytics use
   out of the engine. Put `Permission` in front of `portos-computer-use`. Add the dependency-rule test
   with its allowlist, and extend the docs test to `skydive*`.
2. **Wifedive on the facade.** The plugin builds `Config` and holds a `Call`; `say` pushes into a
   `Text`; the attribute watcher, perf and analytics read events and status. **(call)** "Unchanged"
   means behaviour, not files: the integration tests that import engine internals (about 250
   `use portos_skydive::` lines) move with the code to `skydive`, `crates/portos/tests/skydive_matrix.rs`
   and the test matrix doc are updated to the new paths, and no test's assertions change.
   `portos-skydive` does not re-export engine internals.
3. **`skydive-windows`.** Gather the Windows edges (capture, MF encode, `SendInput` sink, hooks feeding
   `Activity`, desktop watch, overlay window, spotlight, WASAPI, grant) behind `desktop(..)`.
4. **Public channels and memory.** `surface()`, `Frames`, scaling, the public `InputSink` adapter and
   portable `Key`, `text_in()`, `activity()`, `audio_in()`, `AudioOut`, `Memory` with `PoolAllocator`
   and the three allocators, the leak-check test, `Signaller`, `Spawner`, `push_at`, the log filter
   layer, filters and subsystems (Wifedive's analytics, perf and attribute watcher move onto them),
   wrappers, `Storage` with the no-write tests (the own-windows file, analytics files and call
   summaries move to the plugin), `Speed`, actions, poll mode, the counters and the Perfetto exporter.
   The dependency allowlist is empty at the end of this step.
5. **Toy game and CLI.** `examples/grid-game`, `skydive run --demo grid`, the fake-server
   integration test, the budget table and the perf regression test (15.2), and `skydive check`.
6. **Roborock POC (section 11).** `examples/roborock` with its panel, click and hold moves, three
   sounds and status line; the simulated robot first (M2, M3), then the real one through the Port OS
   controller client and TURN (M4); the container image (11.1).
7. **`skydive serve`.** Sessions, leases, limits, the HTTP and WebSocket API.

Later: `skydive-relay`, `skydive-macos`, `skydive-linux`, zero-copy GPU
frames, a C ABI, the repository move, the public name.

## 13. Open questions for the owner

1. **The public name** (section 4).

Resolved: **the robot's camera.** The Roborock route offers `rtc-session`, `remote-control`,
`media-player/play-audio` and `snapshot` (checked 2026-12-19). **How video reaches the engine
(owner):** directly, from Rust, over the robot's own camera session with TURN (section 11).

Resolved: **sign-in (owner).** The library uses whatever token and account it is given, and has no
sign-in flow of its own. Credentials are the host's job:

```rust
Credentials::codex()                         // $CODEX_HOME/auth.json, else ~/.codex/auth.json (today's reader)
Credentials::codex_file(path)
Credentials::token(access_token, account_id) // static; a 401 ends the call with NotSignedIn
Credentials::from_source(impl CredentialSource)  // host refreshes on 401 (`refresh(&rejected)`)
```

Values stay `Secret` (never printed), and real credentials still go only to `https://chatgpt.com`
(the endpoint check stays in the engine). The CLI uses `Credentials::codex()` and, when no file is
found, fails with `NotSignedIn` and tells the user to sign in with Codex. Whether a given deployment is
allowed under OpenAI's terms is the host's responsibility; the README says so.

## 14. Left to the builder

- Exact module boundaries when moving `edge/` (which edges are portable and which go to
  `skydive-windows`), as long as the dependency rule holds.
- How CPU frames enter the Media Foundation pipeline (upload path, colour conversion).
- The full `Key` list (cover everything the model's keymap tool can name).
- Event queue size and drop accounting details.
- Exit codes for new error kinds in `crates/portos/src/exit.rs`, and updates to
  `docs/reference/errors.md`, `docs/guides/cli.md` and `docs/reference/config.md` in the same change.

## 15. Game-systems engineering principles, applied

Game engines have spent decades on the problem this library has: hard deadlines (an audio frame every
20 ms, a release within 100 ms), many producers running at different rates, and no tolerance for a
pause. Each principle below says where it comes from, what the engine already does, and what this
design adds. Numbers in brackets point to section 16.

| Principle | Already true | This design adds |
|---|---|---|
| **Fixed timestep, decoupled from other rates** [1][2] | the core is a 200 Hz fixed-step, sans-IO loop; each frame is stamped once (I8) | the host's render rate never drives the engine: `Frames::wanted()` pulls at the send rate; `push_at` keeps capture time exact (5.3) |
| **Frame budgets** [3][8] | the audio frame and the 100 ms release are hard limits, tested | every stage gets a written budget in ms; `Status` reports spend against it; a fake-server perf test fails on a regression (see below) |
| **No allocation in steady state: pools and arenas** [2][3] | fixed rings, bump arena, 64 MiB frame pool, counting-allocator tests | all pools come from the host's allocators, allocated at call start, checked by the leak test (8) |
| **Data locality** [2][4] | fixed-size records in rings; frames copied once into a slot | keep hot loops over contiguous arrays (histograms, rings); zero-copy GPU frames later (5.3) |
| **Double buffer, newest wins** [2] | the tasks view reads the last snapshot without the writer's lock | `Frames` is a newest-wins slot; `Status` is published the same way |
| **Bounded event queues that never stall the producer** [2] | every lane is a bounded ring; full is reported | the host's event queue and each subsystem's queue drop and count, never block (5.7, 5.10) |
| **Service locator with a null service, decorated** [2] | test fakes stand in for every edge | every slot has a do-nothing or in-memory default (no storage means no disk writes) and wrappers for logging and timing (5.11, 5.12) |
| **Subsystems with managed lifetimes** [14] | the engine's own lanes start and stop with a call | `Subsystem` with a declaration and a scope (5.10) |
| **Determinism makes replay possible** [16] | the core replays in tests from recorded inputs | a recording from the field reproduces a bug on a desk; replay stays a test tool |
| **Hot and cold paths apart** [3] | store writes, traces and analytics run on their own lanes | the decision loop, input and audio paths do no logging, locking, allocation or file I/O; spans are made off the loop (5.15) |
| **Timelines, not averages** [6][7][8] | per-stage percentiles, slowest actions, a local trace | `tracing` spans per action, a Perfetto exporter, perf display levels (5.15) |
| **Measure latency without coordinated omission** [13] | percentile histograms per stage | every latency is measured from when the work was *due* (the action's scheduled time, the frame's capture time), not from when a thread got to it, so a stall counts against every sample it delayed; histograms keep the worst case |
| **Utilisation, saturation, errors for every resource** [12] | ring-full and overflow reports | each pool, queue and thread reports all three: bytes live and peak, full or dropped, failures (8, 5.15) |

### 15.1 Scaling

- **Share nothing between sessions.** Each call has its own threads, pools and storage (7); nothing a
  slow session does can take another's deadline.
- **Threads, not a job system, for now.** Game engines spread a frame's work over a fiber or job
  system [5] because their work is throughput-bound. A call here is latency-bound and mostly waiting
  on I/O, and isolation matters more than packing, so one set of threads per call stays. If a server
  needs hundreds of sessions, the place to add a shared job pool is the CPU-heavy work (scaling,
  software encoding) behind the `Spawner` (9), not the decision loop.
- **Admission control.** `max_sessions`, `max_live_calls` and the exclusive leases (7) refuse new work
  up front rather than letting every call get slower.
- **Degrade in a fixed order under load**, the way games drop resolution before dropping frames: first
  the context video's frame rate and bitrate, then the inspect size, then subsystem frame copies.
  Never the decision loop, input, `release_all` or audio. The pace already lowers the frame rate; the
  rest is new and reported as `Event::Degraded { what }`.

### 15.2 Budgets and the regression test

The builder writes a budget table from measurements on the reference machine before step 4 ends:
per-tick time of the decision loop (5 ms at 200 Hz is the ceiling), scale, encode, send, execute,
settle, each filter, and host frame readback. The fake-server integration test (step 5) runs a fixed
script and fails when a stage's 99th percentile or worst case goes over its budget, or when any
steady-state allocation appears.

### 15.3 What the first review missed

A review of the design as a whole (2026-12-19) found that it tuned what was easy to measure and left
out several things game and streaming teams learn early. Each is now in the design:

1. **Find the critical path before tuning anything** [17]. The engine is tuned in microseconds (a 200 Hz
   loop, no allocation), but a robot move costs about a second, most of it the model, the network and
   video. Speeding up a stage off the critical path changes nothing the user feels. **Added:** one
   end-to-end number, measured like a game's input-to-photon latency: from the capture time of the
   frame the model acted on, through the action, to the first frame that shows its effect. Every
   stage's budget (15.2) is a share of it, and `Report` carries it per action (section 11 lists the
   Roborock's points).
2. **Number the inputs and say which one each picture shows** [19]. Networked games number every
   command, and the server says which command each state reflects, so the client never acts on a
   state from before its own last input. Without it the model can see a picture taken before its move
   finished and send the move again. **Added:** `push_seen` and settling on `seen` (5.3), and the
   status line drawn into the Roborock's picture (11).
3. **Encoder settings and queue depth are latency** [18]. Glass-to-glass delay in a stream hides in
   B-frames, lookahead, large keyframes and buffers, not in the loop. By Little's law the time a frame
   waits in a queue is the queue's length divided by its rate, so a queue "a few frames deep to be
   safe" at 10 frames a second adds hundreds of milliseconds. **Added:** the low-latency encoder list
   and one-frame queues (5.3).
4. **The machine's scheduling is part of the design.** Threads on a shared VM wait for a core, a page
   fault or a waking CPU, whatever the code does. **Added:** pinning, real-time priority through the
   `Spawner`, locked and pre-touched pool memory, and no burstable VM sizes [20] (11.1).
5. **Ship the game, then pull out the engine.** Subsystems, filters, wrappers, Perfetto, poll mode
   and the server were designed before anyone needed them, which delays the moment the real costs show
   up. **Added:** the Roborock-first order (12); the rest is built when something uses it.
6. **Custom allocators cover less than they sound.** The codec, str0m and the OS allocate on their own
   (8.3), and for latency the cost is page faults and cache misses more than allocator speed. That is
   why point 4 pre-touches memory; the pool allocators stay for accounting and the leak test.

## 16. References

1. Glenn Fiedler, "Fix Your Timestep!", Gaffer On Games, 2004. https://gafferongames.com/post/fix_your_timestep/
2. Robert Nystrom, *Game Programming Patterns*, 2014: "Game Loop", "Object Pool", "Data Locality",
   "Double Buffer", "Event Queue", "Service Locator". https://gameprogrammingpatterns.com/
3. Jason Gregory, *Game Engine Architecture*, 4th ed. (memory, concurrency, engine systems). https://www.gameenginebook.com/
4. Mike Acton, "Data-Oriented Design and C++", CppCon 2014. https://www.youtube.com/watch?v=rX0ItVEVjHc
5. Christian Gyrling, "Parallelizing the Naughty Dog Engine Using Fibers", GDC 2015. https://www.gdcvault.com/play/1022186/Parallelizing-the-Naughty-Dog-Engine
6. Tracy Profiler. https://github.com/wolfpld/tracy
7. Perfetto. https://perfetto.dev/
8. Epic Games, "Unreal Insights in Unreal Engine". https://dev.epicgames.com/documentation/en-us/unreal-engine/unreal-insights-in-unreal-engine
9. Valve, "Steam Input" and "ISteamInput Interface", Steamworks documentation. https://partner.steamgames.com/doc/features/steam_controller , https://partner.steamgames.com/doc/api/ISteamInput
10. Valve, "Steamworks API Overview" (`SteamAPI_RunCallbacks`). https://partner.steamgames.com/doc/sdk/api
11. Valve, "Steam Deck and Steam Machine Compatibility Review". https://partner.steamgames.com/doc/steamhardware/compat
12. Brendan Gregg, "The USE Method", 2012. https://www.brendangregg.com/usemethod.html
13. Gil Tene, "How NOT to Measure Latency" (coordinated omission), SpringOne2GX 2013 recording and QCon SF 2015 slides. https://spring.io/blog/2014/06/03/springone2gx-2013-replay-how-not-to-measure-latency , https://videog.infoq.com/downloads/pdfdownloads/presentations/QConSF2015-GilTene-HowNOTtomeasureLatency.pdf
14. Epic Games, "Programming Subsystems in Unreal Engine". https://dev.epicgames.com/documentation/en-us/unreal-engine/programming-subsystems-in-unreal-engine
15. Epic Games, Pixel Streaming frontend (input messages). https://github.com/EpicGamesExt/PixelStreamingInfrastructure
16. Timothy Ford, "'Overwatch' Gameplay Architecture and Netcode", GDC 2017. https://www.gdcvault.com/play/1024001/-Overwatch-Gameplay-Architecture-and
17. Gene Amdahl, "Validity of the single processor approach to achieving large scale computing capabilities", AFIPS 1967. https://doi.org/10.1145/1465482.1465560
18. John D. C. Little, "A Proof for the Queuing Formula: L = λW", Operations Research 9(3), 1961. https://doi.org/10.1287/opre.9.3.383
19. Gabriel Gambetta, "Client-Side Prediction and Server Reconciliation" (input sequence numbers). https://www.gabrielgambetta.com/client-side-prediction-server-reconciliation.html
20. Microsoft, "B-series CPU credit model" (burstable VMs are throttled to their baseline when credits run out). https://learn.microsoft.com/azure/virtual-machines/sizes/b-series-cpu-credit-model

## Appendix A. Compared with Unreal Engine

| Area | Unreal | This design | Note |
|---|---|---|---|
| Input devices | `IInputDevice` modules registered as modular features | `InputSink` slot | gamepads deferred (owner) |
| Input mapping | Enhanced Input: actions, mapping contexts, triggers | none; the host maps keys | a small optional helper later (Roborock's panel is one) |
| Input interception | `IInputProcessor` pre-processors | `InputFilter` (5.10) | |
| Command buffers | game → render thread → RHI command lists | edge-based steps, `send_batch` | we do not render |
| Video in | Media Framework; Pixel Streaming sends frames over WebRTC | `Frames`, `push_at`, relay | |
| Custom rendering | `ISceneViewExtension` | `FrameFilter` (5.10) | |
| Audio | Audio Mixer platform interface, submixes, effects | `AudioIn`/`AudioOut`, `AudioFilter` | echo cancellation is the host's |
| Subsystems | `USubsystem` family with managed lifetimes | `Subsystem` with a declaration (5.10) | |
| Modules | `IModuleInterface`, plugins found at load time | Cargo crates and features | runtime loading comes with the C ABI |
| Memory | swappable `FMalloc`, LLM tags, `FMemStack` | pool allocators, `Counting`, bump arena | |
| Threads | named threads, task graph | named threads, `Spawner` | |
| Settings | console variables, changeable at runtime | `Tuning`, fixed at start | a few live settings may come later |
| Tracing | Unreal Insights | `tracing`, `Timings` events, the log filter layer | |
| Replay | replay system | deterministic core replay in tests | exposing recording is later |
| Platform layer | HAL / `FPlatform*` | one add-on crate per OS | |

## Appendix B. Lessons taken from Steam

| Steam | Lesson | Where |
|---|---|---|
| Steam Input action manifests and action sets | hosts declare named actions; sets switch with context | 5.14 |
| Steamworks `RunCallbacks` on the game's thread | poll mode for events | 5.7 |
| action handles looked up once at init | names resolve to handles at `build()` | 5.10, 5.14 |
| global settings, per-game overrides | defaults, preset, session, call | 5.13 |
| Steam Deck performance overlay levels | one set of counters, shown at levels | 5.15 |
| Steam Deck Verified | `skydive check` rates an integration | 5.16 |
| Steam Cloud saves, resume where you left off | stores are opened by name, summarised, continued | 7.1 |
