# Skydive on Windows — architecture plan

Status: proposed (2026-12-15), revision 4 (fixed-step loop core; milestones to the piano demo; full desktop by
default; the `wifedive` fork; Mac-to-Windows alternatives); updated 2026-12-16 with the answers to
our open protocol questions (§13)
Companion documents: [internal architecture options](skydive-architecture-options.md), [core spec: systems, order, timing and state](skydive-core-spec.md), [customer experience](wifedive-cx.md), [PRFAQ](wifedive-prfaq.md) and the
[README draft](wifedive-readme-draft.md). macOS, Linux and the Azure VM: the [platform plan](skydive-platform-plan.md).
Inputs:

- protocol notes on the macOS client (its architecture, protocol rules and gaps, a Python model
  client, the TLA+ models now in `docs/spec/tla`), and the golden recordings (18 scenarios, 33
  recordings, 282 checks, all passing under the recorder's own evaluator); most recordings were made
  with the recorder's own Python client, not the Mac app. The recordings are kept outside this
  repository ([TESTING](development/TESTING.md#skydive-goldens));
- three drawings made after talking to the agent (2026-12-14): the voice architecture overview, the agent's
  own list of its controls and observations, and its recorded request → result payloads for every control
  it could exercise ("recording-tool-calls"). They are the agent's self-report, not a wire schema, but they
  are the best list we have of what the model believes it can do;
- answers to our open protocol questions (2026-12-16): binding where they state what the Mac app
  does, advisory where marked unverified. Analytics and open source were left open.

This plan says how a Windows Skydive client is built, how it is split into components, which invariants
hold it together and how they are enforced, and how every tool the agent can call is tested. The wire
details stay in the core spec and in the goldens, which are the executable spec.

## 1. Decisions

1. **Rust, in an open-source fork of portos-desktop called `wifedive`.** A bundled plugin worker
   `portos-skydive` around a sans-IO protocol core `portos-skydive-core`. It reuses what already ships in
   portos-desktop on Windows: str0m WebRTC, Opus and WASAPI audio, Media Foundation, `SendInput` and
   capture, the computer-use policy engine, the pinned Codex for ChatGPT credentials, the tray, the
   per-user MSI and the test kit (§12 says why not the C#/.NET plan). The product, binary, tray and
   installer are named `wifedive`; the crates keep their `portos-` names so upstream changes keep
   merging cleanly.
2. **Identify as macOS for now** (owner's decision, 2026-12-16). The client sends the recorded macOS
   session body, `User-Agent` and client version, so the goldens replay and the server behaves as
   recorded. The identity lives in one profile file (§7), and the Windows side translates Mac keys and
   hotkeys. A `platform: "windows"` profile is a later option that needs a G3 comparison first.
3. **A fixed-step loop of small systems, no session blob.** One 200 Hz loop per session runs small
   systems in a fixed order; each owns a private state and talks only through typed queues that are
   empty at the end of every tick (§4).
4. **Invariants are enforced by tooling, not review.** Clippy configuration, architecture tests,
   runtime invariant checks and property tests (§6).
5. **Full desktop by default.** A session sees and controls one whole display (the primary one
   unless the user picks another). Limiting a session to one window is a P1 option (§9).
6. **One tool catalogue drives the tests.** Every command, ink tool, hotkey, named key and result status
   the agent can produce is a row in a catalogue; a test fails if any row lacks a test at a required
   layer (§8).

## 2. What the agent sees and does

### 2.1 The wire, as recorded

```
          ChatGPT credentials (Codex auth)               chatgpt.com
  client ───────────────────────────────▶  POST /realtime/sd  {session:{…}, transport:{type:webrtc, sdp:offer, dcid:0}}
         ◀───────────────────────────────  201 {session:{id}, transport:{sdp:answer}}
                                                    │
          ICE (server is ice-lite) + DTLS-SRTP      │  media is authorised by the answer, not the token
  ══════════════════════════════════════════════════╪══════════════════════════════════════════
  data channel with an empty label (negotiated id 0; the label is never sent)
     server → client : session.created, memory.update, memory.history.request, computer.commands,
                       computer.inspect.started, computer.safety.started/finished, computer.label.updated,
                       tool.call, input.accepted, telemetry.frame, error, session.closed
     client → server : telemetry.report, memory.updated, computer.command.results, computer.input.nack,
                       tool.result.submit, input.text.append, client.error, session.close
                       + binary history frames (24-byte BE header + gzip slice, "gzip-binary-v1")
  video  client → server : H.264 (SDP: profile-level-id=42e01f, packetization-mode=1,
                           level-asymmetry-allowed=1; SPS level the lowest that fits the picture;
                           PT98 + RTX PT99), ~30 fps context frames in the display's aspect
                           (1024×660 on the recorded Mac, 1024×576 at 1080p, §2.3), one-shot inspect
                           IDRs (1376×890 on that Mac); keyframes only on events;
                           every access unit carries a STIME SEI with the capture NTP time
  audio  both ways       : Opus 48 kHz, 20 ms frames, 50 pps, full duplex
```

### 2.2 What the drawings add

The agent's self-report fills gaps the protocol notes left open:

- **The model works in duplex.** Audio in and out overlap; the model may backchannel while the user
  speaks, run tools while it talks, and stop speaking when the user barges in. Turn-taking happens on the
  server, but the client must not feed the model its own voice: **Windows needs echo cancellation** on the
  microphone, or speaker output causes false barge-ins.
  *Correction (2026-12-16, wire Task 24b):* on the wire Skydive is uplink-only. The server sends no
  audio back (the recordings, the protocol notes, an independent client's probe and live runs: 0 RTP
  packets down). Speech reaches the client as `memory.update` tasks with `source: "spoken_summary"`; a
  barge-in is spoken input arriving while a task runs, answered with a `computer.stop`. W8 stays built
  and dormant; echo cancellation still matters for other sound on the speakers.
- **It sees sampled pictures, not video.** It observes frames a few times a second (0.2–0.3 s apart in its
  sample) and asks for `inspect` when it needs detail. Each observation carries a frame time, a monotonic
  time, display and cursor, held modifiers and the picture. Pictures can lag an action's effect.
- **One monotonic clock is model-visible.** Command result `timestamp`s are start times in seconds on one
  client clock, and `wait TIMESTAMP` targets that same clock. That clock is part of the contract.
- **The result vocabulary is small and fixed:** `succeeded` (+ `timestamp`, sometimes `output`),
  `failed/execution_failed`, `failed/invalid_command`, `skipped/stale_context`,
  `skipped/inspection_pending` and `interrupted/user_input`. The reference's full code list adds
  `inspection_timeout`, `review_cancelled` and `no_more_detail` ([core spec](skydive-core-spec.md) F10).
- **The real user interrupts.** Physical mouse or keyboard input interrupts commands
  (`interrupted/user_input`) and the client reports it as `computer.input.nack`
  (`NACK user-input scope=pointer|keyboard|all since=… latest=…`, plus held modifiers), about 30 times
  a second **only while real input is pending**, with the same `since` and an advancing `latest`, and
  never without real input. One real-app stream had 2443 of them. The clean Python
  client leaves this out because it is headless; **a Windows desktop client must implement it.**
- **Ink is a family of tools inside one command** (`computer.ink` with `tool`, `points`, `gesture`,
  `color`, `size`, `text`): `text1`, `bg` (on/off/move/down/lift), `pen` and `pen2`–`pen7`, `selection`
  (outline/copy/cut/paste), `eraser` (alias `erase`), plus `computer.angle` and
  `computer.annotations.clear`. Ink is separate from app content.
- **`confirm` is a review prompt, not a click.** It shows an action at a point for some milliseconds; the
  user continues it (Tab) or it elapses; the result is `output.review = continued | elapsed`, and no input
  follows. The server rejects a `confirm` success without that output (`invalid_result`).
  `confirm cancel` succeeds even with no active review.
- **Hotkeys and key names are macOS names:** `spotlight`, `space_left`, `space_right`; `cmd`, `option`,
  `fn`, `ctrl` and the rest.
- **Tasks, notes and history are not `computer.*`.** The model calls them as server-side tools
  (`request`, `title`, `activate`, `queue`, `stop`, `tasks`, `write`, `append`, `patch`, `read`, `search`,
  `list`, `history …`). Their state reaches the client as `memory.update` ops
  (`upsert_/delete_` tasks, items and files) and is read back through `memory.history.request`. **The
  client is the durable store.**
- **Not observed yet:** `hangup` results from the Mac app (the best guess is a generic `succeeded`
  with no output, after releasing held input), canvas and shape tools (known to the Mac app but never
  enabled: `drawing.supported` is `["ink","annotations.clear"]`), and
  any multi-stream or embodied setup. The "future end state" in the drawing is a non-goal here (§11).

### 2.3 The picture: shape and size (decided 2026-12-16, Q7)

The reference app does not letterbox into a fixed 1024×660. That size is the recorded 16″ Mac's
1728×1117-point display put through the reference's sizing rule. Coordinates are pixels in the
picture, and the video track carries the real frame size, so other sizes are allowed. wifedive uses
the same rule (as the Mac app sizes its capture; the recordings confirm it):

- **Context frames keep the display's aspect ratio.** Start from the longest side at 1024
  (`edge:1024`), only ever scaling down from the display's own pixels, with both sides even. Hard caps:
  at most 255 blocks a side and 4,096 blocks of 32×32 pixels. Then the default refinement: a picture
  over 768 blocks shrinks to a 768-block budget, and a smaller one is raised to a floor of 0.41 × the
  display's size in points (on Windows, device-independent pixels), staying within the budget. So
  "16:9 gives 1024×576" holds only for 1080p-class displays:

  | Display (points or DIPs) | Context picture |
  |---|---|
  | 1728×1117 (the recorded Mac) | 1024×660 |
  | 1920×1080 | 1024×576 |
  | 2560×1440 | 1056×594 |
  | 3840×2160 | 1152×648 |
  | 3440×1440 | 1344×562 |
  | 1280×1024 | 960×768 |

  The table is derived from the sizing rule, not recorded on Windows; a G1 table test pins it
  and G3 runs on two of these displays check it.
- **Inspect stills keep the aspect too**, on a separate, larger path: a floor of 0.78 × the display's
  points and a budget of 2,048 blocks, both sides even, through the same 32-pixel grid fit as context
  frames. That reproduces the 1376×890 observed on the recorded Mac (0.78 × 1728 alone would be about
  1348×872); a 1920×1080 display at 100 % gets 1504×846, and a 4K display at 100 % gets 1920×1080. The
  exact bound is not known (marked [?] in the notes). The rule is one function (`geom::inspect_size`)
  with these constants in one place (`geom::INSPECT_BUDGET`). The offer is level 3.1 (`42e01f`), and the
  recorded Mac still (1376×890) is already level 3.2 and was accepted; a 1080p still is 3.2 or 3.1, and only
  4K at 100 % or 150 % gives a level 4.0 still (1920×1080). **Status: test built, owner run pending (Open
  question 15, wave 3 Task 38).** `live_g3_inspect` (`crates/portos-skydive/tests/g3_calibrate.rs`,
  `docs/development/TESTING.md`) records the IDR size and SPS level, matching acknowledgement, command
  result, and correct answer for each trial. A timeout is inconclusive. Keep the budget after confirmed
  acceptance across the matrix. If independent evidence confirms the server rejects a still above level
  3.2, use `geom::INSPECT_BUDGET_LEVEL_32` (same floor, 1,280 blocks and at most 3,232 pixels per side).
  That gives 1504×846 at 4K and 100% while keeping the Mac's 1376×890. Record the date and results here and
  in the constant's doc comment. The scroll factor (`executor::WHEEL_PER_PX`, provisional 1.0) is measured
  on the scroll page using its target and final offsets and the wheel units accepted by the input sink.
  Record the dated scroll result and selected units here and in the constant's doc comment.
- **No bars, no crop, no display-mode change.** The whole display is in the picture and every picture
  pixel maps to the desktop. W9 is a uniform scale (one factor for x and y, no offsets) per display
  epoch, and a point outside the picture fails as out of bounds.
- **One transform.** W5 and W9 still share `geom::Letterbox` in the media crate. Only its policy
  changes: the target size is computed from the display instead of fixed, so the offsets are always 0.
  This is a code change for wire plan Tasks 13 and 14.
- **The session's `context` text names the real sizes** (`Screen 1056×594, inspect W×H.` on a 1440p
  display), built from the same rule, so the model's text and the pictures agree.
- **A display change has no wire event.** On a display-epoch change (resolution, scale, position or
  the granted display) the reference bumps its generation, forces a keyframe and reconfigures the
  encoder, releases held input, and tells the model in the next submission that the display changed
  and that earlier actions may already have landed. wifedive does the same: W5 and W6 reconfigure and
  force an IDR, C4 invalidates the context, W11 releases held input, and C15 adds a sentence of our own
  wording to the next `input.text.append` it sends.

The H.264 level follows the size (W6): the lowest level that fits at 30 fps, so 3.1 for every context
picture in the table, 3.2 for 1376×890-class stills (4,816 macroblocks; 3.1 allows 3,600), and 4.0 for
larger stills (a 1504×846 still is 4,982 macroblocks, still 3.2; a 1920×1080 one or a 4:3 one needs
4.0).

## 3. System diagram

```
╔══════════════════════════════ portos daemon / runtime (unchanged) ═════════════════════════════════╗
║  CLI · local API · MCP · droid tool ──▶ Skydive interface ──▶ plugin host (supervise, stdio control)  ║
║  computer-use policy engine (grants, allowlist, realtime grant)          Codex (pinned) credentials   ║
╚════════════════════════════════│═════════════════════════════│════════════════════════│════════════╝
                                 │ control only (stdio)        │ grant checks           │ token
╔════════════════════════════════▼═ portos-skydive worker (interactive user session) ═══▼════════════╗
║                                                                                                     ║
║  W1 Identity profile (macOS) ─▶ W2 Signalling (HTTPS) ─▶ W4 Transport (str0m + UDP) ◀══ chatgpt.com ║
║                                                            │ data channel ▲    ▲ video  ▲ audio      ║
║                    ┌──── DC text/binary ◀──────────────────┘              │    │        │            ║
║                    ▼                                                      │    │        │            ║
║  ┌──────────────── portos-skydive-core (5 ms tick, no I/O) ────────────────┴──┐ │        │            ║
║  │ C1 Wire codec ─▶ C2 Schedule┬─▶ C3 Lifecycle      C11 Memory ──┐           │ │        │            ║
║  │      ▲                      ├─▶ C5 Batches ─▶ C6 Commands ◀─ C4 Context    │ │        │            ║
║  │      │                      │                 │  ├─ C7 Inspect ▲          │ │        │            ║
║  │      │ outbound events      │                 │  ├─ C8 Review  │ marks    │ │        │            ║
║  │      └──────────────────────┤                 │  └─ C9 Timing  │          │ │        │            ║
║  │                             ├─▶ C10 Input guard (nack, interrupt)          │ │        │            ║
║  │                             ├─▶ C12 History ◀── store snapshot             │ │        │            ║
║  │                             ├─▶ C13 Safety  C14 Tools  C15 Text input      │ │        │            ║
║  │                             └─▶ C16 Telemetry          C17 STIME/NTP        │ │        │            ║
║  └──────│ Execute / Draw / Review ──────│ InspectRequest ────│ StorePut ───────┘ │        │            ║
║         ▼                               ▼                    ▼                   │        │            ║
║  W15 Policy gate ─▶ W9 Coordinate   W5 Capture (WGC) ─▶ W6 Encoder (MF H.264     │   W7 Audio up      ║
║        │            mapper          frame scheduler     + STIME SEI) ────────────┘   (mic+AEC / WAV)  ║
║        ▼              │               ▲ capture mark ─▶ C4                           W8 Audio down     ║
║  W10 Keymap ─▶ W11 Executor (one input thread, held-input ledger) ──▶ SendInput        (speaker)      ║
║                       │ results ─▶ core                                                              ║
║  W12 Physical input monitor (LL hooks, injected vs real) ─▶ C10                                      ║
║  W13 Overlay (ink canvas, angle pointer, review prompt, indicator + stop) ◀─ Draw / Review          ║
║  W14 Store (memory, files, items; atomic, private home)      W16 Recorder (raw trace, no secrets)   ║
║  W17 Host glue · W18 Clocks · W20 droid window + border (captured)  · W19 Spotlight       ║
╚═════════════════════════════════════════════════════════════════════════════════════════════════════╝
```

Media never passes through plugin stdio or the runtime (architecture plan §10). The worker must run in
the interactive user session, because it captures the screen, injects input and watches real input.

## 4. Design rules: a fixed-step loop, decomposed, no session blob

The Python client is one `SkydiveClientCore` object with everything on it. The Rust client is a
**fixed-timestep loop** in the style of a game engine (decision, 2026-12-15; the alternatives are in
[architecture options](skydive-architecture-options.md)). The exact systems, their order, the tick
timing, every message between systems and each system's state are in the
[core spec](skydive-core-spec.md); this section is the summary.

- **One loop thread per session, 200 Hz (a 5 ms tick).** At 5 ms every protocol constant is a whole number
  of ticks: 20 ms audio is 4, the ±50 ms freshness window 10, the 0.35 s inspect settle 70, the 3.0 s
  inspect timeout 600, the 100 ms interrupt budget 20. The loop exists only while a session is
  connected, so it costs nothing when wifedive is idle.
- **A tick has three phases.**
  - **A, inputs:** everything that arrived since the last tick (data-channel messages, capture marks,
    real input, executor reports, store commits) is sorted by (stamp, source, sequence) and applied, one
    at a time, to the system that owns it. Applying them one at a time keeps the per-event behaviour the
    goldens were recorded with.
  - **B, update:** every system's `update` runs in one fixed, declared order: context, input guard,
    batches, commands (which owns sleep and wait), inspect, review, memory, history, safety, tools,
    text input, lifecycle. The guard runs before commands, so an interrupt stops any dispatch in the same
    tick. Lifecycle runs last, so `session.close` is the last thing sent. The only back edges, inspect
    and review completing a command, arrive on the next tick ([core spec §2, §4](skydive-core-spec.md)).
  - **C, output:** the outbox goes through the codec and the close rule to str0m and the recorder.
- **Systems own their state; nothing else does.** Each system (the C components of §5.1) is a private
  struct with `fn update(&mut self, now: Now, bus: &mut Bus)`, `fn deadline(&self) -> Option<MonoTime>`
  and `fn check(&self)`. Systems never hold references to each other. They talk through the `Bus`: one
  fixed-capacity queue per message type, which **must be empty when a tick ends** (checked every tick in
  debug builds and tests), so no state can hide in it.
- **`Schedule` is the only place that knows the order.** It holds every system as a private field and has
  one method, `tick`. Its order is a `const ORDER: [SystemId; N]`; debug builds record the order they
  ran in and a test compares it with `ORDER`.
- **Time is sampled, not integrated.** `Now` carries monotonic and NTP time and no tick counter, so no
  system can count ticks. Every timer is an absolute deadline. After an overrun the loop does not
  replay missed ticks: it reads the real time, late deadlines fire late but correctly, and the overrun
  count goes to telemetry. A property test checks that the output does not depend on the tick rate.
- **Only one file reads the clock.** `clock.rs` in the worker owns QPC and the one QPC→NTP mapping per
  session (`ClockMap`); the capture thread uses the same mapping to stamp frames, so the STIME in the
  SEI and the mark the core sees are the same value (I8). The core never reads a clock.
- **Slow work never runs in the loop.** Media (capture, encode, audio) runs on its own threads and goes
  to str0m without passing through the systems. Large decodes (`memory.update` up to 8 MB, history
  gzip) go to a job thread behind a sequence barrier that keeps their place in the order. The executor
  runs input on its own thread.
- **The user's input wins without waiting for the loop.** The hook thread bumps an atomic input epoch;
  the executor checks it before every `SendInput` step (text in chunks of at most 16 characters, drags in
  steps of about 8 ms) and releases everything it holds on its own thread. The loop then decides the
  results and the NACK on the next tick.
- **Tests run the same loop on a virtual clock.** A virtual `TimeSource` and fake edges replay the
  goldens, skipping straight to the next input or deadline. Goldens also run at a 0.1 ms virtual tick
  and at 200 Hz, and must produce the same messages apart from times.
- **Wire types stop at the codec.** `C1` turns JSON and binary frames into validated domain enums.
  Nothing past the codec sees `serde_json::Value`; malformed input becomes a typed rejection at the edge.
- **Every ID and coordinate is a newtype.** `CommandId`, `BatchSeq`, `Revision`, `UpdateId`, `CallId`,
  `MonoTime`, `NtpTime`, `ContextPx`, `InspectPx`, `ScreenPx`, `DesktopDelta`. Coordinate spaces
  convert only through `W9`, so a picture pixel can never be sent to `SendInput` by mistake.
- **Persistent state lives in the store, not in systems.** `C11` applies an update and emits
  `StorePut`; `C12` takes its snapshot through the store's queue, after every earlier write, so history
  pages are never older than the revision just acknowledged.
- **One allocation, small and bounded.** `Schedule` and its bus are allocated once when the session
  starts. Each system's state has a size budget, every queue has a fixed capacity with a typed overflow
  outcome (§6), and handling an event allocates nothing after start-up (the
  [performance rules](skydive-architecture-options.md#5-performance-and-memory-layout)).
- **No journal.** The recorder (W16) writes the raw trace only for tests and for an opted-in problem
  report, to a bounded rolling file with no tokens, images or typed text.

## 5. Components

### 5.1 Core (`portos-skydive-core`, sans-IO)

| # | Component | Owns (private state) | Consumes | Produces |
|---|---|---|---|---|
| C1 | Wire codec | nothing | DC text and binary | domain `In` messages or `Rejected{reason}`; outbound encoding |
| C2 | Schedule | the systems as private fields, the bus and `Phase` (connecting, open, closing, closed) | every tick | applies inputs in stamp order (phase A), runs `update` in `ORDER` (phase B), drains the outbox (phase C); drops all outbound after close except the close itself; checks the bus is empty |
| C3 | Lifecycle | handshake gate (data channel within 8 s of the answer, `session.created` within 1.553 s of the data channel), `session.created` validation, close reason | DC open, `session.created`, `error`, `session.closed`, transport loss, unknown event types | startup `telemetry.report`, `session.close`, phase changes; a protocol-error close on an unknown event type |
| C4 | Context | the input context (id, invalid, A, B, C) and a ring of 64 capture marks (NTP, mono, frame, display epoch) | capture marks and display epochs from W5 | the context view; freshness is the reference's A/B/C rule (±50 ms around the armed span), a pure function |
| C5 | Batches | next expected `batch_seq` | `computer.commands` | the checked batch to C6; previews counted and dropped; protocol close on a gap |
| C6 | Commands | the command queue (slab of 128 and a text arena), the command in flight including a pending `sleep` or `wait`, held modifiers | batches, executor reports, interrupts, inspect and review completions, the context view | `Execute`, `Draw`, `ArmInspect`, `ArmReview`; one `computer.command.results` message per command, immediately followed by its command telemetry |
| C7 | Inspect | at most one pending inspect, its 3.0 s deadline and 0.35 s settle | `inspect`, `computer.inspect.started`, transport acceptance of the inspect IDR | `InspectRequest`; `skipped/inspection_pending` for a second one |
| C8 | Review | at most one active `confirm` and its deadline | `confirm`, `confirm.cancel`, overlay continue | `ShowReview`, `HideReview`, result with `output: {"review": …}` (required by the server); a cancelled review ends `review_cancelled` |
| C9 | Timing | part of C6, not a system: a `sleep` or `wait` is the state of the command in flight | `sleep ms`, `wait timestamp`, `Now` | completion at the deadline, to within one tick (5 ms) |
| C10 | Input guard | per-scope (pointer, keyboard) pending `since`/`latest`, held modifiers, quiet periods | physical input notices from W12, frame ticks | `computer.input.nack` (scope `pointer`, `keyboard` or `all`; at most one per frame, only while real input is pending), `Interrupt` to C6, the quiet-period end before desktop commands resume |
| C11 | Memory | `state_revision`, chunk assembly (1..255 chunks, ≤32 KiB each) | `memory.update` | `StorePut(ops)`, then `memory.updated` (`committed`, `revision = base + 1`) |
| C12 | History | the request being served and its page cursor | `memory.history.request`, store snapshot | gzip-binary-v1 frames (page 0 tasks, 1 files, 2+ items), paced |
| C13 | Safety | one guardian slot | `computer.safety.started/finished` | guardian telemetry (`client_wait_ms`) |
| C14 | Tools | declared tool names | `tool.call` | `tool.result.submit` (`Tool not declared by Skydive.` otherwise) |
| C15 | Text input | pending `input.text.append`, the display-changed flag | typed or spoken text (1..8192 UTF-8 bytes), display epochs | `input.text.append`, with a "display changed" sentence on the first one after a display change (§2.3); receipt matching on `input.accepted`, which also acknowledges `computer.command.results` events (no `submission_id`; 86 of 129 receipts in the goldens), so such a receipt is never unexpected |
| C16 | Telemetry | nothing: a pure module | facts passed by the system that has them | `startup`, `command` and `guardian` records |
| C17 | STIME / NTP | nothing | `NtpTime` | the 16-byte UUID plus three BE u64 SEI payload; NTP ↔ ms math |

### 5.2 Worker (`portos-skydive`)

| # | Component | Job | Notes |
|---|---|---|---|
| W1 | Identity profile | session body, headers and capability list | macOS (§7); the `context` text carries the real picture sizes (§2.3); advertises only what we implement |
| W2 | Signalling | `POST /realtime/sd`, answer validation | `reqwest` + rustls; typed errors; no retry once the offer may have been accepted (`OUTCOME_UNKNOWN`); a reconnect is a new session after ~4 s, not a retry (M5) |
| W3 | Credentials | token and account id from the pinned Codex | refresh on 401; tokens never reach traces or logs |
| W4 | Transport | str0m `Rtc`, UDP socket, data channel id 0 | `setup:actpass`, we end up the DTLS server; behind a trait so a libwebrtc shim could replace it |
| W5 | Capture + frame scheduler | DXGI Desktop Duplication of the granted display, falling back to Windows Graphics Capture when duplication is refused (`video_capture`; Graphics Capture makes Windows hold each injected button press until after the next refresh); a window in P1; 30 fps context frames and one-shot inspect frames, both in the display's aspect (§2.3) | stamps capture time once and sends the same mark to C4 and W6; on a display-epoch change re-sizes by the §2.3 rule, reconfigures W6 and forces a keyframe; excludes wifedive's own status windows from capture. Local response diagnostics reduce the same captured texture on the GPU before encoding to 64 × 32 luma samples and one fixture marker. Three staging slots use nonblocking maps. Only a tile mask and marker transition leave capture. A busy or unavailable detector drops observations and leaves the call running |
| W6 | Encoder + SEI | Media Foundation H.264, constrained baseline; the SPS profile and constraint bytes normalised to `4200` (our recordings of the Mac app show `42001f`; the server is understood to accept `42e01f` too with `level-asymmetry-allowed=1`; both are constrained-baseline compatible with the negotiated `42e01f`), the level the lowest that fits the picture (`1f` for a 1024-wide context frame, `20` for a 1376×890-class still, `28` for a larger one; §2.3), as the recorded app does; STIME SEI before slices | keyframes only on events: the first frame, inspect, a display-epoch change, an encoder reconfigure and the server's PLI/FIR, each forced until one is confirmed sent; no periodic GOP; hardware with software fallback; frames stay on the GPU (scale and NV12 there, no CPU readback) and buffers come from pools ([performance](skydive-architecture-options.md#5-performance-and-memory-layout)) |
| W7 | Audio up | WASAPI communications capture **with echo cancellation**, or a WAV replay source for tests → 48 kHz → Opus 20 ms | contiguous sequence numbers, `+960` timestamps |
| W8 | Audio down | Opus decode → WASAPI render | its render stream is the echo reference for W7 |
| W9 | Coordinate mapper | context px, inspect px and relative desktop points ↔ screen px | a uniform scale per coordinate epoch, no bars (§2.3); DPI- and multi-display-aware; clicks outside the picture fail out of bounds |
| W10 | Keymap | Mac key names and hotkeys → Windows chords | table-driven (§7.2) |
| W11 | Executor | runs one command at a time on one input thread with `SendInput`; keeps the held-input ledger | releases everything on stop, hangup, close, crash, lock or session switch |
| W12 | Physical input monitor | low-level mouse and keyboard hooks; tells real input from our own via the `INJECTED` flags | feeds C10 without blocking or swallowing input; keeps the first and latest motion per scope outside the 1,024-slot key and button queue |
| W13 | Overlay | layered, click-through, topmost window: ink canvas, angle pointer, review prompt | draws only; never changes app content; `clear` removes annotations only |
| W19 | Spotlight | `spotlight` starts a query; the following `text`/`press` edit it; `enter` focuses the matching open window or opens the app (§7.3) | an explicit idle/query state machine; the query box is drawn on the overlay so it is in the capture |
| W20 | Session UI | **the existing droid window** (`portos-avatar` and the agent plugin's page: the Echo VRM character, asleep or awake, the Talk/End call button with its status, error cards, tones, ⋯ menu), plus the display border and cursor badge ([CX](wifedive-cx.md)) | the droid window shows in capture (2026-12-17) and never takes keyboard focus from the user's app |
| W14 | Store | tasks, files and items at their revision, under the portos home's private directory | single writer, atomic replace after each acknowledged update; item ciphertext kept opaque |
| W15 | Policy gate | asks the computer-use engine before each input command | realtime display grant; revalidates the display epoch (§9) |
| W16 | Recorder | raw trace in the golden recordings' format | sees data-channel events and metrics only, so it cannot record headers or tokens |
| W17 | Host glue | plugin protocol, status, stop, CLI and local API | documented in `docs/guides/cli.md` in the same change |
| W21 | Analytics | GA4 Measurement Protocol sender for install pings and usage events, on by default (§9.4) | own thread, bounded queue, never during a session, nothing sent from builds without a measurement id |
| W18 | Clocks | `QueryPerformanceCounter` monotonic seconds (the model-visible clock) and one NTP mapping | the only place a clock is read |

### 5.3 Notes on the components that need design

**Input guard (C10 + W12).** W12 installs `WH_MOUSE_LL` and `WH_KEYBOARD_LL` on its own thread and
forwards every event that lacks the `LLMHF_INJECTED` / `LLKHF_INJECTED` flag, with whether it is a
move, a press or a release. C10 turns them into pending `since`/`latest` per scope, emits at most one
`computer.input.nack` per frame (about 30 Hz) only while real input is pending (scope from the event type: pointer for moves, keyboard for keys and modifiers, `all` for buttons, drags, the wheel and gestures; decided 2026-12-16), stops as soon as nothing is pending, and interrupts the running command and the rest of its
batch with `interrupted/user_input`. There is no fixed "user active" window. After the input ends,
optional quiet periods (pointer, keyboard and click, default 0 ms, plugin config) hold back the next
desktop command; they are not the NACK window ([core spec §5.2](skydive-core-spec.md)). Held
modifiers come from the W11 ledger and `GetAsyncKeyState`. The user always wins: the guard never
blocks real input.

**Commands pipeline (C5 → C6 → W15 → W9/W10 → W11).** A `ready` batch becomes ordered commands. For
each one, C6 asks C4 whether its timestamp is fresh. W15 then asks the policy engine whether the display
grant still holds and the display epoch is the frame's. W9 maps coordinates in that frame's epoch, W10
translates keys, and W11 runs the command and reports its start time on the W18 clock. One command's
failure never stops the batch, but an interrupt does. Unknown commands fail on their own with
`failed/invalid_command`.

**Ink and overlay (W13).** One retained scene graph of strokes, text, the `bg` highlighter state, the
selection and its clipboard. `points` are picture pixels in the current epoch; a `+`/`-` point is relative
to that tool's previous point; `@speed` animates a stroke; colours are the named set or hex. `pen2`–`pen7`
are separate pens with separate state. The overlay is visible in capture by default, so the model sees
its own ink as it does on macOS (Q2). Rendering is a pure function from scene to RGBA, so it is
snapshot-tested without a window.

**Review (C8 + W13).** `confirm ms x,y : action` shows the action text at the point with a countdown.
The user's Tab (seen through W12, but not reported as a nack) gives `continued`; the deadline gives
`elapsed`, both as `output: {"review": …}`, which the server requires. Neither produces input.
`confirm cancel` hides any active review and succeeds either way; the review it cancels ends
`review_cancelled` (core spec §6.4, O-S3). Until C8 and W13 exist (M8), `confirm` is not advertised
(§7.1).

**Memory and history (C11, C12, W14).** `memory.update` is validated against `state_revision`, chunks
are assembled, and the ops (`upsert_tasks`, `delete_task_ids`, `upsert_items`, `delete_item_ids`,
`upsert_files`, `delete_file_ids`) go to W14 as one atomic `StorePut`. Only after the store confirms does
C11 send `memory.updated`. A history request takes a snapshot at the requested revision and C12 pages it.
The server asks for history early in every session, and a wrong answer closes the session with
`protocol_error`, so this path is tested as hard as input. The session request's `state_snapshot`
(built by W1 from W14) **omits `deferred_tasks` when there are none**: the server refuses
`deferred_tasks.ids: []` with `invalid_session`, and an object with a made-up id is not the answer
either. When present, `ids` are sorted descending, with matching `submission_ids`, `visible_count`
and `wire_bytes`. `deferred_files` is a plain array and may be `[]`.
At the opening revision, history pages 0 and 1 contain only those deferred tasks and files.
For a later committed revision, they contain all tasks and files at that revision, including
records added since the call opened. Items on pages 2+ follow the
native archive query `ORDER BY created DESC, id DESC` before splitting. This corrects the earlier
ascending-order requirement against the reference archive and the corrected revision 10988 frames.

### 5.4 The UI is the droid's

A Skydive session is a call with the existing Port OS droid, so its window, character, call button,
statuses, error cards, tones, sign-in card, ⋯ menu and the tray's first window are reused unchanged
([droid guide](guides/agent-avatar.md)). The character sleeps with no session and is awake and
presenting during one, as it is today.

- **Who owns what.** The agent plugin keeps the window, the wake word, the character, settings and the
  page's local API. A new voice mode, `voice = "skydive"`, makes Talk start a session in the
  `portos-skydive` worker through the plugin host instead of the page's own WebRTC call. The skydive
  worker owns the microphone, speaker, capture and input for the call; the page does not open the
  microphone.
- **What the page needs from the worker:** call state (connecting, listening, thinking, working,
  speaking, paused, ended), the model's audio level for the mouth (no source: the server sends no audio,
  §2.2, so Speaking and the mouth have nothing to follow), subtitles when the server sends text,
  a direction to look (toward the model's pointer), and errors as codes for the card. These are new
  messages on the existing page API; everything else on the page stays as it is.
- **New to the droid:** the **Working** and **Paused** statuses, the ⋯ menu's **Tasks and notes**,
  **Screen…** and **Report a problem**, the configurable call shortcut (default chord Ctrl+Alt+W, initially off), and the error codes in the
  CX.
- **Not reused:** the page's WebRTC call (Skydive needs H.264 with STIME, which a webview cannot send)
  and Codex as the brain (the model is the server's).

## 6. Invariants and how they are enforced

### 6.1 The invariants

| # | Invariant | Enforced by |
|---|---|---|
| I1 | After close, nothing is sent except the close itself | `Schedule` check; G0/G1; TLA session-close spec as a property test |
| I2 | `batch_seq` is contiguous from 1; a gap closes the session | C5 runtime check; probes |
| I3 | Exactly one result per command id, each in its own message and immediately followed by that command's telemetry; results in command order except inspect and confirm, which complete later | C6 runtime check; golden `ordered` / `ack_links` checks |
| I4 | A command touches the desktop only if its timestamp is fresh (±50 ms) and the display epoch (resolution, scale, position) is the one the frame was captured in; otherwise `skipped/stale_context` | C4 + W15; G1 per-tool stale cases |
| I5 | At most one inspect is pending; a second gets `skipped/inspection_pending` | C7 runtime check |
| I6 | `memory.updated` carries `revision = base + 1`, only after the store committed; the revision never goes back | C11 + W14; property test |
| I7 | History frame headers are consistent (origin revision, contiguous page and chunk indices, matching chunk count) | C12; round-trip test against recorded frames |
| I8 | A frame's STIME NTP equals the capture mark C4 received for it | W5 sends one value to both; G2 metric check |
| I9 | The held-input ledger is empty after stop, hangup, close, crash, lock, session switch, secure desktop, lost display or sleep | W11; G1 and G2 tests per exit path |
| I10 | While real input is pending, no injected input runs and affected commands end `interrupted/user_input`; during a quiet period after it, desktop commands wait; a NACK is sent only for real input | C10 + W11; G1 and G2 |
| I11 | The overlay never takes input and never changes app content; the session UI appears in capture like any window (changed 2026-12-17: screen recordings must show the droid, panel and ink; the model may see them) | W13 and W20 window styles (`WDA_NONE`); G2 hit-test and capture checks |
| I12 | `confirm` never produces input | C8; G1 asserts no executor calls |
| I13 | Tokens and screen contents never reach traces, logs or errors | W16's type has no header field; redaction test |
| I14 | Coordinates convert only through W9 | newtypes; architecture test |
| I15 | Core components read no clock and do no I/O | clippy `disallowed-*`; architecture test |
| I16 | Every component state and queue is bounded | size assertions; typed overflow outcomes |

### 6.2 Lint layer (fails `cargo clippy -D warnings`)

- **Workspace lints already apply:** `unsafe_code = forbid`, `unwrap_used`, `expect_used`, `panic`,
  `todo`, `dbg_macro` denied, pedantic as warnings. Win32 `unsafe` stays inside `portos-windows-desktop`;
  the core and worker crates add none.
- **A `clippy.toml` for `portos-skydive-core`.** Clippy uses the nearest `clippy.toml` and does not merge
  it with the workspace one, so this file copies the workspace keys and adds:
  - `disallowed-methods`: `std::time::Instant::now`, `std::time::SystemTime::now`,
    `std::thread::sleep`, `std::thread::spawn`, `std::fs::*`, `std::net::*`, `tokio::*` (I15).
  - `disallowed-types`: `std::collections::HashMap` / `HashSet`, so iteration order and replays stay
    deterministic (use `BTreeMap`); `std::sync::Mutex` / `RwLock` (no shared state); `serde_json::Value`
    outside `wire` (rule in §4).
- **Extra core lints, in its `[lints]` table:** `indexing_slicing`, `arithmetic_side_effects` (the parsers,
  chunk assembly and history framing work on untrusted lengths), `large_enum_variant`,
  `large_types_passed_by_value`, `wildcard_enum_match_arm` (adding a message or command forces every
  `match` to be revisited).

- **Size limits, so no component outgrows one reader.** Every `crates/portos-skydive*` crate has a
  `clippy.toml` with `too-many-lines-threshold = 60`, and `crates/portos/tests/skydive_size.rs` scans
  them all (a new Skydive crate is covered from the day it exists) and prints every breach:

  | What | Limit | How it is measured |
  |---|---|---|
  | File | at most 500 code lines | non-blank, non-comment lines before the first `#[cfg(test)]`, every `.rs` under `crates/portos-skydive*/src`; a file named `tests.rs` is test code and not counted |
  | System module | at most 300 code lines | same count, `crates/portos-skydive-core/src/systems/*.rs` (one system per file) |
  | Function | at most 60 lines | clippy `too_many_lines` (body lines), threshold set in each crate's `clippy.toml` |
  | Escapes | each `allow(clippy::too_many_lines)` carries a `// size: <reason>` comment on the same or the previous line; at most 3 per crate | the scan test counts them |

  Bring code under a limit by splitting along a real seam (one concept per file, submodule directories
  with `pub use` re-exports so paths stay put), not by escaping.

### 6.3 Architecture tests (`crates/portos-skydive-core/tests/architecture.rs`)

These follow the same idea as `crates/portos/tests/docs.rs`: plain tests that read the source tree or
`cargo metadata`, with no new tools.

- **Dependency direction.** The core's dependencies are an allowlist (`serde`, `serde_json`, `flate2` and the generated types of `skydive-protocol`).
  The worker may depend on the core, never the reverse. Neither depends on `portos-rtc-receiver`.
- **Module boundaries.** A component module may `use` only `crate::{msg, ids, time, wire::types}`, never
  another component's module. A source scan of `use` lines enforces it.
- **No blobs.** Every component state type has a `const` size assertion next to it, and the test checks
  that each component module has one. No struct in the core holds two system states except `Schedule`.
- **Catalogue completeness.** See §8.3.

### 6.4 Runtime and property checks

- Each component implements `fn check(&self) -> Result<(), Violation>`. In debug and test builds `Schedule`
  calls it after every input and every `update`, so G0, G1 and fuzz runs stop at the first broken invariant with the
  message that broke it.
- The TLA+ specs in `docs/spec/tla` (session close, memory revision, batch order, inspect) become
  seeded random-walk tests over the same messages. The generator lives in `portos-testkit`; no new
  dependency.

## 7. Identity: the macOS profile

### 7.1 Profile

**Decision (owner, 2026-12-16): keep `platform: "macos"`, the Mac reference profile with the Mac
keymap (§7.2), for M2, M3 and until a comparison says otherwise.** It is what the recordings prove.

`profiles/macos-recorded.json` holds the session body template (`macos-request-template.json`), the
`User-Agent` (`Skydive/1.0 (macOS) SkydiveEvents/1`), `oai-client-version`, the context text and the
advertised capabilities. A test checks that the body we build equals the recorded body except for
session ids, SDP, the sizes in the context text and the capabilities we do not implement yet (below).

What the answers of 2026-12-16 change in the body:

- **Context text.** The sizes are the real ones from §2.3 (`Screen 1056×594, inspect W×H.` on a
  1440p display), not the recorded 1024×660 and 1376×890.
- **Advertise only what we implement.** `drawing.supported` stays `["ink", "annotations.clear"]`
  (canvas and shape tools are never advertised). `command_extensions` lists only the extensions we
  handle: `hangup` from M2, `confirm` only once C8 and W13 land (M8), so the M2 and M3 body has
  `["hangup"]` instead of the recorded `["confirm", "hangup"]`.
- **`state_snapshot.deferred_tasks`** is omitted when there are none (§5.3).
- `timing` (`sleep_mode: relative`, `client_monotonic`, `client_action_freshness`), `previews:
  ["label_text"]` and the keyboard lists stay as recorded. No `keyboard.layout`: real-app requests
  have none (the server echoes `en-US`, §8.5).
- **`transport.instant_connect`** is sent only on a reconnect or reservation reuse (M5), never on a
  first request: real-app capture 1422 has the first request without it and a second one about 9 s
  later with `true`. The recorded template sends `true` today.

Consequences:

- The model sees the whole display in its own aspect (§2.3); no bars.
- The model believes it is on a Mac: it reaches for `cmd` shortcuts, Spotlight and Spaces, and expects
  a menu bar. W10 translates what it can; G3 measures task success on Windows apps, so we learn how much
  the mismatch costs.
- The service operator should know that the Windows test client reports macOS. It does not block
  any phase.

**Later option, not built now: `platform: "windows"`.** The intended mechanism is to send
`"platform": "windows"` with an honest keyboard profile (`keyboard.keys` and
`keyboard.symbolic_hotkeys` for what we actually support; `keyboard.layout` could be added too,
but real-app requests have none, so we do not add it); there is no separate Windows command
vocabulary, and the model's handling of the Win key, Alt+Tab and the taskbar is server- and model-side.
How the model behaves with it is unverified. It needs a G3 comparison against the macOS profile on the
same tasks before anyone adopts it, so it is not a switch in M2 or M3; it would be a second profile
file and keymap when that comparison is planned.

### 7.2 macOS concepts and their Windows alternatives (W10, W19)

Because the model thinks it is on a Mac, every Mac-only thing it can ask for needs a decided Windows
alternative. Each row is data in W10 and a catalogue case (§8). "Decided" rows are P0; "to
determine" rows get a G1 test now and a G3 measurement before they are fixed.

| Mac concept the model uses | Windows alternative | Status |
|---|---|---|
| hotkey `spotlight` (and `cmd+space`) | W19 query mode: the following `text` and `enter` focus the named open window, or open the app (§7.3). No Windows Search. | Decided |
| hotkey `space_left` / `space_right` | `Ctrl+Win+Left` / `Ctrl+Win+Right` (virtual desktops); capture follows the display, so the model sees the new desktop | Decided |
| `cmd` in shortcuts | `Ctrl` (`cmd+c/v/x/z/a/s/f/t/w/n/l/r/p` and the rest) | Decided |
| `cmd+tab` | `Alt+Tab` | Decided |
| `cmd+q` / `cmd+w` | `Alt+F4` / `Ctrl+W` | Decided |
| `cmd+m`, `cmd+h` (minimise, hide) | `Win+Down` | Decided |
| `cmd+option+esc` (force quit) | refused with `failed/execution_failed`; we do not open Task Manager for the model | Decided |
| text navigation: `cmd+left/right`, `cmd+up/down`, `option+left/right` | `Home`/`End`, `Ctrl+Home`/`Ctrl+End`, `Ctrl+Left`/`Ctrl+Right` (with `shift` kept) | Decided |
| text deletion: `cmd+backspace`, `option+backspace`, `fn+delete` | `Shift+Home` then `Backspace`; `Ctrl+Backspace`; `Delete` | Decided |
| `option` | `Alt` | Decided |
| `ctrl` | `Ctrl` (so `ctrl+c` and `cmd+c` do the same thing) | Decided |
| `delete` | `Backspace` (the Mac key's meaning) | Decided |
| `fn` alone | `failed/execution_failed`: Windows has no such key | Decided |
| `press CHAR`, `text TEXT` | layout-aware `VkKeyScanExW`, Unicode `SendInput` for anything the layout cannot type | Decided |
| `scroll dy` in pixels (positive is up) | high-resolution wheel events; the pixels-to-wheel-delta factor is calibrated on the golden apps | To determine |
| relative `move` in desktop points | points × the display's scale factor | To determine (check on 100 %, 150 % and 200 % displays) |
| `hold cmd` + `click` (add to a selection) | `Ctrl` + click | Decided |
| menu bar, Dock, Finder, Mission Control | nothing to translate: the model sees Windows in the pictures and has to adapt; G3 measures how often it looks for a Mac menu bar | Accepted risk |

### 7.3 Spotlight: open the named app directly (W19)

The hotkey has no argument (`{"type": "computer.hotkey", "name": "spotlight"}`); the app name comes in
the next command. The one recorded use (audio-working 2026-12-15) is `hotkey spotlight`,
`text "Google Chrome"`, `press enter`, then a click on Chrome two seconds later. So wifedive does not
open Windows Search. It treats the three commands as one request and brings the app forward itself
(decision, 2026-12-15):

1. `spotlight` sends no keys. W19 enters *query* mode and draws a small search box on the overlay, which
   is in the capture, so the model sees what it typed as it would on a Mac. The result is `succeeded`.
2. While in query mode, `text` and `press` with printable keys and `backspace` edit the query instead of
   going to the foreground app.
3. `press enter` resolves the query: first an open top-level window on the granted display whose app
   name or title matches (best match; the most recently used on a tie), which W19 restores and focuses;
   otherwise an installed app with that name, launched through the computer-use engine's existing `open`
   operation. Verified foreground activation or a successful launch closes the box and returns
   `succeeded`. Recency uses foreground samples every 250 ms and on Enter, with enumeration order
   for windows that have no samples.
4. If no app matches, the grant refuses the window, or focus or launch cannot be confirmed, the
   box shows "No results" for a second and closes. Enter returns `failed` with `execution_failed`.
   The executor retains the underlying RPC type and reason, including `OUTCOME_UNKNOWN`.
5. Query mode ends without acting on `escape`, any pointer command, any other hotkey, a new batch that
   does not start with `text`/`press`, real user input, or 10 s of nothing.

This is the only place where a command's meaning depends on the previous one, so W19 is a small explicit
state machine (idle, query) with its own catalogue cases, not a special case in the executor. Typing
into Windows Search (`Win+S`) stays as the fallback if a G3 run shows the model needs something query
mode cannot do (a file or setting rather than an app); it would also send the typed text to Bing on many
Windows setups, which this avoids.

## 8. Tool catalogue and per-tool coverage

### 8.1 The catalogue

`crates/portos-skydive-core/catalog/tools.toml` lists every tool the agent can call and every client event
the protocol defines. Each entry has an id, its variants, the result statuses it can produce, and the
test layers that are required for it. The core's `CommandKind` enum, the ink `Tool` enum, the keymap table
and the hotkey table are the source of truth in code. The catalogue must match them exactly.

### 8.2 Data-driven cases

A case is one fixture file, `tests/tools/<tool-id>/<case>.json`. It holds the command as the server sends
it, the fake-desktop state before it, the input or overlay events we expect, and the exact
`computer.command.results` entry we expect. One fixture serves three layers:

- **G0**: the core alone, with a scripted executor that replays the expected outcome;
- **G1**: core + W9/W10/W11/W13 against an in-memory `FakeDesktop` that records `SendInput`-level events
  and renders the overlay offscreen. It is the same pattern as `portos-computer-use/src/fake.rs`, and can
  inject real-user input to drive I10;
- **G2**: the live worker, with the fake server sending the same command over a real data channel.

G3 cases are scenario goldens on the real server, tagged with the tool ids they exercise.

### 8.3 The coverage test

`catalog_is_covered` fails when:

- a variant of `CommandKind`, ink `Tool`, the keymap or the hotkey table is missing from the catalogue, or
  the catalogue lists one the code does not have;
- a catalogue entry × required status × required layer has no fixture (G0–G2) or no tagged golden (G3);
- a fixture names a tool, status or variant the catalogue does not list.

It prints the full matrix, so the gaps are visible at a glance. Line coverage of the core
(`cargo llvm-cov`, a developer tool, not a dependency) is reported alongside it. Adding it to CI is a
separate decision.

### 8.4 The matrix

G0 = core replay, G1 = core + executor with a fake desktop, G2 = live worker against the fake server,
G3 = real server. "Goldens today" lists the macOS scenarios whose recordings already contain the tool.

**Pointer and keyboard**

| Tool | Cases (one fixture each) | Statuses | Layers | Goldens today |
|---|---|---|---|---|
| `computer.move` | absolute; relative `+dx,+dy`; negative relative; picture edge on each display of the §2.3 table; outside the picture | succeeded, interrupted/user_input, skipped/stale_context, failed/execution_failed | G0 G1 G2 G3 | 16 of 17 (all but piano) |
| `computer.click` | left, right, middle | succeeded, skipped/stale_context, interrupted/user_input | G0 G1 G2 G3 | 14, incl. keyboard-mouse, game-2048, time-sensitive-reaction |
| `computer.drag` | left, right, middle; release after interrupt | succeeded, interrupted/user_input | G0 G1 G2 G3 | full-tool-calls, audio-active-action, session-continuation |
| `computer.scroll` | `dy` up and down, `dx`, both (wheel units per pixel: `executor::WHEEL_PER_PX`, set by the G3 scroll calibration, §2.3) | succeeded, interrupted/user_input | G0 G1 G2 G3 | full-tool-calls |
| `computer.press` (key) | every named key: backspace, cmd, ctrl, delete, down, end, enter, escape, fn, home, left, option, pagedown, pageup, right, shift, space, tab, up, f1–f12 | succeeded, interrupted/user_input, failed/execution_failed (`fn`) | G0 G1; G2 for enter, escape, tab, arrows | 8 scenarios; keys seen: cmd, enter, escape, left, shift, up |
| `computer.press` (character) | ASCII letter, digit, shifted symbol, character missing from the layout | succeeded | G0 G1 G2 | game-2048, piano |
| `computer.text` | ASCII, Unicode, emoji, 8 KiB, text that looks like a command | succeeded, interrupted/user_input | G0 G1 G2 G3 | full-tool-calls, audio-active-action |
| `computer.hold` / `computer.release` | hold a key, a character, a modifier; release all; release with nothing held | succeeded, interrupted/user_input | G0 G1 G2 | full-tool-calls, audio-active-action, session-continuation; `model-tools` (`hold cmd`) |
| `computer.hotkey` | `spotlight`, `space_left`, `space_right`; unknown name (the Mac app refuses any other name) | succeeded, failed/invalid_command | G0 G1 G2 | full-tool-calls (`space_left`); `model-tools` (all three) |
| keymap chords | every row of §7.2 | — | G1 | — |
| spotlight query (W19) | `spotlight`, `text`, `enter`, focus or launch, no match, refusal, unknown outcome, `backspace`, `escape`, cancellation by click, real input or 10 s idle | succeeded, failed/execution_failed | G0 G1 G2 G3 | live note only (Google Chrome) |

**View, timing, review and session**

| Tool | Cases | Statuses | Layers | Goldens today |
|---|---|---|---|---|
| `computer.inspect` | one; two at once; timeout; after `inspect.started`; still size in the display's aspect (§2.3) | succeeded, skipped/inspection_pending, failed/inspection_timeout, failed/execution_failed | G0 G1 G2 G3 | image-inspection, keyboard-mouse, ink, audio-input, full-tool-calls; `model-tools` has the first two real-server `succeeded` |
| `computer.sleep` | 0, 32 ms, long sleep cancelled by stop | succeeded | G0 G1 G2 | full-tool-calls, piano |
| `computer.wait` | timestamp in the future, in the past, cancelled | succeeded | G0 G1 G2 | full-tool-calls |
| `computer.confirm` | continued (Tab), elapsed; no input either way; cancelled by `confirm.cancel` | succeeded + `output: {"review": …}` (never without it), interrupted/review_cancelled | G0 G1 G2 | full-tool-calls; `model-tools` (real server; outcomes from the recorder's emulator, probe 157 shows a missing output is refused) |
| `computer.confirm.cancel` | with and without an active review | succeeded | G0 G1 G2 | full-tool-calls, `model-tools` |
| `computer.stop` | arrives without a capture time, so it ends `skipped/stale_context` as in the reference (19 of 19 real-server stops); the client still releases held input locally (I9) | skipped/stale_context | G0 G1 G2 G3 (G3 expects `skipped/stale_context` and no held keys afterwards) | 9, incl. multi-turn, session-close, game-2048 |
| `computer.hangup` | releases held input first (`held_modifiers` empty in the result), then ends desktop control and the session | succeeded, no output | G0 G1 G2; G3 once the reference app's cleanup is known | full-tool-calls; `model-tools` (real server accepts it; the result came from the recorder's emulator) |
| `computer.task.activate` / `dismiss` / `finish` | each | succeeded | G0 G2 | full-tool-calls |
| unknown `computer.*` | `computer.not.a.real.command` | failed/invalid_command | G0 G2 | full-tool-calls |

**Ink and annotations**

| Tool | Cases | Statuses | Layers | Goldens today |
|---|---|---|---|---|
| `ink text1` | colour, size, point, Unicode text | succeeded, skipped/stale_context | G0 G1 G2 G3 | ink and 6 others |
| `ink bg` | on [colour], off, move [@speed] points, down [colour] [width] [@speed], lift | succeeded, skipped/stale_context | G0 G1 G2 | ink and others |
| `ink pen`, `pen2`–`pen7` | each pen; relative points; @speed; hex colour | succeeded | G0 G1 G2 | `pen`; `model-tools` (`pen`–`pen7`) |
| `ink selection` | outline, copy, cut, paste [point] | succeeded | G0 G1 G2 | yes (`selection`) |
| `ink eraser` / `erase` | width, @speed, points; alias | succeeded, failed/execution_failed | G0 G1 G2 | yes (`eraser`) |
| `computer.angle` | degrees, negative degrees | succeeded | G0 G1 G2 | full-tool-calls, `model-tools` |
| `computer.annotations.clear` | with ink present; with none | succeeded | G0 G1 G2 G3 | full-tool-calls |
| colours | every named colour and a hex value | — | G1 (render snapshot) | — |
| shapes: `box`, `rect`, `line`, `circle`, `arc`, `polyline`, `label`, `fill`, `platter`, `canvas`, `canvas.list` | each, while unadvertised | failed/invalid_command | G0 G2; render cases when we advertise them | full-tool-calls |

**Client events, memory, tasks and history**

| Event or tool | Cases | Layers | Goldens today |
|---|---|---|---|
| `computer.input.nack` | pointer (moves), keyboard (keys, modifiers), all (buttons, drags, wheel, gestures), one stream per pending scope; held modifiers; one per frame (~30 Hz) with the same `since` and an advancing `latest`; stops within a frame when nothing is pending; a held-down key keeps it going; none for our own injected input and none without real input; quiet periods delay the next command but send no NACK | G0 G1 G2 | failure-modes |
| `computer.inspect.started`, `computer.safety.*`, `computer.label.updated` | correlation, out-of-order, after close | G0 G2 | image-inspection, full-tool-calls |
| `tool.call` | declared, undeclared, missing `call_id`, after close | G0 G2 | full-tool-calls |
| `input.text.append` / `input.accepted` | typed, `spoken_summary`, empty, 8192 bytes, 8193 bytes, bad delivery | G0 G2 G3 | input-text, active-session-submit and most others |
| task tools (`request`, `title`, `activate`, `queue`, `stop`) | the `memory.update` each produces: upsert and delete of tasks; states active, queued, done | G0 G1 (store) G3 | `memory.update` in most scenarios |
| note tools (`write`, `append`, `patch`, `read`, `search`, `list`) | file upserts and deletes; page 1 returns deferred files at opening and all files at a later revision with exact ciphertext | G0 G1 (store) G3 | session-continuation |
| history tools (`history windows`, `items`, `item`) | items pages 2+, newest first (descending id for ties), chunking at the page limit, a request during close | G0 G1 G2 G3 | `memory.history.request` in 16 scenarios; failure-modes |
| `memory.update` rules | stale base, missing base, chunked 1..255, oversize chunk, duplicate update id | G0 G1 | failure-modes |
| audio up / down | 50 pps, contiguous, `+960`; echo-cancelled loopback; latency from speech end to the `spoken_summary` update and from a spoken barge-in to `computer.stop` (p50, p95); no audio down (uplink-only, §2.2) | G2 G3 | audio-input, audio-active-action |
| video | 30 fps, STIME on every access unit, STIME equals the capture mark, inspect IDR; picture sizes in the display's aspect; SPS level per size; no periodic keyframes; an IDR on PLI/FIR | G2 G3 | image-inspection |

### 8.5 Gaps in today's goldens

The second recordings drop (2026-12-16) adds the `model-tools` scenario (real-server recordings
153–156 and 158; 157 is a probe). It shows on the real server, for the first time: `pen2`–`pen7`,
`spotlight`, `space_right`, `angle`, `hold`, `drag`, `scroll`, `confirm`, `confirm.cancel` and
`hangup`, and two `computer.inspect` results that `succeeded`. The `confirm` and `hangup` results came
from the recorder's own emulator, so they prove what the server accepts, not what the reference app
does. Still missing from any real-server recording: most named keys, the real `continued` and `elapsed`
outcomes (Tab against expiry), `interrupted/user_input` and `skipped/inspection_pending`. They are
covered at G0–G2 by fixtures built from the payloads in the drawing. One new G3 scenario,
`tool-catalogue`, asks the agent to run each of them once on a scratch window and is recorded on
Windows. That scenario closes the remaining real-server gaps. One G3 case belongs with it, the `hangup`
probe: the agent calls `hangup`, then tries
a `move` and a `click`; record whether the server still sends commands and that our client has closed the
session. Q3 is resolved (the owner: `hangup` ends the session), so the probe is a check, not a question.

**The server's effective profile.** `session.created.computer` echoes what the server will actually use,
and it differs from what was asked: layout `en-US`; `keys` are the base set plus `f1`–`f12` (`f13`–`f20`
and `help` are dropped); `symbolic_hotkeys` gain `spotlight`; `drawing.style_profile "ink"` with 12
colours (black, blue, cyan, gray, green, orange, primary, purple, red, secondary, white, yellow);
`previews: []`. A G3 probe records this echo for our request, and the W10 key and hotkey tables, the
ink colours and the §8.4 rows are driven from the echoed lists, not from our request.

**Later items from the recordings analysis** (code, not this plan's M2 or M3):
- M8, core decode: the draw-form schema for `box`, `fill`, `rect`, `line`, `platter`, `circle`, `arc`,
  `polyline`, `label` and `canvas` uses `[x,y]` arrays (`from`, `to`, `center`, `radius`,
  `start_degrees`, `end_degrees`, `at`, `origin`, `size`); today's `points` strings are wrong. These
  stay unadvertised (§7.1), so it matters only if we ever advertise them.
- M8, core decode: per-command strictness as in the reference (required `button`, `dx`/`dy`, `x`/`y`,
  key or character; the hotkey allow-list; no extra keys on `inspect` and `annotations.clear`;
  `confirm` bounds `0 < ms ≤ 10000`, `at` in 0..32768, `action` without CR/LF; `task_id > 0`; the
  `computer.` prefix) giving `failed/invalid_command`; the Python port's `validate_command_args` cases
  become fixtures.
- M8, core decode: `ink` `tool` and `gesture` enums and `speed`; preview `begin`/`delta` validated
  (`field`, typed `append`); a `begin` of `computer.text` means "begins typing".
- M8, core decode: required event fields as in the reference (`label_id`; safety outcome, and
  explanation when blocked; `inspect.started` capture time; error code and message; the
  `session.closed.reason` enum; `delivery == inference_transport`; the `memory.update` required keys).
- M8, core lifecycle: `session.created` checks the answer's id, the snapshot's revision, the history
  verbatim and `window_index ≥ 0`.
- M8, core codec tests: reject NaN, Infinity, overflowing exponents, and bools or floats where an
  integer is required; cap outbound events at 65,536 bytes.
- M8, executor and review: the real `confirm` outcome (Tab against expiry) and `hangup` cleanup; do not
  copy the Python port's `ms`-threshold outcome or its no-op `hangup`.
- M4, store (W14): keep `referenced_item_ids`, `origin_event_id`, task `source: spoken_summary` and
  same-id file revisions; serve legacy JSON `memory.history.page` when `stream` is absent; refuse a
  `page_index` past the count.
- Later, wire types: `task.resume` and `task.dismiss` `{task_id, baseline_revision}`, `audio_clear`,
  telemetry `first_accepted_token`.
- Later (M5), transport: reconnect with ~4 s backoff and a fresh snapshot, feeding the resumption
  probe.

## 9. Policy and safety

### 9.1 What "full desktop" and "window only" mean

- **Full desktop (default, P0).** The model sees one whole display, and its clicks and keys can go to any
  window on it, including the taskbar, the Start menu, other apps and dialogs. This matches how
  Skydive works on macOS, and it is what lets it switch apps, open files from Explorer or answer a
  dialog that appears on top.
- **Window only (P1).** The session is bound to one app window that the user picks. The model sees only
  that window (cropped to it, in the window's own aspect, as §2.3), and input that would land anywhere else ends
  `skipped/stale_context`. It is safer, but the model cannot switch apps, use the taskbar or click a
  dialog that belongs to another process. It is what the current computer-use contract does for agents.

### 9.2 The full-desktop grant

`docs/computer-use-contract.md` already allows an "explicitly permitted display" for observation, but its
input rules are written for app and window targets. **This plan needs a new grant mode in the
computer-use engine: `display`**, giving capture and input on one display. Policy stays in the engine
(AGENTS.md). The contract is updated in the same change that adds the mode; until then this plan and the
contract disagree.

- **Consent.** The first session asks once (see the [CX](wifedive-cx.md)), naming the display and saying
  plainly that the model can click and type anywhere on it. The grant is remembered until the user
  revokes it from the tray, and it is shown at the start of every session.
- **Freshness.** Skydive's rule (the command's capture timestamp) and the display epoch rule (same
  resolution, scale and position as the frame) both have to hold, or the command ends
  `skipped/stale_context`.
- **Always off limits, even in full desktop:** the secure desktop (UAC, sign-in, lock screen) and
  elevated windows, which Windows' UIPI already blocks; and wifedive's own windows (the droid window,
  consent, settings, and any window of the worker or the daemon), which also never appear in capture.
  A refused step ends `failed/execution_failed`. The typed reason (`OUTSIDE_GRANT`, `OWN_WINDOW`,
  `ELEVATED_TARGET`) stays in the daemon's log: a command result has no field for it (the recorded
  `computer.command.results` carry only `command_id`, `status` and `code`), and none is invented. While
  a secure desktop is up the call is paused, not refused: held input is released, the next step waits
  until the user's desktop is back (then ends `interrupted`, since the pointer may have moved unseen,
  and the call goes on), and after 30 s the call ends with `SECURE_DESKTOP`.
- **The user always wins.** Real input interrupts (C10). End call on the droid window, the optional hotkey and
  the tray stop the session. Lock, logout, sleep, revoking the grant or unplugging the display stop it
  and release all input.
- **Visible while it acts.** A border around the controlled display while connected, a stronger
  border while commands run, and a cursor badge when the model moves the pointer.
- **Audit** records commands without screen contents or typed text.

### 9.3 P1 controls

- Window-only sessions (§9.1).
- Private apps: a list of apps (password managers, banking) that are blacked out in capture and refuse
  input. Until it exists, the CX tells users to close them before a session.
- More than one display in a session.

### 9.4 Product analytics (Google Analytics 4)

We want to know how many people install wifedive, how far they get through setup, and how sessions go,
so we can fix what stops them. This is **new network access and new telemetry**, so per AGENTS.md the
reason is stated here and again in the change that adds it.

**How it is sent.** A worker component, **W21 Analytics**, sends events with the GA4 **Measurement
Protocol** (`POST https://www.google-analytics.com/mp/collect?measurement_id=…&api_secret=…`) using the
`reqwest` client W2 already has, so no new dependency. It runs on its own thread with a queue of 64
events and sends at most one request a minute (up to 25 events per request, the protocol's limit) and
one at exit. A failed request is retried once and then dropped; analytics never delays or fails
anything else. The core sends nothing: W21 reads facts the worker already has (lifecycle phase, UI
state, error codes, counters), and W21 holds its queue while a session runs, so a session never shares
the network with analytics.

**Who it is sent for.**

| Kind | Default | Identifier |
|---|---|---|
| **Install and update pings** (`wd_install`, `wd_update`) | on; one ping each, sent by the tray on the first start after install or update | a **fresh random `client_id` for each ping**, never stored, so pings can be counted but not linked to each other or to a person |
| **Usage events** (everything else below) | **on by default** (decision, 2026-12-16; Q6); the first-run window says so and offers **Turn off** | a random `client_id` made on first start, stored locally in the instance's data directory (not in its settings), deleted and replaced by **Settings → Delete my data** or by turning analytics off |

Either kind is off when the instance's flat `analytics` key is `false` (`analytics = false`; there is no `[analytics]` table), `WIFEDIVE_NO_ANALYTICS=1` or `DO_NOT_TRACK=1` is
set, and the MSI accepts `ANALYTICS=0` so an administrator can install with it off. A build without a
measurement id (any build from source, and every fork) has analytics compiled out: only our release
pipeline injects `WIFEDIVE_GA_MEASUREMENT_ID` and `WIFEDIVE_GA_API_SECRET`. The API secret ships in
the binary, as with any desktop GA client, so anyone could send fake events; we treat the numbers as
estimates and filter on our own release versions.

**The events.** Every event carries `app_version`, `os_build` (for example `26100`), `arch` and
`channel`. Durations and counts are sent as buckets (for example `<1s`, `1–3s`, `3–10s`), never as exact
values.

| Event | When | Parameters |
|---|---|---|
| `wd_install` | first start after a fresh install | — |
| `wd_update` | first start after an update | `from_version` |
| `wd_setup_step` | each first-run step finished or abandoned (CX §3.1) | `step` (1–7), `outcome` (done, skipped, failed, quit), `error_code` |
| `wd_setup_complete` | the practice session ended | `duration_bucket` |
| `wd_session_start` | a session reaches Listening | `trigger` (click, talk, wake_word, hotkey, cli), `input` (voice, text) |
| `wd_session_end` | the session closed | `reason` (user, hangup, server, error), `error_code`, `duration_bucket`, `commands_bucket`, `interrupts_bucket`, `talk_to_listening_bucket`, `first_audio_bucket` |
| `wd_tools` | with `wd_session_end` | one count bucket for each tool family: pointer, keyboard, text, scroll, drag, ink, inspect, review, spotlight, sleep, memory |
| `wd_error` | an error card is shown (CX §5) | `error_code` only |
| `wd_feature` | a menu item is used | `name` (tasks_and_notes, screen, report_problem, hotkey_on, hotkey_off) |

**Not sent yet** (wire Task 26b). `trigger` is never `talk` or `hotkey`: the droid cannot yet tell a
Talk press from a click on it, so both are sent as `click`, and there is no hotkey yet. Setup steps
1–3 are not sent: they are the tray's generic setup (sign-in and the Port OS steps before the
Wifedive ones), which knows nothing of Wifedive; steps 4–7 are. Each comes in the change that adds
what it measures.

**Never sent:** screen images, audio, typed or spoken text, tasks, notes, history, window titles, app
names or the Spotlight query, file names, the ChatGPT account, the Skydive session id, tokens, or
anything from a problem report. Event parameters are a closed Rust enum, so there is no free-text field
to put such data in, and a test fails if a parameter value is not one of the declared values or buckets.

**The GA property.** Google signals off, granular location and device data off, data retention two
months, no ads links, `non_personalized_ads: true` on every request.

**Transparency.** Settings shows the analytics switch, the stored `client_id` and **See what is sent**:
the last 100 events exactly as sent, kept locally. `portos wifedive analytics status|on|off` does the same from
the command line, and `docs/guides/cli.md` and `docs/reference/config.md` document it in the same change.

**Tests.** G0 and G1 send to a fake endpoint in `portos-testkit` and check every event against the
table above, the bucket rules and the "never sent" list; no test reaches Google. One opt-in release check
posts a sample of each event to the GA4 validation endpoint (`/debug/mp/collect`).

## 10. Testing layers and milestones

### 10.1 Layers

| Layer | What runs | Server | Where |
|---|---|---|---|
| G0 core replay | the core alone; recorded `client_in` events replayed at their `dt_ms` with a fake clock; catalogue fixtures | none | `cargo test`, every CI run |
| G1 components | core + executor, keymap, mapper, overlay renderer and store against `FakeDesktop`; the 39 protocol-lab probes and 10 FSM regressions as fixtures; TLA random walks | none | `cargo test`, every CI run |
| G2 local live | the real worker (str0m, MF, WASAPI, hooks, overlay) against the fake Skydive server in `portos-testkit`, cross-checked with a Python validation server; fault injection (loss, reconnect, slow executor, close mid-history) | fake | a Windows box with a logged-in desktop |
| G3 real server | the worker against `chatgpt.com/realtime/sd` driving the golden apps (2048, piano, reaction time, ink) and the `tool-catalogue` scenario | real | manual or scheduled, bounded rate |

The Windows worker writes exactly the raw trace format of the golden recordings
(`{"t", "kind", "data"}` per line plus a metrics summary), so Windows runs can be promoted to goldens and
checked by the same 282 checks. The seven check ops (`count`, `fields`, `ordered`, `metric`, `ack_links`,
`command_status_by_type`, `no_errors`) are implemented in Rust (with `fraction_equal`, same-element `where`
predicates and the strict `ack_links` and `no_errors`; Task 7 put them in
`crates/portos-skydive-core/tests/support/checks.rs`, where they reproduce the recordings' published verdicts and
details on all 282) so G0 can evaluate each scenario's own `manifest.json`. The recordings are private test data
kept outside the repository; the repository has a small synthetic set
([TESTING](development/TESTING.md#skydive-goldens)). A Python model client stays as an oracle: the same seeded
event streams go to both cores, and every difference in output is either a documented strictness fix or a bug.

### 10.2 Milestones

Each milestone is something that works end to end against the real server, however small, and is
shown with a short screen recording. Later milestones add to earlier ones and never rewrite them. **The
first demo that matters is M3: the agent plays the piano on Windows from a typed prompt.** Everything
before it is the shortest path there; everything after it widens it.

The piano run (golden `piano`, recording `real-server-piano-151`) is a typed prompt ("Play a short tune
on the piano, for example C E G C, using the letter keys or clicking the piano keys.") followed by 22
command batches, mostly `press` of one letter and `sleep 300`, with 84 `memory.update`s that the client
must acknowledge. Its checks: at least two notes in the piano app's log, no errors, median command
result latency at most 100 ms, and acknowledgements within 50 ms. The app is
`tools/golden_apps/piano.html` in the wifedive repository. So the demo needs live video (commands carry
`has_capture_ts`), keyboard input, `sleep`, memory acknowledgements and a loop that answers within a few
ticks. It needs no audio, ink, inspect, review or mouse.

| # | Milestone | Builds | Can stay fake or minimal | Done when (on Windows) |
|---|---|---|---|---|
| M0 | Harness | vendored goldens with hashes; Rust check evaluator; the loop, `Schedule`, bus and virtual clock with no systems; catalogue and coverage test skeleton; lint and architecture tests | everything else | the evaluator agrees with the recordings' published verdicts on all 282 checks; architecture tests green on an empty loop |
| M1 | **First session established** | W1 profile, W2 signalling, W3 credentials, W4 str0m; C1 codec, C3 lifecycle, C11 memory (acknowledge only), C12 history (answer from an empty store), C17 clocks; synthetic video (a still frame with correct STIME at 30 fps); W16 recorder | audio (silence), desktop, store on disk | G0 and G2 `session-new` and `session-close`; G3: offer, 201 answer, data channel open, `session.created`, history frames sent, clean `session.close`. **Go or no-go for str0m.** |
| M2 | **First tool acknowledged, text input** | C15 text input (`input.text.append`, `input.accepted`); C5 batches, C6 commands, C4 context, C9 timing (`sleep`, `wait`); C16 telemetry; executor against `FakeDesktop` | real input and capture: the model still sees the still frame | G0 and G2 `input-text`; G3: a typed "press the letter a" gets `computer.commands` and the client answers `succeeded` results in order, with every `memory.update` acknowledged |
| M3 | **First control and screen capture, text input: the piano demo** | W5 WGC capture of the granted display and W6 hardware H.264 with STIME (GPU path); W9 mapper, W10 keymap, W11 executor (`press`, `text`, `click`, `move`, `sleep`, `wait`); W12 hooks and C10 input guard (interrupt and release; NACK); W15 `display` grant; W20: Talk and End call on the droid window (`voice = "skydive"`), awake during the call and asleep after; a typed prompt from `portos wifedive say` or the droid text box; pictures in the display's aspect (§2.3); connect stage budgets (8 s data channel, 1.553 s `session.created`) | the OOBE (a config file grants the display); overlay, ink, review, inspect; automatic reconnect (M5) | G3 `piano` passes all five checks on Windows, three runs in a row, plus G1 catalogue rows for every command the piano run uses; moving the mouse during the run interrupts it and releases all keys |
| M4 | **Several turns and several sessions, text input** | W14 store on disk (tasks, items, files, revisions); history pages from the store; turns within a session | — | G2 and G3 `multi-turn` (two and three turns) and `session-continuation` (history number 82, then 83, in consecutive sessions); the piano demo works as the second session |
| M5 | **Session resumption** | the reference's app-level reconnect: after a drop, a new session request after ~4 s of backoff, with a fresh snapshot and revision and `history.resume = true`; then the reservation reuse, where the request carries `transport.instant_connect = true` and skips the `/realtime/sd` POST while a cached answer is valid (data channel budget 5 s instead of 8 s; never on a first connect). First a probe records what the server does | — | the probe is recorded as a new golden; then that golden passes at G2 and G3 and the user sees "Reconnecting…" instead of an error for a short drop; never two sessions at once |
| M6 | **First control and screen capture with audio input** | W7 microphone with echo cancellation (and WAV input for tests), W8 speaker (dormant: no audio comes down, §2.2); barge-in by voice | — | G2 audio checks (50 packets a second, timestamps +960, contiguous sequence, echo matches); G3 `audio-input` and `audio-active-action`; the piano demo by voice |
| M7 | **Several sessions with audio input** | continuation and resumption by voice | — | `session-continuation` with spoken prompts; a voice session resumed after a short drop |
| M8 | Every tool | C7 inspect (inspect-size IDR, §2.3), C8 review and the countdown (and `confirm` added to the advertised extensions, §7.1), W13 overlay and ink, hotkeys, W19 Spotlight, scroll, drag, hold; C13 safety, C14 tools | — | every catalogue row green at G1 and G2; G3 `game-2048`, `time-sensitive-reaction`, `ink`, `image-inspection`, `active-session-submit`, `tool-catalogue` |
| M9 | Product | OOBE and error states from the [CX](wifedive-cx.md), installer and tray named wifedive, README, W21 analytics (§9.4) with the first-run choice and Settings | — | a new user goes from install to the practice session in under 3 minutes; build, test, clippy and fmt clean |

Notes:

- **M5 is unrecorded on our side.** Every recording sends `history.resume = false`. The Mac app is
  understood to reconnect at the app level: a new session after about 4 s, with a fresh
  snapshot and revision and history resume; the WebRTC peer itself never retries media, and
  `instant_connect` is used only on a reconnect or reservation reuse. M5 builds that, starting with a
  probe that records the server's side. If the server does not resume, M5 becomes "reconnect as a
  continuation session" (M4's mechanism), and the CX says so. Until M5 a dropped or timed-out connect
  is an error card (CX C1) and the user tries again; M2 and M3 do not retry on their own.
- **Connect timing.** Our ~3 s connects are within the reference's stage budgets (ICE gather up to 8 s
  before the POST, the data channel within 8 s of the answer, `session.created` within 1.553 s of the
  data channel). Any timeout must name the stage that ran out (wire plan Task 4).
- **The synthetic still frame in M1 and M2** is enough for the server's freshness rules (STIME and
  capture marks are real); the model sees a still screen and should not be asked to act on it.
- **Stretch for M3:** the piano by clicking keys instead of letters, which adds `click` and `move` on a
  scaled display at 100 %, 150 % and 200 %.

## 11. Open questions, risks and non-goals

| # | Item | Proposal |
|---|---|---|
| Q1 | The macOS identity hides Windows from the model, which then uses Mac habits; and an open-source client that reports macOS needs OpenAI's OK | **Platform: decided 2026-12-16** (owner): `platform: "macos"` with the Mac keymap for M2 and M3 (§7.1). `platform: "windows"` with an honest keyboard profile is the intended mechanism but unverified for the model; it is a later option that needs a G3 comparison before adoption, not a switch now. Alternatives in §7.2; measure task success at G3. **Still open:** get written agreement before the repository is public (see the [PRFAQ](wifedive-prfaq.md)). |
| Q4 | Full desktop with several displays: which one does the model see? | The one granted (primary by default); switching displays mid-session is P1. |
| Q5 | The `display` grant mode changes the computer-use contract | Update `docs/computer-use-contract.md` in the change that adds the mode. |
| Q2 | Should the model see its own ink in capture? | Visible by default (matches macOS as far as we know); `WDA_EXCLUDEFROMCAPTURE` is a one-line switch if the recordings say otherwise. |
| Q3 | Unobserved results (`hangup`, canvas forms) | **`hangup`: resolved 2026-12-16 (owner): it ends the session**, as we do. It gets a generic `succeeded` with no output, after releasing held input, then the client closes. The client must close: the real server does not end the session itself. In `model-confirm-hangup-158` it sent a `computer.stop` 8.3 s after the hangup and 116 `memory.update`s until the client closed, 34.1 s after it. That recording's `succeeded` and continuation came from the recorder's no-op emulator, so the golden deviations that rest on it stay listed with that reason. Canvas and shape tools are never enabled in the reference, so we do not advertise them and return no `canvas_id` or output. Fake-server tests now; the G3 `hangup` probe (§8.5) as a check; never guess a payload. |
| R1 | str0m vs libwebrtc (bandwidth estimation, RTX, pacing, DTLS role) | M1 is the go or no-go against the real server; the transport trait keeps a shim possible. |
| R2 | Hardware H.264 encoders differ | Normalise SPS bytes; check capabilities at start; software MF fallback. OpenH264 only if licensing is settled. No periodic GOP: keyframes only on events (W6), so an encoder that cannot hold an infinite GOP needs its forced-IDR path checked. |
| R3 | Echo cancellation quality varies by device | Use the system communications path first; measure false barge-ins in G2 with a loopback WAV; fall back to a software canceller only if needed. |
| R4 | Low-level hooks can be slow, and Windows removes a hook whose callback stalls | Hooks on a dedicated thread that only forwards events; a test that measures callback time. |
| R5 | Tests that need a real desktop | G2 and G3 on a dedicated Windows box or VM with auto-logon, not a service session; G0 and G1 run anywhere. |
| D1 | New dependencies | `flate2` (pure-Rust backend) for history frames; more `windows` crate features for WGC, the MF encoder and hooks. Each is justified in its change, per AGENTS.md. |
| D2 | Network access | `chatgpt.com` only while a session runs; and `www.google-analytics.com` for install pings and usage events, never during a session (§9.4). |
| Q6 | Analytics on by default (decided 2026-12-16) | Get a privacy review before the first public release. EU rules (GDPR, ePrivacy) generally require consent before analytics identifiers are stored, and a pre-ticked or opt-out choice does not count, so EU users may need a real yes or no first. The switch already exists; only its default would change by region. |
| Q7 | Screen shape | **Resolved 2026-12-16**: no letterbox. The picture keeps the display's aspect, sized by the Mac app's rule (1024 on the longest side, a 768-block budget, a 0.41×points floor: 1024×576 at 1080p, 1056×594 at 1440p), and inspect stills keep it too (0.78×points floor, 2,048 blocks; the exact bound is decided by G3 `image-inspection`); no crop, no display-mode change; clicks outside the picture fail. The rule is §2.3. W5 and W9 keep sharing `geom::Letterbox`; only its policy changes (wire plan Tasks 13 and 14). |

Non-goals here: several audio or image streams at once, physical sensors or actuators (the "future end
state" in the drawing), and any change to the server protocol.

## 12. Why not the C#/.NET plan

An earlier migration note recommends a C#/.NET core, a WPF/WinUI shell and a native libwebrtc shim. Its
protocol rules, reducer split, strictness list and phase gates are kept here. The stack changes because
portos-desktop already runs WebRTC (str0m), Opus, WASAPI, Media Foundation, capture, `SendInput`, a
policy engine, plugin supervision, CLI and local API, and a test kit on Windows. A .NET client would
rebuild all of that and still need the libwebrtc build, which is the largest cost in that plan. One
language and one sans-IO style from transport to protocol keeps the replay tests meaningful down to the
wire. The Python model client stays the oracle; nothing in the product depends on it.

## 13. Changes 2026-12-16 (protocol answers)

- Queue diagnostics carry a stable source label and the occupancy at refusal. Phase A holds later
  transport events in order once the eight-slot BatchReady lane is full, then resumes next tick.
  The driver admits local reports before transport. At most 256 of the 512 core input slots can
  hold transport backlog. The worker ingress ring holds 512 reports and has a separate one-slot
  overflow channel. The link's inbound and outbound queues each hold 256, with an 8,192-event
  backlog for inbound messages. If ingress disconnects, the worker checks the overflow channel
  again before reporting a lost connection. Transport overflow keeps the public `connection_lost`
  label with the queue's typed capacity and fill in status, metrics and the overflow log line.
  The hooks queue holds 1,024 discrete edges plus one failure slot. Motion
  keeps a first sample in a dedicated nonblocking slot per scope, plus a coalesced latest sample.
- The Media Foundation input wait is 500 ms. On a stall, the media lane can replace the affected
  encoder on the same device with the existing display capture, scaler, picture and clock. The
  receiver holds the last decoded picture during the gap. Capture freshness resumes once an IDR
  with the replacement encoder's SPS and PPS enters the link. If the link refuses the first
  complete IDR, the lane retains its SPS and PPS for the next IDR from that encoder and display
  epoch. The retried picture carries its own STIME before the parameter sets. A failed hardware
  open or bind tries software in the same attempt. A repeated hardware stall within five seconds
  tries software directly, including after a full capture rebuild.

From the answers to our protocol questions, the controller's rulings on them and the owner's decisions
of the same day:

- **Screen shape (Q7) resolved:** new §2.3. No letterbox; context frames and inspect stills keep the
  display's aspect, sized by the Mac app's budgets (a size table; 1024×576 only at 1080p); inspect
  stills use the 0.78×points / 2,048-block path, unconfirmed; a display change releases input, forces
  an IDR and adds a "display changed" sentence; W9 is a uniform scale; clicks outside the
  picture fail. §2.1, W5, W9, §8.4 and §9.1 follow.
- **Video:** SDP `profile-level-id=42e01f`, `packetization-mode=1`, `level-asymmetry-allowed=1`; SPS
  level per picture size; keyframes only on events, no periodic GOP (W6, R2).
- **Identity (Q1, §1, §7.1):** the owner kept `platform: "macos"` with the Mac keymap; `platform:
  "windows"` is a later option after a G3 comparison, not a switch. The request body advertises only
  what we implement (`command_extensions: ["hangup"]` until M8), names the real picture sizes and omits
  an empty `deferred_tasks` (§5.3). The open-source sign-off part of Q1 stays open.
- **Input guard (§2.2, C10, §5.3, I10, §8.4):** NACKs only while real input is pending, ~30 Hz, scope
  `pointer`, `keyboard` or `all`; no 300 ms window; new quiet periods (default 0 ms) delay commands
  after real input.
- **Results (§2.2, C8, §5.3, §8.4, Q3):** the full status and code list; `confirm` output is required;
  a cancelled review ends `review_cancelled`; `hangup` releases input, then succeeds with no output;
  canvas and shape tools are not advertised.
- **Connect and reconnect (C3, W2, M3, M5):** stage budgets 8 s (data channel) and 1.553 s
  (`session.created`) replace 10 s and 10 s; an unknown event type closes the session; the Mac app's
  app-level reconnect (~4 s backoff, history resume, `instant_connect` on reuse only) is M5, not M2 or M3.
- **CLI:** the command is `portos wifedive` (`start`, `stop`, `say`, `status`; also `analytics` in
  §9.4), and the plugin is named `wifedive`. Skydive stays the protocol name and the crates keep their
  `portos-skydive-*` names.
- Analytics (Q6, §9.4 apart from the command name) and the PRFAQ are unchanged: those questions are
  still open.

Also from the second set of recordings, with the controller's rulings on it:

- **§2.3 sizes:** the context size follows the Mac app's budget (768 blocks, 0.41×points floor,
  4,096-block cap); a size table replaces "16:9 gives 1024×576", which holds only at 1080p (1440p gives
  1056×594, 4K 1152×648). Inspect stills use the 0.78×points floor and 2,048-block budget;
  the exact bound is unconfirmed and the G3 `image-inspection` run decides it.
- **Display change (§2.3, W5, C15):** no wire event; release held input, reconfigure, force a keyframe
  and add a "display changed" sentence to the next submission.
- **§7.1:** no `keyboard.layout` (real-app requests have none); `instant_connect` only on a reconnect
  or reservation reuse, never on a first request.
- **§8.4 `computer.stop`:** it ends `skipped/stale_context`, as in the reference; the client still
  releases held input locally (I9); the G3 expectation follows.
- **§8.4 and §8.5:** `model-tools` shows `pen2`–`pen7`, `spotlight`, `space_right`, `angle`, `hold`,
  `confirm`, `confirm.cancel` and `hangup` on the real server (the `confirm` and `hangup` outcomes came
  from the recorder's emulator) and two `computer.inspect` results that succeeded. The server's echoed
  effective profile drives W10 and the §8.4 matrix. The M4–M8 code items are listed in §8.5.

### Local response measurement

Session-relative integer nanoseconds map the RTC and native input Instants, WASAPI packet
QPC and WGC source QPC to the REC origin. The diagnostics lane retains up to 30 seconds.
It measures E at speech end or successful typed write, D₀ at the first actionable batch,
Dᵢ at each ready batch’s RTC receipt, Iᵢ at accepted effective input and Vᵢ at the first
qualifying changed source capture. Vᵢ − E equals (D₀ − E) + (Dᵢ − D₀) + (Vᵢ − Dᵢ).
The lane records preview and control batches separately from D₀. It retains unresolved
requests independently and tallies each duration once at its own level. Before replacing
the display reduction or ending capture, the worker tries each pending slot once in
source order without waiting. It records unavailable samples as `e2e.frame_gap` at their
source time. A diagnostics queue gap invalidates the next comparison. Reused pictures,
retired epochs, gaps and ambiguous actions cannot supply visual evidence. See the
[status guide](guides/cli.md#commands).
