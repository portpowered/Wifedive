# Skydive core: systems, order, timing and state

Status: proposed (2026-12-16); updated the same day with the answers to our protocol questions (§11). This is the implementation spec for the fixed-step loop chosen in the
[architecture options](skydive-architecture-options.md#4-decision-b-the-fixed-step-game-loop-2026-12-15)
and summarised in the [Windows plan](skydive-windows-plan.md#4-design-rules-a-fixed-step-loop-decomposed-no-session-blob).
Where they differ, this document wins and the plan is updated to match.

It says, for the core crate `portos-skydive-core`:

1. which systems exist and in what order they run, with a reason for each position (§2);
2. how a tick runs and what "on time" means (§3);
3. every message between systems, who sends it, who receives it, and what happens when its queue is full (§4);
4. the state each system owns, with its fixed capacity (§5);
5. the state machines, as transition tables (§6);
6. the threads around the loop and the channels between them (§7);
7. which orderings on the wire are guaranteed and which are not (§8).

The facts it relies on come from the golden recordings (kept outside this repository; see
[TESTING](development/TESTING.md#skydive-goldens)), from protocol notes on the macOS client, and from the
answers to our protocol questions (2026-12-16; binding where they state what the Mac app does, advisory
where marked unverified). Where a rule is inferred and not yet observed, it
says so and names the open question (§10).

## 1. What the recordings fix

These facts constrain the design. Each was checked against a recording or the protocol notes.

| # | Fact | Source |
|---|---|---|
| F1 | Every `ready` command gets **its own** `computer.command.results` message (one result in `results`), immediately followed by that command's `telemetry.report` (`type: command`). A batch of two commands produces result, telemetry, result, telemetry. | `active-session-submit` (batch 5: two moves) |
| F2 | `capture_to_ready_ms` grows across consecutive commands (717, 720, 1024, 1025, 1332, 1639 ms in the piano run): the server keeps using one capture time while the context stays valid. The freshness rule therefore accepts a timestamp far older than the newest frame. | `piano` |
| F3 | Freshness is the reference's A/B/C rule: valid iff the context is not invalidated, A and B are set, `A − 50 ≤ t ≤ B + 50`, and (C unset or `t > C + 50`); the 50 ms tolerance is confirmed by the owner (2026-12-16). Invalidation sets A and B to unset, C to the old B, and bumps the context id. A command without a capture timestamp (`has_capture_ts` absent, as on every `computer.stop` the real server sent: 19 of 19; §5.4) is `skipped/stale_context`. Two known differences that do not apply to us: the reference treats context id 0 as always valid (our id starts at 1 and never takes 0, §5.1), and it also requires `mode != 1`, a mode we do not know and do not have. | the protocol notes; `piano` cmd:8 |
| F4 | `computer.inspect` does not hold the queue: `memory.update`s and later work continue while it is pending. | `audio-input` |
| F5 | `memory.updated` follows its `memory.update` within a millisecond in the reference (median 0.2 ms, max 7.1 ms); the golden budget is ≤ 50 ms. | `piano` metrics |
| F6 | A sleep of 300 ms produces its result 303–306 ms after the batch arrived. | `piano` |
| F7 | The NACK text is `NACK user-input scope=<pointer|keyboard|all> since=<s> latest=<s>` in local monotonic (model-clock) seconds with six decimals (`%.6f`, as the Mac app writes them), never NTP or Unix time, plus `held_modifiers`, the held keys in press order (`["cmd","a"]`). `since` is the oldest pending real input, `latest` the newest. The goldens' shorter form (`since=3.15`) is the malformed probe the server rejected with `invalid_event`. | `failure-modes`, protocol answers |
| F8 | Startup telemetry is the first thing sent, right after `session.created`. | every recording |
| F9 | Batches seen: 182 of one command, 3 of two, 1 of three, 1 of 39. | all goldens |
| F10 | Result codes seen: `succeeded`, `skipped/stale_context`, `failed/inspection_timeout`, `failed/invalid_command`. The full reference set: `status` is `succeeded`, `failed`, `skipped` or `interrupted`; `code` (non-success only) is `stale_context`, `invalid_command`, `inspection_timeout`, `user_input`, `review_cancelled`, `inspection_pending`, `no_more_detail` or `execution_failed`; `timestamp` (seconds) on success; `output` optional. The envelope is `computer.command.results` with `held_modifiers`. | all goldens; protocol answers |
| F11 | A NACK is sent only while real physical input is pending or rejected, at the session loop's cadence (~30 Hz), with the same `since` and an advancing `latest`, and stops as soon as none is pending. There is no fixed "user active" window and no server reply. A NACK is never synthesized without real input. | protocol answers |
| F12 | `computer.confirm` succeeds only with `output: {"review": "elapsed" \| "continued"}`; the server rejects a missing output (`invalid_result`, "Unexpected command result output."). `computer.hangup` has no fields; its result is a generic `succeeded` with `timestamp` and no `output`, and `held_modifiers` is what is held after cleanup. | protocol answers |
| F13 | The live event decoder has a closed set of 17 cases over 16 type strings (`memory.update` is two cases: `update` and `chunk`). An unknown type is a protocol error ("Skydive event does not match the v1 protocol.") and the session fails. | protocol answers; the protocol notes |
| F14 | Connect budgets: ICE gather before the POST up to ~8 s; the data channel open within 8 s of the answer (5 s on a reservation reuse); `session.created` as the first event within 1.553 s of the data channel opening, else "Timed out waiting for Skydive session.created." | protocol answers |

## 2. Systems and their order

### 2.1 What is a system and what is not

A **system** owns state that lives across ticks and may have a deadline. Everything else is a pure
module: a function from input to output with no state.

| Kind | Name (plan id) | Why |
|---|---|---|
| Pure module | Wire codec (C1) | decodes and encodes; keeps nothing |
| Pure module | Freshness predicate (part of C4) | `fn fresh(ctx: &InputContext, t: NtpMs) -> bool`, so it can be tested with every boundary on its own |
| Pure module | Telemetry records (C16) | builds `startup`, `command` and `guardian` records; the system that has the facts calls it |
| Pure module | STIME / NTP (C17) | SEI bytes and time arithmetic; used by the worker |
| System | the twelve in §2.2 | own state, deadlines or both |

Timing (C9) is not a system of its own: a `sleep` or `wait` is the state of the command in flight, so it
lives in Commands as `InFlight::Sleeping { until }`. Telemetry (C16) has no state left once each
system builds its own records, so it is a module. The frame scheduler belongs to the worker's capture
(W5), not to the core.

### 2.2 The order

`Schedule` runs `update` in this order every tick. The order is a `const ORDER: [SystemId; 12]`; debug
builds record the order they actually ran and a test compares it with `ORDER` and with this table (§9).

| # | System | Plan id | Why it is here |
|---|---|---|---|
| 1 | Context | C4 | Commands and the guard read its view (current input context, newest frame) in the same tick, so it goes first. |
| 2 | Guard | C10 | An `Interrupt` must reach Commands in the same tick, so no command is dispatched after the user moved. Reads Context's newest frame to send at most one NACK per pending scope per frame. |
| 3 | Batches | C5 | Hands checked batches to Commands in the same tick. |
| 4 | Commands | C6 (+C9) | The only place results are emitted. Runs after everything that feeds it forward. |
| 5 | Inspect | C7 | Receives `ArmInspect` from Commands in the same tick, so a second inspect in one batch is refused at once (I5). Its completion goes back on the next-tick lane (§4.2). |
| 6 | Review | C8 | Same reason as Inspect, for `confirm`. |
| 7 | Memory | C11 | Independent of the command path. Its acknowledgements are emitted in phase A or on a store commit; `update` only enforces the chunk deadline. |
| 8 | History | C12 | After Memory, so a page snapshot is requested after any store write emitted in this tick (both go to the store's single FIFO). Paces binary frames and JSON chunks in `update`. |
| 9 | Safety | C13 | Independent; phase A only. |
| 10 | Tools | C14 | Independent; phase A only. |
| 11 | Text input | C15 | Independent; sends typed or spoken text and matches receipts. |
| 12 | Lifecycle | C3 | Last, so every system can request a close in this tick on the forward lane, and `session.close` is the last thing in the outbox. Everything emitted earlier in the tick is still sent; nothing after it is (I1). |

Systems 7–11 have no edges to one another or to 1–6. Their relative order is fixed only so that runs
are reproducible.

### 2.3 Routing in phase A

Every input has exactly one owner. `Schedule` routes by type; before the session is open it routes only
lifecycle inputs, and everything else becomes `Rejected { reason: PreHandshake }` (the reference executed
commands before `session.created`; we do not).

| Input (phase A) | Owner |
|---|---|
| `DcOpen`, `TransportLost`, `TransportOverflow`, `UserStop`, `Hangup`, `session.created`, `error`, `session.closed`, `Rejected` | Lifecycle |
| `CaptureMark`, `DisplayEpoch` | Context |
| `PhysicalInput` | Guard |
| `computer.commands` | Batches |
| `ExecReport`, `OverlayRefused` | Commands |
| `OverlayReport` (a drawing presented, or not) | none: measured only (`overlay_present`) |
| `computer.inspect.started`, `telemetry.frame`, `InspectSent` | Inspect |
| `ReviewContinue` (Tab on the review card) | Review |
| `memory.update`, `ChunkReady` (a chunk decoded before the loop, §7), `StoreCommitted`, `StoreFailed`, `Assembled` (job) | Memory |
| `memory.history.request`, `memory.attachment.*`, `HistoryFrames`, `HistoryJson`, `HistoryRefused`, `DcBuffered` | History |
| `computer.safety.started`, `computer.safety.finished` | Safety |
| `tool.call` | Tools |
| `UserText`, `input.accepted` | Text input |
| `computer.label.updated`, `audio_clear` | none: counted and dropped |

An unknown event type is a `Rejected { UnknownType }` for Lifecycle, which closes the session with
`protocol_error`, as the reference does (F13). Tolerating new event types would be a deliberate
deviation and would need its own flag; we do not have one. The codec's `In` enum has 16 variants for
the reference's 17 cases: `memory.update` with `update` and with `chunk` is one variant, and Memory
tells the two apart (§5.7). The 16 type strings are the same on both sides, so there is no gap. A 17th
variant, `In::AudioClear`, is known and ignored: `audio_clear` is counted (`Counters::audio_clears`)
and dropped, and does not close the session. It is the one deliberate exception to F13. The
protocol notes list `{"type":"audio_clear"}` among the data channel's control messages without
saying which side sends it; an independent client parses it as server-sent, so a server that sends it
must not end the call as an unknown type.

**While `Closing`, routing drops new work** (core Task 12). Once a stop or close has been applied, a
`computer.commands` and a `memory.update` (or the job's `Assembled` for one) are dropped at routing and
counted in `dropped_after_close`: the commands get no result and run nothing, the update is neither
written nor acknowledged. This holds per input, inside one tick too: a batch stamped after a
`UserStop` that phase A routes in the same tick is dropped. Everything else is still routed while
`Closing` (executor reports, store answers, `session.closed`), so cleanup and the close itself finish.
Wire messages a system emitted before the close input still go out, and so do the cleanup effects
(`ReleaseAll`, `HideReview`; I9).

The schedule also makes one input itself: in the tick the session opens it gives Memory
`MemoryInput::Start { revision }`, the `state_revision` of `session.created`, so Memory's `applied`
and `committed` start from the server's revision.

Three codec rules decide what reaches the owners. An unknown `op` in a command batch's `updates[]` is
a `Rejected { UnknownOp }`, which Lifecycle treats like an unknown event type: the session closes with
`protocol_error`, since a batch we cannot read in full cannot be answered in order. An update with no
`op` (absent, `null` or not a string) is the same `UnknownOp`, for the same reason: it is no op the
protocol has. Any other part of a batch the codec cannot read (a missing or malformed `batch_seq`,
`updates`, update or `command_id`, or an id over 64 bytes) is a `Rejected { BadBatch(field) }`, which
closes the same way: a rejected batch never vanishes silently, and neither does an update whose
preview the reference could not decode. Previews are checked as the reference decodes them, and
never more strictly: `field` is optional, on a `delta` too (the recordings strip it, so they cannot
show the real server always sends it), and where given it is a string (`null` is given, and refused); `"points"` needs
`append` as `"x,y"` point strings, read as a ready ink's points are, and `"text"` an optional string
`append`; `command_type` is a string; with `computer.ink` the update carries its `Ink` preview, enums
and points checked. A `begin` of `computer.text` is the typing signal (the reference's
`beginsTyping`): it is kept on the update and counted (`Schedule::typing_begins`). A malformed
*command* inside a readable update is answered `failed/invalid_command` and fails only itself: the M8
per-command checks of plan §8.5 (required fields; `scroll` `dx`/`dy` signed integers, an `absolute`
coordinate an unsigned integer and a `relative` one a signed integer; the hotkey grammar; the
`confirm` bounds; `task_id > 0`; the ink enums). The hotkey grammar (`wire::hotkey`) accepts the
profile's whole names (`spotlight`, `space_left`, `space_right`) and what the keymap translates:
modifiers joined to one key with `+` (`cmd+space`, `cmd+left`), case ignored, of any length (the
whole name is read; one with escapes is checked as it decodes, on the stack, and only a name that
passes is copied into the arena, so a malformed name is `invalid_command` however full the arena is).
F1–F24 accept leading zeros. With `fn` held the key must be one
`fn` gives a meaning (`delete`, `backspace`, `left`, `right`, `up`, `down`, an F key) or a whole
name, so `fn+a` is invalid, and `fn` alone is too (Windows has no key for it); a chord the keymap
refuses only as policy (force quit) is a hotkey, refused when it runs. `portos-skydive`'s
`tests/hotkeys.rs` checks, through the wire decoder, that it accepts exactly what the keymap
translates or refuses as policy. Plain and escaped point strings use the same trim and parse rules
up to the event cap. Escaped points use stack scratch space reused across the batch. All ready-ink
points are validated before the command allocates any payload in the arena. A known event without a
field the reference's decoder requires (`label_id`, the safety outcome and its explanation, the inspect capture time, the error's
code and message, a string close reason, `delivery == "inference_transport"` on `input.accepted`, the
`memory.update` body, a `session.created` field) is `Rejected { BadEvent(field) }` and closes the same
way, and so is a required id over 64 bytes, which cannot be kept. The close reason is not checked
against the reference's `CloseReason` enum: any string up to the event cap is a close (review 32
ruling); the reasons the client knows (`idle_timeout`, `session_expired`, `policy_violation`) are
shown as their labels, and any other, or one longer than 64 bytes (kept as no reason), as `server`
(Wifedive CX C3). A memory update, inline or joined from chunks, needs a string `update_id`, an
integer `base_revision` and `next_task_id`, the task and file lists (arrays of objects) and
`delete_task_ids` (integers) and `delete_file_ids` (strings); `items` and `delete_item_ids`, where
given, are arrays too. The lists are accepted under the real server's names (`tasks`, `items`,
`files`, as every recording has them) or the reference's (`upsert_tasks`, `upsert_items`,
`upsert_files`). When both names are present, the task matcher reads the same `tasks` list as
the store. A joined body that cannot be decoded as a JSON object is `BadEvent("memory.update")`.
A missing or malformed field in that body is `BadEvent(field)`. Both close with `protocol_error`
before any store write. A valid body whose update ID or revision does not match is refused.
An event over 65,536 bytes, of any
type, is `Rejected { Oversized }` and closes too (§3.2); no outbound event over 65,536 bytes is sent:
`effects::outbound_fits` is the cap, checked before the outbox's room. A refusal is counted
(`Outbox::oversized`) before anything is queued and closes `client_overloaded` with
`outbound_oversized`, the byte limit and the encoded size.
Inbound protocol-error closes keep the reference's text for status and the problem report
(`Schedule::close_detail`): "Skydive event exceeds 65,536 bytes." for an oversized event, "Skydive
event does not match the v1 protocol." for the rest. A capture time
(`has_capture_ts`, `t`) below 1 reads as absent, so the command is `skipped/stale_context` (F3).

## 3. The tick

### 3.1 Clock and schedule

- **Rate.** 200 Hz: tick boundaries at `T0 + k × 5 ms`, where `T0` is the moment signalling succeeded.
  The loop thread waits on a high-resolution waitable timer set to the **absolute** next boundary, so
  ticks do not drift.
- **`Now`.** Sampled once at the start of a tick from `ClockMap` and passed to every call in that tick:
  `Now { mono: MonoTime, ntp: NtpMs }`. All systems see the same `now`. It carries no tick number.
- **Overrun.** If a tick ends after the next boundary, the next tick starts at once with a fresh `now`;
  missed boundaries are not replayed. Each overrun increments a counter that goes into the problem
  report and the bench.

### 3.2 The three phases

```
tick(now):
  A  inputs   drain every channel; keep inputs with stamp ≤ now.mono; sort by (stamp, source, seq);
              apply each to its owner's on_input, in that order; run check() after each (debug);
              a close an input pushed on the Close lane is applied to Lifecycle at once
              then deliver the next-tick lane (§4.2) to its receivers' inboxes;
              publish Lifecycle's phase view
  B  update   for s in ORDER: s.update(now, views, inbox, ports); s.check() (debug)
              assert every forward queue is empty (debug)
  C  output   for each outbox entry in order: close rule (§8, I1) → encode → transport / worker ring
```

Phase C hands each entry to the driver as an `Emitted`: `Wire { event_id, out, text }` for a data-channel
message, `Effect(e)` for an effect with nothing to read, and `Body { effect, body }` for a `StorePut`
or `ChunkPut` whose bytes the schedule holds (`TextAt::Held`): `body` borrows them from the tick's text
store, so the driver copies them to the store or job ring before the tick ends. A body that cannot be
read any more is a bug: debug builds record a violation, and every build sets the overload flag, so the
next tick closes with `CLIENT_OVERLOADED` (the update was accepted and would never be acknowledged).

- **The close takes effect per input.** A stop, hangup, rejection, `session.closed` or transport loss
  moves Lifecycle to `Closing` (or `Closed`) as phase A applies it. A close an input asks for on the
  Close lane in phase A (a batch-sequence gap, an `input.accepted` on the wrong transport, a store
  failure, a full lane) is applied right after that input, the same way. Routing drops new work from
  then on (§2.3), and the phase is published at the end of phase A, so every system in phase B reads
  this tick's phase: Commands releases and abandons, Inspect and Review stand down, in the tick the
  close arrived. A close a system asks for in phase B (`computer.hangup`, an overload in Commands or
  History) still waits for Lifecycle, last in `ORDER`, and the systems before it see it next tick.
- **The one call out of phase C.** After phase C encodes an `input.text.append` it calls
  `TextInput::submitted(event_id)`: the event id is the submission id, and it exists only once phase C
  has assigned it. This is the only system method phase C calls (`tests/architecture.rs` checks it). A
  next-tick lane would not do: the server's receipt can be applied in the next tick's phase A, before
  that tick's phase B would deliver the id.
- **Stamps.** Every input is stamped by the thread that produced it, with `ClockMap` at receipt.
  `source` is a fixed rank (transport 0, job 1, capture 2, hooks 3, executor 4, store 5, UI 6), and `seq`
  counts per source. Sorting by (stamp, source, seq) makes the order the same in a live run and in a
  replay.
- **Late arrivals.** An input with a stamp ≤ `now` that reaches its channel after phase A drained it is
  applied next tick, sorted by its original stamp ahead of newer inputs.
- **The event cap.** The reference caps every data-channel event at 65,536 bytes (`wire::EVENT_MAX`),
  whatever its type: its decoder fails `oversized`, "Skydive event exceeds 65,536 bytes.", and large memory updates arrive as chunks of at most 32 KiB.
  `Schedule::receive_text` checks the cap first, before the holding buffer: a longer text is not
  held, comes back as `InputKind::DcOversized` (stamped and ordered like any data-channel message),
  and Lifecycle closes the session with `protocol_error` and the reference's text when it is applied.
  So even a text larger than the whole holding buffer closes `protocol_error`, not
  `client_overloaded`. The codec checks the size before anything else too (`Rejected { Oversized }`),
  as it costs nothing. The largest batch in the recordings is about
  6.2 KB (39 commands, F9), so the cap is far from real traffic. A full decode arena below the cap
  stays `client_overloaded`: that is our own limit, not the server breaking the protocol.

### 3.3 What "on time" means

| Thing | Rule | Lateness bound |
|---|---|---|
| Response to an input (an ack, a skip, a result for a report) | emitted in the tick that applies the input | that tick's work after arrival for an input that wakes the loop (below); otherwise ≤ one tick after arrival (5 ms) plus that tick's work |
| A deadline (sleep, wait, inspect settle and timeout, review, handshake, close, quiet period) | fires in the first tick with `deadline ≤ now.mono` | ≤ 5 ms after the deadline |
| `sleep ms` | `until = start + ms`, where `start` is the stamp of what let it start: its batch's input, or the report that ended the command before it | result `ms` to `ms + 5` ms after `start` (F6: reference 303–306 ms for 300) |
| `wait timestamp` | `until` = the model-clock timestamp mapped to `MonoTime`; already past → succeeds this tick | as for deadlines |
| Inspect settle | starts at transport acceptance of the inspect IDR (`InspectSent`) | 350 ms to 355 ms after the write if already acknowledged |
| NACK | at most one per pending scope per captured frame (~30 Hz, the reference's loop cadence) while real input is pending; emitted in the tick that first sees a newer frame (F11) | ≤ one tick after the frame mark |
| Releasing held input after real input | not the loop's job: the executor does it itself (§7) | < 10 ms p99, independent of the tick |

On the fixed step alone, an acknowledgement would wait on average 2.5 ms for its tick (F5 shows 0.2 ms
in the reference), and a command's result as much again for the tick after its executor report. A live
run measured `memory.updated` 8.3 ms after its update (median; two tick waits and a 3.4 ms flush) and a
click's result 19 ms after it was ready. So the loop runs an extra tick as soon as an input with an
answer arrives: a ring sender wakes its wait (`LoopClock::wake`) for data-channel messages and the
channel's open and close, executor reports, store commits, job results and the UI. Hook motion, capture
marks, audio and buffer reports do not wake it. The boundary it was waiting for still comes, so no rule
above changes; the response row's bound becomes that tick's work after arrival, the wake latency of
the OS wait included (tens of µs). `LoopStats::woken_ticks` counts the extra ticks.

### 3.4 Budgets

| Measure | Budget | Checked by |
|---|---|---|
| One `on_input` call | p99 < 50 µs | bench over the goldens |
| One whole tick with no input | p99 < 20 µs | bench |
| One whole tick, worst case in the goldens | < 1 ms | bench; G1 fails on an overrun |
| Allocation in the loop after session start | zero | counting allocator around every tick of every golden recording |
| Core memory | ≈ 400 KiB plus the 128 KiB text hold, allocated once (§5.13) | size assertions |

The allocation row is measured by `tests/budgets.rs` with a counting allocator around every `Schedule::tick` of
the golden replay (`tests/support/golden.rs` on `sim::Replay`), over every golden recording, after the session
opens (the sim's copy of what phase C emits is the driver's work and is left out). Every tick allocates nothing,
ticks that decode data-channel text included. Inbound text waits in a buffer allocated once, sized for one
largest event (65 536 bytes) plus one in flight (`HOLD_BYTES`, 131 072 bytes: the holding buffer of §3.2,
counted in §5.13). The codec validates each text in one pass and reads it in place (`src/wire/json`): plain
strings and numbers are read from the text, ids are copied inline, and text a record keeps is copied once,
unescaped, into the decode arena. A text the arena or a slab cannot hold is the existing typed rejection or
close, never an allocation. The same test prints the decode time per text. Every event over 65 536 bytes,
`memory.update` included, closes the session (§2.3); there is no large-text path.

### 3.5 Metrics

`Schedule::metrics() -> Metrics` copies out one fixed-size snapshot (`src/metrics.rs`, `Copy`, no allocation,
under 640 bytes) that the driver can read at any time and export. It holds only counts, durations and sizes: no
content, ids, tokens, or account or session ids. Two rules decide who counts what. What goes out is counted in
phase C after the close rule (I1), so results, NACKs, `memory.updated` and history frames mean *sent*; what
phase C drops is counted apart (`dropped_after_close`, `encode_dropped`). What only a system can see is
counted by it: Guard its interrupts, Lifecycle its close reason, and Memory, Commands and Inspect their
latencies. A latency is timed to the tick that queued the answer, which is the tick that sends it, so an
answer phase C then drops is in the histogram and not in the sent count (the difference is at most
`dropped_after_close`). Inputs are counted when the schedule applies them, after the close filter. Overruns
come two ways: the core counts a tick that starts more than a tick after the deadline it had asked for
(`late_ticks`, with how late as a histogram, the same on every run), and the driver reports a tick that ended
after the next boundary (`note_overrun`, §3.1), which only it sees.

| Field | Meaning |
|---|---|
| `inputs[7]` | inputs applied, by source: transport, job, capture, hooks, executor, store, ui (not those arriving after the session closed) |
| `rejections[11]` | pre-handshake and each codec reason (`invalid_json`, `unknown_type`, `unknown_op`, `missing_field`, `bad_field`, `id_too_long`, `arena_full`, `oversized`, `bad_batch`, `bad_event`) |
| `results` | command results sent, by status (4) and code (none and 8) |
| `nacks`, `interrupts` | NACKs sent; interrupts Guard raised |
| `overruns`, `late_ticks`, `lateness` | ticks the driver reported as overrun; ticks the core saw start over a tick after their deadline, and how late (histogram) |
| `closes[8]` | the session's close, by reason (one at most): user stop, hangup, protocol error, client overloaded, store unreadable, connection lost, handshake timeout, server |
| `dropped_after_close`, `encode_dropped` | effects phase C dropped after `session.close` (I1); wire messages not sent because the text arena ran out (a bug) |
| `memory_acks`, `history_frames` | `memory.updated` messages sent; history replies sent |
| `ack_latency` | a memory update's accept to its acknowledgement |
| `command_latency` | a command's batch arrival to its result, for commands that ran: a refusal (it never ran) and a review's result, however it ends (continued, elapsed or cancelled: its length is the user's choice), are not timed. Sleeps, waits and inspects are, so it is time to result, not processing time |
| `inspect_latency` | an inspect's batch arrival to its completion, settled or timed out |

Histograms have 13 buckets with upper edges (inclusive) of 1, 2, 5, 10, 20, 50, 100, 200, 500, 1000, 2000 and
5000 ms and one for anything longer, plus the sum in nanoseconds. Latencies run on the tick's `now`, so they are
tick-granular: an acknowledgement is timed from the tick that accepted the update to the tick that sent it.
Talk-to-listening time is the worker's, not the core's. The analytics buckets of the plan (§9.4) are derived
from these by the worker. The piano replay gives 83 acknowledgements and 15 results; under the golden replay,
whose user stop comes a few milliseconds early, the last acknowledgement falls behind the close, so 82 are sent;
the close rule drops two effects that tick, that acknowledgement among them (`dropped_after_close` is 2).

## 4. Messages between systems

### 4.1 Ports and lanes

A system never holds a reference to another. It gets a **ports** struct that contains only the senders
it is allowed to use, and its `update` receives an **inbox** with only the receivers it owns. The ports
and inboxes are plain structs written by hand in `schedule.rs`; giving a system a new sender is a visible
change to that file. A system may also read the **views** of other systems (§4.4).

```rust
pub trait System {
    type Input;           // what it owns in phase A
    type Inbox<'a>;       // its forward and next-tick receivers
    type Ports<'a>;       // its senders and its outbox handle
    fn on_input(&mut self, now: Now, input: Self::Input, ports: &mut Self::Ports<'_>);
    fn update(&mut self, now: Now, views: &Views<'_>, inbox: Self::Inbox<'_>, ports: &mut Self::Ports<'_>);
    fn deadline(&self) -> Option<MonoTime>;
    fn check(&self) -> Result<(), Violation>;
}
```

A deadline is never at or before the last tick: work owed to the next tick asks for the last tick
plus 5 ms, so a driver that sleeps until the earliest deadline never spins. `Schedule::deadline`
debug-asserts it.

`Schedule` calls each system by name (static dispatch). There are two lanes:

- **Forward lane:** from phase A, or from a system to one later in `ORDER`. Delivered in the same
  tick. Every forward queue must be empty when phase B ends.
- **Next-tick lane:** the only back edges, from a system to one earlier in `ORDER`. Delivered at the
  end of the next tick's phase A. Only the edges in §4.2 may use it. The architecture test rejects any
  other back edge.

### 4.2 The catalogue

| Message | From → to | Lane | Capacity | When full |
|---|---|---|---|---|
| `Interrupt { scope, at }` | Guard → Commands | forward | 3 | coalesce: keep the earliest `at` per scope |
| `BatchReady { seq, updates: ArenaRef }` | Batches → Commands | forward | 8 | Phase A holds later transport events in order until the next tick. A push that reaches a full lane closes with `ClientOverloaded`. |
| `ArmInspect { id, command, t, ready, deadline }` | Commands → Inspect | forward | 4 | the extra ones end `skipped/inspection_pending` |
| `ArmReview { id, until, at, action: ArenaRef }` | Commands → Review | forward | 2 | the older one ends `elapsed` |
| `CancelReview` | Commands → Review | forward | 1 | coalesce |
| `Completed { id, outcome }` | Inspect, Review → Commands | **next tick** | 8 | cannot fill: at most one inspect and one review are open |
| `Close { reason }` | any system → Lifecycle | forward | 4 | coalesce: the first reason wins |

### 4.3 Effects (the outbox)

The outbox is one ordered queue of 256 entries per tick. Phase C sends each entry to the right ring.

| Effect | Emitted by | Goes to |
|---|---|---|
| `Wire(Out)` (ordinary JSON events) | any system | transport, through the codec |
| `WireHistory(FrameRef)` | History | transport reads a binary frame or JSON chunk from the store thread’s pool |
| `Execute { id, cmd, epoch }` | Commands | executor (W15 → W9/W10 → W11) |
| `ReleaseAll` | Commands, on `computer.stop`, `computer.hangup` and the first tick of a close | executor (W11): releases every held key and button at once; no report and no result of its own (§5.4) |
| `Draw(InkRef)`, `ClearAnnotations` | Commands | overlay (W13) |
| `ShowReview`, `HideReview` | Review | overlay (W13) |
| `InspectCapture { id, t, request, deadline }` | Inspect | capture (W5): forces one inspect-size IDR (the display's aspect; plan §2.3) |
| `StoreSession` | Lifecycle | store persists the accepted history number (W14) |
| `StorePut { revision, update: JobRef }` | Memory | store commits the update (W14) |
| `Snapshot { origin_revision, page, legacy }` | History | store selects the requested revision and encodes binary frames or legacy JSON chunks (W14) |
| `ChunkPut { assembly, index, count, data: JobRef }`, `ChunkDrop { assembly }`, `ChunkRelease { slot }` | Memory; `ChunkRelease` also phase A, for a `ChunkReady` Memory never sees | job |
| `UiState` | Schedule, from views | droid page (W20) |

`JobRef` says where the bytes of an update body or chunk are: `Text { at: TextAt, span }` is a span of
a data-channel text, `Assembly(n)` is the joined body of chunk assembly `n` in the job's buffer, and
`Slot { slot, len }` is a chunk's decoded bytes in job slot `slot` (a `ChunkPut` of a `ChunkReady`).
`TextAt::Held(r)` is a text the schedule holds until the end of the tick (phase C hands its bytes over
with `Emitted::Body`). Every event is at most 65,536 bytes.

**Chunks are decoded before the loop.** The transport pump recognises a `memory.update` chunk, decodes
its base64 into a free job slot (256 of 32,768 bytes, allocated once at start) on its own thread, and
hands the loop a fixed-size `ChunkReady { update_id, index, count, len, slot }` in the chunk's place on
the transport ring, in wire order. The loop never holds a chunk's text, so a largest update's 255
chunks no longer queue through the 128 KiB text hold and nothing behind them waits (perf review C1).
Memory checks a `ChunkReady` exactly as a chunk text and answers it with exactly one of a `ChunkPut`
of `JobRef::Slot` or a `ChunkRelease { slot }`; phase A releases the slot of one it drops (closing,
closed, before the handshake, input buffer full), and applies one only while the outbox has room past
the reserve for its two effects (`CHUNK_EFFECTS_MAX`), holding it and every later transport input until
the next tick otherwise. A chunk the pump does not take (no free slot, bad base64, not a well-formed
chunk) stays a text, and the loop handles it as before: the codec or Memory refuses it, or the loop
decodes its base64 into a free slot itself, so every refusal is the same. The loop copies held bytes
into slots and never allocates (§3.4): a held `ChunkPut`'s base64 into a job slot, a `StorePut`'s
update object into one of the store's 32 slots of 65,536 bytes. Job slots are free bits in a lock-free
set; store slots pass by index over a bounded channel; a thread `try_lock`s only a slot it holds, so
none waits; no free slot, or a full queue, is `RingFull` and closes `CLIENT_OVERLOADED` (§7).

**Who owns job-held bytes.** The job owns a chunk assembly's buffer. A `StorePut` naming `Assembly(n)`
moves it to the store, which takes it from the job's buffer in its FIFO order (so before any later
`Snapshot`) and frees it once written; `ChunkDrop { assembly: n }` frees it when the assembly is broken,
stalled or refused. A `ChunkPut` of held text copies the data into the assembly's buffer; one of a
`Slot` joins the slot's bytes to it, and the job frees the slot.

Phase C lets `ChunkDrop`, `ChunkRelease` and `UiState` through even after `session.close`, as
bookkeeping, and `ReleaseAll` and `HideReview`, which clean up locally after the session (I9; the review
card goes away). A `StorePut` of `Assembly(n)` it drops after the close is replaced by
`ChunkDrop { assembly: n }`, and a `ChunkPut` of `Slot { slot, .. }` by `ChunkRelease { slot }`, so the
job's buffers do not wait for the end of the session. Anything the job or store still holds
when the session ends is freed with it.

**Text promises.** Phase C encodes each wire message into the outbox arena, after every text of the
tick. So queuing a wire message promises the arena its encoded size (measured with a stand-in event
id; every id is 36 bytes), and copies and later messages fit only in what is neither used nor
promised. A message that would not fit is refused when it is queued, never dropped in phase C.
`session.close` is encoded on the stack and promises nothing.

**The reserve.** `OUTBOX_RESERVE` (41) effects and `OUTBOX_TEXT_RESERVE` (1 KiB) are kept for the
systems that run after Commands in phase B, from their worst case per tick: Review 4 (a cancel's hide,
a show per arm, the deadline's hide), Memory 1 (`ChunkDrop`), History 33 (a `Snapshot` and 32
frames), Lifecycle 1 (`session.close`), the `UiState` after phase B 1, and the sim's probe 1. They
write no text in phase B; the text reserve is a margin. Commands stops for the tick when what is left
past the reserve is less than one command needs (§5.4). A const assertion checks that the capacity
covers the reserve plus one command, and Review and History assert their shares.

A full outbox is a bug, not a load condition: 256 is more than the largest tick in the goldens.
Debug builds fail. Release builds close the session with `CLIENT_OVERLOADED` and write a problem report.

### 4.4 Views

A view is a small `Copy` struct, or a borrowed slice, that a system publishes after its `update`.
A system later in `ORDER` reads the current tick's view. A system earlier in `ORDER` reads the
previous tick's view, and the table says so.

| View | Published by | Read by | Contents |
|---|---|---|---|
| `ContextView` | Context | Guard, Commands, Inspect (current tick) | `InputContext` (§5.1), newest `FrameSeq`, display epoch, the mark ring as `&[..]` |
| `CommandsView` | Commands | Inspect, Review, `UiState` (current tick); Guard (previous tick) | held modifiers (from the last executor report), busy flag, open command count |
| `GuardView` | Guard | Commands, `UiState` (current tick) | which scopes have pending real input (Commands ends desktop commands `interrupted/user_input`; the droid shows Paused) and `resume_at`, the end of the quiet period (§5.2) before which Commands dispatches no desktop command |
| `PhaseView` | Lifecycle | phase A routing, `UiState` | `Phase` |

The phase A router reads Lifecycle's phase after every input, so a `session.created` makes the inputs
after it in the same phase A routable.

## 5. State shapes

Every state type has a `const _: () = assert!(size_of::<T>() <= N)` next to it. All capacities are
fixed at session start. Identifiers from the server (`command_id`, `update_id`, `check_id`, `call_id`)
are `IdStr`: at most 64 UTF-8 bytes, stored inline. A longer id is a codec rejection.

### 5.1 Context (C4)

```rust
struct Context {
    ctx: InputContext,
    marks: MarkRing<64>,   // SoA: ntp: [NtpMs; 64], mono: [MonoTime; 64], seq: [FrameSeq; 64], epoch: [Epoch; 64]
    epoch: Epoch,          // the display epoch of the granted display
}
struct InputContext { id: u64, invalid: bool, a: Option<NtpMs>, b: Option<NtpMs>, c: Option<NtpMs> }
```

- A mark in the current epoch sets `b = mark.ntp`, and sets `a` and clears `invalid` if `a` is unset
  (arming). A mark from an old epoch is dropped.
- `DisplayEpoch` (resolution, scale, position or grant changed) invalidates: `id += 1`, `invalid = true`,
  `a = b = None`, `c = old b`.
- The id starts at 1. The reference treats id 0 as "always valid"; we never use 0.
- This is the reference's rule (O-S5, resolved): the first accepted frame after a reset sets A = B,
  later frames advance B only; while the context is invalid, frames do not update it, and the
  invalidity clears when the display switch completes. Here the old epoch's marks are dropped, and
  the first mark of the new epoch is that completion: it arms `a = b` and clears `invalid`.
- 64 marks are 2.1 s at 30 fps. They are used for the NACK frame cadence,
  not for freshness. ≈ 1.6 KiB.

### 5.2 Guard (C10)

```rust
struct Guard { scopes: [ScopeState; 3], clicked: bool, last_nack_frame: FrameSeq, quiet: QuietPeriods, resume_at: Option<MonoTime> }
struct ScopeState { pending: bool, since: MonoTime, latest: MonoTime, held_down: u8, fresh: bool }   // pointer, keyboard, all
struct QuietPeriods { pointer_ms: u32, keyboard_ms: u32, click_ms: u32 }    // from session config; default 0
```

**Scopes come from the event type** (the reference, 2026-12-16; O-S8). The hooks give each real
event one of three classes (`PhysicalInput.scope`), and each class is its own scope:

| Scope | Physical events |
|---|---|
| `pointer` | mouse movement only |
| `keyboard` | key down and key up, modifier keys included (on Windows a modifier is a key like any other) |
| `all` | mouse button down and up (left, right, middle, other buttons), drags, the scroll wheel, gestures |

Key and button edges are `Down`/`Up` (`PhysicalKind`): keys, modifier keys included, count under
`keyboard`, buttons under `all`, each in its scope's `held_down`. A modifier is never `Motion`: the
low-level keyboard hook reports it as its own key down and up (wire Task 17). Everything else
(movement, drag and wheel steps, gestures) is `Motion`.

There is no fixed "user active" window (F11; the earlier 300 ms `QUIET` is gone). A scope has
**pending** real input from its first real event until a captured frame passes with no new real
event in that scope and no key or button of that scope still held down by the user (`held_down`).
That is our reading of "pending/rejected" in the reference; it stops the NACKs within one frame of the
user letting go.

- When a scope becomes pending, the guard sends `Interrupt`.
- While a scope is pending, the guard sends one NACK for each newer frame (≈ 30 Hz), with the same
  `since` and the newest `latest`. Each pending scope sends its own NACK, with its own `since` and
  `latest`, in the order `pointer`, `keyboard`, `all`: several scopes pending in one frame are several
  NACKs, never merged into `scope=all` (`all` names the event class, not "both"). When nothing is
  pending it sends nothing. A NACK is never made up without a real event, and our own injected input
  is never one (W12).
- **Quiet periods.** When a scope stops being pending, `resume_at` is set to that moment plus the
  scope's quiet period: `keyboard_ms` for `keyboard`; for `pointer` and `all`, `pointer_ms`, or
  `click_ms` if the last pointer event was a button press (`clicked`) and it is longer. The latest
  `resume_at` wins. Until `resume_at`, Commands holds desktop commands back without failing them (§5.4). The three
  periods are the reference's `skydive.pointerQuietPeriodMilliseconds`,
  `keyboardQuietPeriodMilliseconds` and `clickQuietPeriodMilliseconds`; ours are plugin config
  (`pointer_quiet_period_ms`, `keyboard_quiet_period_ms`, `click_quiet_period_ms`, each default 0, so
  by default commands resume at once). They are not the NACK window.
- **Pointer dead zone.** A hand resting on the mouse, or sensor noise, moves the cursor a pixel or
  two, or reports a move with no change, many times a second. Each such move would make `pointer`
  pending and end the agent's commands `interrupted` while nobody is using the mouse. So pointer
  movement (no button held) is real input only once the cursor is at least `pointer_deadzone_px`
  from an anchor. The anchor is where the cursor was when the pointer last went quiet: the position
  of the last mouse event that counted (a move out of the zone, a button, the wheel), or where the
  cursor was when the hooks started; our own injected moves also move it, and stay never input. A
  move with no change is at distance 0 and never counts. Buttons, the wheel, drags and keys always
  count. The radius is in logical pixels, scaled by the display's DPI (the hook reports physical
  pixels), default 8 (12 physical at 144 dpi); 0 turns it off, so every move counts, as before. The
  dead zone is our addition: the reference notes say nothing about how far the cursor must move
  before it counts. It is applied on the hook thread, before the input epoch is bumped, not in this
  system: the epoch bump is what stops a command in flight, and the hooks lane coalesces motion, so
  by the time the guard sees a `Motion` the positions are gone. The guard's rules above are
  unchanged; a move the dead zone ignores is never a `PhysicalInput`. The status JSON counts the
  ignored moves (`hooks.motionIgnored`).

Held modifiers in the NACK come from `CommandsView`, which sits later in `ORDER`, so the guard reads
the previous tick's value. That is fine: modifiers change only on executor reports. ≈ 120 B, up to
128 B (the size assertion's bound).

### 5.3 Batches (C5)

```rust
struct Batches { next_seq: BatchSeq }   // starts at 1
```

A gap or repeat sends `Close(ProtocolError)`. `begin`, `delta` and `cancelled` updates are counted and
dropped; nothing is kept for them. 8 B.

### 5.4 Commands (C6, with C9)

```rust
struct Commands {
    cmds: SlotQueue<Cmd, Decided, 128>,  // decoded commands (payload text and ink points in `arena`):
                                         // the ready queue in arrival order, and the decided ones
                                         // owed their answers, in the order they were decided
    refused: Ring<IdStr, 128>,       // refused at admission, answers owed
    arena: BumpArena<65_536>,        // reset whenever nothing is live
    in_flight: InFlight,
    drawing: Drawings,               // live calls: up to DRAWINGS (8) drawings handed over, not yet answered
    held: HeldKeys,                  // held keys in press order (F7), from the last ExecReport
    hung_up: bool, closed: bool,
    retry_at: Option<MonoTime>,      // the next tick, while answers are owed or dispatch waits
}
struct Cmd { id: IdStr, batch: BatchSeq, clock: CommandClock, waiting: bool, command: Command }
struct Decided { outcome: Outcome, end: MonoTime, error: Option<&'static str> }
enum InFlight { Idle, Executing(SlotIdx), Sleeping(SlotIdx, MonoTime) }
```

- `update` first handles its inbox (interrupts, batches, completions), then dispatches while
  `in_flight` is `Idle` and the queue is not empty:
  1. A well-formed command with no `t`, or whose `t` fails the predicate, ends
     `skipped/stale_context`, with no
     `client.error` (no skip is a client error: golden 158 and the live server send none). A stop
     without a capture is skipped: all 20 in the goldens carry none, and the live server ends every
     batch with one. A skipped `computer.stop` or `computer.hangup` still emits `ReleaseAll` before its
     result, so held input is released locally: I9 is a safety rule, not a protocol one. A skipped
     hangup does not close. A fresh stop releases and succeeds (local-full-run1 `cmd:24`). Whether the
     reference also cancels a pending `sleep` or `wait` on stop is not known; we do not. A malformed
     or unknown command is never stale: it ends `failed/invalid_command` (rule 10) whatever its
     capture, since its arguments, not its timing, are what is wrong (review 32 ruling).
  2. While `GuardView` shows pending real input, a command that needs the desktop ends
     `interrupted/user_input` (I10). After that, until `GuardView.resume_at` (the quiet period,
     §5.2), the next desktop command waits at the head of the queue; it is neither failed nor
     skipped, and its freshness is checked again when it is dispatched.
  3. An input command becomes `Execute` and `Executing`. In live calls, ink, angle and annotation
     clear go to the overlay as `Execute` too, and are answered when they are handed to it, as the
     Mac app answers once it has written the drawing to its overlay helper: the result goes out
     on the next tick, `succeeded`, unless the loop reported the hand-off refused
     (`OverlayRefused`: the overlay's queue full, or no overlay), which ends it
     `failed/execution_failed`. Drawings inject no input, so neither the guard nor a quiet period
     holds them, and they do not occupy `in_flight`: they wait in `drawing`, and the next drawing is
     dispatched on the tick it arrives (up to `DRAWINGS` awaiting their answer). Anything else waits
     the one tick until those are answered, so results keep command order (O4); it does not wait for
     the overlay to draw them, and neither does the reference. The overlay's own report
     (`OverlayReport`: presented, or could not be) answers nothing: it is measured as the
     `overlay_present` stage, from hand-off to visible. The overlay continues any animation on its
     own. Replay retains the immediate completion timing for drawings and annotation clear.
     A `text1` label writes itself in, as the reference's labels do row by row: left to right, one
     line after another, behind a soft edge a quarter of a line high, and on a background (`bg on`)
     that is a rounded rectangle (padding a fifth of a line, corners three tenths) growing with the
     text, never ahead of it by more than its padding. The front moves eased out over the label's
     `@speed` when it has one, else at 800 logical pixels a second scaled by the display's DPI, kept
     between 150 and 700 ms (`overlay::reveal`). It runs on the overlay's own clock and frame
     interval (`scene::FRAME`), as a stroke's `@speed` does, adds no timer, and stops asking for
     frames when the label is whole; the finished label is exactly the one drawn at once. With
     Windows' "Show animations" off (`SPI_GETCLIENTAREAANIMATION`, read when each label is drawn) a
     label shows at once. Grouping, replacing and the close box use the whole label's bounds
     (its background's, when it has one) from the first frame. The command is answered on hand-off,
     as any drawing, not when the label finishes.
  4. `sleep` and `wait` become `Sleeping`. `wait`'s timestamp is model-clock seconds on the same
     `MonoTime` origin as the observations, so the worker must stamp observations and map the model
     clock from one shared `MonoTime` origin (wire plan, Task 10).
  5. `inspect` becomes `ArmInspect`. Inspect emits `InspectCapture` only when idle. It does not occupy `in_flight` (F4); the
     next command is dispatched in the same `update`.
  6. `confirm` becomes `ArmReview` and does not occupy `in_flight`. Its success always carries
     `output: {"review": "continued" | "elapsed"}` (F12); the result's output is a typed value
     (`ResultOutput::Review(..)`), encoded as a JSON object, not a string.
  7. `confirm.cancel` (with `CancelReview`) and `task.*` complete at once with a generic
     `succeeded` and no output.
  8. A fresh `hangup` emits `ReleaseAll` and ends at once with a generic `succeeded`, a `timestamp`, no
     output and empty `held_modifiers`. Then Commands sends `Close(Hangup)`, which ends desktop control,
     and starts nothing after it: `hangup` ends the session (plan Q3, resolved 2026-12-16 by the
     owner). The real server does not close on a hangup: in `model-confirm-hangup-158` it went on
     sending updates and a stop until the client closed, 34.1 s later, and that recording's
     `succeeded` came from the recorder's no-op emulator, not the reference app.
  9. Canvas and shape commands (`canvas`, `canvas.list`, `box`, `fill`, `rect`, `line`, `platter`,
     `circle`, `arc`, `polyline`, `label`) are not advertised (plan §7.1), so the server should not send
     them; if it does they end `failed/invalid_command` like any unknown command. We never invent a
     `canvas_id` or an output for them.
  10. An unknown or invalid command ends `failed/invalid_command` with a `client.error` "Invalid
     Skydive command.", and the queue goes on. So does a command the executor reports
     `failed/invalid_command`, such as a point outside the picture; other executor failures send
     "Command failed.", and an executor skip sends none.
- An `ExecReport` ends `Executing` with its outcome and updates `held`.
- An `Interrupt` ends the command in flight and every queued command of the same batch with
  `interrupted/user_input`. Later batches stay queued.
- Every end, whether local, reported, or a `Completed` from Inspect or Review, goes through one
  function, which decides the command once. Its answer (the result message, then the command
  telemetry record (F1), then any `client.error`) goes out in the order commands were decided, and
  the slot is freed then. `check()` asserts that each slot ends exactly once (I3).
- **Outbox room.** An answer needs at most 4 effects (`ReleaseAll` or its start effect, the result,
  the record, a `client.error`) and 2 KiB of text, encoded. Answers go out only while that much room is
  left past the reserve for later systems (§4.3), counting the text already promised this tick, and
  dispatch starts a command only with that room plus the command's own text. Otherwise the rest waits,
  in order, for the next tick (`deadline()` is the next tick, never a past time): no answer is
  dropped, and a 120-command ink batch spans ticks.
- **A command that can never fit.** A command whose own text is more than `COMMAND_TEXT_MAX` (64 KiB
  less the text reserve and one answer, 62 464 B) could never be copied out with its answer. When it
  reaches the head of the queue it ends `failed/execution_failed` with `client.error` "Command
  failed." and the queue goes on. Rules 1 and 2 come first: a stale one is `skipped/stale_context`
  and one met by pending real input `interrupted/user_input`, whatever their size. It is failed at the head, not at admission, so results stay in
  command order (O4).
- More than 128 queued commands, or more than 64 KiB of text and ink in flight: each extra command ends
  `failed/execution_failed` with `client.error` "Client command queue is full.", sent when there is
  room, and the session goes on. Up to 128 such answers wait for room (one full batch beyond a full
  queue); refusals still owed when the next batch arrives go first, room allowing. The largest batch
  recorded is 39 commands (F9).
- **The one input that closes.** More than 128 refusals owed at once closes the session with
  `CLIENT_OVERLOADED`. It takes more than 128 commands refused before the answers of earlier ones
  could leave: a batch of more than 128 ready commands beyond a full queue, or two full batches in one
  tick while the queue is full. No legal batch carries more than 128; the second case is legal only
  in the sense that nothing forbids it, and no recorded server comes near it.
- **Closing.** On the first tick of `Closing` or `Closed`, Commands emits `ReleaseAll` if any key is
  held or a command is executing (I9); everything still live, queued, in flight, waiting for Inspect
  or Review, or owed, is abandoned unanswered, so admitted = ended + abandoned. The worker also
  releases everything when the session ends (wire plan, Task 10): the loop's `ReleaseAll` is not the
  only line of defence.
- ≈ 40 KiB (the 128 refused ids included) plus the 64 KiB arena.

### 5.5 Inspect (C7)

Inspect keeps a session-local request serial, the batch arrival time and the latency histogram.
Only an admitted request asks for a still. The transport returns the serial, the still’s own STIME
and the successful writer timestamp on its reliable input lane. A `computer.inspect.started`
must follow that receipt before the deadline. Its capture time must lie between the command’s
capture time and the current NTP time, allowing 1 ms of rounding at either end. The server need
not echo the still’s STIME. Ordinary frame telemetry never satisfies this condition.

Capture receives the same monotonic deadline as Inspect. The worker retries an unusable still
once per request, including across encoder or pipeline restarts. Refusal or expiry releases the
capture lane for context video. The core still reports `inspection_timeout` at the deadline.

### 5.6 Review (C8)

```rust
enum State { Idle, Showing { slot: SlotIdx, until: MonoTime } }
struct Review { state: State, generation: u64, ignored: u32 }
```

The action text stays in Commands' arena until the review ends. When the session closes, an open card
is hidden (`HideReview`, which passes the close rule) and its command is abandoned. At most 32 B.

### 5.7 Memory (C11)

```rust
struct Memory {
    applied: Revision,               // after the last update we accepted
    committed: Revision,             // after the last update the store committed
    acks: Ring<(IdStr, Revision, MonoTime), 16>,   // accepted (and when), waiting for the store, in order
    ack_latency: Histogram,          // accept to the tick that queued the ack (§3.5)
    chunk: Option<ChunkAssembly>,
}
struct ChunkAssembly { uid: IdStr, count: u8, next: u8, bytes: u32, job: u32, deadline: MonoTime }
```

- An update is accepted when it has exactly one of `update` or `chunk`, a string `update_id`, and
  `base_revision == applied`. Accepting it sets `applied += 1` and emits `StorePut`.
- `StoreCommitted(revision)` pops the head of `acks` and emits `memory.updated { update_id, outcome: committed,
  revision }` (I6). Acknowledgements therefore leave in update order and only after commit. The store
  answers puts in the order it took them, so `revision` is always the popped one's; another is a
  broken store, reported by the `commits-match-acks` check.
- Chunks must arrive in order (`next`); each must be 1..=32 768 bytes; the decoded uid must match. The
  bytes go straight to the job thread's buffer (`ChunkPut` into assembly `job`): the loop keeps only
  the header. A `ChunkReady` (decoded before the loop, §4.3) is checked the same way; put, its slot
  goes to the job (`JobRef::Slot`), refused, it is released (`ChunkRelease`). After the last chunk the job answers `Assembled { assembly, header }` with the joined
  body's `update_id` and `base_revision`, and Memory accepts or refuses it as an inline update, the body
  going to the store as `StorePut { update: Assembly(job) }`. A broken stream ends without an ack
  (`ChunkDrop`). The stall deadline is 10 s after the last chunk received, and it holds until
  `Assembled` arrives, so a job that never answers cannot wedge the next chunked update: on expiry
  the assembly is dropped and counted (O-S2).
- A chunk of another update while one is being built is refused and the open one goes on (O-S9).
- `StoreFailed` closes the session with `SKYDIVE_STORE_UNREADABLE`. No acknowledgement is sent for
  an update the store did not commit.
- 16 pending acknowledgements is usually far more than the store needs: it commits in about 0.3 ms (an
  append written through to the disk: `crates/portos-skydive-session/src/edge/store/disk.rs`), and every
  put already queued behind a commit goes in the next one (one append for all of them). A disk that
  stalls for longer than 16 updates take to arrive still fills the ring, which closes with
  `CLIENT_OVERLOADED`. ≈ 1.3 KiB.

### 5.8 History (C12)

```rust
struct History {
    origin: Revision, page: u64, waiting: bool, legacy: bool,  // the pending Snapshot
    costs: Box<Costs>,                           // end of the announced range and cumulative byte charges
    next: u32,                                   // of them sent
    credit: u32,
    pace: Pace, since: MonoTime,                 // Idle, More (cap hit; wake next tick), Stalled (no credit)
    counts: HistoryCounts,                       // legacy, attachments_in, stalled_ms
    broken: bool,                                // a frame range out of order
}
const FRAME_COST: u32 = 24 + 32_768;   // the most one binary frame takes of the send buffer
const FRAMES_PER_TICK: u32 = 32;       // leaves the outbox room for everyone else
```

- The Windows store prunes expired items and unreferenced completed tasks before building the offer
  and opening archive. Pending submissions and intents end with the call in TextInput, so only
  references in retained items, task origins, files and deferred lists survive until pruning.
- The opening archive excludes tasks, files and items already inline in `state_snapshot`.
  On normal continuation the disk store can send `state_snapshot.items` when the
  typed records fit the session request and no tasks or files are deferred.
  In this case `history.remaining_items` is zero and there are no item pages.
  Large, deferred and legacy archives retain paged delivery. Page 0 carries
  the task records named by `deferred_tasks.ids` in descending id order. Page 1 follows `deferred_files` owner order, then file
  id ascending, without `referenced_item_ids`. Each fixed page is `[]` when its list is empty.
  Pages 2+ hold `history.remaining_items` records in total, sorted by `created` descending then
  `id` descending before splitting at 262,144 raw bytes. Binary and legacy replies share this layout.
- A request emits `Snapshot` to the store in `update`, behind any `StorePut` Memory queued in the same
  tick. The FIFO orders delivery. The disk store retains the archive offered at call start as well
  as the latest committed state and selects by `origin_revision`. A later commit cannot change the
  opening archive. For a later committed revision, both reply formats send all tasks and files at
  that revision on pages 0 and 1, including additions without deferred metadata. Tasks descend by
  id and files follow store order. With two requests in a tick, the first snapshot goes in phase A and the second
  in `update`. Binary replies announce a range via `HistoryFrames { first, count }`. Each legacy
  packet announces its index and encoded byte count via `HistoryJson`. Indices start at zero and
  stay contiguous. A gap closes with `protocol_error`.
- `update` sends packets in (page, chunk) order while credit covers the next packet, up to
  `FRAMES_PER_TICK` per tick (I7). Credit starts at 256 KiB. Each binary frame reserves
  `FRAME_COST`. Each legacy packet costs its full JSON length including base64. On a report
  `DcBuffered { free, taken }`, credit becomes `free` minus the charges for sent packets the
  transport has yet to take. The core measures time stalled for credit in `stalled_ms`.
- The store's 64 MiB frame pool keeps every frame until the transport edge has sent it, and frees it
  then. Every frame it holds has been announced to History (or will be sent by it), so the pool never
  pushes one out: a frame lost there would reach the server as a page with chunks missing, and,
  never taken by the transport, would keep its `FRAME_COST` out of the credit for good (after 7 such
  frames History could send nothing more).
- A response that does not encode, or does not fit the pool beside the frames not yet sent, is
  answered with an empty range (`HistoryFrames { count: 0 }`, counted as `history_failed`): that
  request gets no frames, nothing already announced is touched, and the session goes on. Requests
  that come faster than the data channel drains are refused this way until it catches up.
- `gzip-binary-v1` page 0 streams the whole archive. With no `stream`, split the requested raw
  page into 32,768-byte chunks. Each `memory.history.page` event carries a fresh `event_id`,
  `origin_revision`, `page_index`, zero-based `chunk_index`, `chunk_count` and padded base64 `data`.
  The 65,536-byte cap applies to each encoded event. An unavailable origin or out-of-range page
  produces `HistoryRefused` and ends the call with `protocol_error`. An attachment request answers
  `memory.attachment.unavailable`.
- ≤ 64 B plus a preallocated 8,192-packet window of cumulative byte counts.

### 5.9 Safety (C13), Tools (C14), Text input (C15)

```rust
struct Safety { slot: Option<(IdStr, MonoTime)> }         // one guardian check at a time
struct Tools;                                             // nothing declared: every call fails
struct TextInput { pending: [Option<Pending>; 4],         // submission ids and task matches waiting for input.accepted
                   epoch: Option<Epoch>, display_changed: bool, thinking_until: MonoTime,
                   submission: Option<SubmissionKey>, task: Option<u64>, /* … */ }
```

- **Safety.** A duplicate `started` does not reset the time. An unmatched `finished` emits nothing.
  Safety's state is up to 128 B.
- **Tools.** Every call gets `tool.result.submit { status: failed, output: "Tool not declared by
  Skydive." }`. `session.created.tools` does not register anything.
- **Text input.** Text is 1..=8192 UTF-8 bytes with source `typed` or `spoken_summary`. The text goes
  into the outbox arena, not into this state. A receipt for an id we do not have is counted, not
  applied. When the display epoch changes (a `DisplayEpoch` input moves Context's epoch), the next
  text ends with a fixed sentence in our own words (`text_input::DISPLAY_CHANGED`): the display
  changed, earlier actions may already have landed, so check the new picture before repeating one,
  use only its coordinates, and carry on without remarking on it. The Mac app adds a sentence of the
  same purpose to the submission's context. It is joined to the user's text by a blank line (`\n\n`),
  and sent once. Phase A reads the epoch after applying earlier inputs of the tick, so a display change in the
  same tick as the text, before it, puts the sentence on that text.
  A matched receipt starts or renews a 30 s **Thinking** deadline. An applied update creating
  an active or queued `spoken_summary` task acknowledges microphone speech and also starts
  Thinking. Task ids already issued are ignored for microphone acceptance. A text task links to
  its receipt by `submission_id`, including when the task update arrives first. Inline updates
  and the chunk assembly job match completions by task id for the accepted turn and linked
  pending submissions. A pending submission whose task finished cannot start or renew Thinking
  when its receipt arrives. Phase A clears Thinking in input order on the next command batch,
  a guard interrupt, a server error, or a `done` update for the tracked task. Phase B expires it
  on the monotonic clock and cancels the deadline when it sees the call leave `Open`. The UI and route
  publish the flag only in `Open`, with `busy` taking precedence on the droid. Receipt matching
  itself has no timeout.

### 5.10 Lifecycle (C3)

```rust
struct Lifecycle { phase: Phase, session: Option<SessionInfo>, close_reason: Option<CloseReason>,
                   deadline: Option<MonoTime>, t_offer: MonoTime, t_dc_open: Option<MonoTime> }
```

`SessionInfo` holds the session id, the revision, the history number and the window index. It is
validated against what the request asked for (§6.1). ≈ 200 B.

### 5.11 The bus, the views and the outbox

The forward queues are ≈ 200 B. The next-tick lane is 8 entries. The outbox is 256 entries plus a
64 KiB arena for outbound text (input text up to 8 KiB, client errors, and every wire message's
encoding, promised when it is queued; §4.3).

### 5.12 Schedule

```rust
struct Schedule {
    context: Context, guard: Guard, batches: Batches, commands: Commands, inspect: Inspect,
    review: Review, memory: Memory, history: History, safety: Safety, tools: Tools,
    text_input: TextInput, lifecycle: Lifecycle,
    bus: Bus, next_tick: NextTick, outbox: Outbox, inputs: InputBuf<512>,
}
```

`Schedule` is the only struct that holds more than one system's state.

### 5.13 Total

About 150 KiB of state plus two 64 KiB arenas and the input buffer of 512 entries: ≈ 400 KiB, in one
`Box<Schedule>` made at session start. Beside it, allocated at the same time, is the 128 KiB holding buffer
for inbound data-channel text (`HOLD_BYTES`: one largest event plus one in flight, §3.4), so ≈ 530 KiB in all.
Large payloads (`memory.update` bodies, history frames, encoded video) never enter it.

## 6. State machines

### 6.1 Session (Lifecycle)

| From | Event | To | Emits |
|---|---|---|---|
| `Connecting` | `DcOpen` | `AwaitingCreated` | arms the created deadline (1.553 s, F14) |
| `Connecting` | deadline (8 s after the answer, F14) | `Closed` | `SKYDIVE_CONNECTION_LOST` to the UI; stage label `DATA_CHANNEL_TIMEOUT` in the close reason (the transport's matching stage is `STAGE_TIMEOUT` with `data.stage` `DC open`) |
| `AwaitingCreated` | `session.created`, valid | `Open` | startup telemetry (F8) |
| `AwaitingCreated` | `session.created`, mismatched (window, revision, history number) | `Closing` | `session.close`; `protocol_error`; no startup telemetry |
| `AwaitingCreated` | deadline | `Closed` | `SKYDIVE_CONNECTION_LOST`; stage label `SESSION_CREATED_TIMEOUT`, detail "Timed out waiting for Skydive session.created." (the transport's matching stage is `STAGE_TIMEOUT` with `data.stage` `session.created`) |
| `Open` | `Close { reason }`, `UserStop`, `Hangup` | `Closing` | `session.close` (last outbox entry); arms the closed deadline (2 s) |
| `Open` | `session.closed` | `Closed` | reason from the server |
| `Open` | `error` | `Open` | counted for the problem report; the server closes the session if it means to |
| `Closing` | `session.closed` | `Closed` | keeps the local reason (a duplicate does not overwrite it) |
| `Closing` | `computer.commands` | `Closing` | none: dropped at routing (`dropped_after_close`), no result, nothing runs (§2.3) |
| `Closing` | `memory.update` | `Closing` | none: dropped at routing (`dropped_after_close`), not written, no `memory.updated` (§2.3) |
| `Closing` | deadline | `Closed` | — |
| any | `TransportLost` | `Closed` | `SKYDIVE_CONNECTION_LOST` unless already closing |
| any | `TransportOverflow` | `Closed` | `SKYDIVE_CONNECTION_LOST` with queue details unless already closing |

On `Closing`, every system's `update` cancels its deadlines: in the same tick when an input closed the
session in phase A (the phase is published after phase A, §3.2), next tick when a system asked for the
close in phase B. Phase C drops everything after `session.close` (I1). `Closed` stops the loop thread.

The two deadlines are the reference's stage budgets (F14), not one connect timeout: they replace the
earlier 10 s and 10 s, which is a change to `CONNECT_TIMEOUT_NS` and `CREATED_TIMEOUT_NS` in
`systems/lifecycle.rs`. The stages before the answer (ICE gather up to 8 s, the POST) belong to the
worker, which records each stage's time (wire plan Task 4), so any timeout names the stage that ran
out. Reconnecting after a drop is not the core's job: it is a new session with a new `Schedule`
(plan §10.2, M5).

### 6.2 Input context (Context)

| From | Event | To |
|---|---|---|
| `Unarmed { id, c }` | mark in the current epoch | `Armed { id, a = b = mark, c }` |
| `Armed` | mark in the current epoch | `Armed { b = mark }` |
| any | `DisplayEpoch` changed | `Unarmed { id + 1, c = old b }` |
| any | mark from an old epoch | unchanged (dropped) |

### 6.3 Inspect

| From | Event | To | Emits |
|---|---|---|---|
| `Idle` | `ArmInspect` | `Pending { timeout = ready + 3.0 s }` | `InspectCapture` |
| `Pending`, `Written`, `Settling` | `ArmInspect` | unchanged | `Completed { skipped/inspection_pending }` for the new one |
| `Pending` | `InspectSent` for this inspect | `Written { command, done = sent + 0.35 s }` | — |
| `Pending`, `Written` | `telemetry.frame` | unchanged | — |
| `Written` | fresh `inspect.started` after the write | `Settling { done }` | — |
| `Pending`, `Written` | unmatched `inspect.started` | unchanged | counted |
| `Settling` | `done` | `Idle` | `Completed { succeeded }` |
| `Pending`, `Written`, `Settling` | `timeout` | `Idle` | `Completed { failed/inspection_timeout }` |
| any | `Closing` | `Idle` | — |

### 6.4 Review

| From | Event | To | Emits |
|---|---|---|---|
| `Idle` | `ArmReview` | `Showing { until }` | `ShowReview` |
| `Showing` | `ReviewContinue` (Tab on the current generation) | `Idle` | `HideReview`; `Completed { succeeded, review: continued }` |
| `Showing` | `until` | `Idle` | `HideReview`; `Completed { succeeded, review: elapsed }` |
| `Showing` | `CancelReview` | `Idle` | `HideReview`; `Completed { interrupted/review_cancelled }`, no output (the reference's, O-S3) |
| `Showing` | `ArmReview` | `Showing { new }` | the old one `Completed { interrupted/review_cancelled }`, no output (the reference's: a newer confirm cancels the old); `ShowReview` |

The `confirm.cancel` command itself always succeeds, with or without an open review (plan §2.2).
Each arm gets a new session-local generation, even when a command slot or deadline is reused.
The overlay publishes the generation from `ShowReview` only after successful presentation and
clears it to zero when hidden. On a fresh physical Tab down with no effective modifiers, the hook
thread sends `ReviewContinue` with the painted generation and bypasses the guard for that press.
Review ignores a stale generation, including a press queued while a replacement was rendering.
Modifiers held by automation prevent approval. Plain Tab is reserved from call shortcuts.

### 6.5 Command in flight (Commands)

| From | Event | To |
|---|---|---|
| `Idle` | queue not empty, command needs the desktop | `Executing` |
| `Idle` | `sleep` or `wait` | `Sleeping { until }` |
| `Executing` | `ExecReport` | `Idle` |
| `Sleeping` | `until` | `Idle` (succeeded) |
| `Executing`, `Sleeping` | `Interrupt` | `Idle` (in flight and the rest of its batch `interrupted/user_input`) |
| any | `Closing` | `Idle`; `ReleaseAll` once if a key is held or a command was executing; no result is sent |

The executor's held-input ledger (W11) and Spotlight's query mode (W19, plan §7.3) are worker state
machines. They follow the same table style in the worker crate.

## 7. Threads and channels

| Thread | Owns | Sends to the loop | Receives from the loop | Ring size, when full |
|---|---|---|---|---|
| Loop | `Schedule` | — | — | — |
| Transport | str0m `Rtc`, UDP socket | DC messages (a `memory.update` chunk as `ChunkReady`, decoded into a job slot by the pump, §4.3), `InspectSent`, `DcOpen`, `DcBuffered { free, taken }`, `TransportLost`, `TransportOverflow` | `Wire`, `WireHistory` | The driver admits local reports first and retains at most 256 transport reports in the 512-slot input buffer. The worker ingress ring holds 512 reports and has a separate terminal overflow slot. The underlying link holds 256 reports inbound and 256 messages outbound, with a separate inbound backlog of at most 8,192 events and 64 MiB (`INBOUND_BACKLOG`, `INBOUND_BACKLOG_BYTES`). Data-channel messages waiting for the channel are two queues: texts go out ahead of history frames, each in the order taken (O1–O7 order history only among itself), except that `session.close` and anything after it wait behind the history (O7). History goes on the channel only while it buffers under 64 KiB (`HISTORY_IN_CHANNEL`), so a text waits behind at most about 96 KiB of history; the rest of the credit waits in the transport. Texts waiting past 1 MiB (`OUTBOUND_TEXT_BYTES`, a channel that stopped draining while ICE still answers) close the link with `OutboundBacklog`, which the pump reports as `TransportOverflow` `transport_output` in bytes. A full transport queue reports `TransportOverflow` with its source, capacity and fill under the public `connection_lost` label. `DcBuffered`: `free` is the send buffer's room net of the frames handed to the transport and not yet queued on the channel, `taken` the `WireHistory` frames it has taken so far; sent whenever the buffered amount falls below a low-water mark, and at least once after each drain while frames are pending, so History never waits on a report that does not come. The str0m transport sets the send buffer to 256 KiB (`SEND_BUFFER`, History's credit before a report), the low-water mark to 64 KiB, and reports (`Inbound::Buffered`) after each turn that took or wrote a history reply and on str0m's `ChannelBufferedAmountLow`; one report waits for the caller at a time. Its log filter holds str0m, `is`, `dimpl` and `sctp_proto` at `info` whatever `PORTOS_LOG` or `RUST_LOG` says: at debug they print ICE credentials (I13) |
| Capture + encode | WGC, video processor, MF encoder | `CaptureMark`, `DisplayEpoch` | `InspectCapture` | 64 plus one failure slot. Full → drop the oldest mark. If a required display report cannot fit, report the overflow through the reserve. |
| Audio up / down | WASAPI, AEC, Opus | — (audio goes straight to transport) | — | — |
| Hooks | `WH_MOUSE_LL`, `WH_KEYBOARD_LL` | `PhysicalInput`, `ReviewContinue` | — | 1,024 for key and button down/up events, with one reserved overflow-report slot. Motion uses two separate slots per scope (first and latest pointer, drag, wheel, gesture or modifier-change report). A discrete edge queue overflow closes the call because the core can no longer account for held input (§5.2) |
| Executor | `SendInput`, ledger, W9, W10, W15, W19 | `ExecReport` | `Execute` | 128; cannot fill (one command at a time) |
| Overlay | layered window, scene | — | `Draw`, `ShowReview`, `HideReview`, `ClearAnnotations` | 64; full → drop `Draw`, keep review |
| Store | files under the private home | `StoreCommitted`, `StoreFailed`, `HistoryFrames`, `HistoryJson`, `HistoryRefused` | `StoreSession`, `StorePut`, `Snapshot` | 32 FIFO; full → `CLIENT_OVERLOADED`. Takes the bytes of a `StorePut` (held text in one of its 32 slots of 65,536 bytes, allocated once and passed by index as the job's are, handed back as soon as they are copied out; an `Assembly(n)` from the job's buffer), in FIFO order, and commits every put already queued together (one commit, then one `StoreCommitted(revision)` per put, in order). A `Snapshot` waits for the puts before it to commit and selects its revision then; the store's encoder thread builds and frames its pages, in `Snapshot` order, into the frame pool, so puts after it are not held up by the encoding. The pool keeps every frame until the transport has sent and released it; a response that does not fit its 64 MiB cap beside the unsent frames gets no frames (`history_failed`), and nothing is ever pushed out (§4.3, §5.8). A save that exceeds 8 MiB on disk or in the next session body returns `StoreFailed` |
| Job | chunk assembly, update headers | `Assembled` | `ChunkPut`, `ChunkDrop`, `ChunkRelease` | 256 chunk buffers of 32,768 bytes (255 chunks is a largest update, the store's 8 MiB, and one more; about 8 MiB), allocated once at start and passed between the threads by index (free: bits in a lock-free set; filled: a bounded channel, loop to job). The transport pump decodes each chunk's base64 into a free buffer with `try_lock` on a slot it took (never contended; if it is, counted and the chunk stays a text) and forwards `ChunkReady` (§4.3); a chunk text that reaches the loop is decoded there the same way, so the loop allocates and waits for nothing; none free when the loop needs one → `CLIENT_OVERLOADED`. Chunks only. Holds each assembly's buffer until a `StorePut` moves it or `ChunkDrop` frees it (§4.3) |
| UI bridge | local page API | `UserText`, `UserStop` | `UiState` | 16; `UiState` is a latest-value cell, not a queue |

The driver reports a mandatory queue overflow with `RingFull`, carrying the queue label,
capacity and fill. It stamps the report at refusal, on the ring's source and with its sequence
number. Lifecycle closes `CLIENT_OVERLOADED` when it applies the report, and a replay closes the
same way. Outbound refusals use the reserved slot of the loop's owed reports. Capture and hooks
use a reserved slot in their inbound rings. Excess `Execute` refusals report the owed queue.
A transport overflow still closes as `connection_lost` and carries its capacity diagnostics.
The loop ticks every boundary `t0 + k·TICK_NS` (the rings can only be polled);
a tick that ends past the next boundary, or a wake past several, runs one tick at once and skips the
missed boundaries (wire Task 6, `LoopStats::{late_ticks, missed_boundaries}`). Between boundaries a
sender on the transport (data-channel messages), executor, store, job or UI ring wakes the loop for
an extra tick at once (§3.3, `LoopStats::woken_ticks`). On Windows the wait is a high-resolution
waitable timer and an event in one `WaitForMultipleObjects`; condition-variable timeouts there are
whole milliseconds.

The **capture lane** runs on its own thread and is paced by composition, not by the loop's tick.
Windows tells it each time a new picture is composed, and every such picture carries its
composition time. The lane checks each picture for change and keeps the newest. A changed picture
is sent as soon as 1/`video_max_fps` has passed since the last frame sent, otherwise when that gap
ends. With nothing changing, a frame is sent every 1/`video_base_fps` (default 30 and 30). The lane
learns the display's refresh period and phase from the composition times and places its steady
slots just after a composite, so a change waits for the next slot rather than for a fixed grid;
holding that lock may stretch a gap by up to 2 ms. When the executor injects a click or key press,
the lane expects its effect on the composite `video_predict_refreshes` refreshes later (counting
the next one as the first). If the next steady slot would come one refresh too early and the
screen is still, that slot waits one refresh, once per input, and never closer than 1/`video_max_fps`
to the last frame; a changed frame is never held for it. Whether the change did appear on the
expected composite is counted per input as a hit or a miss. Frame timestamps, the encoder's sample
times and RTP timestamps all derive from composition time, so a frame's visible stamp is when it was
on screen, not when the lane got to it.

The **reflex path** does not go through the loop. The hook thread increments an atomic input epoch.
The executor reads it before every `SendInput` step (text in chunks of at most 16 characters, drags in
steps of about 8 ms). If it changed, the executor releases everything it holds and reports
`Interrupted`. The loop then decides the results and the NACK.

## 8. Wire-order guarantees

Guaranteed, and checked by the golden comparison:

| # | Guarantee | Why it holds |
|---|---|---|
| O1 | Startup telemetry is the first outbound message after `session.created` | Lifecycle emits it in `on_input`; nothing else is routable before `Open` |
| O2 | `memory.updated` messages leave in update order, each after its commit | Memory's ack ring is FIFO; the store is FIFO |
| O3 | A command's result is immediately followed by its command telemetry record | one function emits both (§5.4) |
| O4 | Results leave in command order, except inspect and confirm, whose results come when they complete | the queue is FIFO; inspect and confirm do not occupy `in_flight` (F4) |
| O5 | History frames leave in (page, chunk) order, contiguous | History's cursor |
| O6 | At most one NACK per pending scope per captured frame, and none while no real input is pending | `last_nack_frame`; §5.2 |
| O7 | Nothing after `session.close` | Lifecycle runs last; phase C close rule |

Not guaranteed: how different systems' messages interleave within one tick beyond O1–O7. For example,
a `skipped/stale_context` result and a `memory.updated` that arrive in the same 5 ms may leave in either
order. The golden comparison therefore checks O1–O7, per-type order and the recorded ack links. It does
not check the total order.

## 9. How this document is kept true

`crates/portos-skydive-core/tests/architecture.rs` reads this file, the same way `crates/portos/tests/docs.rs`
reads the guides:

- The §2.2 table equals `ORDER`.
- Every row of §4.2 has a sender in that system's ports and a receiver in its inbox. Every back edge in
  the code is a "next tick" row.
- Every state type in §5 has a size assertion, and its capacity constants match the table.
- Every §6 table has a test that walks each row.
- Every §8 guarantee is named in the golden comparator.

## 10. Open questions

| # | Question | How we close it |
|---|---|---|
| O-S2 | Whether the server ever pauses a chunked update for long (our 10 s drop) | the `memory.update` probes at M4 |
| O-S3 | Resolved (answered 2026-12-16): `confirm.cancel`, or a newer `computer.confirm`, ends an open review `interrupted/review_cancelled` with no output (§6.4) | — |
| O-S4 | Resolved (answered 2026-12-16): app switches do not invalidate. The context changes only with frames and display epochs (§6.2); there is no app-change input | — |
| O-S5 | Resolved (answered 2026-12-16): the first accepted frame after a reset sets A = B, later frames advance B only; while invalid, frames do not update the context, and the invalidity clears on display-switch completion. §5.1 and §6.2 do exactly this (the new epoch's first mark is that completion) | — |
| O-S7 | A second display-epoch change while already unarmed: §6.2 sets C to the old B, which is unset, so an earlier C is lost and its exclusion window with it | the code follows §6.2; check against the Mac app's behaviour before M3 |
| O-S8 | Resolved (answered 2026-12-16): the scope comes from the physical event type (`pointer` mouse movement, `keyboard` keys and modifier changes, `all` buttons, drags, wheel and gestures), each pending on its own until a frame passes with no new event and nothing held (§5.2). Our ruling: several scopes pending in one frame send one NACK each | compare our NACK stream with the reference app's under the same scripted mouse and keys at M3 |
| O-S9 | A chunk of a second update while one is being assembled: we refuse it and keep the open one; the reference's handling is not recorded | the `memory.update` probes at M4 (interleave two chunked updates) |

Also confirmed by the owner on 2026-12-16: F3's 50 ms tolerance (`A − 50 ≤ t ≤ B + 50`, `t > C + 50`)
and Q3 (`hangup` ends the session, §5.4 rule 8).

## 11. Changes 2026-12-16 (protocol answers)

From the answers to our protocol questions and the controller's rulings on them:

- §1: F7 and F10 widened (scope `all`, local monotonic seconds; the full status and code set); new
  F11 (NACK only while input is pending), F12 (`confirm` output, `hangup` result), F13 (unknown event
  type closes; 17 cases) and F14 (connect stage budgets).
- §2.3: an unknown event type closes the session with `protocol_error` (was open question O-S6, now
  resolved); our 16-variant `In` matches the reference's 17 cases, plus `audio_clear`, known and
  ignored, the one exception to F13 (wire Task 1). A batch with no `op`, `command_id` or `batch_seq`
  closes like an unknown `op` (`BadBatch`, wire Task 1).
- §3.2 and §4.3 (wire Task 1, Task 6 fix round): any event over the reference's 65,536-byte cap,
  `memory.update` included, closes `protocol_error` ("Skydive event exceeds 65,536 bytes.");
  `receive_text` rejects it unheld (`DcOversized`), and the barrier path (`DcBarrier`, `Decoded`,
  `DecodeLarge`, `JobRelease`, `decode_large`, `TextAt::Job`) is removed (wire Task 9); phase C frees the
  job-held bytes of a write it drops after the close.
- §7 (wire Task 6): a full store or job ring is the input `RingFull`, not a call on the schedule.
- §5.2: the guard has no 300 ms `QUIET` window (O-S1 resolved). NACKs go out only while real input is
  pending, once per frame, with `scope=all` when both scopes are pending (superseded by core Task 12,
  below: three scopes by event type). New quiet periods (pointer,
  keyboard, click; default 0 ms; plugin config) delay the next desktop command after real input.
- §5.4: `confirm` output is a typed JSON object; `hangup` releases held input through the executor
  before its result, then closes; canvas and shape commands are not advertised and fail as unknown.
- §6.1: the handshake deadlines are 8 s (answer to data channel open) and 1.553 s (data channel open to
  `session.created`), replacing 10 s and 10 s; a timeout names its stage.
- §6.4 and O-S3: `confirm.cancel` ends an open review with `review_cancelled` (status `interrupted`
  until a capture says otherwise) instead of `succeeded`/`elapsed`.
- §4.3: the inspect IDR keeps the display's aspect (no fixed 1376×890).
- §3.3, §7, §8 (O6): NACK timing, hooks ring coalescing and the O6 guarantee follow §5.2. New O-S8.

Core code these changes need (carried by wire plan Task 1): the two lifecycle deadlines and a stage in
the timeout close reason; `NackScope::All`; the guard's pending rule, `held_down` and quiet periods
(and a down/up kind on `PhysicalInput`); `GuardView.resume_at`; a typed result output; the `hangup` and
`confirm.cancel` rules in Commands and Review.

Also from the second set of recordings:

- F3 and §5.4 step 1: `computer.stop` never carries a capture time, so it always ends
  `skipped/stale_context`, as the reference's does; Commands emits the new `ReleaseAll` effect (§4.3)
  first, so held input is still released locally (I9).
- Later code, not M2 or M3 (plan §8.5 lists them): M8 decode strictness (the draw-form `[x,y]` schema,
  per-command argument checks giving `failed/invalid_command`, `ink` enums and `speed`, preview
  validation, required event fields), M8 `session.created` checks (answer id, snapshot revision,
  history verbatim, `window_index ≥ 0`), M8 codec tests (NaN, Infinity, overflowing exponents, bools or
  floats as integers; outbound events capped at 65,536 bytes); M4 store fields and legacy
  `memory.history.page`; later wire types (`task.resume`, `task.dismiss`, telemetry
  `first_accepted_token`; `audio_clear` from the server is now known and ignored, §2.3).

Core Task 12 (2026-12-16, with the reference's later answers):

- §2.3, §3.2, §6.1: the close takes effect per input. Phase A applies a close an input pushes on the
  Close lane at once, the phase is published after phase A, and while `Closing` routing drops
  `computer.commands`, `memory.update` and `Assembled` (counted in `dropped_after_close`). Nothing runs
  in the tick a close input arrives; `ReleaseAll` and `HideReview` go out in that tick.
- §5.2, §7, §8 (O6), O-S8: three guard scopes by event type; a button is `all`, not `pointer`; one NACK
  per pending scope per frame (no more "both pending → `all`"); the Interrupt lane has a slot per scope.
- §6.4, O-S3: a newer confirm cancels the open review (`interrupted/review_cancelled`), as
  `confirm.cancel` does; it no longer ends `elapsed`.
- §5.5: the inspect start's "not from the future" bound uses the tick's clock.
- §1 F3, §5.1, O-S4, O-S5: app switches do not invalidate; the reference's arming rule is ours; id 0
  and `mode != 1` noted as differences that do not apply.
