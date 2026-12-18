# Implementation plan, wave 1: the Skydive core (`portos-skydive-core`)

Status: active (2026-12-16). Spec: [core spec](skydive-core-spec.md) (binding). Argument:
[Windows plan](skydive-windows-plan.md) §4–§6, §8, §10 (milestones M0–M2 at the core level).

Wave 1 builds the sans-IO decision core and proves it against every golden recording on a virtual
clock (layers G0 and G1). Wave 2 (a later plan) adds the worker: signalling, str0m transport, capture
and encode, the executor and the droid UI, which need a real desktop and the real server.

*Since then:* the recorded goldens moved out of the repository. `tests/goldens/` below is now the
private folder named by `PORTOS_SKYDIVE_GOLDENS`, and the repository keeps a synthetic set in
`tests/goldens-synthetic/` ([TESTING](development/TESTING.md#skydive-goldens)).

## Global Constraints

These bind every task. Reviewers check them.

- **Crate:** `crates/portos-skydive-core`, library `portos_skydive_core`, `edition.workspace = true`,
  `[lints] workspace = true` plus the extra lints in the plan §6.2 (`indexing_slicing`,
  `arithmetic_side_effects`, `large_enum_variant`, `large_types_passed_by_value`,
  `wildcard_enum_match_arm` at `deny`). Dependencies: `serde`, `serde_json`, `flate2` only (workspace
  versions; `flate2` is already in `Cargo.lock` transitively, so add it with the version the lock has).
  No other dependency. The only dev-dependency is `toml` (workspace version, Task 1).
- **No I/O, no clock, no threads, no randomness in `src/`** (I15): a crate-local `clippy.toml` (copy
  the workspace `clippy.toml` keys, then add) with `disallowed-methods` = `std::time::Instant::now`,
  `std::time::SystemTime::now`, `std::thread::sleep`, `std::thread::spawn`, `std::fs::read`,
  `std::fs::write`, `std::fs::File::open`, `std::fs::File::create`, `std::fs::read_to_string`, and
  `disallowed-types` = `std::collections::HashMap`, `std::collections::HashSet`,
  `std::sync::Mutex`, `std::sync::RwLock`. Tests (`tests/`, `#[cfg(test)]`) may read fixture files.
- **`serde_json::Value` only inside `src/wire/`.** Nothing past the codec sees it.
- **Newtypes for every id and time:** `IdStr` (≤ 64 UTF-8 bytes stored inline, `Copy`), `BatchSeq(u64)`,
  `Revision(u64)`, `FrameSeq(u64)`, `Epoch(u32)`, `SlotIdx(u16)`, `MonoTime(u64 ns)`, `NtpMs(u64)`,
  `Now { mono: MonoTime, ntp: NtpMs }`. Tick = 5 ms (`TICK_NS = 5_000_000`).
- **Bounded everything:** fixed-capacity `Ring<T, N>`, `Slab<T, N>`, `BumpArena<N>` from
  `src/bounded.rs`; every full container returns a typed error, never panics, never grows. Every system
  state type has `const _: () = assert!(core::mem::size_of::<T>() <= N);` next to it with the budget
  from spec §5 (round up to the next power of two where the spec says "≈").
- **Module layout** (fixed; later tasks fill it):
  `src/lib.rs`, `ids.rs`, `time.rs`, `bounded.rs`, `check.rs` (`Violation`), `wire/{mod.rs,types.rs,
  history.rs}`, `fresh.rs`, `telemetry.rs`, `effects.rs`, `input.rs`, `metrics.rs`, `schedule.rs`,
  `systems/{mod.rs,context.rs,guard.rs,batches.rs,commands.rs,inspect.rs,review.rs,memory.rs,
  history.rs,safety.rs,tools.rs,text_input.rs,lifecycle.rs}`, and `sim/` (virtual clock and fake
  edges, behind the crate feature `sim`, which tests enable). A system module may `use` only
  `crate::{ids, time, bounded, check, wire::types, fresh, telemetry, effects, input, metrics}` — never
  another system's module and never `schedule`.
- **Systems:** each is a struct with `on_input(&mut self, now: Now, input: <its input enum>, ports: &mut
  <its ports struct>)`, `update(&mut self, now: Now, views: &Views, inbox: <its inbox>, ports: &mut
  <its ports struct>)`, `deadline(&self) -> Option<MonoTime>` and `check(&self) -> Result<(),
  Violation>`. A shared trait is optional; dispatch is static (no `dyn`). Systems never hold references
  to one another. The exact order, routing, lanes, capacities, state shapes and state tables are spec
  §2–§6, used verbatim.
- **Wire facts** come from a Python model client (its message builders and handlers), its protocol
  rules (the "gap" rows are bugs we do **not** copy, except where spec §10 O-S6 says to follow the
  reference), and the golden fixtures; none of them is in this repository. Client `event_id`s are upper-case UUID v4 strings, generated from a seeded 128-bit
  generator passed in at session start (the core has no randomness of its own).
- **Errors:** no `unwrap`, `expect`, `panic`, indexing without `get` in `src/`. Invariant breaks are
  `Violation`s returned from `check()`.
- **Every task ends green:** `cargo build --workspace`, `cargo test -p portos-skydive-core --all-features`,
  `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo fmt --all -- --check`.
  Report the exact commands and results. Commit on the current branch with a message ending in
  `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Do not push.
- **Size limits** (plan §6.2; `crates/portos/tests/skydive_size.rs` and clippy enforce them): a file is
  at most 500 code lines, a system module at most 300, a function at most 60 lines; split along a real
  seam rather than add an `allow(clippy::too_many_lines)` (each needs a `// size:` reason, at most 3
  per crate). Splits keep public paths through `pub use`, so the module layout above names modules,
  which may be directories (`wire/types/`, `schedule/`).
- **Tests:** no fixed sleeps, no shared paths, deterministic (seeded) randomness only, no network.

## Task 1: Crate skeleton, primitives, lints, fixtures and the architecture test

**Goal:** the crate exists with its primitives, lint wall, golden fixtures and structural tests, so
every later task only fills modules.

**Files:** `Cargo.toml` (workspace: add `portos-skydive-core` to `[workspace.dependencies]`),
`crates/portos-skydive-core/{Cargo.toml,clippy.toml,src/*}` per the layout (empty system modules hold
a `pub struct <Name>;` placeholder and its size assertion, nothing else), `crates/portos-skydive-core/tests/architecture.rs`,
`crates/portos-skydive-core/tests/goldens/` (now the private goldens).

**Do:**
1. `ids.rs`, `time.rs`, `bounded.rs`, `check.rs` as in the Global Constraints. `IdStr::new(&str) ->
   Result<IdStr, IdTooLong>`; `Ring` (push/pop/peek/len/is_full/iter, FIFO), `Slab` (insert → `SlotIdx`,
   get, get_mut, remove, len), `BumpArena` (alloc bytes or str → `ArenaRef { off: u32, len: u32 }`,
   `get(ArenaRef) -> &[u8]`, `reset()`). `time.rs` has checked/saturating arithmetic only and
   `MonoTime::from_ms`, `NtpMs` ↔ `MonoTime` conversion through a `ClockMap { mono0, ntp0 }` value
   (pure; the worker samples it).
2. Unit tests for each container, including full/empty edges and arena reset.
3. Copy the golden fixtures into the goldens folder, keeping the layout (they now live outside the
   repository, [TESTING](development/TESTING.md#skydive-goldens)): for every scenario `<s>/manifest.json`, and for every recording
   `<s>/recordings/<r>/{client-trace.jsonl,metrics.json,manifest-entry.json}` (skip files that do not
   exist). Also copy `goldens/index.json` and `goldens/README.md`. Before committing, grep the copies
   for `Bearer`, `eyJ`, `@gmail`, `api_key`, `authorization` (case-insensitive) and stop with
   BLOCKED if anything matches.
4. `tests/architecture.rs`:
   - the crate's normal dependencies are exactly `serde`, `serde_json`, `flate2` (parse its
     `Cargo.toml` with `toml`, which the workspace already has; add `toml` as a dev-dependency with the
     workspace version — this is the one allowed dev-dependency);
   - no file under `src/systems/` has a `use` of `crate::systems::` or `crate::schedule`
     (scan the source text);
   - no file under `src/` outside `src/wire/` mentions `serde_json::Value` or `Value` imported from
     `serde_json`;
   - every file in `src/systems/` except `mod.rs` contains `size_of::<` (the size assertion).
5. Document the crate in a short `crates/portos-skydive-core/README.md` (one paragraph and a pointer
   to the spec).

**Acceptance:** all four commands green; `tests/goldens` contains 17 scenario manifests.

## Task 2: Wire codec (C1)

**Goal:** every server message in every golden decodes to a typed `In`, and every client message the
core can send encodes to the exact JSON shape the reference sends.

**Files:** `src/wire/{mod.rs,types.rs,history.rs}`, `tests/wire_goldens.rs`.

**Do:**
1. `types.rs`: `In` (one variant per server type in the plan §2.1: `session.created`,
   `computer.commands`, `computer.inspect.started`, `computer.safety.started`,
   `computer.safety.finished`, `computer.label.updated`, `memory.update`, `memory.history.request`,
   `memory.attachment.request`, `memory.attachment.chunk`, `memory.attachment.unavailable`,
   `tool.call`, `input.accepted`, `telemetry.frame`, `error`, `session.closed`) with typed fields;
   `Command` (every `computer.*` type seen in the goldens: move, click, press, text, hotkey, scroll,
   drag, hold, release, sleep, wait, stop, hangup, inspect, confirm, confirm.cancel, ink and the
   drawing forms box/fill/rect/line/circle/arc/polyline/label/canvas/platter/angle, annotations.clear,
   canvas.list, task.activate/dismiss/finish, plus `Unknown { type_name: IdStr }`); command payload
   text and point lists are stored as `ArenaRef`s into a caller-provided `BumpArena`, so decoding does
   not allocate per command. `Out` (`telemetry.report` with `startup`/`command`/`guardian` records,
   `memory.updated`, `computer.command.results`, `computer.input.nack`, `input.text.append`,
   `tool.result.submit`, `session.close`, `client.error`, `memory.attachment.unavailable`).
2. `mod.rs`: `decode_text(&str, &mut BumpArena) -> Result<In, Rejected>` with
   `Rejected { reason: RejectReason }` (`InvalidJson`, `UnknownType`, `MissingField(&'static str)`,
   `BadField(&'static str)`, `IdTooLong`, `ArenaFull`); `encode(&Out, event_id: &str, arena: &BumpArena)
   -> String` producing the field order and shapes of the model client's messages — compact JSON,
   no spaces. Note the result message shape from the goldens: `{"type":"computer.command.results",
   "event_id":…,"held_modifiers":[…],"results":[{"command_id":…,"status":…,("code":…|"has_timestamp":
   true …)}]}` — match `msg_command_result` exactly, including how it writes the timestamp.
3. `history.rs`: gzip-binary-v1 frames: header `u64 BE origin_revision, u64 BE page_index, u32 BE
   chunk_index, u32 BE chunk_count`, then ≤ 32 768 bytes of one gzip stream; `encode_frames(origin,
   page, raw_json: &[u8]) -> Vec<Vec<u8>>` (allowed to allocate: it runs on the store thread, not the
   loop) and `decode_frame(&[u8]) -> Result<FrameHeader, Rejected>`; compression level 1, as the
   reference.
4. `tests/wire_goldens.rs`: for every `client_in` line in every fixture trace, rebuild the JSON from
   `type` + `data` and decode it: zero rejections except the lines the failure-modes scenario
   deliberately breaks (assert those reject with the expected reason). For every `client_out` line of
   a type in `Out`, decode the golden JSON into `Out` with a test-only parser, re-encode, and compare as
   JSON values ignoring `event_id`, `observed_at_ntp_ms` and values the normalizer replaced with
   `"<ntp>"`/`"<session>"`. Round-trip property test on history frames (seeded inputs, sizes 0, 1,
   32 767, 32 768, 32 769, 200 000 bytes).

**Acceptance:** green; the golden test prints how many lines of each type it checked.

## Task 3: Freshness, Context (C4) and Guard (C10)

**Goal:** the A/B/C freshness rule, the context system and the input guard, each tested against every
row of their spec tables.

**Files:** `src/fresh.rs`, `src/systems/context.rs`, `src/systems/guard.rs`, `src/input.rs`
(the input kinds these two own: `CaptureMark { seq: FrameSeq, ntp: NtpMs, mono: MonoTime, epoch:
Epoch, inspect: bool }`, `DisplayEpoch(Epoch)`, `PhysicalInput { scope: Scope, at: MonoTime }`),
`src/effects.rs` (start it with `Effect::Wire(Out)`), tests in the modules.

**Do:**
1. `fresh.rs`: `InputContext` and `pub fn fresh(ctx: &InputContext, t: Option<NtpMs>) -> bool`, exactly
   spec F3 / §5.1 (`None` → false; invalid → false; A or B unset → false; `A-50 ≤ t ≤ B+50`; C set ⇒
   `t > C+50`; id 0 never occurs). Table tests: ±50 accepted and ±51 rejected around A and B, the C
   exclusion at C+50 and C+51, unarmed, invalidated, `None`.
2. `Context` per spec §5.1 and §6.2 with `ContextView` (§4.4). Test every §6.2 row and a
   2-second run of 30 fps marks (ring wraps).
3. `Guard` per spec §5.2 with `QUIET_NS = 300_000_000`: `Interrupt { scope, at }` once per scope
   activation (forward lane message type defined in `effects.rs` or a `bus.rs` section of
   `schedule.rs`'s types — put lane message types in `src/input.rs` under `pub mod bus` so systems can
   use them), at most one NACK per newer frame while active, NACK text exactly
   `NACK user-input scope=<pointer|keyboard> since=<s> latest=<s>` with model-clock seconds to two
   decimals (spec F7), `held_modifiers` from the previous tick's `CommandsView` value passed in.
   `GuardView` (§4.4). Tests: activation, quiet expiry at exactly 300 ms, one NACK per frame over 10
   frames, two scopes independent.

**Acceptance:** green; every row of §6.2 and every rule of §5.2 named in a test name.

## Task 4: Schedule, routing, lanes, Lifecycle (C3) and the virtual clock

**Goal:** the loop machinery, end to end with one system that matters (Lifecycle), so a session can
be established on the virtual clock: `session.created` in, startup telemetry out, close works.

**Files:** `src/schedule.rs`, `src/systems/lifecycle.rs`, `src/input.rs` (full `Input { stamp,
source: Source, seq: u32, kind: InputKind }` and routing table of spec §2.3), `src/effects.rs`
(complete `Effect` per spec §4.3; payload types may be placeholders the later tasks fill),
`src/sim/{mod.rs,clock.rs}` (`VirtualClock`, `run_until(deadline)` that jumps straight to the next
input stamp or system deadline, tick-aligned), `src/telemetry.rs` (startup record), tests.

**Do:**
1. `Schedule` exactly as spec §5.12 (all twelve systems as fields; systems not yet implemented are the
   placeholders from Task 1 with no-op `update`), `const ORDER: [SystemId; 12]` in spec §2.2 order,
   `tick(now, inputs)` implementing §3.2: phase A (filter stamp ≤ now, sort by (stamp, source, seq),
   route to owner, `check()` after each in debug), deliver next-tick lane, phase B in `ORDER` (debug
   build records the order run; a test compares it with `ORDER`), assert forward queues empty (debug →
   `Violation`), phase C close rule (drop everything after `session.close`; I1) and returns the
   effects for the caller to send. Pre-handshake routing → `Rejected { PreHandshake }` to Lifecycle
   (counted, not closed). `Bus` with the forward queues and capacities of §4.2, `NextTick` lane,
   `Outbox` (256) with its 64 KiB text arena. `Views` per §4.4.
2. The DC barrier of §3.2 (`Decoded { seq }` re-entry) as a router feature with a test using a fake
   job: messages after a barrier input are held until its decode returns, other sources are not held.
3. `Lifecycle` per spec §5.10 and every row of §6.1 (deadlines 10 s, 10 s, 2 s), startup telemetry per
   `msg_telemetry_startup` (offsets `offer_to_data_channel_open_ms`, `data_channel_open_to_session_
   created_ms`), `session.created` validated against a `SessionExpect { window_index, revision:
   Option<Revision>, history_number: Option<u64> }` given at construction. Unknown event types follow
   the reference (O-S6): `Close(ProtocolError)`. `UiState` effect emitted whenever `Phase` changes.
4. Tests: every §6.1 row; O1 (startup first); O7/I1 (nothing after close, even when a system emits
   in the same tick after Lifecycle requested close — use a test-only system hook or the Batches
   placeholder); late-arrival rule; overrun (a tick whose `now` jumps 3 ticks does not replay ticks);
   determinism (same inputs twice → identical effects).

**Acceptance:** green; a sim test replays the first two lines of `session-new` and produces startup
telemetry equal (ignoring ids/times) to the golden's.

## Task 5: Memory (C11) and History (C12) with a fake store

**Goal:** `memory.update` → `memory.updated` after commit, chunk assembly, and history requests answered
with paced binary frames — the path that runs early in every session.

**Files:** `src/systems/memory.rs`, `src/systems/history.rs`, `src/sim/store.rs` (`FakeStore`: FIFO of
`StorePut`/`Snapshot`, commits after a configurable delay, builds history frames from the updates it
holds with `wire::history::encode_frames`; `fail_next()` for `StoreFailed`), tests.

**Do:**
1. Memory exactly spec §5.7 (accept rules, `applied`/`committed`, ack ring of 16, chunk rules:
   in-order, 1..=255 chunks, 1..=32 768 bytes each, uid match, 10 s stall drop, `StoreFailed` →
   `Close(StoreUnreadable)`), `memory.updated` per `msg_memory_updated`.
2. History exactly spec §5.8: `Snapshot` after any `StorePut` in the same tick (order through the
   outbox), frames paced by `credit` from `DcBuffered` (default credit 256 KiB when no report has come),
   `(page, chunk)` order (I7), never downgrade `gzip-binary-v1`, attachments → `memory.attachment.
   unavailable`. The page layout follows the model client's dynamic path;
   where its layout is a known gap (the protocol rules' gap rows for history), implement the
   layout in [Windows plan §5.3](skydive-windows-plan.md#53-notes-on-the-components-that-need-design) in `FakeStore` and mark
   it with a comment naming the gap. **Superseded:** the earlier ascending item order. Page 0 holds
   tasks, page 1 files and pages 2+ items sorted by `created DESC, id DESC` before splitting.
3. Tests: the protocol rules' memory rows (stale base, missing base, both bodies, missing update_id,
   chunk out of order, interleaved, oversize, empty, uid mismatch), ack-after-commit, acks in order
   with a store that commits in bursts, history frame headers consistent (I7), pacing under low credit.

**Acceptance:** green; sim replay of `multi-turn/recordings/real-server-2turn-140` produces the
golden's `memory.updated` sequence (revisions and update ids, all 123). The 139 recording cannot be
the acceptance: its one `memory.updated` is a deliberately minimal probe (`update_id` and `outcome`
null) that the server refused as `invalid_event`, so it has no sequence to match. Its replay instead
checks that we acknowledge the update it answers (`upd:1`, committed, 11145) before the server's error.

## Task 6: The command path: Batches, Commands, Inspect, Review, Safety, Tools, Text input

**Goal:** every command type is dispatched, timed, interrupted and answered exactly as spec §5.3–§5.9
and §6.3–§6.5, with one result message per command followed by its telemetry.

**Files:** `src/systems/{batches,commands,inspect,review,safety,tools,text_input}.rs`,
`src/telemetry.rs` (command and guardian records), `src/sim/{executor.rs,capture.rs,overlay.rs}`
(fake executor: completes `Execute` after a configurable delay with `succeeded`, or a scripted
outcome; fake capture: emits 30 fps marks and an `InspectSent` 30 ms after `InspectCapture`; fake
overlay: records draws and can send `ReviewContinue`), tests.

**Do:**
1. Batches §5.3 (gap/repeat → `Close(ProtocolError)`; previews counted).
2. Commands §5.4 dispatch rules 1–8 verbatim, `InFlight` §6.5, `sleep until = start + ms` with `start`
   per spec §3.3, `wait` mapping model-clock seconds via `ClockMap`, interrupts end the in-flight
   command and the rest of its batch `interrupted/user_input`, one function ends every command (result
   message then `msg_telemetry_command` record with `capture_to_ready_ms`, `ready_to_start_ms`,
   `execution_ms`), overflow rule, `check()` asserts each slot ends once (I3). `CommandsView`.
3. Inspect §5.5/§6.3 (3.0 s timeout from ready, 0.35 s settle from `InspectSent`, second inspect →
   `skipped/inspection_pending`, Task INSPECT requires a successful still write followed by `inspect.started` fresh against the command within the reference window (50 ms before to 60 s after the command)), Review
   §5.6/§6.4 (`continued`/`elapsed`, cancel, replace), completions on the next-tick lane.
4. Safety, Tools, Text input §5.9 (guardian record as the model client sends it; tool failure text
   `Tool not declared by Skydive.`; text 1..=8192 bytes, source `typed|spoken_summary`).
5. Tests: every §6.3–§6.5 row; F1 ordering on a two-command batch; O3/O4; a 39-command batch; the
   protocol rules' command, inspect, safety, tool and input rows (the "confirmed rules" and the gaps we
   fix); `computer.stop` without a timestamp → `skipped/stale_context` (F3); 300 ms sleep result at
   300–305 ms (F6).

**Acceptance:** green; sim replay of `piano/real-server-piano-151` produces 15 results with the
golden's statuses in the golden's order.

## Task 7: Golden replay (G0/G1) and the check evaluator

**Goal:** every golden recording replays through the core on the virtual clock and its manifest checks
are evaluated in Rust; the order guarantees O1–O7 are checked on every run.

**Files:** `src/sim/replay.rs` (drives a `Schedule` from a fixture trace), `tests/goldens.rs`,
`tests/support/checks.rs` (the evaluator).

**Do:**
1. Replay: feed each `client_in` line at its `dt_ms` (as `MonoTime` from a fixed origin) through the
   codec; synthesise `DcOpen` before the first line; capture marks at 30 fps from the fake capture; for
   commands with `has_capture_ts: true` substitute the newest mark's NTP (the normaliser removed the
   real value), absent otherwise; fake executor, store and overlay from Task 5/6. Collect outbound
   `Wire` effects as a normalised trace (`signal: client_out`, `type`, `data`, `dt_ms`).
2. Evaluator: implement the golden recorder's check evaluator for ops `count`, `metric`, `no_errors`, `command_status_by_type`, `ack_links`, `ordered`, `fields`.
   `metric` checks on `app_log.*` and on metrics that need the real server or a real desktop are
   reported as `skipped (G3)`; `derived.*` latency metrics are recomputed from the replay.
3. `tests/goldens.rs`: one test per scenario; each prints `pass/skip/fail` per check; fails on any
   `fail`. Plus: O1–O7 checked on every replay; the same replay at a 0.1 ms tick and at 5 ms produces
   the same messages apart from times (plan §4); every replay ends with every system's `check()` ok.
4. If a check cannot pass because the golden encodes a reference bug the spec fixes (the protocol
   rules' gap rows), mark it in a checked-in `tests/goldens/expected-deviations.json` with the spec section
   that justifies it; the test fails if an entry is unused.

**Acceptance:** green; the summary shows every non-G3 check passing or listed as a justified
deviation.

## Task 8: TLA+ specs as property tests

**Goal:** the four reference TLA+ models (session close, memory revision, client batch order,
inspect) hold for the Rust core under seeded random walks, and the models are kept in the repository.

**Files:** `docs/spec/tla/` (copy `SkydiveSession`, `SkydiveMemory`, `SkydiveClient`, `SkydiveInspect`
`.tla` and `.cfg` and the spec README from the protocol notes),
`tests/tla_walks.rs`, `src/sim/rng.rs` (SplitMix64, seeded), optionally `tests/tlc.rs`.

**Do:**
1. For each model, read its variables, actions and invariants; write a generator that performs the
   same actions as core inputs (random but legal and illegal server messages, user stops, transport
   loss, time jumps) for 200 seeds × 300 steps, and after every tick assert the model's invariants
   translated to core state or emitted effects (for example: nothing after close; `memory.updated`
   revision = base + 1 and monotonic; batch order contiguous or session closed; at most one pending
   inspect and every armed inspect ends exactly once).
2. A failing seed prints the seed and the step list so it can be replayed with `SKYDIVE_SEED=<n>`.
3. `tests/tlc.rs`: `#[ignore]` test that runs TLC on each model when `TLA2TOOLS_JAR` and `java` are
   available, and says how to run it in the test's doc comment.

**Acceptance:** green with 200 seeds per model in under 30 s in debug.

## Task 9: Metrics and budgets

**Goal:** the core reports the numbers the plan and CX care about, and the zero-allocation and tick
budgets are enforced by tests.

**Files:** `src/metrics.rs`, wiring in `schedule.rs` and the systems that own each fact,
`tests/budgets.rs`.

**Do:**
1. `Metrics` (fixed-size, `Copy`-able snapshot): counters (inputs by source, rejections by reason,
   results by status/code, NACKs, interrupts, overruns, closes by reason, memory acks, history frames)
   and fixed-bucket histograms (bucket edges in ms: 1, 2, 5, 10, 20, 50, 100, 200, 500, 1000, 2000,
   5000, +inf) for: ack latency (update stamp → ack emitted), command latency (ready → result),
   inspect latency, talk-to-listening is worker-side and not here. `Schedule::metrics() -> Metrics`.
   The analytics buckets of the plan §9.4 are derived from these by the worker later.
2. `tests/budgets.rs` with a counting `#[global_allocator]`: after session start and the first 100
   ticks of the piano replay, the rest of the replay allocates zero times in `Schedule::tick`
   (measure only around `tick` calls; the codec on the replay side may allocate). If the codec must
   allocate for large messages, those go through the barrier and are excluded by design — assert only
   on ticks with no barrier input.
3. A timing test (debug, generous): one tick with no input under 1 ms; print p50/p99 of per-input
   `on_input` time over all goldens (informative, not asserted in debug).

**Acceptance:** green; metrics from the piano replay show 83 acks and 15 results.

## Task 10: The spec and the code agree

**Goal:** the spec's tables are machine-checked against the code (spec §9), so they cannot drift.

**Files:** `tests/spec_tables.rs`.

**Do:** parse `docs/skydive-core-spec.md` (relative to the crate: `../../docs/`): the §2.2 table equals
`ORDER` (names mapped by a small table in the test); every §4.2 row names a lane message type that
exists and whose capacity constant matches; every §6 table row has a test whose name contains the
row's state and event (list them in the test and assert the test names exist by scanning
`src/systems/*.rs` and `tests/*.rs` for `fn` names); every §8 guarantee O1–O7 is referenced in
`tests/goldens.rs`. Fix any drift found by changing the code or, where the code is right and the spec
wrong, the spec (say so in the report).

**Acceptance:** green.

## Task 11: Allocation-free decode (ring buffer and slabs)

**Goal:** the loop allocates nothing, including on ticks that decode data-channel text (spec §3.4). Today
the codec parses into `serde_json::Value`, about 27 allocations per decoded text (core Task 9's
measurement).

**After:** core Task 7 (golden replay, the decode regression net) and Task 9 (the allocation counter).

**Files:** `src/wire/decode/*`, `src/wire/types/*`, the inbound lane, `tests/budgets.rs`, spec §3.4.

**Do:**
- inbound text lands in a preallocated byte ring sized for the largest event (65,536 B) plus one
  in flight; the driver writes into it, the loop reads from it, no per-message buffer;
- decode with a streaming, borrowing parse (serde's derive with `&str` borrows, or a hand-written
  visitor; no new dependency) straight into the existing bounded slabs: commands into the command slab
  (128), points and keys into their fixed arrays, memory items into the store's own buffers;
- a string that needs unescaping is copied once into the 64 KiB text arena; plain strings stay
  borrowed until the tick ends and are copied only if kept;
- a value that does not fit its slot (too many commands, points, or a string too long for the arena)
  is the same typed reject or close the spec already names, never an allocation.

**Tests:** `tests/budgets.rs` asserts zero allocations on every tick after warm-up, text ticks included,
over every golden recording; the wire goldens round-trip unchanged; the golden replay score is
unchanged.

**Acceptance:** green; §3.4 no longer needs its allocation note.

## Task 12: Close timing, NACK scopes and review replacement

**Goal:** nothing new runs once a stop or close is applied; the guard's NACK scopes and a replaced
review follow the reference. Rulings 2026-12-16: core Task 8's review, then the answers to our protocol questions
(which replaced the owner's earlier app-change ruling: app switches do **not** invalidate the context).

**After:** core Task 8 (its walks check the close rule) and Task 7 (the golden score).

**Files:** `src/schedule/phase_a.rs`, `src/schedule/route.rs`, `src/input.rs`, `src/systems/{commands,
guard, review}.rs`, `src/sim/store.rs`, `tests/tla/*`, spec §3.1, §5.1, §5.2, §6.4 and §10.

**Do:**
- **Close timing.** Publish the phase right after phase A, so systems read this tick's phase. While
  `Closing`, routing drops `computer.commands` and `memory.update` (counted as `dropped_after_close`,
  no result, no ack). Earlier wire messages and `ReleaseAll` still go out (I9). The walk check
  tightens from per tick to per input; the review card is hidden in the tick that starts Closing.
- **NACK scopes by event class.** `pointer` is mouse movement; `keyboard` is key down/up and modifier
  changes; `all` is button down/up, drags, other buttons, the wheel and gestures. Three scopes, each
  with its own `since`/`latest`; "both pending → all" is removed. Pending clears when the next accepted
  frame passes it with nothing held; no fixed timeout. The quiet periods stay as they are (§5.2).
- **Review replacement.** A new `confirm` while a review is open ends the old one
  `interrupted/review_cancelled`, no output (was `elapsed`).
- **Sim store FIFO.** `FakeStore` never stamps an answer earlier than the last one scheduled; the
  walk's workaround goes.
- **Spec.** O-S3, O-S4 (no), O-S5 and O-S8 resolved; §5.x names the tick clock for the "from the
  future" bound; F3 notes the reference's id 0 and `mode` checks that do not apply to us.

**Tests:** a command stamped after a `UserStop` in the same tick gets no result and runs nothing; a
`memory.update` while `Closing` is not acked; one NACK stream per event class (a click → `all`, a move
→ `pointer`, a key → `keyboard`); a replaced review is `interrupted/review_cancelled`; walks at 200 seeds;
the golden score is unchanged or each change explained.

**Acceptance:** green, including a release walk run at 5,000 seeds.
