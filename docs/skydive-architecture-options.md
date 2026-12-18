# portos-skydive: internal architecture options

Status: decided (2026-12-15): option B
Companion to the [architecture plan](skydive-windows-plan.md). The plan says *what* the client must do
(components C1–C17 and W1–W20, invariants, the tool catalogue). This document compares three ways to
structure *how* it does it. Each option was designed separately by an architect asked to make it as
strong as possible and to say where it breaks. The scores are each designer's own, so read them as a
rough guide, not as a measurement.

## 1. The three options

### A. Hub and spoke with stateless effect reducers (Redux / Elm style)

One hub thread owns all protocol state, split into one slice per reducer. Every event goes to the hub;
the reducers that subscribe to that event kind run as `(slice, reads, event) -> effects`. Spokes are the
I/O adapters (str0m, capture, executor, overlay, store, timers) and feed their results back as events.

- To keep the implicit order safe, a reducer may not read the slice of another reducer on the same
  event. When one decision must win (a Tab during a review is "continue", not "user input"), the first
  reducer *raises* a follow-up event that the second subscribes to.
- Strong: pure reducers make per-tool tests trivial.
- Weak: precedence becomes chains of raised events
  (PhysInput → UserInput → Interrupt → InspectCancel → InspectResolved). Adding one subscriber can
  reorder effects and change goldens with no visible cause in the code. The hub orders effects but not
  how they run across spokes.

### B. Fixed-timestep game loop

One loop thread ticks at 200 Hz (5 ms). At 5 ms, every protocol constant is a whole number of ticks:
20 ms audio is 4 ticks and ±50 ms is 10. Each tick has two phases:

- Phase A applies the inputs queued since the last tick, in stamp order, to the system that owns each.
- Phase B runs the systems (guard, context, lifecycle, batches, commands, memory, history, telemetry,
  frame scheduler) in a fixed, declared order.

Systems own private state and talk through typed queues that must be empty at the end of every tick.
str0m is polled inside the tick.

- Strong: one decision thread, a virtual clock, and an explicit order make replay exact. It is also
  easy to explain.
- Weak:
  - The loop wakes 200 times a second even when idle.
  - Matching the goldens' event order needs 0.1 ms virtual ticks in tests, so the timing we test is not
    the timing we ship.
  - An 8 MB `memory.update` decode overruns about 6 ticks.
  - Where an event lands relative to Phase A/B quietly changes behaviour.
- ECS was judged overkill: a shared component world would be the session blob again.

### C. Deterministic reactors with a journal (Lingua Franca style, plus deterministic-simulation replay)

Every outside event (data-channel bytes, capture marks, real input, executor results, store commits)
goes through one sequencer. The sequencer stamps it once with QPC and appends it to a journal. The core
is a fixed graph of small reactors. Each reactor owns private state and has typed input and output
ports, and each reaction declares what triggers it and what it writes.

- Ordering:
  - At assembly time, the reactions are sorted into an acyclic precedence graph.
  - When two orders are both legal, the choice is an explicit edge, for example "results before
    telemetry".
- Time:
  - Every deadline (inspect 3.0 s, settle 0.35 s, `wait`, `sleep`, the review countdown, NACK pacing)
    is a logical timer that the runtime fires at an exact time.
  - The thread sleeps until the next input or the next deadline, so there is no fixed tick.
- Strong: any journal replays the outbound bytes exactly, so every live run or field bug becomes a
  replay test, and the order is declared rather than implied.
- Weak:
  - Logical time and precedence edges are unfamiliar to most contributors.
  - Rules that cut across concerns (inspect needs freshness, the IDR confirmation and the result list;
    review interacts with the input guard) can form cycles that must be broken with an explicit delay.
  - The journal holds typed text, so redacting it for privacy breaks exact replay of `computer.text`.

The designer of C weighed and rejected:

| Option | Why rejected |
|---|---|
| Statecharts | Good for the modes of one concern, but say nothing about ordering or replay. They are used inside reactors instead. |
| Actors with supervision | Mailbox interleaving is not deterministic, and restarting is wrong for a session that must close on `protocol_error`. |
| Pure event sourcing | Has no internal structure, so it drifts back into one big reducer. |
| FRP / dataflow | Suits media, not an ordered, cancellable control plane. |
| Esterel / Lustre | The right idea, but has no Rust tooling. |
| Time-triggered polling | Too much latency. |

## 2. Scores

1 is worst, 5 is best. Each designer scored their own option.

| Criterion | A: hub + reducers | B: game loop | C: reactors + journal |
|---|---|---|---|
| Determinism and replay | 4 | 5 | 5 |
| Timing fidelity | 3 | 4 | 4 |
| Interrupt latency | 3 | 4 | 5 |
| Decomposition (no blob) | 4 | 4 | 5 |
| Invariants enforceable by lints and tests | 4 | 4 | 5 |
| Per-tool testability | 5 | 5 | 5 |
| Fit with str0m, tokio and the computer-use engine | 4 | 3 | 4 |
| Learning cost (higher is easier) | 2 | 3 | 2 |
| Ease of protocol change | 3 | 4 | 3 |
| **Total** | **32** | **36** | **38** |

## 3. What all three agreed on, whichever option we pick

The designers worked separately and still reached the same answers on these points. They should go into
the plan as requirements, not options:

1. **One decision thread, with no clock and no I/O.** The protocol core is a pure function of stamped
   inputs. str0m is already sans-IO and fits it.
2. **The media plane never enters the core.** Mic → Opus → str0m and WGC → Media Foundation (with
   STIME) → str0m run on their own threads, so a slow decision never delays a 20 ms audio frame.
3. **A reflex path for user interrupts.** The hook thread bumps an atomic input epoch. The executor
   checks it before every `SendInput` step (text in chunks of 16 or fewer characters, drags in steps of
   10 ms or less) and releases everything it holds on its own thread. The core only decides the result
   and the NACK. This is what makes "input released within 100 ms" hold even when the core is busy.
4. **One clock mapping.** QPC → NTP is fixed once per session. The capture thread stamps each frame once
   and gives the same value to the encoder's SEI and to the core (I8).
5. **Memory writes and history snapshots go through one FIFO store.** All three found the same race:
   history pages built before the store has committed the revision are wrong, and the server closes the
   session with `protocol_error`.
6. **The inspect settle timer starts when the 1376×890 IDR is actually sent,** not when it was
   requested.
7. **Large payloads are decoded off the decision thread** (up to 255 chunks of 32 KiB each), behind a
   sequence barrier that keeps the order.
8. **Golden comparison tolerates small `dt_ms` differences.** The recording shows 3002 ms where an exact
   client produces 3000 ms. Everything else is compared exactly after normalisation.

## 4. Decision: B, the fixed-step game loop (2026-12-15)

The owner chose **B**. C scored higher on paper, but what it adds over B (declared ports, a checked
precedence graph, the journal) is hard to explain, and a journal that grows for the whole session is a
cost and a privacy risk. B gives the same determinism from one loop thread, a virtual clock and an
explicit order, and it is easier to read.

What B takes from this comparison:

- The eight points in §3 hold regardless, and are in the plan.
- The loop exists only while a session is connected, so its 200 wake-ups a second cost nothing when
  wifedive is idle.
- Large decodes run on a job thread behind a sequence barrier, so they cannot overrun ticks.
- Where an event is handled (phase A, per event, or phase B, per tick) is part of each system's
  documentation, and a change between the two needs a golden to prove it.
- No journal. The recorder writes a bounded trace only for tests and opted-in problem reports.

The plan's [§4](skydive-windows-plan.md#4-design-rules-a-fixed-step-loop-decomposed-no-session-blob)
describes the loop as adopted.

## 5. Performance and memory layout

The three designs above were compared on ordering, time and testability. This section adds what they
left out: where the time and memory actually go, and how the data is laid out. The numbers are
estimates from the protocol and the goldens; §5.5 says how we measure them.

### 5.1 Where the bytes and the work are

| Path | Rate | Size | What dominates |
|---|---|---|---|
| Display capture (full desktop, the default) | 30 fps | 2560×1440 BGRA = 14.7 MB a frame (442 MB/s); 4K = 33 MB (about 1 GB/s) | memory bandwidth, if it ever reaches the CPU |
| Context frame after scaling | 30 fps | 1024×660 BGRA = 2.7 MB (81 MB/s) | the same |
| Inspect frame | on request | 1376×890 BGRA = 4.9 MB | one IDR |
| Encoded video | 30 fps | about 1–3 Mbit/s: roughly 5–15 KB a frame, an IDR 50–150 KB, in 1200-byte RTP packets | packetising, SRTP |
| Audio up and down | 50 packets/s each way | 960 samples (20 ms) of PCM in, about 100 bytes of Opus out | AEC and Opus, on audio threads |
| Control plane (everything the core decides) | a few hundred events/s: 30 capture marks, input coalesced to at most 200, tens of data-channel messages, timers | mostly under 1 KB; `memory.update` up to 255 × 32 KiB (8 MB) | JSON decode |

At about 5 µs an event, the control plane costs well under 1 % of one core in any of the three designs.
**The performance risk is the media plane, not the decision core.** Most of all, it is the full-display
frames: copying a 4K desktop to the CPU 30 times a second, as the existing `BitBlt` path does for
screenshots, would use about 1 GB/s of memory bandwidth before any encoding.

### 5.2 Rules for the media plane (any architecture)

1. **Frames stay on the GPU.** WGC gives a D3D11 texture. Scaling to 1024×660 (and 1376×890 for
   inspect) and conversion to NV12 happen on the GPU (the D3D11 video processor), and the Media
   Foundation hardware encoder reads the texture through a DXGI device manager. No CPU readback in the
   steady state; the CPU sees only the encoded access unit. The software encoder fallback is the one
   path that reads back, and only the scaled frame.
2. **One allocation at session start, then pools.** Encoded access units, RTP packets, Opus frames and
   PCM blocks come from fixed-size pools (slabs of equal-size buffers indexed by a small handle) sized
   when the session starts. Buffers go back to the pool; nothing is allocated per frame or per packet.
3. **Single-producer, single-consumer rings between threads,** fixed size, with "drop the oldest
   context frame" and "never drop an inspect frame" as the only overflow rules. No locks on the audio
   threads.
4. **The STIME SEI is written into the access unit's buffer in place,** not by building a new buffer.

### 5.3 Rules for the decision core (any architecture)

The core holds about twenty components, one of each. Structure-of-arrays only pays when code loops over
many items of the same kind, so it is used where there are many, and nowhere else:

| Data | Count | Layout |
|---|---|---|
| Capture marks | 64 in a ring | SoA: arrays of NTP times, frame numbers and epochs, both fixed-size; used for inspect matching and the NACK cadence. Freshness itself needs only the A/B/C context ([core spec §5.1](skydive-core-spec.md#51-context-c4)) |
| Commands of the current batch | up to a few dozen | a slab owned by the batch; commands refer to each other by index, never by pointer; cleared, not freed, between batches |
| Ink strokes | hundreds to thousands of points | SoA: x, y and time arrays per stroke in a per-session arena, cleared on `annotations.clear` |
| Result slots | one per command | a fixed array beside the command slab |
| Tasks, items, files | tens to hundreds | a slab with generational ids, sorted index by id; lives in the store, not the core |
| The components themselves | one each | plain fields of one struct |

And:

- **The whole core is one allocation.** The assembly (A's hub, B's `Schedule` or C's reactor graph) is
  a single struct with fixed capacities, allocated once when the session starts. Ports and queues are
  fixed-size arrays inside it. That keeps everything the core touches in one contiguous block, which is
  the "primary allocation" we want.
- **Static dispatch only.** No `Box<dyn ...>` in the core, no per-component heap mailboxes, no
  `Rc`/`Arc` graphs. A reaction, reducer or system call is a direct function call the compiler can
  inline.
- **Zero allocations in the steady state.** After start-up, handling a capture mark, an input event or
  a command batch allocates nothing. JSON is decoded borrowing from the received buffer; only
  `memory.update` and history, which must outlive the message, copy into the store's slab, off the
  decision thread.

### 5.4 What this means for the three options

| | A: hub + reducers | B: game loop | C: reactors + journal |
|---|---|---|---|
| Natural layout | slices inside one hub struct: contiguous | systems as fields of `Schedule`: contiguous; the most natural home for SoA and slabs | as fast as B **if** the graph is a generated struct with static dispatch; as slow as a heap of objects if it is built at run time from `Box<dyn Reactor>` and per-reactor queues |
| Extra cost | raised events are extra calls and copies; event cloning must be avoided | 200 wake-ups a second when idle; overruns when a large decode lands in the loop | the journal: about 100 bytes an event into a preallocated ring, written to disk by another thread |
| Risk | low | low | depends entirely on the implementation |

So the comparison in §2 held with one condition: C was only acceptable as a compile-time assembly,
one struct with fixed-capacity ports and direct calls, which makes it the same machine code as B with a
different way of declaring the order. We chose B (§4); its systems, order and state are in the
[core spec](skydive-core-spec.md).

### 5.5 Budgets and how we check them

| Budget (starting values) | Checked by |
|---|---|
| Core: p99 under 50 µs an event; zero allocations after start-up | benchmarks over the golden inputs, and an allocation-counting test over a replay (needs a dev-dependency such as `dhat`; the reason goes in that change, as AGENTS.md asks) |
| Capture to first RTP packet: p95 under 20 ms at 1024×660 on a hardware encoder | G2, using STIME against the send time |
| Full-desktop 4K capture: no CPU readback in the steady state | G2: process memory bandwidth and CPU, plus a test that the readback path is not taken |
| Real input to all held input released: p99 under 10 ms (the hard limit is 100 ms) | G1 with the fake desktop, G2 with real hooks |
| The whole worker: under 10 % of one core and under 200 MB resident on a 4-core laptop, encoder on the GPU | G3 runs |

## 6. Open questions

| # | Question |
|---|---|
| O2 | Should freshness be checked again when a command runs after a long `wait`? Today the plan checks the capture timestamp when the batch arrives and only the display epoch at dispatch. |
| O3 | How are input races at the instant of injection, which only the executor sees, tested beyond G2? None of the options can replay them from the journal. |
| O4 | Does the D3D11 video processor scale and convert to NV12 on every supported Windows 10 and 11 machine, and do Intel, AMD and NVIDIA hardware encoders accept its textures? Check at G2; a compute-shader scaler is the fallback. |
