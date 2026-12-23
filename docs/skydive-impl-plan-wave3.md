# Implementation plan, wave 3: every tool, the store, resumption and the product gaps

Status: draft (2026-12-16). Spec: [Windows plan](skydive-windows-plan.md) §2.2 (drawings), §5.1–5.4
(C and W components), §7.1–7.3 (profile, keymap, Spotlight), §8 (catalogue), §10.2 (M4, M5, M7, M8),
[core spec](skydive-core-spec.md) §5.5–5.8, §6.4–6.5, and [CX](wifedive-cx.md) §3–§6. Wave 2:
[wire plan](skydive-impl-plan-wire.md). Its Tasks 1–26 are done. Task 26b (GA4) and Task 27 (test matrix,
branch `wire-task-27`, commit 426b809, not yet merged here) are running, and 28 and 29 are still to do.
This wave continues the numbering at **Task 30**, so the task map's W numbers stay unique.

Wave 3 has four parts:
- It turns the counted-and-dropped drawing effects into a real overlay. That comes first, because OOBE
  step 7 ("Try it") depends on ink.
- It finishes M8 with review, Spotlight, calibration and the catalogue.
- It puts the model's memory on disk (M4), reconnects after a drop (M5) and does both by voice (M7).
- It closes the product gaps that wire Task 27 found, each mapped to its CX row.

| Milestone | Acceptance |
|---|---|
| **M8** every tool | Every row of `catalog/tools.toml` is green at G1 and G2. G3 `game-2048`, `time-sensitive-reaction`, `ink`, `image-inspection`, `active-session-submit` and `tool-catalogue` pass (owner-run). `confirm` is advertised. Ink is visible in the capture and never takes input. |
| **M4** several turns and sessions | G2 and G3 `multi-turn` (2 and 3 turns) and `session-continuation` (history number 82, then 83) pass. The piano works as the second session against a store on disk. |
| **M5** resumption | The probe is recorded as the golden `reconnect` and passes at G2 and G3. A short drop shows "Reconnecting…", not C1. There are never two sessions at once. |
| **M7** by voice | `session-continuation` passes with spoken prompts. A voice session resumes after a short drop (G3, owner-run). |

## Global Constraints

These bind every task. Reviewers check them. The wire plan's constraints are carried over word for
word where they still hold; additions are marked **(wave 3)**.

- **Binding decisions.**
  - Option B: a fixed-step loop with a 5 ms tick (`portos_skydive_core::time::TICK_NS`) on its own
    thread. The core is sans-IO and the driver owns all IO (I15).
  - The droid window is the UI: Talk / End call, awake during a call and asleep after, excluded from
    capture. The model gets the full desktop of the granted display (primary by default).
  - The identity is macOS (`Profile::macos_recorded`, plan §7.1), advertising only what we implement.
    Pictures keep the display's aspect (plan §2.3). The CLI is `portos wifedive` and the plugin is
    `wifedive`; crates keep their `portos-skydive-*` names.
  - **(wave 3)** `confirm` joins `command_extensions` only when Task 35 lands (plan §7.1).
    `instant_connect` is set only on a reconnect (Task 45). Ink is visible in the capture (plan §11 Q2).
    The session UI (droid, border, cursor badge) is excluded from it (I11).
- **Secrets.**
  - Tokens, `authorization`, `chatgpt-account-id`, cookies, SDP ICE credentials, session ids and account
    ids never reach a log line, a trace, an attribute, a panic message or test output (I13).
  - Credentials travel only as `credentials::Secret`.
  - Every task that adds logging, a trace or a file on disk adds a test that scans what it wrote for the
    fake secrets (`FakeCredentials::dummy` values and the fake server's session id).
  - **(wave 3)** The trace (Task 48) and the problem report also carry no typed text, no spoken
    transcript, no screen image and no item ciphertext (CX §6).
  - The store (Task 41) holds item ciphertext opaque and never logs it.
- **New crate (wave 3):** `crates/portos-skydive-overlay`, library `portos_skydive_overlay`.
  - `edition.workspace = true`, `[lints] workspace = true`, and a `clippy.toml` like the other skydive
    crates. The presenter uses the `WindowSurface` trait. Windows uses the existing
    `portos-windows-desktop` Win32 exception for the layered window and GDI text.
  - `scene.rs`, `ink.rs` and `raster.rs` name no Windows type, and an architecture test checks this.
  - No other new crate. No new third-party dependency without the reason in the change description
    (AGENTS.md).
- **Boundaries.**
  - The driver converts between the core's types and the edges' types in one place per edge
    (`src/edge/*.rs`). `session/*` may name both but converts nothing.
  - Coordinates convert only through the input crate's mapper (I14). That includes overlay points,
    which are picture pixels in an epoch, mapped to screen pixels once, in `edge/overlay.rs`.
  - Computer-use policy (the display grant, own-window refusal, opening an app) lives in
    `portos-computer-use`, not in the driver, the overlay or the backends.
  - `portos-jsonrpc` and `portos-domain` stay free of desktop code.
- **Bounded.** Every channel is `std::sync::mpsc::sync_channel` with the capacity in the table below,
  and every send from the loop thread is `try_send`. The loop thread never blocks except in its tick
  sleep (I16).
- **Errors.**
  - Every new error path is a typed JSON-RPC error (`portos_jsonrpc::error_codes`) with `data.type`
    and `data.reason`, mapped in `crates/portos/src/exit.rs` and listed in `docs/reference/errors.md`.
  - A command that may have reached the worker or the desktop, and whose end is unknown, fails with
    `OUTCOME_UNKNOWN`.
  - Reasons reuse the CX codes in [wifedive-cx.md §5](wifedive-cx.md) where one fits:
    `SKYDIVE_CONNECTION_LOST`, `SKYDIVE_STORE_UNREADABLE`, `MICROPHONE_UNAVAILABLE`,
    `DISPLAY_GRANT_REQUIRED` and the rest.
- **Docs in the same change.**
  - User-facing behaviour goes in `docs/guides/cli.md`, and in `docs/guides/agent-avatar.md` for the
    droid.
  - `docs/reference/cli.md` is regenerated (`PORTOS_UPDATE_DOCS=1 cargo test -p portos --test docs`),
    never hand-edited. `config.md`, `errors.md` and `local-api.md` are hand-written, and the docs tests
    fail when they miss a key, reason or method.
  - **(wave 3)** A task that changes user-visible behaviour also updates `docs/wifedive-cx.md`: it
    removes the matching "not built" line from "Changes 2026-12-16".
- **Test matrix (wave 3).** Each task updates the rows it closes in `docs/skydive-test-matrix.md`,
  replacing an `H<n>` hand step with the test that now covers it. It also trims `docs/skydive-hand-tests.md`
  to match. `crates/portos/tests/skydive_matrix.rs` fails on an empty row. Both files arrive with wire
  Task 27, so any task touching them waits for that merge.
- **Goldens (wave 3).**
  - Recorded goldens (now kept outside the repository, `PORTOS_SKYDIVE_GOLDENS`) are never edited.
  - A deviation goes in `expected-deviations.json` with its reason.
  - A new golden (`reconnect`, `tool-catalogue`) is recorded live by the owner and vendored with its
    hash, as M0 did.
- **Size limits.** Plan §6.2 applies: 500 code lines a file, 300 a system module, 60-line functions,
  enforced by `crates/portos/tests/skydive_size.rs`. Split before the limit, not after.
- **Tests.**
  - The layers are plan §10.1. G0 is core replay. G1 is components against `FakeDesktop` / `FakeSink`,
    with the overlay rendered offscreen. G2 is the live worker against `FakeSkydive` (`portos-testkit`).
  - No fixed sleeps (deadline loops only), no shared paths (`TestHome`), no leaked child processes or
    threads (every test joins what it starts).
  - **G3 is owner-run.** It is `#[ignore]` **and** returns early unless `PORTOS_SKYDIVE_LIVE=1` is set.
    Desktop-input tests also need `PORTOS_SKYDIVE_DESKTOP=1`. They print timings, counts and event types
    only.
- **Every task ends green:**
  - `cargo build --workspace`
  - `cargo test --workspace`
  - `cargo clippy --workspace --all-targets --all-features -- -D warnings`
  - `cargo fmt --all -- --check`

  Report the exact commands and results. Commit on the task's branch with a message ending in
  `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Do not push. Never edit `Cargo.lock` by
  hand.

## What wave 3 adds to the worker

### Threads (new or changed)

| Thread (name) | Owns | Blocks on | Start | Stop |
|---|---|---|---|---|
| `skydive-overlay` | the `Scene`, the RGBA buffer, and Task 34's review card and Spotlight box | its queue, a revocation wake, or the next animation frame | 1 (with the other edges) | 2: clears the scene or confirms window destruction before media stops (CX §4.4). After confirmed destruction, the presenter has a 250 ms join budget |
| `skydive-overlay-window` | the native window and its Win32 message queue | its messages or the destruction event | with the overlay | destroys the window on its own thread, including when the desktop watch requests teardown after the presenter misses its deadline |
| `skydive-store` (Task 41) | `DiskStore` (replaces `MemStore`): the files under the store directory, one writer | its 32-slot queue | 1 | 2 (drains, then the last atomic replace) |
| `skydive-trace` (Task 48, only with `trace = true`) | the open trace file | its queue | 1 | 2 (flushes) |
| `skydive-input` (Task 36) | adds the Spotlight state machine (`Spotlight`), next to the executor that feeds it | unchanged | unchanged | unchanged |

### Rings and channels (new)

| Ring | Direction | Capacity | When full |
|---|---|---|---|
| overlay | loop → overlay | 64 | Annotations go to the overlay on the tick they arrive, up to 8 awaiting their answer, and are answered on the next tick without waiting for presentation (core spec §5.4 rule 3). A queue refusal is counted (`overlay_dropped`) and results in `failed` (`OverlayRefused`). Revocation closes admission and fails accepted drawings before the watch requests stop. Task 34 uses a reserved slot for independent clear and hide effects. |
| overlay wake | loop and desktop watch → overlay | 1 | One pending wake is enough. The overlay checks revocation before taking another draw. |
| review showing | overlay → hooks | `Arc<AtomicBool>` | — (latest value) |
| spotlight box | input → overlay | 4 (latest wins) | coalesce to the newest query text |
| trace | loop and pump → trace | 1,024 | drop the line and count it (`trace_dropped`); never block |
| reconnect | main → session | 1 | a second drop while one reconnect is pending is ignored |

### Effects to IO (changes from the wire plan's table)

| Core output | Wave 3 driver action | Back into the core |
|---|---|---|
| `Effect::Execute { id, cmd, epoch }` for ink or angle | `edge/overlay.rs`: copies the command from the phase C `ArenaRead` and queues it. The overlay thread maps picture pixels to screen pixels at the command's epoch (I14) and presents it. | `OverlayRefused` when the hand-off fails; `OverlayReport` (measured only) when presented |
| `Effect::Execute { id, cmd, epoch }` for annotations clear | the overlay clears every pen, the `bg` highlighter and the angle pointer (plan W13) | as for ink |
| `Effect::ShowReview{at, action, until}` / `HideReview` | the review card: "About to: …" (the `action` text from the arena), a countdown to `until`, a mark at `at` if any; it sets the "review showing" flag | — |
| Tab down while the card shows | hooks edge (Task 35) | `InputKind::ReviewContinue`, not `Physical` (core spec §6.4) |
| `Effect::UiState(..)` | adds the attributes `thinking` (Task 49), `microphone` and `refused` (Task 50), and `callState: reconnecting` (Task 45) | — |
| `Effect::StorePut` / `Snapshot` | the disk store; the snapshot and history come from what is on disk (Tasks 41, 42) | unchanged |

## Tasks

### Task map

```mermaid
graph TD
  classDef done fill:#2e7d32,color:#fff,stroke:#1b5e20
  classDef run fill:#f9a825,color:#000,stroke:#f57f17
  classDef ready fill:#1565c0,color:#fff,stroke:#0d47a1
  classDef todo fill:#eceff1,color:#000,stroke:#90a4ae
  classDef gate fill:#6a1b9a,color:#fff,stroke:#4a148c
  classDef deferred fill:#fff,color:#777,stroke:#bbb,stroke-dasharray:4 3

  subgraph M8 [M8 every tool]
    T30[30 overlay scene graph, ink groups]:::done --> T31[31 overlay window on the call's display]:::done
    T31 --> T34[34 ink, clear, review card, hover close per ink group]:::done
    T34 --> T35[35 review: Tab, confirm]:::done
    T34 --> T36[36 Spotlight box]:::done
    T32[32 decode strictness]:::done --> T39[39 tool catalogue]:::done
    T33[33 border and cursor badge]:::deferred
    T37[37 call shortcut, default Ctrl+Alt+W, off by default]:::done
    T38[38 inspect and scroll calibration]:::done
    T35 --> G8{{40 M8 gate: ready}}:::ready
    T36 --> G8
    T37 --> G8
    T38 --> G8
    T39 --> G8
  end

  subgraph M4M5M7 [M4, M5, M7 sessions]
    T41[41 store on disk]:::done --> T42[42 snapshot and history from store]:::done
    T42 --> HIST[HIST continued calls: history reply fixed, owner retest]:::done
    HIST --> FORGET[FORGET forget history, expiry, task cleanup: implementing]:::run
    T42 --> G4{{43 turns; M4 gate: ready}}:::ready
    T42 --> T44[44 M5 probe, owner runs]:::todo
    G4 --> G5{{45 reconnect; M5 gate}}:::gate
    T44 --> G5
    G5 --> G7{{47 voice continuation; M7 gate}}:::gate
    T46[46 computer sleep ends the call]:::done
  end

  subgraph Product [Product gaps]
    T48[48 Report a problem: bundle and send]:::ready
    REC[REC record calls: screen, mic, wire]:::done --> T48b[48b recordings replay as goldens]:::done
    REC --> INSP[INSPECT inspect only a still the server received]:::done
    T49[49 Thinking state]:::done --> T50[50 C4 head shake, C8 mic card]:::done
    T34 --> T51[51 first-run setup]:::done
    T41 --> T52[52 Tasks and notes view]:::done
    T41 --> T53[53 Delete my data; no Sign out]:::done
    SET[SET settings: Skydive or GPT Live first, record toggle]:::done
    USAGE[USAGE plan usage window and CLI: fix 1 in review]:::run
  end

  subgraph Live [From the owner's live calls]
    INST[INSTALL bundled plugin, single dev MSI]:::done
    DEV[DEV one-command dev launch]:::done
    LOGS[LOGS daemon log on disk, call history]:::done
    STAB[STAB client overloaded, encoder stalls]:::done
    LAT[LAT per-stage latency in status]:::done --> ELAT[E2E-LAT request to visible response, per turn]:::done
    DIRECT[DIRECT direct GPT-Live calls isolated]:::done --> CODEXHOME[CODEXHOME droid uses the user's Codex home]:::ready
    FLAKE[FLAKE deterministic flaky tests]:::done --> FLAKE2[FLAKE-2]:::ready
    W26B[26b GA4 install analytics, on by default]:::done
    FONT[Manrope text1, silent browser tests]:::done
  end
```

Status as of 2026-12-17: green done · yellow running · blue ready for the next build slot · grey waiting · purple milestone gate · dashed deferred.


The priority order for one implementer is the user's order:
1. the overlay and ink (30, 31, 34);
2. review, inspect and Spotlight (32, 35, 36, 38, 39, 40);
3. the store, resumption and voice (41–47);
4. the product gaps (33, 37, 48–53).

The groups say what can run at the same time on disjoint files. A task can start once everything in
its "Depends on" has merged.

| # | Task | Group | Depends on |
|---|---|---|---|
| 30 | Overlay crate: scene graph and pure renderer | A | — |
| 31 | Overlay window: layered, click-through, captured | B | 30 |
| 32 | Core decode strictness (plan §8.5, M8 rows) | A | — |
| 33 | Border and cursor badge, excluded from capture | A | — |
| 34 | Overlay edge: ink, clear, review card, end-of-call clear | C | 31 |
| 35 | Review: Tab → `ReviewContinue`, `confirm` advertised | D | 34 |
| 36 | Spotlight query mode (W19), box on the overlay | D | 34 |
| 37 | Configurable call shortcut | B | — |
| 38 | Inspect and scroll calibration (owner-run G3) | A | — |
| 39 | Tool catalogue, fixtures and `catalog_is_covered` | B | 32 |
| 40 | **M8 gate** | E | 34–39 |
| 41 | W14 store on disk | A | — |
| 42 | Snapshot and history from the store; history continuity | B | 41 |
| 43 | Turns within a session; **M4 gate** | C | 42 |
| 44 | M5 probe (owner-run), golden `reconnect` | C | 42 |
| 45 | Reconnect after a drop; **M5 gate** | D | 43, 44 |
| 46 | Sleep and resume | A | — |
| 47 | Voice continuation and resumption; **M7 gate** | E | 45 |
| 48 | Trace writer (W16) and Report a problem | A | — |
| 49 | Thinking state (CX §4.2) | A | — |
| 50 | C4 head shake and C8 microphone card | B | 49 |
| 51 | OOBE steps 3, 5 and 7 | D | 34, wire Task 27 merged |
| 52 | Tasks and notes view | B | 41 |
| 53 | Delete my data and Sign out | C | 41, 48, wire Task 26b |

Groups:
- **A:** 30, 32, 33, 38, 41, 46, 48, 49 can start together. Their files are disjoint: the new overlay
  crate, the core decoders, the agent's border module, live tests, `edge/store*`, `os.rs` and
  `edge/desktop.rs`, the new `trace.rs`, and the core's `UiState`.
- **B:** 31, 37, 39, 42, 50, 52, 53 run after their one A task. 50 and 52 both touch `worker.rs` and
  `lib.rs`: run them one after the other, or rebase.
- **C:** 34, 43, 44.
- **D:** 35, 36, 45, 51. 35 and 36 touch different overlay modules and different input files; they
  share only the overlay edge's message enum. 36 adds one variant.
- **E:** 40, 47.

---

## Task 30: Overlay crate: scene graph and pure renderer (group A)

**Goal:** a retained scene of everything the model has drawn, and a pure function from scene to RGBA,
snapshot-tested. No window yet.

**Depends on:** —

**Files:**
- `crates/portos-skydive-overlay/{Cargo.toml, clippy.toml, src/lib.rs, src/scene.rs, src/ink.rs,
  src/raster.rs, src/text.rs}`
- `tests/render.rs`, `tests/snapshots/*.png`
- the workspace `Cargo.toml` (member)
- `crates/portos-skydive-core/tests/architecture.rs`: the new crate's pure modules name no Windows type

**Do:**
- **Model the plan §2.2 ink family:**
  - `text1`;
  - `bg` with its gestures on / off / move / down / lift (a translucent highlighter under the pens);
  - `pen` and `pen2`–`pen7`, each with its own state (colour, size, last point);
  - `selection` (outline / copy / cut / paste on a drawn region only, never app content);
  - `eraser` / `erase`;
  - `computer.angle` (a pointer at a point and angle);
  - `annotations.clear`.
- **Points:**
  - Points are picture pixels in the command's epoch, already mapped to overlay pixels by the caller
    (Task 34).
  - `+` / `-` points are relative to the pen's last point.
  - `@speed` turns a stroke into a timed animation. `Scene::advance(now)` reveals segments, and
    `Scene::next_due()` says when to render next.
  - Colours are named or hex (the core's `Ink.color` strings). Sizes come from `Ink.size`, and the
    default `text1` size is 11.9 (the profile `context` line).
- **Render:** `render(&Scene, &mut Rgba)`.
  - Strokes are polylines with round caps, using an in-house coverage rasteriser (anti-aliased, premultiplied
    alpha) in `raster.rs`.
  - Text is a `Glyphs` trait. Tests use a built-in 5×7 bitmap face. The window draws `text1` in
    Manrope SemiBold through `ab_glyph` (owner ruling 2026-12-17: plain black text by default, no
    outline, the brand face; this replaced Task 31's GDI Segoe UI text).
- `Scene` is bounded: at most 4,096 strokes and 262,144 points. Past that, the oldest stroke is dropped
  and counted. `annotations.clear` empties it.
- Every command that cannot be drawn (an unknown pen, a bad colour) was already refused by the decoder
  (Task 32). The scene treats any that slip through as a no-op and counts them; it never panics.

**Tests:** G1.
- Snapshot PNGs, via `png` already in the lock: one pen stroke, `pen2` beside `pen` keeping separate
  colours, `bg` under a pen, `selection` copy / paste, eraser, `text1`, an angle pointer, and
  `annotations.clear` leaving a fully transparent buffer.
- `@speed` reveals half the stroke at half the time (a virtual clock).
- Relative points accumulate.
- A property test: render never panics and never writes outside the buffer for any scene the
  decoder accepts.
- Scenes built from the ink commands in goldens `ink` (`audio-replay-141`, `live-voice-107`),
  `full-tool-calls` (angle, `annotations.clear`) and `model-tools` (`pen2`, `selection`, `bg`) render
  without a dropped command.

**Acceptance:** four commands green; the snapshots are reviewed by eye once and committed.

**Invariant:** I11 (the renderer has no input path). Points arrive mapped, so I14 holds.

## Task 31: Overlay window: layered, click-through, captured (group B)

**Goal:** a window that shows the scene over the granted display and can never take input or focus.

**Depends on:** 30

**Files:**
- `crates/portos-skydive-overlay/src/window.rs` and the Win32 wrappers in `crates/portos-windows-desktop/src/layered.rs`
- `tests/window.rs` (Windows only)

**Do:**
- **Create the window:**
  - Extended styles: `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE |
    WS_EX_TOOLWINDOW`.
  - Size: the granted monitor's rectangle.
  - Display: `UpdateLayeredWindow` with the premultiplied buffer from Task 30.
  - `SetWindowDisplayAffinity(WDA_NONE)` explicitly, so ink stays **in** the capture (plan §11 Q2;
    the one-line switch to `WDA_EXCLUDEFROMCAPTURE` is a named const).
- Its own message loop runs on the overlay thread. The window is never activated or shown in the
  taskbar or Alt+Tab.
- `Glyphs` for real text through GDI (`CreateFontW`, `DrawTextW` into a DIB section), behind the
  same trait.
- Return its `HWND` so the worker can list it as its own window for the grant (Open question 6).
- On a display epoch change (resolution, scale or layout), the overlay hides and clears the old
  scene. It moves and resizes once a transform for the granted monitor is available (I4).
- On grant revocation, the desktop watch signals the overlay outside the draw queue and waits up to
  250 ms for the window to hide and close. Pending draws are rejected. If the presenter stalls,
  independent window destruction allows cleanup to proceed after the bounded presenter join.
  If Windows cannot confirm destruction, the worker exits with status 86. The supervisor
  reports `SKYDIVE_OVERLAY_TEARDOWN_FAILED` for that worker generation.

**Tests:**
- G1, Windows desktop test (`PORTOS_SKYDIVE_LIVE=1` and `PORTOS_SKYDIVE_DESKTOP=1`):
  - **Hit test:** with the window shown over the whole monitor, `os::window_at` (the grant's
    `WindowFromPoint`) at its centre returns the window **under** the overlay, not the overlay. That
    proves a click-through overlay never turns a point into `OWN_WINDOW` (plan §9.2).
  - The foreground window is unchanged after show / update / hide.
  - A Windows Graphics Capture frame (via `portos-skydive-media`'s capture) contains a drawn red
    stroke.
- G1 offline: style flags are asserted through a `WindowSpec` value before creation (no desktop
  needed).
- Offline teardown tests gate a fake upload until capture stops and final call status is available.
  A fake that cannot confirm destruction exercises the emergency exit. A child process using the
  same status exercises the host's typed translation.

**Acceptance:** four commands green; the desktop test passes on the owner's machine.

**Invariant:** I11: the overlay takes no input and no focus, and it is visible in the capture.

The controller requires an honest ink result in Task 31. The worker starts the annotation lane
here, routes ink, angle and clear through it, and waits for the window's presentation result. The
later Task 34 adds review, hover close and its other overlay effects. The capacity stays 64. An
annotation that cannot be queued or presented receives a failed result. The loop copies raw payload
bytes into preallocated slots, and the overlay thread decodes them.

## Task 32: Core decode strictness, M8 rows (group A)

**Goal:** the decoder refuses what the reference refuses (plan §8.5, "M8 core decode strictness"), so
the overlay, review and Spotlight never see a malformed command.

**Depends on:** —

**Files:**
- `crates/portos-skydive-core/src/wire/decode/{commands.rs, events.rs, ink.rs (new, split out)}`
- `src/wire/codec.rs`
- `tests/wire_goldens.rs`, `tests/commands.rs`, `tests/spec_tables.rs`

**Do (each row of plan §8.5):**
- Required fields per command are enforced.
- The hotkey allow-list is the profile's `symbolic_hotkeys` plus `spotlight` and the keymap's names.
- `confirm`: `0 < ms ≤ 10000`, `at` within 0..32768, and the text has no CR or LF.
- `task_id > 0` (today it is `as_u64` unchecked).
- Ink `tool` and `gesture` are enums, and `@speed` must be finite and positive.
- Previews are validated.
- Required event fields are checked, plus the `session.created` checks.
- The codec rejects NaN and Infinity.
- The outbound cap is 65,536.

Each refusal is `failed/invalid_command` for a command, or a protocol close for an event, exactly as
the spec rows say.

**Tests:** G0.
- One case per refusal in `tests/commands.rs`.
- Every golden still passes in `tests/goldens.rs`. That covers all scenarios, especially
  `failure-modes`, `model-tools` and `full-tool-calls`. No new entry in `expected-deviations.json`.

**Acceptance:** every §8.5 decode row names its test in `spec_tables.rs`.

**Invariant:** core purity (architecture tests).

## Task 33: Border and cursor badge, excluded from capture (group A)

**Goal:** the user always sees which display the model controls, and when it is working (CX §4.2 and
§4.3; plan W20; hand row H10, border and badge part).

**Depends on:** —

**Files:**
- `crates/portos-agent/src/wifedive/{border.rs (new), view.rs}`
- `src/bin/avatar.rs` (start / stop only)
- `docs/guides/agent-avatar.md`

**Do:**
- The avatar process owns two native windows, both `WS_EX_LAYERED | WS_EX_TRANSPARENT |
  WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST` with `WDA_EXCLUDEFROMCAPTURE` (Open question 5):
  - a **border** frame around the granted monitor (its rectangle from the worker's `get-displays` and
    the `display` setting);
  - a small **cursor badge** that follows `GetCursorPos` at 30 Hz while a call is live.
- They are driven by the call attributes the droid already watches:
  - **Listening:** the border is shown.
  - **Working** (`busy`): the border is brighter and the badge is shown.
  - **Paused:** the border dims.
  - **Ended:** both are hidden (CX §4.4).
- Both windows' handles join `own_windows` in `start-call`. Their pixels never reach the model, and
  the grant refuses them anyway.

**Tests:**
- G1: a view-model test maps each `Phase` to border and badge state.
- Windows desktop test (`PORTOS_SKYDIVE_DESKTOP=1`): a WGC frame of the monitor does not contain the
  border colour, and `WindowFromPoint` on the border's edge returns the window under it.

**Acceptance:** four commands green; H10 (border and badge part) becomes a test row in the matrix.

**Invariant:** I11 (session UI never in the capture, never takes input).

## Task 34: Overlay edge: ink, clear, review card, end-of-call clear (group C)

**Goal:** replace the `Discard` overlay sink with the real overlay. Ink, angle and clear are drawn, the
review card and its countdown show, and every ending removes them.

**Depends on:** 31

**Files:**
- `crates/portos-skydive-session/src/edge/{overlay.rs (new), mod.rs}`
- `src/run_loop/{route.rs, stats.rs}`
- `src/session.rs` (start / stop order)
- `src/deps.rs` (`OverlayStart` trait, with a fake)
- `crates/portos-skydive-overlay/src/review.rs` (card layout)
- `tests/overlay.rs` (new, G2)
- `docs/guides/cli.md`

**Do:**
- **The sink:** `OverlaySink` takes `Effect::Draw / ClearAnnotations / ShowReview / HideReview`.
  - For `Draw`, it reads the command's points and text from the arena and maps them, using the
    mapper at the command's epoch, from picture pixels to overlay pixels (I14).
  - A point outside the picture is dropped and counted; the core already answered.
  - It sends an `OverlayMsg` to `skydive-overlay` with `try_send`. A clear or hide goes through the
    reserved slot.
- **The review card** (CX §4.3) is part of the overlay, so it is in the capture (Open question 2):
  - "About to: <action>", "Press Tab to go ahead now", and a countdown bar to `until`;
  - a mark at `at` when present;
  - the "review showing" flag set while it shows.
- **Endings:** every ending clears the scene and hides the card before the media stops. That covers
  `hangup`, `end-call`, lock, connection lost and a server close (CX §4.4; plan §8.5 "hangup cleanup").
- `deps.rs` gives a `FakeOverlay` that records messages, used by every existing G2 test.
- **Note (code vs plan):** the profile has advertised `drawing.supported = ["ink","annotations.clear"]`
  since M3, while the effects were dropped. That breaks "advertise only what we implement"
  (plan §7.1). This task ends the gap. No change to the profile is needed.

**Tests:**
- G2 against `FakeSkydive`: replay the `ink` golden's batches. The `FakeOverlay` gets one `Draw` per
  ink command, in order, with mapped points. `annotations.clear` from `full-tool-calls` empties the
  scene. A call ended mid-stroke sends `Clear` before the transport closes.
- A full overlay ring drops `Draw`, counted, but never `Clear`.
- G1: an offscreen render of the `ink` replay matches a snapshot.

**Acceptance:** `Lane::Overlay` no longer counts drops in a normal run; four commands green.

**Invariant:** I11, I14, I16 (`try_send` only).

## Task 35: Review: Tab → `ReviewContinue`, `confirm` advertised (group D)

**Goal:** `confirm` works end to end with the real outcome (`review: continued | elapsed`, or
`review_cancelled`), and the server is told the client supports it.

**Depends on:** 34

**Files:**
- `crates/portos-skydive-session/src/edge/hooks.rs`
- `crates/portos-skydive-input/src/monitor.rs` (report the virtual key with key-down)
- `crates/portos-skydive-transport/src/profile.rs` (`command_extensions = ["confirm","hangup"]`)
- `crates/portos-skydive-session/tests/review.rs` (new)
- `docs/guides/cli.md`

**Do:**
- While the "review showing" flag is set, the hooks edge turns a physical Tab key-down (no modifiers)
  into `InputKind::ReviewContinue`. The guard does not count it as user input (core spec §6.4: "the
  worker's hook thread decides this").
- Tab is not swallowed: Windows still delivers it to the foreground app, since W12 never swallows
  (Open question 3).
- Any other key, a click or a mouse move stays `Physical`, so the guard interrupts the batch as it
  does now (CX §4.3: "any other key or a mouse move interrupts").
- Add `confirm` to `command_extensions`. Update `profile.rs`'s tests: the Windows body now equals the
  recording's `["confirm","hangup"]`.
- `confirm` never produces input (I12). The executor never sees it, and a test asserts the
  `SinkLog` is empty across a review.

**Tests:**
- G0: `model-tools`' `confirm` cases pass with `continued` (a scripted `ReviewContinue`) and with
  `elapsed`.
- G2 with `FakePhysical`:
  - Tab during the card gives `review: continued`, and no NACK.
  - A mouse move during the card interrupts and NACKs.
  - Letting it run gives `elapsed` within one tick of the deadline.
  - `confirm.cancel` gives `review_cancelled`, and the card hides.
- The request-body test shows `confirm` advertised.

**Acceptance:** four commands green; the matrix rows for C8 review close.

**Invariant:** I12, I10 (other input still interrupts).

## Task 36: Spotlight query mode (W19), box on the overlay (group D)

**Goal:** `hotkey spotlight`, then `text "…"`, then `press enter` brings the app forward without Windows
Search (plan §7.3, core spec §6.5). Today `spotlight` fails with `execution_failed`
(`Failure::NotForExecutor`).

**Depends on:** 34

**Files:**
- `crates/portos-skydive-input/src/{spotlight.rs (new), executor/mod.rs, edge.rs}`
- `crates/portos-skydive-session/src/edge/{spotlight.rs (new: window matching and the call into the engine),
  overlay.rs (box message)}`
- `crates/portos-skydive/src/os.rs` (`EnumWindows`, `SetForegroundWindow` via `AllowSetForegroundWindow`)
- `crates/portos-skydive-overlay/src/spotlight_box.rs`
- `crates/portos-computer-use/src/lib.rs` (only if the `open` operation needs a name-resolving entry
  point; policy stays there)
- `tests/spotlight.rs`

**Do:**
- **The state machine:** `Spotlight` is an explicit `Idle | Query{text, since}` machine on the input
  thread.
  - `Translation::Spotlight` enters Query and the result is `succeeded`.
  - While in Query, `text`, printable `press` and `backspace` edit the query, and no key reaches
    `SendInput`.
  - Each change sends the box text to the overlay (in the capture).
- **`press enter` resolves the query:**
  - First choice: an open top-level window on the granted display whose process name or title matches.
    Matching is case-insensitive: prefix first, then substring, with the most recently used winning a
    tie (Open question 17). That window is restored and focused, through `DisplayGrant::check` (an
    elevated or own window is refused, and the refusal is logged).
  - Otherwise: the computer-use engine's `open` with the query as the app name.
  - Enter succeeds only on verified focus or successful launch. Otherwise show "No results" for 1 s,
    return `failed` with `execution_failed` and retain the RPC type and reason locally.
- **Query ends without acting** on `escape`, any pointer command, any other hotkey, a new batch not
  starting with `text`/`press`, real input (the `InputEpoch` bump), or 10 s idle. All of these are
  named consts.

**Tests:**
- G1:
  - catalogue fixtures for each transition (step 1 to 5 of plan §7.3);
  - real input during Query ends it, and nothing is sent;
  - the `SinkLog` is empty for the whole query;
  - matching ranks prefix over substring and MRU on a tie, using a fake window list.
- G0: the `spotlight` batch in `model-tools` passes, `succeeded` in order.
- Windows desktop test (owner-run): with Notepad open on the granted display, `spotlight` `notepad`
  `enter` focuses it.

**Acceptance:** four commands green; the `spotlight` catalogue row is green at G1 and G2.

**Invariant:** policy in `portos-computer-use` (opening an app, the grant), I10, I11 (the box is
overlay pixels only).

## Task 37: Configurable call shortcut (group B)

**Goal:** CX §4.1. The configurable shortcut presses Talk, or End call during a call.
It starts off, with Ctrl+Alt+W offered in Droid Settings. H8.

**Depends on:** The avatar's existing Talk and End call actions.

**Files:**
- `crates/portos-agent/src/{hotkey.rs (new), bin/avatar.rs, wifedive/view.rs}`
- `crates/portos-tray/assets/settings-wifedive.js`, `crates/portos-tray/src/wifedive_settings.rs`
- `docs/reference/config.md` (`hotkey`, chord string, `"off"`), `docs/guides/agent-avatar.md`

**Do:**
- Use `RegisterHotKey` with the configured chord and `MOD_NOREPEAT` on the avatar's message loop.
- Show the saved shortcut separately from pending or failed activation. A preflight conflict
  leaves the settings unsaved. Show another program holds the chord only for the Windows
  registration conflict code.
- `WM_HOTKEY` maps to the same action as the button for the current phase.
- The low-level hook sees the chord before Windows delivers `WM_HOTKEY`. Pause injection while it
  can still complete the registered shortcut. Unrelated keys and abandoned modifiers count as
  physical input. Seed the new call with any remaining keys of the confirmed start press.

**Tests:**
- G1: the phase-to-action map.
- The settings round-trip through the local API (wire Task 27 style).
- A hooks-edge test: the hotkey chord does not NACK.
- Owner-run desktop test: the hotkey starts and ends a call against `FakeSkydive`.

**Acceptance:** H8 becomes a test row.

**Invariant:** I10 is not weakened for any other chord.

## Task 38: Inspect and scroll calibration, owner-run G3 (group A)

**Goal:** settle the provisional inspect constants (plan §2.3: the 0.78 × points floor, the 2,048-block
budget, wire Open question 14 on the H.264 level) and `wheel_per_px` (`executor/maps.rs`, 1.0 "until
G3").

**Depends on:** —

**Files:**
- `crates/portos-skydive/tests/g3/{inspect.rs (new), golden_live.rs}`
- `crates/portos-skydive-media/src/geom.rs` (constants only, with their source)
- `crates/portos-skydive-input/src/executor/maps.rs`
- `docs/skydive-windows-plan.md` §2.3 (mark the constants decided)

**Do:**
- **Inspect:** run `image-inspection` (`highres-143`) live at 100 %, 150 % and 200 % on a 1080p and a
  4K display. Record whether an inspect still above level 3.1 is accepted. If it is not, lower
  `INSPECT_BUDGET` so stills stay at 3.2 (wire Open question 14's fallback).
- **Scroll:** on the scroll page, compare the first intended scroll with the page's measured target
  displacement and the wheel units actually sent. Require Section 4 to be reached with wheel input.
  Use the dated owner results to set `wheel_per_px`. The `game-2048` recording stays in G0.
- Both are owner-run. The task's code change is the constants and the live tests that measure them.

**Tests:**
- G3, owner-run: `image-inspection` scored by `golden_live.rs` (renumber rules), 3 runs; the scroll
  probe prints pixels per wheel unit.
- G0: `image-inspection` and `game-2048` still pass after the constant change.

**Acceptance:** the constants carry a doc comment with the run date and result; Open question 15 is
answered.

**Invariant:** none new.

## Task 39: Tool catalogue, fixtures and `catalog_is_covered` (group B)

**Goal:** plan §8.1–8.4. One catalogue, one fixture per case, and a test that fails on any gap.

**Depends on:** 32. Rows for ink, `confirm` and `spotlight` turn green as 34–36 land.

**Files:**
- `crates/portos-skydive-core/catalog/tools.toml` (new)
- `crates/portos-skydive-core/tests/tools/<tool-id>/<case>.json` (new)
- `tests/catalog.rs` (new: G0 runner and `catalog_is_covered`)
- `crates/portos-skydive-session/tests/catalog_g2.rs` (new: the same fixtures over `FakeSkydive`)
- `crates/portos-skydive-input/tests/catalog_g1.rs` (new: `FakeSink` and the offscreen overlay)
- `docs/skydive-test-matrix.md`

**Do:**
- **The catalogue:** list every `CommandKind`, ink `Tool`, keymap row, hotkey and client event, with
  its variants, statuses and required layers.
- **The coverage test** fails on:
  - a code variant missing from the catalogue, or a catalogue row missing from the code;
  - a required status × layer with no fixture;
  - a fixture naming an unknown tool.
- A row may be `pending = "Task NN"` only while that task is open. The M8 gate (Task 40) asserts no
  pending row is left.
- The test prints the matrix.

**Tests:** G0 / G1 / G2 per fixture, from the same files.

**Acceptance:** four commands green; the printed matrix has no gap other than named pending rows.

**Invariant:** the catalogue matches the code exactly (plan §8.1).

## Task 40: M8 gate (group E)

**Goal:** plan §10.2 M8 "done when".

**Depends on:** 34, 35, 36, 37, 38, 39

**Files:**
- `crates/portos-skydive/tests/g3/{tool_catalogue.rs (new), golden_live.rs}`
- `tool-catalogue/` in the private goldens (new)
- `docs/skydive-task-map.md`

**Do:**
- Remove every `pending` row.
- Record the `tool-catalogue` scenario live: one typed prompt per catalogue family, plus the hangup
  probe (plan §8.5). Vendor it with its hash.
- Run the six G3 scenarios.

**Tests:**
- G1 and G2: every catalogue row.
- G3, owner-run: `game-2048`, `time-sensitive-reaction`, `ink`, `image-inspection`,
  `active-session-submit` and `tool-catalogue`, 3 runs each, scored by `golden_live.rs`.

**Acceptance:** all green; M8 marked done in the task map. Then cut a private build (see the release
line).

## Task 41: W14 store on disk (group A)

**Goal:** the model's tasks, files and items survive the call (plan W14, core spec §5.7; plan §8.5 "M4
store").

**Depends on:** —

**Files:**
- `crates/portos-skydive-session/src/edge/store/{mod.rs, mem.rs (today's MemStore, kept for tests),
  disk.rs (new), format.rs (new)}`
- `src/deps.rs` (the store directory)
- `src/config.rs` (`store_cap_bytes` if it is made a key)
- `tests/store.rs` (new)
- `docs/reference/config.md`, `docs/reference/errors.md`, `docs/guides/cli.md`

**Do:**
- **Location:** `DiskStore` lives under the store directory (Open question 8).
  - The default is the plugin's private data directory under the portos home, as plan W14 says.
    Everything wifedive keeps is in one place that Delete my data can remove (Task 53).
  - One writer (the store thread).
  - After each acknowledged `memory.update`: write `state.json.tmp`, flush, then `MoveFileEx`
    (`MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH`). `memory.updated` goes out only after the
    replace succeeds (I6).
- **What it keeps:** `referenced_item_ids`, `origin_event_id`, task `source: spoken_summary`, and
  same-id file revisions (plan §8.5). Item ciphertext is opaque bytes. The 8 MiB cap stays.
- **Read at session start:**
  - An unreadable or corrupt file is renamed `state.json.unreadable-<n>`, and the call starts fresh.
    The droid shows C11 **Your saved tasks couldn't be read** (`SKYDIVE_STORE_UNREADABLE`), and the
    call goes on (CX C11, original wording).
  - A write failure during a call keeps today's behaviour: `StoreFailed` closes the call with the
    "couldn't be saved" wording (Open question 11).
- **Format:** versioned JSON (`version: 1`), because the snapshot is JSON anyway. History items are
  kept in their wire form.

**Tests:**
- G1:
  - round-trip of every §8.5 store field;
  - a crash between write and replace (an injected fault) leaves the last good file;
  - an unreadable file gives `SKYDIVE_STORE_UNREADABLE` and is kept;
  - the cap refuses with `StoreFailed`;
  - a leak scan of the file for the fake secrets.
- G2: `memory.updated` is never sent before the replace (an injected slow disk).

**Acceptance:** four commands green; the CX "Changes" note on C11 is updated.

**Invariant:** I6, I13, single writer.

## Task 42: Snapshot and history from the store; history continuity (group B)

**Goal:** each call starts from what is on disk: the snapshot, the revision and the history id and
number. `memory.history` is served from the store (plan §5.3 memory/history; M4 build list).

**Depends on:** 41

**Files:**
- `crates/portos-skydive/src/deps.rs` (`init` from the store, not `first_run_init(FIRST_HISTORY)`)
- `crates/portos-skydive-transport/src/profile.rs` (`continuation_init(store view)`; `deferred_tasks`
  still omitted when empty)
- `crates/portos-skydive-session/src/edge/store/history.rs`
- `crates/portos-skydive-core/src/systems/{lifecycle.rs, history.rs}`
- `crates/portos-testkit/src/skydive.rs` (`FakeSkydive` keeps state across two sessions)
- `tests/continuation.rs`

**Do:**
- **The snapshot:** `state_snapshot` is built from the store: `revision`, `next_task_id`,
  `last_update_id`, `tasks`, `files` and `deferred_files`, with `deferred_tasks` omitted when empty.
- **History:**
  - `history.id` persists in the store (Open question 9), and `history.number` is the last one plus 1.
    `remaining_items` is the count of stored items.
  - `SessionExpect{revision, history_number}` is checked against `session.created` as now.
  - The core serves the legacy JSON `memory.history.page` when `stream` is absent, and refuses a
    `page_index` past the count (plan §8.5).
- A first run, with no store yet, keeps today's `first_run_init`.

**Tests:**
- G0: `session-continuation` (`text-sequence-session1`, then `-session2`, history 82 then 83) passes,
  with its known "no ack chain" deviation unchanged.
- G2: two calls against one `TestHome`. The second request's snapshot equals the first call's final
  state, and its number is +1.
- A legacy page request is answered with JSON.
- A `page_index` past the count is refused.

**Acceptance:** four commands green.

**Invariant:** I6, I4 (revision checked against `session.created`).

## Task 43: Turns within a session; M4 gate (group C)

**Goal:** plan §10.2 M4 "done when".

**Depends on:** 42

**Files:**
- `crates/portos-skydive/tests/{multi_turn.rs (new), g3/golden_live.rs}`
- `docs/skydive-task-map.md`
- `crates/portos-skydive-core/src/systems/memory.rs`, only if the probe below finds a gap

**Do:**
- Drive 2 and 3 typed turns in one call against `FakeSkydive`.
- Probe chunked memory updates (core spec §10 O-S2 and O-S9) with the largest update in `multi-turn`.
- Run the piano as the second session of a store.

**Tests:**
- G0 and G2: `multi-turn` (`real-server-2turn-140`, `3turn-142`) and `session-continuation`.
- G3, owner-run: `multi-turn`, `session-continuation`, and `piano` as a second session, scored by
  `golden_live.rs`.

**Acceptance:** M4 done; O-S2 and O-S9 answered in the core spec.

## Task 44: M5 probe, owner-run; golden `reconnect` (group C)

**Goal:** record what the server does on an app-level reconnect before building it (plan M5 note: "M5 is
unrecorded on our side").

**Depends on:** 42 (the probe needs a persisted history id and snapshot)

**Files:**
- `crates/portos-skydive/tests/g3/reconnect_probe.rs` (new)
- `reconnect/` in the private goldens (new)

**Do:**
- **Probe 1, resume:**
  1. Open a call and make one turn.
  2. Kill the link (drop the str0m socket).
  3. Wait 4 s.
  4. Send a new request with the stored snapshot, a fresh revision and `history.resume = true` (same
     id and number).

  Record whether `session.created` accepts it and what history it asks for.
- **Probe 2, reservation reuse:** repeat with `transport.instant_connect = true` while a cached answer
  is valid, measuring the data channel against a 5 s budget.
- Vendor the trace as the golden `reconnect`, scrubbed with the `tests/g3/live.rs` id scrubber.

**Tests:** G3, owner-run only. The vendored golden must then pass at G0.

**Acceptance:** the golden is vendored; Open question 10 is answered (resume, or continuation).

## Task 45: Reconnect after a drop; M5 gate (group D)

**Goal:** a short drop shows "Reconnecting…" and the call continues, not C1 (plan M5).

**Depends on:** 43, 44

**Files:**
- `crates/portos-skydive/src/{worker.rs (Slot::Reconnecting), session.rs, session/handle.rs, deps.rs}`
- `crates/portos-skydive-transport/src/profile.rs` (`resume_init`, `instant_connect` reuse)
- `crates/portos-skydive-core/src/systems/lifecycle.rs` (expect a resumed history)
- `crates/portos-agent/src/wifedive/{view.rs, cards.rs}` (a Reconnecting phase)
- `docs/guides/cli.md`, `docs/wifedive-cx.md` (C1 and the "Changes" note)

**Do:**
- **Which drops reconnect:** `SKYDIVE_CONNECTION_LOST` while the call was open and the user did not end
  it. These never reconnect: a server close (C3), `protocol_error` (C2), lock or sleep, or the user's
  End call.
- **Steps:**
  1. Release held input (I9).
  2. Clear the overlay.
  3. Set `callState: reconnecting`.
  4. Wait the backoff, about 4 s (a named const).
  5. Start one new session.
- **The new session:**
  - It uses the store's snapshot and a fresh revision.
  - It sets `history.resume = true` with the same id and number, or a continuation (number +1) if Task
    44 says the server does not resume.
  - It sets `instant_connect = true` and skips the POST while the cached answer is valid, with a 5 s
    data channel budget.
- The old session is fully closed (`Schedule::is_closed`) before the new one starts. There are never
  two at once.
- One attempt, then C1 with today's wording (Open question 10).

**Tests:**
- G2: `FakeSkydive` drops the link mid-call.
  - One new request arrives after the backoff, with `resume=true` and the same history id.
  - The attribute sequence is `live → reconnecting → live`.
  - Held keys are released before it.
  - A second drop ends with C1.
  - End call during the backoff ends cleanly, with no new request.
- G0: the `reconnect` golden passes.
- G3, owner-run: the `reconnect` golden, live.

**Acceptance:** M5 done; the CX C1 note is updated.

**Invariant:** never two sessions, I9, I13 (the cached answer's ICE credentials are never logged).

## Task 46: Sleep and resume (group A)

**Goal:** the parked W26 ruling. Today ICE liveness (1 s × 8) ends the call about 8 s after resume, with
up to about 8 s of a held key.

**Depends on:** —

**Files:**
- `crates/portos-skydive/src/{os.rs, edge/desktop.rs}` (the message-only window that already gets WTS
  notifications)
- `tests/release.rs`
- `docs/guides/cli.md`

**Do:**
- Register for `WM_POWERBROADCAST`. On `PBT_APMSUSPEND`, do what a lock does (CX §4.4: "the computer
  sleeps" is an ending):
  - `UserStop`;
  - immediate `release_all`;
  - the end reason is `SKYDIVE_SUSPENDED`, mapped in `exit.rs` and listed in `errors.md`, with no card
    because the user did it.
- Nothing reconnects on resume (Open question 16); the next Talk starts a fresh call.

**Tests:**
- G1: a fake power notification gives `UserStop` and `release_all`, using `SinkLog`.
- G2: a held shift is released, and the close reason is `SKYDIVE_SUSPENDED`.

**Acceptance:** four commands green; the release table gains its row.

**Invariant:** I9.

## Task 47: Voice continuation and resumption; M7 gate (group E)

**Goal:** plan §10.2 M7.

**Depends on:** 45

**Files:**
- `crates/portos-skydive-session/src/edge/audio.rs` (reopen the lanes on a reconnect)
- `tests/{audio.rs, g3/voice.rs}`
- `docs/skydive-task-map.md`

**Do:**
- The audio lanes survive the reconnect gap: the microphone stays open, and nothing is sent while
  reconnecting.
- On the new session, the RTP sequence and timestamps restart as for a fresh track.
- Spoken prompts in a continuation call.

**Tests:**
- G2 with WAV input:
  - two sessions with spoken prompts (`session-continuation` shape);
  - a drop mid-utterance, then a resumed session receiving audio;
  - the audio checks from M6 (50 packets/s, +960, contiguous).
- G3, owner-run: `session-continuation` spoken, and a voice session with a forced drop.

**Acceptance:** M7 done.

## Task 48: Trace writer (W16) and Report a problem (group A)

**Goal:** the `trace` setting writes a redacted trace (it is read but unused today). Report a problem in
the ⋯ menu saves one for the user to look at (CX §4.5, §6; hand row H11; C2's card).

**Depends on:** —

**Files:**
- `crates/portos-skydive/src/{trace.rs (new), edge/transport/tap.rs (promoted out of test-util,
  feeding trace.rs), config.rs}`
- `crates/portos-skydive/src/lib.rs` (`MESSAGES` gains `save-report`)
- `crates/portos-agent/src/wifedive/{run.rs, cards.rs}`, `assets/avatar.js` (menu item; C2's card
  regains **Report a problem**)
- `docs/reference/config.md`, `docs/reference/local-api.md`, `docs/guides/cli.md`, `docs/wifedive-cx.md`

**Do:**
- **The trace file:** with `trace = true`, `skydive-trace` writes `<data>/traces/<utc>-<n>.jsonl` in
  the golden recordings' client-trace format, and keeps the last 10.
- **What it may carry:** data-channel event types, ids scrubbed as in `tests/g3/live.rs`, sizes,
  statuses, timings and counters.
- **What it never carries:** `input.text.append` text, transcripts, item ciphertext, task text, images,
  headers or SDP.
- **`save-report`** copies the newest trace, a status summary and the version into a
  plain folder, `<data>/reports/<utc>/`. `zip` is not in the lock, so there is no archive
  (Open question 18). Then it opens Explorer at the file. Nothing is uploaded: there is no
  new network path.
- If no trace exists, the item says "Turn on traces in Settings first".

**Tests:**
- G2: a `FakeSkydive` call with `trace = true` writes a file that renormalises to the shape of the
  `input-text` golden's `client-trace.jsonl` (event types and order).
- A leak scan finds no fake secret and no typed text from `say`.
- The report contains no image bytes.
- A full trace ring drops lines and counts them.

**Acceptance:** H11 (Report a problem) becomes a test row; the CX "not built" line is removed.

**Invariant:** I13; no new network access.

## Task 49: Thinking state, CX §4.2 (group A)

**Goal:** the droid shows **Thinking** between the user's turn and the first command, and the button
says "End call: Thinking" (hand row H9: today it says Working).

**Depends on:** —

**Files:**
- `crates/portos-skydive-core/src/{effects.rs (UiState.thinking), systems/text_input.rs,
  schedule/mod.rs}`
- `crates/portos-skydive/src/worker.rs` (`CallStatus::attributes` adds `thinking`)
- `crates/portos-agent/src/wifedive/view.rs` (`Phase::Thinking`, pose "thinking")
- `assets/avatar.js` (the existing `CALL_STATUS.thinking`)

**Do:**
- `thinking` starts on a matching text `input.accepted` receipt or an applied `memory.update`
  that creates a `spoken_summary` task for microphone speech. It clears at the next
  `computer.commands` batch, completion of the associated task, a guard interrupt, a server
  error, or a 30 s timeout.
- Publish it only while the call is open. `busy` takes precedence over `thinking` (Open question 4).

**Tests:**
- G0: in `active-session-submit` and `multi-turn`, the `UiState` sequence shows thinking between each
  submission and its first batch.
- G0: replay microphone acceptance in `audio-input` and verify Thinking before the first command.
- G1: the view maps the attribute to the pose and label.

**Acceptance:** H9 becomes a test row.

**Invariant:** core purity; no model text in an attribute.

## Task 50: C4 head shake and C8 microphone card (group B)

**Goal:** two droid signals the worker already knows but does not publish (hand rows H13 and H15).

**Depends on:** 49 (same `attributes()` and `view.rs`)

**Files:**
- `crates/portos-skydive/src/{worker.rs, edge/grant.rs, edge/audio.rs}`
- `crates/portos-agent/src/wifedive/{view.rs, cards.rs, watch.rs}`, `src/gestures.rs`
- `docs/guides/agent-avatar.md`

**Do:**
- **C4:**
  - A step refused with `ELEVATED_TARGET` bumps a `refused` counter attribute, tagged only with the
    allow-listed reason, never the app.
  - The droid plays `shake_head` once per bump (the gesture exists in `gestures.rs`), and the call goes
    on.
  - The log line naming the app stays where it is (CX C4). `OUTSIDE_GRANT` and `OWN_WINDOW` do not
    shake.
- **C8:**
  - The attribute `microphone: live | lost | absent` is driven from `AudioView`'s `DeviceState`.
  - `lost` or `absent` during a call shows the `MICROPHONE_UNAVAILABLE` card, and the call goes on with
    text.
  - `live` again clears the card.

**Tests:**
- G2: a refused elevated click (fake grant) gives one `refused` bump and no app name in any attribute.
- A fake microphone loss gives `microphone: lost` and back gives `live`.
- G1: the view maps them to the gesture and the card, and the card clears.

**Acceptance:** H13 and H15 become test rows.

**Invariant:** I13 (no app name or window title in attributes).

## Task 51: OOBE steps 3, 5 and 7 (group D)

**Goal:** the three OOBE gaps (CX §3.1; hand row H3; the `wifedive_oobe.rs` stop at step 5).

**Depends on:** 34 (step 7), and wire Task 27 merged (`crates/portos-tray/tests/wifedive_oobe.rs`)

**Files:**
- `crates/portos-tray/assets/{oobe.js, setup.js, setup.html}`
- `crates/portos-tray/src/{wifedive.rs, first_run.rs}`
- `crates/portos-tray/tests/wifedive_oobe.rs`
- `docs/wifedive-cx.md`

**Do:**
- **Step 3:**
  - Add the line "Use the ChatGPT account that has Skydive access."
  - If a Codex sign-in exists, show a **Copy my existing Codex sign-in** button. It runs the existing
    `portos agent setup --copy-codex-auth` (`crates/portos/src/agent.rs::copy_codex_auth`), only on the
    click, never silently.
- **Step 5:**
  - **Refuse** stores `display = "off"` and carries on to step 6 (Open question 12). The setup ends with
    "Choose a screen in Settings to start a call".
  - Step 7 is then skipped, since a call would be refused with `DISPLAY_GRANT_REQUIRED`.
- **Step 7:**
  - The practice call is a real call. "Circle the clock on my screen" passes when the overlay has drawn
    at least one ink stroke: the attribute `inkDrawn` (a count) from Task 34's stats.
  - Otherwise, after the call, the step says "Didn't see any ink. Try again?"

**Tests:**
- G2 (`wifedive_oobe.rs`): a fresh `TestHome` runs through every step, against `FakeSkydive` scripted to
  send one ink batch:
  - the copy button calls copy, and no click means no copy;
  - refusing at step 5 reaches the end with `display = "off"` and no call;
  - step 7 passes on `inkDrawn ≥ 1`.

**Acceptance:** H3 becomes a test row; the OOBE test no longer stops at step 5.

## Task 52: Tasks and notes view (group B)

**Goal:** CX §4.5: a read-only window of the model's tasks and notes, from the store.

**Depends on:** 41

**Files:**
- `crates/portos-skydive/src/lib.rs` (`MESSAGES` gains `get-tasks`), `src/edge/store/view.rs`
- `crates/portos-agent/src/wifedive/{run.rs, tasks.rs (new)}`, `assets/avatar.js` (menu item and
  panel)
- `docs/reference/local-api.md`, `docs/guides/cli.md`

**Do:**
- **`get-tasks`** reads the store file. It never goes through the running call's loop, so a call is
  never blocked.
- It returns tasks (active, queued, done) with their notes' plain-text titles and bodies. It never
  returns item ciphertext, the history or ids.
- It is served only on the local API, like `get-status`. This is the "new call into the worker" that
  the CX notes ask for, and the only way model-written text leaves the worker.
- An unreadable store gives `SKYDIVE_STORE_UNREADABLE`.

**Tests:**
- G2: after a call that stored two tasks, `get-tasks` returns them.
- During a call, it answers within 100 ms while the loop is under the piano's load.
- A corrupt file gives the typed error.
- G1: the panel renders.

**Acceptance:** H11 (Tasks and notes) becomes a test row; the CX "not built" line is removed.

**Invariant:** I16; I13 (no ids or ciphertext).

## Task 53: Delete my data and Sign out (group C)

**Goal:** CX §6 Settings actions (hand row H12).

**Depends on:** 41, 48, wire Task 26b (the analytics `client_id`)

**Files:**
- `crates/portos-tray/src/wifedive_settings.rs`, `assets/settings-wifedive.js`
- `crates/portos-skydive/src/lib.rs` (`MESSAGES` gains `delete-data`)
- the W21 analytics module from Task 26b (`client_id` replacement)
- `docs/guides/cli.md`, `docs/wifedive-cx.md`

**Do:**
- **Delete my data:**
  - It is refused during a call with `SKYDIVE_BUSY` and "End the call first".
  - Otherwise it removes the store, traces, reports and the "See what is sent" event list, and replaces
    the analytics `client_id` with a new random one. It keeps settings and the held-input ledger
    (safety state) (Open question 14).
  - The result card lists what was removed.
- **Sign out:** none (Open question 13, ruled by the owner): Settings shows no sign-in note and no
  Sign out. wifedive keeps using the droid's ChatGPT sign-in.

**Tests:**
- G2: after a call with a store and a trace, `delete-data` leaves none of them, a new `client_id`
  differs from the old one, and settings are kept.
- During a call, it is refused with the typed error.

**Acceptance:** H12 becomes a test row (no Sign out, as ruled).

---

## M4–M8 release line (interleaving with wire Tasks 28 and 29)

- **Build 1, now:** wire Task 28 cuts `release/wifedive-<version>` from the integration branch with
  M3 + M9 as built: no ink, no review, no store, no reconnect. Task 29's hand pass runs on it.
  - Expected hand failures are rows H3, H8–H13 and H15, and they are already wave 3 tasks.
  - The owner skips those rows in build 1 and does not file them as findings.
  - Other findings become fix tasks ahead of wave 3 in the queue, each with a failing test first.
- **Build 2, "Try it":** after Tasks 30, 31, 33, 34 and 51 (ink, border and badge, OOBE). Hand rows
  H3, H10 (ink and border) and the OOBE pass are re-run.
- **Build 3, M8:** after Task 40. Hand rows H8 and H10 (review, Spotlight) are re-run.
- **Build 4, M4 + product:** after Tasks 43, 48–50 and 52–53. Hand rows H9, H11, H12, H13 and H15 are
  re-run, plus a second-session piano.
- **Build 5, M5 / M7:** after Tasks 45–47. A Wi-Fi off/on drop, sleep and resume, and voice
  continuation are re-run.
- **Rules for every build:**
  - Each build follows Task 28's rules: a local branch, an unsigned per-user MSI (signing deferred),
    the clean-profile smoke set, and no push, tag or public artifact without the owner saying so.
  - A build is cut only at a group boundary, never mid-line.
  - A Task 29 finding that touches a wave 3 task's files is folded into that task, not run beside it.
  - `docs/skydive-hand-tests.md` shrinks with each build as rows move to the matrix.

## Open questions

| # | Question | Blocks | Proposed default |
|---|---|---|---|
| 1 | Plan §5.3 wants rendering as "a pure function from scene to RGBA", but the lock has no rasteriser (only `png` and `windows` / `windows-sys`). | 30, 31 | An in-house anti-aliased stroke rasteriser in `raster.rs`, with text through GDI into a DIB behind a `Glyphs` trait (bitmap face in tests). No new crate; revisit if text quality fails H10. |
| 2 | Is the review card in the capture? Plan W13 puts the review prompt on the overlay (captured). CX §4.3 lists it with the session UI. | 34 | On the overlay, captured, as W13 says: the model then sees what it is waiting on. |
| 3 | Is Tab swallowed during a review? W12 never swallows, so the foreground app also gets the Tab. | 35 | Not swallowed (no hook may eat input). Revisit if G3 shows a stray Tab breaks a task. |
| 4 | What defines Thinking? Skydive sends no model-turn signal (wire Task 20 as built). | 49 | A matching text receipt or a new `spoken_summary` task starts Thinking for an open call. The first batch, associated task completion, guard interrupt, server error, or 30 s clears it. `busy` wins. |
| 5 | Are the border and badge in the capture, and who owns them? Plan W20 says not captured; neither document names the process. | 33 | The avatar process owns them, with `WDA_EXCLUDEFROMCAPTURE`, driven by the attributes it already watches. |
| 6 | Overlay vs the grant's `OWN_WINDOW` rule: `os::window_at` is `WindowFromPoint`. | 31 | `WS_EX_TRANSPARENT` makes `WindowFromPoint` skip the overlay, proven by Task 31's test. The overlay HWND is still listed as own, so a direct target is refused. |
| 7 | Where does the overlay's `unsafe` go? The wire constraint allows `unsafe` only in `portos-skydive/src/os.rs`. | 30 | Task 31 round 1 places the Win32 calls in the existing `portos-windows-desktop` exception. |
| 8 | Store location: CX §6 says `%LOCALAPPDATA%\wifedive`; plan W14 says the portos home's private directory. | 41, 53 | The plugin's private data directory under the portos home (one place for Delete my data). The CX line is reworded to "wifedive's data folder". |
| 9 | Does the history id persist across sessions, with the number +1? `session-continuation` shows the same `hist:1`, 82 then 83. | 42 | Yes: the id is stored with the snapshot; the number is last + 1. |
| 10 | Does the server resume (`history.resume = true`)? How many reconnect attempts? | 45 | The Task 44 probe decides; if not, reconnect as a continuation (plan M5 note). One attempt after about 4 s, then C1. |
| 11 | C11 has two wordings: the CX table says "Saved tasks couldn't be read at start"; the change note says "Your tasks couldn't be saved" (written when nothing was on disk). | 41 | Both: read failure at start is C11 as in the table, and the call goes on fresh. A write failure mid-call keeps the change note's wording and ends the call. |
| 12 | OOBE step 5: the CX has a required checkbox (no way past without granting); the product gap asks for "refuse and carry on". | 51 | Refuse stores `display = "off"`, skips step 7 and ends setup with "Choose a screen in Settings". |
| 13 | Sign out: the sign-in is Codex's, shared with the droid. Options: (a) remove the shared copy, which signs the droid out too; (b) a wifedive-only flag that refuses calls until sign-in again; (c) CX text only, pointing at the droid's sign-out. | 53 | Ruled: no Sign out and no sign-in note. |
| 14 | Delete my data scope: what stays? The `client_id` comes from 26b. | 53 | Remove the store, traces, reports and the analytics event list, and replace `client_id`. Keep settings and the held-input ledger. |
| 15 | Inspect stills above the offer's level 3.1 (wire Open question 14): accepted? | 38 | Pending the [owner's test matrix](development/TESTING.md#inspect-and-scroll-calibration-owner-run). A timeout is inconclusive. Independently confirmed rejection above level 3.2 triggers `INSPECT_BUDGET_LEVEL_32`. |
| 16 | Sleep: end the call like a lock, or reconnect on resume (M5)? | 46 | End like a lock with immediate release (no ~8 s held key), and no reconnect on resume. |
| 17 | Spotlight matching rule: plan §7.3 says "best match" without defining it. | 36 | Case-insensitive prefix, then substring, on process name and title, with the most recently used winning a tie. Launch through the engine's `open`. |
| 18 | Report a problem: the CX says the user sees the file "before sending it anywhere", but there is no upload path and no `zip` crate in the lock. | 48 | Save a plain folder locally and open Explorer. No upload, and no new dependency. |


## Changes 2026-12-16 (owner)

- **Ink groups close one at a time.** Every ink grouping (one per drawing command) is a first-class
  scene item with a stable id, bounds and `remove_group(id)` (Task 30). Task 34 adds a small close
  control beside each group. The overlay stays click-through (I11), so the control is its own tiny
  window, excluded from capture; closing removes the group from the overlay, and the model sees it gone
  in the next frame. The close control appears only on hover: the overlay cannot see the
  mouse, so the existing input hook (W10) reports the real cursor, and the control shows while it is
  inside a group's bounds (plus a small margin) and hides when it leaves. Injected (model) cursor
  moves never show it. *Open question:* is a user-closed group reported to the server? Default: no, the
  picture is the report.
- **Task 33 (border and cursor badge) is deferred.** Its unreviewed work is parked on branch
  `w3-task-33-parked`. Task 37 (hotkey) no longer waits for it.
- **No Sign out** (Q13, ruled). Task 53 builds Delete my data only; Settings has no sign-in note.
- **"Sleep" in Task 46 is the computer sleeping (suspend),** not the model's `sleep` tool, which is
  the timed wait C9 already implements.
- **New Task 48b: record live traffic for replay and goldens.** Depends on 48. An opt-in flag records
  a live call at the application layer, both directions: every data-channel message, the signalling
  request and answer status and timings (no headers), and the media itself, teed from our own encoders before
  packetisation: the H.264 access units exactly as sent (Annex B, with their STIME and capture mark)
  and the microphone audio as sent (the encoded frames plus a WAV of the input). One index file
  orders every message, frame and audio packet on the session clock, so a replay can feed the fake
  server the same stream at the same times, or feed the client the server's half. No muxing crate:
  raw `.h264`, `.wav` and our own index. Screen and audio are the user's: recordings stay local,
  owner-run, and only recordings of test scenes (the piano fixture, the e2e pages) may be committed
  as goldens. Packet captures are useless here because DTLS and SRTP encrypt them. The file
  uses the vendored golden format, redacted: tokens, session, account and history ids become fixed
  placeholders; typed and spoken text is kept only with a second explicit flag. Tests: a recorded file
  replays through the G0/G1 replay and `eval_raw`; a redaction test scans for the fake secrets; the
  recording itself is owner-run.

## Changes 2026-12-17 (owner)

- **Ink groups by place, not by command** (supersedes "one per drawing command" above). The owner:
  ink running over the same area is one group, and text written on top of other text erases it.
  `portos-skydive-overlay` (`group.rs`, `scene/place.rs`): a command's ink joins every group with an
  item whose box is within `GROUP_GAP` (1.5) line sizes of its own, merging them into the oldest id; a
  line size is a box's smaller side clamped to `MIN_LINE` (`TEXT_SIZE`) .. `MAX_LINE` (4 ×
  `TEXT_SIZE`). Place only, not time. A `text1` label whose box overlaps an earlier label's by at
  least `OVERWRITE_SHARE` (half) of the smaller box replaces it; strokes never replace and are never
  replaced. The Mac app groups ink too, but its rules are not known **[M]**, so these thresholds are
  ours, set from the recorded notes (`text1` lines 18 px apart at 11.9 px, a
  note rewritten line by line in place).
