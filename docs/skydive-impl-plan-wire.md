# Implementation plan, wave 2: the Skydive worker (`portos-skydive`)

Status: draft (2026-12-16), updated the same day with the answers to our protocol questions (see "Changes
2026-12-16" at the end). Spec: [core spec](skydive-core-spec.md) §7 (threads, rings, edges) and the
[Windows plan](skydive-windows-plan.md) §3 (W1–W20), §9.2 (display grant), §10 (M2, M3). Wave 1:
[core plan](skydive-impl-plan-core.md); its Tasks 1–6 are done before this plan runs, Tasks 7–10 wait
until after M3 ("end to end first").

Wave 2 wires the sans-IO core to the existing edge crates (`portos-skydive-transport`,
`portos-skydive-media`, `portos-skydive-input`) inside one plugin worker, reaches **M2** with a still
frame and a fake desktop, then **M3** with real capture, real input, the display grant and the droid
window.

| Milestone | Acceptance |
|---|---|
| **M2** first tool acknowledged | A typed "press the letter a" gets `computer.commands`; the client answers `succeeded` results in order; every `memory.update` gets `memory.updated`; the executor runs against the fake desktop (`portos_skydive_input::fake::FakeSink`); video is a still frame whose STIME equals its capture mark. Offline (G2, fake server) and once live. |
| **M3** piano demo | The G3 piano run (`real-server-piano-151` checks: ≥ 2 notes in the app log, no `error`, median command→result ≤ 100 ms, every ack ≤ 50 ms) passes 3 runs in a row on the real server; moving the mouse during a run interrupts the batch and releases every held key. |

## Global Constraints

These bind every task. Reviewers check them.

- **Binding decisions.** Option B: a fixed-step loop, 5 ms tick (`portos_skydive_core::time::TICK_NS`)
  on its own thread; the core is sans-IO and the driver owns all IO (I15). The droid window is the UI
  (Talk / End call; awake during a call, asleep after; excluded from capture). The full desktop of the
  granted display (primary by default). The macOS identity (`Profile::macos_recorded`; owner's
  decision 2026-12-16, plan §7.1), advertising only what we implement. The picture keeps the
  display's aspect, no letterbox (plan §2.3, Q7 resolved). Connect stage budgets: data channel 8 s
  after the answer, `session.created` 1.553 s after the data channel (core spec §6.1). No automatic
  reconnect before M5. The CLI is `portos wifedive` and the plugin is named `wifedive`; crates keep
  their `portos-skydive-*` names. GA4 (W21) is out of scope.
- **Secrets.** Tokens, `authorization`, `chatgpt-account-id`, cookies, SDP ICE credentials, session
  ids and account ids never reach a log line, a trace, an attribute, a panic message or test output
  (I13). Credentials travel only as `credentials::Secret` (it redacts in `Debug`). Every task that adds
  logging adds a test that scans captured output for the fake secrets (`FakeCredentials::dummy` values
  and the fake server's session id), as `connect.rs` does today.
- **New crate:** `crates/portos-skydive`, library `portos_skydive` plus the binary
  `portos-skydive-worker`. `edition.workspace = true`, `[lints] workspace = true`. Dependencies: the
  four skydive crates, `portos-plugin-sdk`, `portos-jsonrpc`, `portos-computer-use` (the display-grant
  policy, Task 15), `serde`, `serde_json`, `tracing`, and `windows-sys` (workspace version, already in
  the lock) for WTS session notifications. No new third-party dependency. `unsafe` only in
  `src/os.rs`.
- **Boundaries.** The driver converts between the core's types and the edges' types in one place per
  edge (`src/edge/*.rs`). Nothing else in the driver names both. Coordinates convert only through the
  input crate's mapper (I14). Computer-use policy (the display grant, own-window refusal) lives in
  `portos-computer-use`, not in the driver or the backends.
- **Bounded.** Every channel is `std::sync::mpsc::sync_channel` with the capacity in the table below,
  and every send from the loop thread is `try_send`. The loop thread never blocks except in its tick
  sleep (I16).
- **Errors.** Every new error path is a typed JSON-RPC error (`portos_jsonrpc::error_codes`) with
  `data.type` and `data.reason`, mapped in `crates/portos/src/exit.rs`, listed in
  `docs/reference/errors.md`. A command that may have reached the worker or the desktop and whose end
  is unknown fails with `OUTCOME_UNKNOWN`. Reasons reuse the CX codes in
  [wifedive-cx.md §5](wifedive-cx.md) where one fits (`SKYDIVE_CONNECTION_LOST`,
  `SKYDIVE_PROTOCOL_ERROR`, `SKYDIVE_BUSY`, `SKYDIVE_NO_ACCESS`, `DISPLAY_GRANT_REQUIRED`,
  `SCREEN_CAPTURE_UNAVAILABLE`, `SECURE_DESKTOP`).
- **Docs in the same change.** User-facing behaviour goes in `docs/guides/cli.md` (and
  `docs/guides/agent-avatar.md` for the droid). `docs/reference/cli.md` is regenerated
  (`PORTOS_UPDATE_DOCS=1 cargo test -p portos --test docs`), never hand-edited. `config.md` and
  `errors.md` are hand-written and the docs tests fail when they miss a key or reason.
- **Tests.** L0–L2 run offline with fakes: the fake Skydive server (Task 3), `FakeSink`, the synthetic
  picture, `TestHome`. No fixed sleeps (deadline loops only), no shared paths, no leaked child processes
  or threads (every test joins what it starts). Live tests are `#[ignore]` **and** return early unless
  their env var is set (`PORTOS_SKYDIVE_LIVE=1`; desktop-input tests also need
  `PORTOS_SKYDIVE_DESKTOP=1`). They print timings, counts and event types only.
- **Every task ends green:** `cargo build --workspace`, `cargo test --workspace`,
  `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo fmt --all -- --check`.
  Report the exact commands and results. Commit on the task's branch with a message ending in
  `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Do not push. Never edit `Cargo.lock` by
  hand.

## The worker

### Threads

| Thread (name) | Owns | Blocks on | Start order | Stop order |
|---|---|---|---|---|
| `skydive-loop` | `Box<Schedule>`, the session `ClockMap`, every ring receiver, every effect sender | `LoopClock::sleep_until_woken(next boundary)` only (a ring sender's wake ends it early, core spec 3.3) | 6 (last: needs every edge) | 1 (first: stops emitting) |
| `skydive-signal` (short-lived) | the HTTP POST (`SignallingClient::post_offer`) on a current-thread tokio runtime | the POST | 2 | joined before the loop starts |
| str0m thread (inside `Link`) | the UDP socket, DTLS, SCTP, RTP | its socket | 3 (`Transport::start`) | 5 (`Link::close`) |
| `skydive-pump` | `Link::recv_timeout` → transport ring | `recv_timeout(20 ms)` | 4 | 4 (sees `Closed`, or the stop flag) |
| `skydive-media` | `MediaPipeline` (M3) or `StillPicture` (M2), a clone of `Link::sender()` | the pipeline's `next_due()` | 5 | 3 |
| `skydive-input` | `Executor` and its ledger (`executor::spawn`) | its 128-slot queue | 1 (first: release-on-start runs before anything) | 6 (last: releases held input) |
| `skydive-hooks` | `Monitor` (low-level hooks) (M3) | its message loop | 1 | 6 |
| `skydive-job` | chunk assembly only: 256 chunk slots of 32,768 B, allocated once and passed by index (no large decodes: every event over 65,536 B is rejected on the loop) | its filled-slot queue | 1 | 2 |
| `skydive-store` | `MemStore` (M2/M3; on disk at M4): puts, the history page encode into the `FramePool`, 32 held-text slots of 65,536 B passed by index | its 32-slot queue | 1 | 2 |
| plugin main | the stdio JSON-RPC loop, `SessionHandle`, the UI cell → attributes | stdin | 0 | 7 |

### Rings and channels

Capacities are core spec §7. Inbound rings carry `(MonoTime, Source-local seq, payload)`; the loop
admits local reports before transport each tick. It retains at most 256 transport inputs in the
512-slot core buffer. The core applies inputs in `(stamp, source, seq)` order.

| Ring | Direction | Capacity | When full |
|---|---|---|---|
| transport in | pump → loop | 512 + separate terminal slot | the pump reports `TransportOverflow` with the queue name, capacity and fill, then stops. The public reason is `connection_lost` |
| transport out | loop → str0m (`Link::sender()`) | 256 (`LINK_CAPACITY`) | a full queue reports `TransportOverflow` next tick and a disconnected queue reports `TransportLost` |
| video | media → str0m (same `Link::sender()`) | shared | frame dropped, `frames_dropped` counter; next frame is an IDR |
| capture marks | media → loop | 64 | drop the oldest mark and preserve display epochs. Inspect receipts travel on the reliable transport lane |
| hooks | hooks → loop | 1,024 + 1 reserved | key and button edges in the queue, motion coalesced in two separate slots per scope (first and latest). A full edge queue reports the close through the reserve (core spec §5.2, §7) |
| execute | loop → executor (`ExecutorHandle::submit`) | 128 | report `Failed` for that command (core answers `failed`) |
| exec reports | executor → loop | 128 | cannot fill: at most one report per queued command |
| job | loop ↔ job | 4 each way | inbound text refused (`TextRefused::NotNow`) is held by the pump until there is room (core back-pressure) |
| store | loop → store | 32 FIFO | the loop feeds `RingFull(Store)` next tick; core closes `ClientOverloaded` |
| inspect request | loop → media | 1 (latest) | coalesce |
| UI out | loop → main | latest-value cell (`Mutex<Option<UiState>>` + wake) | overwrite |
| UI in | main → loop | 16 | `say` refused with `SKYDIVE_BUSY` |

The reflex path skips the loop: `Monitor` bumps the shared `InputEpoch` (an `Arc<AtomicU64>`) the
moment real input arrives, and the executor checks it before every step (I10). The hooks ring only
tells the core afterwards.

### Clocks (W18)

One `ClockMap` per session, sampled once (`portos_skydive_media::clock::os::sample()`) by
`src/clock.rs` before the POST. The loop converts it once to the core's `time::ClockMap`; the media
pipeline gets the same map, so a frame's STIME is the NTP time the core sees for its mark (I8).

| Clock | Owner | Used for |
|---|---|---|
| monotonic (QPC, `clock::os::now`) | every thread reads; the loop's boundaries come from it | stamps, ticks, deadlines |
| session NTP (`ClockMap::ntp_ms`) | loop (core `Now.ntp`) and media (STIME) | wire timestamps, STIME |
| RTP video clock (90 kHz) | media | `Outbound::Video.rtp_time` |
| `std::time::Instant` | input crate only | converted to `MonoTime` in `edge/input.rs` with one offset sampled at session start |

### Effects to IO, IO to inputs

| Core output | Driver action | Back into the core |
|---|---|---|
| `Emitted::Wire{text,..}` | `link_tx.try_send(Outbound::Text(text.to_owned()))` | — |
| `Effect::WireBinary(FrameRef)` | the frame's bytes from the store's own frame pool (`FrameRef.index`), `Outbound::Binary` | — |
| `Emitted::Effect{effect: Execute{id,cmd,epoch}, arena}` | `edge/input.rs`: core `Command` → `portos_skydive_input::command::Command`, its text and key names read from the `ArenaRead` the phase C callback hands over (valid for that call only), `CoordEpoch(epoch)`, `ExecutorHandle::submit` | `ExecReport{id, status, code, held, at}` (`at` = when the command finished) → `InputKind::ExecReport` |
| `Effect::InspectCapture{id,t,request,deadline}` | inspect cell → `MediaPipeline::request_inspect()` | `InputKind::InspectSent{request,capture,at}` after the transport accepts the still’s `IDR` |
| `Effect::StorePut{update}` / `Snapshot{..}` | store queue; the bytes come from `Emitted::Body{body}` (`TextAt::Held`) or from the job's own buffer (`JobRef::Assembly(n)`); `ChunkDrop` frees the job's; a `Snapshot` is framed by the store thread itself | `StoreCommitted` / `StoreFailed` / `HistoryFrames` |
| `Effect::UiState(..)` | UI cell → attributes `callState`, `reason`, `paused`, `busy` | — |
| `Effect::Draw`, `ShowReview`, `HideReview`, `ClearAnnotations` | counted and dropped (overlay is M8) | `ReviewContinue` never sent |
| `Inbound::ChannelOpen` | — | `DcOpen` |
| `Inbound::Text(s)` | `Schedule::receive_text(&s)` on the loop, every text; over 65,536 B it is rejected unheld (`DcOversized`) and the session closes `protocol_error`, as the reference does for every event type (large updates come as chunks of at most 32 KiB) | `DcText` / `DcOversized` |
| `Inbound::Buffered{free, taken}` | — | `DcBuffered{free, taken}` |
| `Inbound::Closed(_)` | — | `TransportLost`, or `TransportOverflow` for a full link backlog |
| `EncodedFrame{mark,..}` | `Outbound::Video{annex_b, rtp_time}` | `CaptureMark(..)`; a new display epoch also `DisplayEpoch(e)` |
| `Monitor` physical input | — | `Physical(PhysicalInput{scope, kind: move/down/up, at})` |
| `say` / `end-call` / lock / hangup | — | `UserText{..}` / `UserStop` / `Hangup` |

### Startup and shutdown

Start (`Session::start`): (1) spawn input, hooks, job and store threads; the executor first releases
anything a crashed run left held (ledger file, Task 19); (2) sample the clock, build the offer
(`Str0mTransport::offer`) and the request body (`Profile::first_run_init` / `request_body`), POST it on
`skydive-signal`; (3) `Transport::start(answer)` → `Link`; (4) start the pump; (5) start media;
(6) start the loop with `Schedule::new(SessionConfig{seed, epoch, lifecycle})`. A failure at any step
unwinds the steps already done in reverse.

Stop (`end-call`, `UserStop`, server close, `TransportLost`, `TransportOverflow`, deadline): the core moves to closing and
emits `session.close`; the loop runs until `Schedule::is_closed()` or 2 s, then: (1) loop stops;
(2) job and store drain and stop; (3) media stops; (4) pump stops; (5) `Link::close()`;
(6) `ExecutorHandle::release_all()` then `shutdown()`, `Monitor::shutdown()`. The final `UiState`
carries `close_reason()`.

### Held input is always released (I9)

| Exit path | What releases |
|---|---|
| normal close, `end-call`, hangup, server close | stop step 6 |
| connection lost | core emits no more `Execute`; stop step 6 |
| real mouse or keyboard | `InputEpoch` bump → executor interrupts the step and runs `release_all` (input crate behaviour), report `Interrupted` |
| screen lock, user switch, logoff (WTS notification) | `UserStop` + immediate `release_all` from the main thread |
| panic on any skydive thread | panic hook: `release_all` through a static `ReleaseHandle`, then abort the session |
| `SessionHandle` dropped | `Drop` runs the stop sequence |
| worker process killed or crashed | ledger file in the data dir (held keys, characters and buttons) → released on the next worker start, before the first session; the host restarts the worker; the call is not resumed (CX C9) |

## Tasks

Order: Task 1 and group A first, then the M2 line (6 → 12), then group B and the M3 line
(17 → 21). Tasks in the same group touch no shared files and can run in separate worktrees at once;
the "Files" line of each is complete.

| # | Task | Group | Depends on |
|---|---|---|---|
| 1 | Core edge audit | — | core Tasks 5, 6 |
| 2 | Skydive errors in exit.rs, errors.md and the docs test | A | — |
| 3 | Fake Skydive server in `portos-testkit` | A | — |
| 4 | Connect stage timings, budgets, request body fixes and the live smoke test | A | — |
| 5 | Worker crate skeleton, plugin manifest, clock | A | — |
| 6 | Rings and the loop thread | M2 line | 1, 5 |
| 7 | Transport edge: connect, pump, outbound (a connect timeout racing the core's data-channel deadline reports the transport's stage) | M2 line | 3, 4, 6 |
| 8 | Synthetic video lane | M2 line | 7 |
| 9 | Job and store threads | M2 line (parallel with 8, 10) | 6 |
| 10 | Input edge on the fake desktop | M2 line (parallel with 8, 9) | 6 |
| 11 | Plugin route and the `portos wifedive` CLI | M2 line | 2, 7 |
| 12 | **M2 gate** | — | 8–11 |
| 13 | Media pipeline: session clock, granted monitor, aspect-fit sizes, event keyframes | B | — |
| 14 | W9 mapper on `geom::Letterbox`, aspect fit | B | — |
| 15 | Display grant in the computer-use engine | B | 2 |
| 16 | Droid `voice = "skydive"`, capture exclusion, focus | B | — |
| 17 | Hooks and the input guard | M3 line | 12 |
| 18 | Real capture lane | M3 line | 13, 14, 17 |
| 19 | Real executor, grant enforcement, crash release | M3 line | 15, 18 |
| 20 | Droid ↔ skydive call link | M3 line | 11, 16 |
| 21 | **M3 gate**: G3 piano | — | 19, 20 |
| 22 | The input line on the droid | M3 line | 20 (meter: 24) |
| 23 | Demo D1: Marketplace scan into Notepad | — | 21, 22 or 11, 15 |
| 24 | Audio lanes and real barge-in tests | beside the M3 line | 7 |

Group B can start any time after Task 5 lands (13, 14 and 16 do not even need it); it runs beside the
M2 line.

---

## Task 1: Core edge audit

**Goal:** the driver can turn every effect into IO and every edge event into an input without reaching
into core internals.

**Files:** `crates/portos-skydive-core/src/{effects.rs,input.rs,schedule/,systems/lifecycle.rs,
systems/guard.rs,systems/commands.rs,systems/review.rs,wire/types/outbound.rs,wire/encode.rs}`,
`tests/edge.rs` (new), and the core's own tests that pin the old values.

**Consumes / produces (as built):** core Tasks 5–6 already provide the edge, under these names:
- command text: `Emitted::Effect{effect: Execute{..}, arena: ArenaRead}`; the driver reads
  `Text{text}`, `Hotkey{name}` and key names from that `ArenaRead` inside the phase C callback and
  copies what it needs (there is no `Schedule::command_text`);
- `InputKind::ExecReport(ExecReport{id: IdStr, status: ResultStatus, code: Option<ResultCode>, held:
  HeldKeys, at: MonoTime})`, `at` being when the command finished (no `started`);
- `InputKind::UserText` carries the text (through `Schedule::receive_user_text(&str, TextSource)`, the
  same hold-buffer pattern as `receive_text`);
- job and frame bytes are not read through the schedule (no `Schedule::job_bytes` or
  `frame_bytes`): held text comes as `Emitted::Body{body}`, a `JobRef` names bytes in the job's own
  buffer (`JobRef::Assembly(n)`), and a `FrameRef` indexes the store's own
  frame pool.

**Core changes from the protocol answers** (core spec §11; each with a test):
- `systems/lifecycle.rs`: `CONNECT_TIMEOUT_NS` 10 s → 8 s (answer to data channel open),
  `CREATED_TIMEOUT_NS` 10 s → 1.553 s (data channel open to `session.created`); the timeout close
  reason names its stage (`DATA_CHANNEL_TIMEOUT` and `SESSION_CREATED_TIMEOUT` are the core's close-reason
  stage labels, with "Timed out waiting for Skydive session.created."; the transport's error is
  `STAGE_TIMEOUT` with `data.stage` `DC open` or `session.created`) so status and the problem report can tell them apart. The unknown
  event type close (O-S6, already in the code) stays; its comment cites F13.
- `wire/types/outbound.rs`: `NackScope::All` (`"all"`) returns.
- `systems/guard.rs`: drop `QUIET_NS` (300 ms). A scope is pending until a frame passes with no new
  event and nothing held down; one NACK per newer frame while pending, scope from the event type (pointer = move, keyboard = key or modifier, all = button, drag, wheel, gesture), one stream per pending scope;
  `PhysicalInput` gains `kind` (move, down, up). Quiet periods (`QuietPeriods{pointer_ms, keyboard_ms,
  click_ms}`, default 0, in `SessionConfig`) set `GuardView.resume_at`, and Commands holds desktop
  commands until then.
- `wire/types/outbound.rs`, `wire/encode.rs`: a result's `output` is a typed value
  (`ResultOutput::Review(Continued | Elapsed)`) encoded as a JSON object, not a string, so `confirm`
  can carry `{"review": …}`.
- `systems/commands.rs`, `systems/review.rs` (core Task 6 fills them; check they follow): `hangup` is
  an `Execute` the executor runs as release-all, its result is generic `succeeded` with the
  `held_modifiers` left after cleanup, then `Close(Hangup)`; `confirm.cancel` succeeds and ends an open
  review `interrupted/review_cancelled`; canvas and shape commands (incl. `canvas.list`) end
  `failed/invalid_command`. `computer.stop` (never with a capture time) ends `skipped/stale_context` as
  in the reference, after a new `Effect::ReleaseAll` that Task 10 maps to `ReleaseHandle::release_all`
  (I9; core spec §4.3, §5.4).
- Later code, not M2 or M3: the M4 and M8 items from the recordings analysis (decode strictness,
  `session.created` checks, codec tests, store fields) are listed in plan §8.5; do not start them here.

**Do:** read the Task 5/6 code; add only what is missing; keep the core sans-IO.

**Tests:** `tests/edge.rs` drives `Sim` through one `computer.commands` batch with `press a` and a
`memory.update`, resolves every effect through the public API only, and answers with `ExecReport` and
`StoreCommitted`. Plus: the handshake deadlines fire at 8 s and 1.553 s; a NACK stream stops one frame
after the last event, keeps one `since`, and takes its scope from the event type (a click is `all`, not mixed input); no NACK without input; a
5 ms quiet period delays the next `press` without failing it; a `confirm` result encodes
`"output":{"review":"elapsed"}`; `hangup` reports `held_modifiers: []`; a `computer.stop` with a held
`shift` emits `ReleaseAll` and ends `skipped/stale_context`.

**Acceptance:** the test passes with no `pub(crate)` widened beyond what is listed.
**Invariant:** I15 (no IO in the core); one result per command (I3) is visible from outside.

## Task 2: Skydive errors in exit.rs, errors.md and the docs test (group A)

**Goal:** every transport reason the user can see is documented and has an exit code.

**Files:** `docs/reference/errors.md`, `crates/portos/tests/docs.rs`, `crates/portos/src/exit.rs`
(tests only, unless a kind is missing), `crates/portos-skydive-transport/src/error.rs` (add
`SkydiveError::ALL_REASONS: &[&str]`).

**Consumes:** `SkydiveError::reason()`, `to_rpc_error()`, `retry_safe()`.

**Do:** add a section per reason (`NO_CREDENTIALS`, `CREDENTIALS_INVALID`, `UNAUTHORIZED`,
`TOO_LARGE`, `ENDPOINT_REFUSED`, `SERVER_UNREACHABLE`, `OFFER_REJECTED`, `OFFER_OUTCOME_UNKNOWN`,
`TRANSPORT`, `STAGE_TIMEOUT` (with `data.stage`), `SESSION_CREATED_MISMATCH`,
`SERVER_ERROR`, `SERVER_CLOSED`) with its JSON-RPC kind, exit code and what to do. Extend
`every_error_type_and_reason_is_in_the_error_reference` to scan the skydive crates
(`reason: "…"` and `ALL_REASONS`). Add an exit.rs test: `OFFER_OUTCOME_UNKNOWN` → 6, `UNAUTHORIZED`
and `ENDPOINT_REFUSED` → 8, the rest → 1 (or 4 where the kind is unavailable).

**Acceptance:** removing any reason from errors.md fails the docs test.
**Invariant:** typed errors; a POST whose answer was lost is `OUTCOME_UNKNOWN`.

## Task 3: Fake Skydive server in `portos-testkit` (group A)

**Goal:** one scriptable offline server for every driver test (G2).

**Files:** `crates/portos-testkit/src/skydive.rs` (new), `crates/portos-testkit/src/lib.rs`,
`crates/portos-testkit/Cargo.toml` (a `skydive` feature; `str0m` and `tokio` are already its
dependencies), `crates/portos-skydive-transport/tests/{common/mod.rs,loopback.rs}` (use the new one;
delete the copy).

**Produces:** `FakeSkydive::start(Script) -> FakeSkydive` with `endpoint()`, `received() ->
Vec<Value>` (client→server messages, stamped), `push(Value)`, `video_frames() -> Vec<VideoSeen{rtp_time,
stime: Option<u64>, idr}>`, `shutdown()`. `Script` steps: `SessionCreated`, `Send(Value)`,
`AwaitClient{type_, timeout}`, `Close`. Ready-made scripts: `Script::input_text()` (echo the typed
text as `input.accepted`) and `Script::press_a()` (`session.created`, then on `input.text.append` a
`computer.commands` batch `[press "a"]` with `memory.update` before and after, then await results).
The fake session id and account id are fixed fake strings, listed in `FAKE_SECRETS` for leak scans.

**Tests:** the existing loopback tests pass unchanged against it; a new test parses STIME from the SEI
of each frame.

**Acceptance:** `cargo test -p portos-skydive-transport` and `-p portos-testkit --features skydive`
green; nothing listens on a fixed port.
**Invariant:** no network beyond loopback; no leaked threads (the server joins on `shutdown`/drop).

## Task 4: Connect stage timings, budgets, request body fixes and the live smoke test (group A)

**Goal:** know which stage each connect spends its time in and which stage a timeout ran out in; hold
each stage to the reference's budget; send a request body the server and the reference agree on; keep
one real-server check.

**Files:** `crates/portos-skydive-transport/src/{connect.rs,signalling.rs,str0m_transport.rs,
transport.rs,profile.rs}`, `crates/portos-skydive-transport/profiles/*`, `tests/live.rs`,
`examples/skydive-connect.rs`.

**Produces:** `ConnectTimings{offer_built, post_sent, response_headers, answer_body, ice_connected,
dtls_connected, sctp_up, channel_open, session_created}` as `Duration`s since the offer started, in
`M1Report` and in `LinkStats` (str0m phases from its `Event::IceConnectionStateChange` and
`Event::Connected`); the signalling client records DNS+TLS separately when reqwest's connection is new.
Logged once at `info` as `skydive connect: gather=…ms post=…ms answer=…ms ice=…ms dtls=…ms dc=…ms
created=…ms`, never with ids, SDP or headers. A failed connect names its stage (`gather`, `post`,
`ice`, `dtls`, `dc`, `created`) in the error detail and in `M1Report`.

**Budgets (protocol answers):**

| Stage | Budget | On timeout |
|---|---|---|
| ICE gather, before the POST | ≤ 8 s (str0m's host candidates are immediate; the cap matters only if gathering becomes asynchronous) | `TRANSPORT`, stage `gather` |
| POST to answer | the profile's request timeout (45 s, as recorded) | as today (`SERVER_UNREACHABLE` or `OFFER_OUTCOME_UNKNOWN`), the latter with `data.stage` `POST` (before the response) or `answer` (reading its body) |
| answer to data channel open | 8 s (`ConnectOptions::data_channel_timeout`, already 8 s) | `STAGE_TIMEOUT`, `data.stage` `ICE`, `DTLS` or `DC open` |
| data channel open to `session.created` | 1.553 s, was 10 s (`ConnectOptions::session_created_timeout`) | `STAGE_TIMEOUT`, `data.stage` `session.created`, message "Timed out waiting for Skydive session.created." |

No automatic retry here: a reconnect is a new session after ~4 s and belongs to M5 (plan §10.2).

**Request body (`profile.rs`):**
- `first_run_state_snapshot()` omits `deferred_tasks` instead of sending a made-up `ids: [1]`; any
  snapshot with no deferred tasks omits the field; when present, `ids` descend with matching
  `submission_ids`, `visible_count` and `wire_bytes`; `deferred_files` stays `[]`. The test
  `the_first_run_snapshot_has_a_deferred_task` becomes "an empty deferred list is omitted".
- `request_body` takes the picture sizes (`PictureSizes{context: (u32, u32), inspect: (u32, u32)}`,
  a plain transport type; the worker fills it from the media crate's sizing rule, Task 13) and writes
  them into the `context` text (`Screen 1056×594, inspect W×H.` on a 1440p display; plan §2.3).
- `command_extensions` lists only what the worker implements: `["hangup"]` for M2 and M3; `confirm`
  is added with the review overlay (M8). `drawing.supported` stays `["ink", "annotations.clear"]`.
  The "body equals the recording" test allows exactly these differences.
- `transport.instant_connect` is left out of a first request (real-app capture 1422 sends it only on
  the second request, about 9 s later); it returns with the M5 reconnect. The test at `profile.rs`
  that expects `true` flips.
- No `keyboard.layout`: real-app requests have none, although the answers' suggested shape has one.
  `previews` stays `["label_text"]` as recorded.
- The offer's H.264 fmtp carries `level-asymmetry-allowed=1` beside `profile-level-id=42e01f` and
  `packetization-mode=1` (str0m `FormatParams`); a unit test in `str0m_transport.rs` asserts all three
  in the offer (the loopback test file belongs to Task 3).

**Do:** add the stamps and budgets; make `tests/live.rs` return early unless `PORTOS_SKYDIVE_LIVE=1`;
the live test reads credentials through `AuthFile::discover`, runs `run_m1`, prints only the timings,
the outcome reason and stage, and message types, and asserts that its captured output contains none
of the token, account id or session id.

**Tests:** loopback test asserts every timing is present and monotone; a fake server that never sends
`session.created` fails at 1.553 s with stage `created`; one that never opens the channel fails at 8 s
with stage `dc`; a first-run body has no `deferred_tasks`; a leak test runs with
`FakeCredentials::dummy` and `--trace` and scans the output.

**Acceptance:** the live test, run by hand ten times, prints a per-stage breakdown, and any timeout in
those runs is attributed to one stage (the earlier one-in-seven timeout gets its stage). The real
server accepts the first-run body without a deferred task.
**Invariant:** I13; typed errors.

## Task 5: Worker crate skeleton, plugin manifest, clock (group A)

**Goal:** an empty worker that installs, starts and answers `get-status`.

**Files:** `Cargo.toml` (workspace member and `portos-skydive` path dep), `crates/portos-skydive/
{Cargo.toml, src/lib.rs, src/clock.rs, src/config.rs, src/bin/portos-skydive-worker.rs,
plugin/plugin.toml, plugin/config.schema.json}`, `docs/reference/config.md` (new `wifedive` section),
`scripts/package*.py` (bundle the worker like `portos-rtc-receiver-worker`).

**Produces:** `clock::SessionClock{media: media::clock::ClockMap, core: core::time::ClockMap}` with
`SessionClock::sample()` and `SessionClock::from(media::clock::ClockMap)`; `config::SkydiveConfig{
display: DisplayChoice{Primary, Monitor(String)}, auth_file: Option<PathBuf>, endpoint:
Option<String> (tests only, refused unless loopback), trace: bool, pointer_quiet_period_ms: u32,
keyboard_quiet_period_ms: u32, click_quiet_period_ms: u32}` (the quiet periods default to 0 and go to
the core's `SessionConfig`, core spec §5.2; the reference's
`skydive.pointerQuietPeriodMilliseconds` and siblings). The plugin is named `wifedive` (the crate
stays `portos-skydive`): route `wifedive` with capability `wifedive`, messages `start-call`, `end-call`, `say`, `get-status` (only `get-status` works here; Task 11b
wires the rest to the call, so no message answers "not implemented" any more). Attributes `callState`
(`idle`), `reason`, `paused`, `busy`.

**Tests:** `clock` round-trip test (core `ntp_at(mono)` equals media `ntp_ms(mono)` over 10⁶ random
points, both floor); a `TestHome` test installs the plugin and reads its attributes.

**Acceptance:** `portos devices show` lists the wifedive device with `callState = idle`; the three
quiet-period keys are in `config.schema.json` and `config.md` (the config docs test checks them).
**Invariant:** one ClockMap per session (W18); I8 is possible.

## Task 6: Rings and the loop thread

**Goal:** the fixed-step loop runs the core and routes its output, with fake edges.

**Files:** `crates/portos-skydive/src/{rings.rs, run_loop.rs, edge/mod.rs}`, `tests/loop.rs`.

**Consumes:** `Schedule::{new, tick, receive_text, deadline, is_closed, close_reason, counters}`,
`Input::new`, `Emitted`, `Effect`, `media::clock::os::{now, sleep_until}`.

**Produces:** `rings::{InRing<T>, Stamped<T>}` (a `sync_channel` wrapper that stamps and counts drops
by policy: `Fail`, `DropOldest`, `Coalesce`); `edge::{EffectSink, LoopClock}` traits (real:
`OsClock`; tests: `ManualClock`); `run_loop::Loop::new(schedule, clock, rings, sinks).run(stop)`.

**Do:** sleep to absolute boundaries `t0 + k·TICK_NS` (a late tick runs once, never catches up in a
burst; `late_ticks` counter). Drain rings in rank order, sort, tick, route. Count tick duration
(p50/p99) and ring high-water marks in `LoopStats`.

**Tests:** with `ManualClock` and scripted rings: inputs from two sources with equal stamps arrive in
rank order; a full store ring closes with `ClientOverloaded`; `stop` ends the thread within one tick.

**Acceptance:** tests green; the loop thread makes no blocking call other than `sleep_until`.
**Invariant:** I15 (the loop, not the core, does IO); I16.

## Task 7: Transport edge: connect, pump, outbound

**Goal:** a session established through the driver (M1 again, but owned by the loop).

**Files:** `crates/portos-skydive/src/{edge/transport.rs, session.rs}`, `tests/connect.rs`.

**Consumes:** `Profile::macos_recorded`, `first_run_init`, `request_body`, `SignallingClient::
{new, post_offer}`, `Str0mTransport::new(Str0mConfig::from_profile(..))`, `Transport::{offer,
start}`, `Link::{sender, recv_timeout, close, stats}`, `events::{check_session_created,
startup_telemetry, session_close}` (only where the core does not already emit them).

**Produces:** `session::Session::start(SessionDeps) -> Result<SessionHandle, RpcError>`;
`SessionHandle::{stop, say, status, join}`; the pump thread mapping `Inbound` as in the table above.
`ConnectTimings` (Task 4), with the stage of any timeout, go into `SessionHandle::status()`. str0m's
8 s connect timeout and the core's 8 s data-channel deadline (`DATA_CHANNEL_TIMEOUT`) can fire in the
same tick: status then prefers the transport's stage label (`STAGE_TIMEOUT` with its `data.stage`),
which says where the connect stopped; the core's label is the fallback.

**Do:** startup order and unwind as above. The request body gets the picture sizes of the lane that
will run (the still picture's at M2, the aspect-fit sizes from Task 13's rule once Task 18 lands) and
the snapshot without an empty `deferred_tasks` (Task 4). A dropped or timed-out session ends; nothing
reconnects on its own before M5. Outbound uses `try_send`. A full link reports `TransportOverflow` with the queue's capacity and fill.
Every text goes to `Schedule::receive_text` (over 65,536 B it closes `protocol_error`). `stop`
is graceful: `SessionHandle::stop` sends `UserStop` through the UI ring, waits for the loop to end
on `is_closed()` or 2 s, whichever comes first, and only then sets the loop's stop flag (a hard
stop, within one tick). Errors keep `SkydiveError`'s reasons; a POST that may have
reached the server and got no answer is `OFFER_OUTCOME_UNKNOWN`.

**Tests:** against `FakeSkydive` (`Script::input_text`): the core reaches `Phase::Live`; `stop`
sends `session.close` then closes; a killed fake server yields `ConnectionLost`; leak scan.

**Acceptance:** connect + clean close offline in < 2 s; status shows timings.
**Invariant:** I1 (nothing after close), I13.

## Task 8: Synthetic video lane

**Goal:** the M2 still frame, with STIME from the session clock.

**Files:** `crates/portos-skydive-session/src/edge/media.rs`, `tests/video.rs`.

**Consumes:** `synthetic::{StillPicture::new, next_access_unit, FRAME_RATE}`, `SessionClock`,
`Link::sender`.

**Produces:** `MediaLane::synthetic(screen)`, a `MediaStart`; the session starts it with a `MediaCtx`
carrying the session clock, the loop's `LoopClock` (`time`: the lane paces and stamps on it), the
link sender, the capture ring (`marks`), the inspect cell and the lane's counters. It emits
`CaptureMark{seq, ntp, mono, epoch: Epoch(0), inspect: false}` and `Outbound::Video` at 30 fps
(`seq` is the frame's slot, RTP time `seq * 3000`); an inspect request (`InspectSink` → `InspectCell`)
makes the next frame an IDR whose mark has `inspect: true`, followed on successful transport write by `InspectSent{request, capture, at}`.
A fresh `computer.inspect.started` after the write must meet the command timestamp rule in
[core spec §5.5](skydive-core-spec.md#55-inspect-c7). The capture worker retains the deadline and
one retry per serial across rebuilds. After refusal or expiry it resumes context frames.

**Tests:** against `FakeSkydive`: every received frame's SEI STIME equals the `ntp` of the mark the
core saw for that `seq`; a full link drops frames without blocking (counter rises).

**Acceptance:** I8 holds for 300 frames.
**Invariant:** I8.

## Task 9: Job and store threads

**Goal:** memory updates commit and are acknowledged; chunked updates assemble on the job thread and history pages are framed on the store thread.

**Files:** `crates/portos-skydive-session/src/edge/{job.rs, store.rs}`, `tests/memory.rs`.

No large decodes remain (wire Task 6 fix round: the reference caps every event at 65,536 B, so
`Schedule::receive_text` rejects larger ones): this task also removes the core's barrier path
(`InputKind::{DcBarrier, Decoded}`, `Effect::{DecodeLarge, JobRelease}`, `wire::decode_large`, `TextAt::Job`) and
its tests. The job thread carries chunks only: 256 chunk buffers of 32,768 bytes (255 chunks is a largest update, the store's 8 MiB, and one more), allocated
once and passed between the threads by index over two bounded channels; the loop decodes each chunk's
base64 into a free buffer (`try_lock` on a slot it owns, never contended) and allocates and waits for nothing;
past that the session closes `CLIENT_OVERLOADED`. (Since then the transport pump decodes each chunk into a free buffer before the loop and
forwards a fixed-size `ChunkReady`; the loop decodes only a chunk the pump left as text: core spec §4.3.) The store thread (cap 32) writes puts and frames each
`Snapshot` into a frame pool that keeps every frame until the transport has sent and released it
(`release_before`), never pushing one out; a response that does not fit the 64 MiB cap beside the unsent
frames is answered with no frames (`history_failed`).

**Consumes:** `wire::decode_update_header`, `Effect::{StorePut,
ChunkPut, ChunkDrop, Snapshot, WireBinary}`, `Emitted::Body` (held bytes; a `JobRef`
otherwise names bytes in the job's own buffer, and a `FrameRef` an index in the store's own frame
pool; Task 1), `InputKind::{Assembled, StoreCommitted, StoreFailed, HistoryFrames}`.

**Produces:** `JobLane::spawn(256 chunk buffers)`, `MemStore` (bounded by bytes, 8 MiB; over the cap →
`StoreFailed`) behind `StoreLane::spawn(cap 32)`.

**Tests:** 84 `memory.update`s (the piano count) are all acknowledged, each `memory.updated` after
its `StoreCommitted` (I6); a 200 KiB history request round-trips through the store thread, and a full 8 MiB update (255 chunks) sent in one burst is assembled and acknowledged, one chunk past the buffers with a stalled job closes overloaded, and a chunked update arriving during a history request completes.

**Acceptance:** ack latency p99 < 15 ms offline.
**Invariant:** I6; I16.

## Task 10: Input edge on the fake desktop

**Goal:** `Execute` effects run on `FakeSink` and their results flow back.

**Files:** `crates/portos-skydive-session/src/edge/input.rs`, `tests/execute.rs`.

**Consumes:** `executor::{spawn, ExecutorHandle, FixedMap, Config}`, `fake::FakeSink::new`,
`edge::{Execute, CoordEpoch, InputEpoch, ExecReport, Outcome}`, `command::Command`, the
`ArenaRead` of `Emitted::Effect` (Task 1).

**Produces:** `fn to_input_command(&core::wire::types::Command, ArenaRead<'_>) -> Result<command::Command,
Unsupported>`, called inside the phase C callback; `fn to_core_report(ExecReport, &InstantMap) -> InputKind`; `InputLane::spawn(sink,
maps, epoch)` returning a `ReleaseHandle` (`Clone`, `release_all()`).

**Do:** map every core command variant (`Text`, `Press`, `Hotkey`, `Move`, `Click`, `Scroll`, `Drag`,
`Hold`, `Release`); an unsupported one becomes a `failed` result, never a panic. `Outcome::Succeeded`
→ `ResultStatus::Succeeded`, `Interrupted` → the core's interrupted status, `Failed` → failed with the
reason. `held: Modifiers` → `HeldKeys`. A point outside the picture is reported `Failed` with
`ResultCode::InvalidCommand` (the core answers it like an invalid command). The worker releases
everything it holds when the session ends, whatever the loop sent (core spec §5.4, Closing). The
`MonoTime` the worker stamps observations with is the origin `computer.wait` maps its model-clock
seconds onto (core spec §5.4 rule 4): capture, executor and model clock share that one origin.

**Tests:** table test for each variant; `press a` on `FakeSink` logs key down/up of `a`; dropping the
lane releases a held `shift` (`SinkLog` shows the up); `Effect::ReleaseAll` releases a held `shift` with
no result of its own; ending the session with `shift` held releases it.

**Acceptance:** tests green.
**Invariant:** I3, I9.

## Task 11: Plugin route and the `portos wifedive` CLI

**Goal:** a person starts a session and types a prompt.

**Split (2026-12-16):** 11a is `worker.rs`'s `Session` library (start, say, end, status), which the M2 gate tests directly; 11b is the worker binary, plugin route and CLI on top of it, which the M2 gate does not wait for.

**Files:** `crates/portos-skydive/src/{worker.rs, lib.rs, deps.rs, bin/portos-skydive-worker.rs}`,
`crates/portos/src/wifedive.rs` (new; the CLI's command modules sit directly in `src/`, there is no
`cli/`), `crates/portos/src/{main.rs, commands.rs, exit.rs}`, `crates/portos-runtime/src/sign_in.rs`
(the daemon resolves the sign-in file), `docs/guides/cli.md`, `docs/reference/cli.md` (regenerated),
`docs/reference/errors.md`, `docs/reference/config.md`.

**Produces:** worker messages: `start-call {}` (starts `Session`; `CONFLICT`/`SKYDIVE_ALREADY_RUNNING`
when one runs), `say {text}` (starts a session when none runs, then feeds `UserText`; text over
`HOLD_BYTES` is `INVALID_PARAMS`/`TEXT_TOO_LONG`), `end-call {}`, `get-status {}` (call state, phase,
counters, `ConnectTimings`). The UI cell publishes attributes. CLI: `portos wifedive start | stop |
say <TEXT> | status [--json]`, all through the running daemon's local API (`message/dispatch` to the
`wifedive` route, as `portos devices control` sends it), so no extra window opens. Worker refuses to start outside the interactive desktop session
(`UNAVAILABLE`/`SKYDIVE_NOT_INTERACTIVE`).

**Tests:** `TestHome` + fake server: `portos wifedive say "hi"` → fake server sees one
`input.text.append`; second `start` → exit 7; `stop` → `callState = idle`; leak scan of CLI output and
daemon log.

**Acceptance:** commands in cli.md; reference regenerated; docs tests green.
**Invariant:** typed errors mapped in exit.rs.

## Task 12: M2 gate

**Goal:** prove M2 offline (G2) and once live.

**Files:** `crates/portos-skydive/tests/m2.rs`, `crates/portos-skydive/tests/live_m2.rs`.

**Do:** first wire `JobLane`/`StoreLane` into the session (today `..Sinks::discard()`) and send `WireBinary` frames from the store's frame pool on the transport edge, calling `release_before` once sent (wire Task 9 review). Then G2: a plain Rust integration test on the library, with no CLI, daemon or plugin route: `Session` (from `worker.rs`) + `FakeSkydive::press_a()` + `FakeSink` + synthetic video, all in-process. Live: same
driver against the real server with `FakeSink`, gated by `PORTOS_SKYDIVE_LIVE=1`, prompt "press the
letter a".

**Acceptance:** the fake server receives `computer.command.results` with `succeeded` for each command
in order, one per command; every `memory.update` has a `memory.updated`; every frame's STIME equals
its mark; `FakeSink` logged `a`. Live: the same, printing only types, counts and latencies (median
command→result, max ack).
**Invariant:** I1, I3, I6, I8, I13.

---

## Task 13: Media pipeline: session clock, granted monitor, aspect-fit sizes, event keyframes (group B)

**Files:** `crates/portos-skydive-media/src/{pipeline.rs, capture.rs, geom.rs, encode/*, nal.rs}`,
`tests/live.rs`.

**Consumes / produces:** `MediaPipeline::new(MediaConfig{monitor: MonitorChoice{Primary,
Handle(isize)}, clock: ClockMap, ..}, first_frame_ms)`; the pipeline no longer samples its own map.
`MediaPipeline::monitor_rect() -> (DisplayRect-like i32 x, y, w, h)` for the mapper and the grant.
New `geom::picture_sizes(native_px: (u32, u32), points: (u32, u32)) -> PictureSizes{context, inspect}`,
the plan §2.3 rule in one function, called by the worker before the POST (Task 7 writes the sizes into
the context text) and by the pipeline on every display epoch.

**Do:**
- Sizes (plan §2.3): context from `edge:1024`, downscale
  only, even sides, at most 255 blocks a side and 4,096 blocks of 32×32; then the 768-block budget and
  the 0.41 × points floor. Inspect: the 0.78 × points floor and the 2,048-block budget, behind named
  constants, because the G3 `image-inspection` run may change them. `CONTEXT_SIZE` and `INSPECT_SIZE`
  stop being fixed.
- `geom::Letterbox` keeps its API, but its target is the computed size, so the offsets are always 0 and
  the scale is uniform; no bars are ever drawn.
- The SPS level is the lowest that fits the frame at 30 fps (3.1, 3.2 or 4.0 for today's sizes).
- Keyframes are event-driven: drop `gop: 300`. Force an IDR on the first frame, on an inspect frame, on
  a display-epoch change, on an encoder reconfigure and on PLI/FIR (`Inbound::KeyframeRequest`), and
  keep the request set until an IDR has been sent.
- A display change is any change of size, DPI scale, origin or granted display (plan §2.3; checked
  every step). It keeps today's behaviour (bump the epoch, force an IDR) and also recomputes the sizes
  and reconfigures the encoder.

**Tests:**
- An offline test with an injected `ClockMap` checks `mark.stime()` = `clock.ntp_ms(mark.mono)`.
- A table test of `picture_sizes` covers 1728×1117 → 1024×660, 1920×1080 → 1024×576, 2560×1440 →
  1056×594, 3840×2160 → 1152×648, 3440×1440 → 1344×562 and 1280×1024 → 960×768, plus even sides and the
  block caps. The inspect rows are marked provisional.
- 600 frames with no event give exactly one IDR; a PLI gives one more; a display epoch gives one more,
  at the new size.
- The SPS level matches the size.
- A live test (`PORTOS_SKYDIVE_LIVE=1`) captures a non-primary monitor when one exists.

**Acceptance:** `cargo test -p portos-skydive-media` green; no fixed picture size left in the crate.
**Invariant:** W18, I8.

## Task 14: W9 mapper on `geom::Letterbox`, aspect fit (group B)

**Files:** `crates/portos-skydive-input/{Cargo.toml (add portos-skydive-media), src/coords.rs,
src/executor.rs (EpochMaps), tests/executor.rs}`.

**Do:** delete the input crate's own `Letterbox`, including `OutOfBounds::Letterbox`; `Mapper` wraps
`portos_skydive_media::geom::Letterbox` (`to_display` for context and inspect pixels, `display_pixel`
for rounding) plus the monitor origin for `ScreenPx`. With the aspect-fit policy the mapping is one
uniform scale with no offsets. `EpochMaps::set(epoch, Letterbox)` is keyed by the media `Epoch`.

**Tests:** the existing coords tests are updated to the new sizes. A property test checks that every
picture pixel maps inside the monitor and that a point outside the picture maps to `None` (a `failed`
result, never a clamp), on each display of the Task 13 table.

**Acceptance:** one picture-transform implementation in the workspace.
**Invariant:** I14.

## Task 15: Display grant in the computer-use engine (group B)

**Files:** `crates/portos-computer-use/src/{lib.rs, grant.rs (new)}`, `docs/computer-use-contract.md`,
`docs/reference/config.md` (computer-use section), `docs/reference/errors.md`, `crates/portos/src/
exit.rs` (test).

**Produces:** a pure `DisplayGrant{monitor, own_windows: Vec<WindowId>}` with `DisplayGrant::check(
&self, at: ScreenPoint, under: WindowInfo) -> Result<(), GrantRefusal>` and
`DisplayGrant::from_config(&Value)`; config key `display_grant = "primary" | "<monitor id>" | "off"`
(off by default; M3 sets it in the config file instead of the OOBE). Refusals: `DENIED`/
`DISPLAY_GRANT_REQUIRED` (no grant or display gone), `DENIED`/`OWN_WINDOW` (target is our window),
`DENIED`/`ELEVATED_TARGET` (CX C4). Lock, logoff and grant revocation end any display session (the
engine owns that rule; the worker calls in).

**Tests:** pure unit tests for each refusal; contract doc lists the mode.

**Acceptance:** errors documented, exit 8; existing app-allowlist sessions unchanged.
**Invariant:** policy in the engine, not in backends (AGENTS.md); our own windows are off limits.

## Task 16: Droid `voice = "skydive"`, capture exclusion, focus (group B)

**Files:** `crates/portos-agent/src/{settings.rs, bin/avatar.rs}`, `crates/portos-agent/plugin/
config.schema.json`, `docs/guides/agent-avatar.md`, `docs/reference/config.md` (agent section).

**Do:** add `Voice::Skydive` (`"skydive"`). With it, the avatar window calls
`SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` and gets `WS_EX_NOACTIVATE`, and remembers
the last foreground window that is not ours (`portos_windows_desktop::foreground`); after a Talk click
it gives focus back to it, so the piano keeps the keyboard. The worker passes the avatar's hwnd (as a
number) to the wifedive route in `start-call` (`own_windows`).

**Tests:** settings parse/round-trip; a Windows-only `#[ignore]` + `PORTOS_SKYDIVE_DESKTOP=1` test
captures the screen with WGC and checks the avatar's rectangle is not in it.

**Acceptance:** docs list the voice; config docs test green.
**Invariant:** I11 (our UI never in capture).

## Task 17: Hooks and the input guard

**Files:** `crates/portos-skydive-session/src/edge/hooks.rs`, `src/session.rs`, `tests/guard.rs`.

**Consumes:** `monitor::Monitor::start(epoch, tx)`, `Monitor::{stats, shutdown}`, `InputEpoch`,
`InputKind::Physical`.

**Do:** start `Monitor` with the executor's `InputEpoch`; map `edge::PhysicalInput{scope, kind, at}`
to the core's `PhysicalInput` (Instant → MonoTime through the session offset), classing each hook event
by its type (core spec §5.2, the reference's rule):

| Core scope | Hook events | Kind |
|---|---|---|
| `Pointer` | mouse movement with no button held (`WM_MOUSEMOVE`) | `Motion` |
| `Keyboard` | key down and key up (`WM_KEYDOWN`/`WM_SYSKEYDOWN`, `WM_KEYUP`/`WM_SYSKEYUP`), modifier keys included | `Down`, `Up` |
| `All` | mouse button down and up (left, right, middle, X buttons) | `Down`, `Up` |
| `All` | movement while a button is held (a drag), the wheel (`WM_MOUSEWHEEL`, `WM_MOUSEHWHEEL`), gestures | `Motion` |

Coalesce `Motion` per scope in the hooks ring, keeping every down and up so the core knows what is
held. The core's Guard turns them into `interrupted` results and NACKs: one per frame for each pending
scope, with that scope's same `since` and an advancing `latest`, none once nothing is pending. The quiet
periods come from `SkydiveConfig` (Task 5).

**Tests:** with a fake `PhysicalInput` sender:
- a batch of 5 presses in flight, one physical event → the remaining commands get `interrupted` and
  `FakeSink` shows every held key released;
- a held mouse button keeps the `all` scope pending through a drag, and NACKs stop on the first frame
  after the up;
- a click or a wheel step gives `scope: all`; pointer and keyboard input together give one `pointer`
  and one `keyboard` NACK per frame, not `all`;
- with `pointer_quiet_period_ms = 200` the next command waits 200 ms after the last pointer event, and
  with the default 0 it does not wait.

**Acceptance:** reflex path never waits for a tick (measured: epoch bump → sink stops ≤ 1 step).
**Invariant:** I10, I9.

## Task 18: Real capture lane

**Files:** `crates/portos-skydive-session/src/edge/media.rs`, `src/session.rs`, `tests/live_capture.rs`.

**Do:** `MediaLane::real(MediaPipeline, ..)` replaces the synthetic lane when `SkydiveConfig` says so
(default on Windows); every `EncodedFrame` → `Outbound::Video` + `CaptureMark`; a new
`mark.display_epoch` sends `DisplayEpoch` and updates `EpochMaps` with `EncodedFrame.letterbox` (now the
aspect-fit transform, Task 13) before the mark reaches the loop (so no command maps against an old
epoch, I4). A display epoch also releases held input (`ReleaseHandle::release_all`) and sets the core's
display-changed flag, so the next `input.text.append` carries the reference's "display changed"
sentence (plan §2.3, C15; a core change, open question 12). Inspect requests call
`request_inspect`; `MediaError::Unsupported` at start → `UNAVAILABLE`/`SCREEN_CAPTURE_UNAVAILABLE`.
The worker process must be per-monitor DPI aware (V2) before it creates the pipeline, or
`monitor_rect()` and the DPI the picture size uses are logical (96 dpi), not physical (Task 13). The
lane logs `MediaPipeline::warnings()` (DPI unaware, keyframe give-ups) once whenever it changes.

**Tests:** offline with the synthetic lane still green; live (`PORTOS_SKYDIVE_LIVE=1`) 10 s session
against the real server: STIME = mark for every frame, no `error` from the server.

**Acceptance:** live test passes; frame drop rate printed.
**Invariant:** I4, I8.

## Task 19: Real executor, grant enforcement, crash release

**Files:** `crates/portos-skydive/src/{edge/input.rs, os.rs, ledger_file.rs, session.rs}`,
`tests/release.rs`, `docs/guides/cli.md`.

**Do:** `SendInputSink` when the grant allows, `FakeSink` otherwise (tests); before each pointer step
the executor asks `DisplayGrant::check` (through a `MapSource` wrapper, so the input crate stays
policy-free); refusal → `failed` with the reason. Mirror `Hold`/`Drag` state to
`<data>/skydive-held.json` (written in place on change, listing nothing when empty, removed when the sink ends with nothing held); on worker start, release what it
lists. Panic hook and `Drop` per the release table. WTS notifications
(`WTSRegisterSessionNotification` on a message-only window in `os.rs`) → `UserStop` +
`release_all`; secure desktop → pause, end after 30 s with `SECURE_DESKTOP`. Before each key step
the executor asks `DisplayGrant::check_keys` with the foreground window. The worker parses its
`display` setting with the engine's `portos_computer_use::DisplaySelection::parse` (one syntax:
`"off" | "primary" | "monitor:<name>"`) instead of its own `parse_display`.

**Tests:** offline: a panicking store lane releases a held key (`SinkLog`); a stale ledger file is
released at start; refusal for a point outside the granted monitor. Live desktop test
(`PORTOS_SKYDIVE_DESKTOP=1`): hold shift, kill the worker, restart, shift is up.

**Acceptance:** every row of the release table has a test.
**Invariant:** I9, I10, own-window rule.

## Task 20: Droid ↔ skydive call link

**Files:** `crates/portos-agent/src/{worker.rs or call.rs, avatar/mod.rs}`, `crates/portos-agent/
assets/index.html` (states only), `docs/guides/agent-avatar.md`.

**Do:** with `voice = "skydive"`, Talk sends `start-call {own_windows}` to the wifedive route and End
call sends `end-call`, both through the local API using `portos_path` (`portos devices control`);
call state follows `portos events --type attributes` filtered to the wifedive device and maps
`callState` to the page states (Connecting, Listening, Thinking, Working, Speaking, Paused, Call
ended; **Speaking** has no source: the server sends no audio, see Task 24); the character wakes on `live` and sleeps on `idle`. Both subprocesses are children of the
worker, killed with it.

**Tests:** agent worker test with a fake `portos` script: Talk → one `start-call`; attribute lines →
page states over SSE; worker exit leaves no child.

**Acceptance:** with the skydive plugin and the droid installed, Talk starts a session and End call
ends it, by hand.
**Invariant:** no leaked children; UI is the droid window.

**As built (amended):**
- The page states live in `assets/avatar.js` (`CALL_STATUS`), not `index.html`.
- Thinking and Speaking have no source: Skydive sends no model-turn or speech signal, and its audio
  is uplink-only by design. The states are Connecting, Listening, Working (`busy`), Paused and Call
  ended. The page's own Paused pose (CX §4.2) is a follow-up; Paused shows the listening pose.
- `own_windows` is consumed in W19 (`DisplayGrant::check`). W19 could also take the avatar's PID.
- With `voice = "wifedive"` the droid starts Codex for sign-in when its credential file is missing
  (INSTALL round 1 ruling). Its `session-id` during a call is
  `wifedive-N`, and `end-session` with it sends `end-call`.
- The watch is `portos events --type attributes --type instance`. A `gap` line, or an `instance`
  event for the wifedive instance, rereads `get-status`. If no instance answers, the call is idle.
- Messages go one at a time, in order. The body goes on standard input (`--body-file -`), never in
  argv.

## Task 21: M3 gate: G3 piano

**Files:** `crates/portos-skydive/tests/g3_piano.rs`, `docs/development/TESTING.md`.

**Do:** a Rust test, `#[ignore]` + `PORTOS_SKYDIVE_LIVE=1` + `PORTOS_SKYDIVE_DESKTOP=1`: serve
`wifedive/tools/golden_apps/piano.html` from a loopback server that collects `/log`, open it in the
default browser, focus it, start a session in-process with `display_grant = "primary"`, say the
golden prompt ("Play a short tune on the piano, for example C E G C, using the letter keys or
clicking the piano keys."), stop after the first `notes ≥ 2` plus 5 s or 90 s. Record a client trace
in the golden format and evaluate the `real-server-piano-151` checks. Run 3 times. The interrupt check
has two forms: automated, the test feeds a `PhysicalInput` into the monitor's channel mid-batch (the
hooks ignore injected `SendInput` by design, so a synthetic mouse move cannot stand in); and by hand
(`PORTOS_SKYDIVE_HUMAN=1`), the test asks the tester to move the mouse during the tune. Both assert
`interrupted` results and no held keys (`GetAsyncKeyState` on every key the ledger saw).

**Acceptance:** 3 consecutive passes; median command→result ≤ 100 ms, max ack ≤ 50 ms, ≥ 2 notes,
no `error`; the interrupt test passes. Results (timings only) in the commit message.
**Invariant:** I9, I10, I11, I13.

## Task 22: The input line on the droid (M3 line)

**Files:** `crates/portos-agent/assets/{index.html, avatar.css, avatar.js}` (or a new `inputline.js`),
`avatar/mod.rs` (`AvatarRequest::Say{text}`, `AvatarRequest::Mic{on}`, `AvatarRequest::Stop`),
`docs/guides/agent-avatar.md`.

**Do:** one rounded input line under the character while `voice = "wifedive"`. It has three states, and
the same line serves voice and typing:

| State | Left | Right |
|---|---|---|
| Ready (no call, or a call with the mic off) | text field, placeholder "Control computer" | microphone icon (outline, grey); click starts the mic and the call if none |
| Listening (mic on) | text field, same placeholder; typing still works | a live level meter of four short vertical bars driven by the microphone level, then a round black **Stop** button with a white square |
| Typing | the typed text; Enter sends it into the call (`say`), starting one if none | unchanged from the state underneath |

- Stop ends the call: it releases held input, closes the session, and returns the line to Ready with
  the field cleared.
- The meter moves only with real input level (about 15 updates a second, no fake animation), and sits
  still in silence.
- Focus goes back to the previous window after Enter, as the droid does today.
- The look follows the reference screenshots: light rounded pill, grey placeholder at left, controls
  at right, no other chrome.

**Tests:** page tests for the three states and the transitions (mic click, Stop, Enter with and without
a call); the meter is driven from a fake level feed; a worker test that Enter sends one `say` and Stop one
`end-call`.

**Acceptance:** a typed prompt plays the piano; mic, meter and Stop behave as above by hand.

---

## Task 23: Demo D1, Marketplace scan (after M3)

**Goal:** a real task in the user's own browser: wifedive opens Facebook Marketplace in a browser the user is
already signed in to, searches for "Echo Show 2", looks through the listings and writes one line per listing
(title, price, location, link) into Notepad.

**Depends on:** M3 (Task 21), the droid text box or `portos wifedive say` (Task 22 or 11), and the display grant.

**Rules for the run:**
- read only: no messages to sellers, no offers, no posts, no purchases, no changes to the account; the
  instruction says so, and the operator watches the run;
- the user signs in themselves; wifedive never types a password or code;
- the session ends when the list is written, or at a 10-minute cap.

**Acceptance:** at least 10 listings in Notepad that match what the page shows; no action on Facebook beyond
search, scrolling and opening listings; timings and the command mix recorded as a G3 scenario.

---

## Task 24: Audio lanes and real barge-in tests (after Task 7, beside the M3 line)

**Goal:** interrupts by voice and by hand are tested on the real server, not only on recordings. Covers plan W7 (audio up, with echo cancellation) and W8 (audio down) ahead of M6.

**Correction (2026-12-16, Task 24b): Skydive is uplink-only.** The server sends no audio back: the model
does not speak, it acts (the recordings, the protocol notes, an independent client's probe and the first live
runs: 0 RTP packets down from any SSRC). What the user said arrives as a `memory.update` holding a task
with `source: "spoken_summary"`, often before the speech ends, and the client acknowledges it. A voice
barge-in is that: spoken input arriving while a task runs (the live run saw the spoken update, then a
`computer.stop` batch). So the down lane (W8) is built and tested against the fake server but stays
dormant and counted on a live call; the live tests assert zero audio down, so a change on the server's
side shows. The *no false barge-in* test, the model-audio timings and the "hand interrupt while
speaking" audio check below have no subject and are dropped; *barge-in* is rewritten as above.

**Files:** a new `crates/portos-skydive-audio` (WASAPI capture in communications mode with echo
cancellation, a WAV replay source for tests, 48 kHz, Opus 20 ms up; Opus decode and WASAPI render down,
the render stream being the echo reference), its edge in `crates/portos-skydive`, `tests/live_audio.rs`.

**Tests:**
- **Fake server (G2):** 50 packets a second, timestamps +960, contiguous sequence numbers, from both the
  microphone and the WAV source; the down lane plays what the fake server sends.
- **Echo, on this machine:** play a known WAV through W8 while W7 captures; the echo left after
  cancellation stays under a threshold set from a first measured run.
- **Live, opt-in (`PORTOS_SKYDIVE_LIVE_AUDIO=1`, plays sound out loud):**
  - *spoken question:* a WAV question reaches the server as a `spoken_summary` memory update; print
    the time from the end of the speech to it;
  - *barge-in:* a WAV request for a long task; once its commands run, a second WAV request; record what
    the server does with the running task (a `computer.stop`, more batches, a new spoken update) and
    assert what was observed (desktop-driving variants are Task 24c);
  - *change of mind mid-task:* ask for task A (for example, type a long list into Notepad), then, while
    A is still running, ask for task B (for example, open Calculator and add two numbers instead). Run it
    at 1 s, 3 s and 6 s after A starts, by voice and by typing. Assert: A's remaining commands stop
    (whatever the server sends for that, as the `active-session-submit` and `audio-active-action`
    recordings show), held keys and buttons are released, nothing of A runs after B's first command, and B
    completes. Record the time from the second request to B's first command;
  - *speech while working:* a spoken remark mid-batch that is not a new task; record what the server does
    with the running batch;
  - *hand interrupt while commands run:* scripted mouse input while commands run: commands end
    `interrupted/user_input`, the NACK stream is right, and the microphone goes on;
  - the `audio-input` and `audio-active-action` golden scenarios, run live (G3).
- Each live test prints timings only: speech end to the spoken update, to the first batch, to a stop;
  and asserts that no audio came down.

**Device changes (product rule: unplugging a headset never ends the call or leaves audio dead).** Each
lane watches the default communications endpoints (`IMMNotificationClient`: default device changed,
device added, removed or changed state) and reopens on its own; the other lane keeps running.

- One state per lane, with the device's name: `Live`, `Lost` (the device went: invalidated, removed, the
  default moved, or its thread failed or panicked), `Reopening`, `Absent` (no usable device). A change is
  reported only when the state changes. The worker maps `Lost`/`Absent` to C8 **Couldn't use the
  microphone** (or C12 for the speaker) and `Live` clears it. The typed `AudioError` is kept for failures
  that are not about the device.
- Reopen on the next notification, else on a backoff from the loss: 250 ms, 500 ms, 1 s, then every 2 s.
  A reopened microphone re-applies communications mode and echo cancellation and points the echo
  reference at the current speaker.
- The RTP stream goes on across a swap: frame indices stay contiguous, and the RTP time moves forward by
  the wall time the microphone was gone. Nothing is sent while it is gone (not silence).
- While the speaker is gone the down lane decodes and drops (`dropped_no_device`); nothing is queued.
- Tests: a fake device layer (unplug, panic, plug a new device) checks the states, the frame and time
  continuity, the backoff and that no device thread leaks; an ignored by-hand test
  (`PORTOS_SKYDIVE_AUDIO_HOTPLUG=1`) runs 30 s while a headset is unplugged and replugged.

**Acceptance:** all of the above green on this machine, with a headset and with speakers; what the server
sends on a barge-in (a spoken update, then a `computer.stop`; no audio) is written down and asserted on.

---

## Release line (owner, 2026-12-16)

After the M3 gate. Five tasks, in this order of dependency: 25 and 26 in parallel, then 27, 28 and 29.
The OOBE and Settings are milestone M9 in the architecture plan and had no task here until now.

## Task 25: Config, not magic numbers

**Goal:** every tunable is config, and every fixed value is a named constant with its source.

**Do:** sweep `portos-skydive*` and the droid call path for numeric and string literals.
- A value a person or a test may want to change (timeouts, budgets, retry backoff, quiet periods,
  frame rates, sizes, caps that are not the reference's) becomes a plugin config key with a default,
  in `docs/reference/config.md`.
- A value the reference fixes (`EVENT_MAX` 65,536, `SLACK_MS` 50, the 8 s data-channel budget) stays a
  `const`, named, with a doc comment citing its spec row (F-row or reference answer).
- Everything else is a named `const` next to its only user, never a bare literal in logic.

**Tests:** the config docs test covers every new key; a new `skydive_consts` test fails on a bare
numeric literal other than 0, 1 or 2 in `portos-skydive*` `src/` outside a `const` item or a test
module (an allow-list names any exception with its reason); a config change round-trips through
`get-status`.

**Acceptance:** no bare tunables left; config.md complete; four commands green.

## Task 26: OOBE, Settings and error states (M9)

**Goal:** the first-run flow, the Settings page and the error states from the
[CX](wifedive-cx.md) §3 to §6, on the tray's existing first window and the droid.

**Do:** the three added OOBE steps (display grant, microphone check, analytics choice, per the CX),
Settings (display, microphone, analytics, quiet periods if Task 25 makes them user-facing) and every
error state the CX lists, each with its typed error and exit code.

**Tests:** see Task 27; this task ships each screen with the test that drives it.

## Task 27: End-to-end testability check

**Goal:** prove the product can be tested end to end without a person, so hand testing (Task 29)
finds only what a test cannot.

**Do:**
- **OOBE:** a test drives a fresh `TestHome` from install state through every OOBE step (both
  analytics choices, grant given and refused, no microphone) to the practice session against the fake
  server, and asserts the config written and the GA4 events queued (none when declined).
- **Settings:** for each setting, a test changes it the way the UI does (the same local API call)
  and asserts the effect: the next session uses it, or the running one does where the CX says so.
- **Coverage matrix:** `docs/skydive-test-matrix.md` maps every CX flow, error state and setting to
  the test that covers it, or to a Task 29 hand step with the reason it cannot be automated. A test
  fails when a CX row or config key has no row (like core Task 10's `ROW_TESTS`).

**Acceptance:** the matrix has no empty rows; the gaps are listed and each is in the hand script.

## Task 28: Final builds on private branches

**Goal:** release builds the owner can install, without publishing anything.

**Do:** cut `release/wifedive-<version>` locally from the integration branch; build the per-user MSI
(unsigned while signing is deferred) with the version and commit stamped; install it on a clean
Windows user profile and run the smoke set (start, say, stop, uninstall, no leftover process or
autostart entry). Push only to a private branch, and only when the owner says so; no tag, no
release, no public artifact without asking.

**Acceptance:** the MSI installs and uninstalls cleanly; the smoke set passes; version shown in
`portos wifedive status`.

## Task 29: Owner hand testing and iteration

**Goal:** the owner tests the build by hand; what they find is fixed and retested.

**Do:** write `docs/skydive-hand-tests.md`: the steps the matrix could not automate plus a
whole-product pass (install, OOBE, typed and spoken prompts, barge-in and change of mind, headset
unplug and back, mouse interrupt, piano, Marketplace scan, each setting, analytics off, uninstall),
each with what to expect. Each finding becomes a task with a failing test first where one can be
written, goes through the usual implement → review loop, and lands in a new private build (Task 28);
repeat until a pass finds nothing blocking.

**Acceptance:** one full hand pass by the owner with no blocking finding.

## Open questions

| # | Question | Blocks | Recommended default |
|---|---|---|---|
| 1 | How does the droid reach the skydive worker: a separate plugin driven through `portos devices control` / `portos events`, or the session in-process inside the agent worker? | Task 20 | Separate plugin and subprocesses (isolation, own crash restart); revisit if Talk→connecting latency > 300 ms. |
| 2 | Where does the display grant live before the OOBE: computer-use config or skydive config? | Tasks 15, 19 | `display_grant` in the computer-use instance config; the skydive worker reads it through the engine library. |
| 3 | Does the CLI `say` steal focus from the piano? | Task 21 | The G3 harness starts the session in-process and focuses the browser itself; CLI use is documented as "focus the target after running". |
| 4 | Core edge gaps after core Tasks 5/6 (command text, `ExecReport` fields, `UserText` text, `JobRef`/`FrameRef` bytes). | Task 1 → everything | Resolved in Task 1: command text from the phase C callback's `ArenaRead`, `ExecReport.at` the finish time, job and frame bytes from the job's and store's own buffers. |
| 6 | Foreground (app) change invalidates the input context (O-S4). | — | Resolved 2026-12-16 (protocol answers): no. Only display selection, display switches and display-parameter changes invalidate; nothing to feed. Task 17's hooks classify each physical event as pointer (move), keyboard (key or modifier) or all (button, drag, wheel, gesture) for the guard (core Task 12). |
| 9 | One `Epoch`/`FrameSeq`/`MonoTime` type across core, media and input, or conversions at the edge? | Tasks 6, 10, 14 | Conversions in `edge/*.rs` now; unify after M3. |
| 11 | Does `FakeDesktop` in the M2 acceptance mean the input crate's `FakeSink` or computer-use's `FakeBackend`? | Task 12 | `FakeSink` (the executor's sink); `FakeBackend` has no executor. |
| 12 | Where does the Mac app put its "display changed" sentence: in the next `input.text.append` text, or in a separate per-submission context field? | Task 18 | Append it to the next `input.text.append` text, in our own wording. |
| 13 | Can DNS and TLS be timed apart from the POST? reqwest has no connect-timing hook without a new dependency (a tower layer or custom connector); Task 4 records POST sent, headers and body times only. | Task 4 follow-up | Leave it: the POST time includes DNS and TLS. |
| 14 | Inspect stills can need H.264 level 4.0 (1920×1080 on a 4K display at 100 %), but the SDP offer advertises `42e01f` (3.1) and the recorded Mac already sends 3.2 stills. Does the server or its decoder accept a level above the offer? | Task 18, G3 | G3 decides; the fallback is a lower inspect cap (fewer blocks in `geom::INSPECT_BUDGET`) so stills stay at 3.2. |

## Changes 2026-12-16 (protocol answers)

From the answers to our protocol questions, the controller's rulings, the owner's decisions and the
second set of recordings:

- **Binding decisions:** `platform: "macos"` with the Mac keymap is decided for M2 and M3 (plan Q1);
  `platform: "windows"` is a later option, not a switch. The CLI is `portos wifedive` and the plugin
  `wifedive` (Tasks 5, 11, 16, 20); crates keep their `portos-skydive-*` names.
- **Task 1:** core prerequisites from the answers: the 8 s and 1.553 s handshake deadlines with a stage
  in the close reason, `NackScope::All`, the guard's pending rule and quiet periods, a typed result
  output, and the `hangup`, `confirm.cancel` and canvas rules.
- **Task 4:** per-stage timings and budgets (gather 8 s, data channel 8 s, `session.created` 1.553 s),
  no retry; the request body omits an empty `deferred_tasks`, names the real picture sizes, advertises
  only `hangup`, leaves out `instant_connect` on a first request and adds no `keyboard.layout`; the
  offer carries `level-asymmetry-allowed=1`.
- **Tasks 13 and 14:** aspect-fit sizes by the reference's budgets (a size table; inspect provisional
  until G3), `geom::Letterbox` with zero offsets, levels per size, event-driven keyframes; the mapper
  is a uniform scale and a point outside the picture fails.
- **Tasks 17 and 18:** the guard's pending rule and quiet periods replace the 300 ms window; a display
  epoch releases held input and sets the "display changed" sentence.
- **Open questions:** 5 (`QUIET`), 7 (where the connect time goes, now Task 4's stage timings), 8 (Q7)
  and 10 (command name) are resolved and removed; 12 (where the "display changed" sentence goes) is
  new.
