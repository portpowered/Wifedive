# Skydive part 2 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** Give the robot app a move line, Stop, Go home, macros with a writer, saved sessions, mixed audio in, a viewer, a CLI on every OS, a cloud image with injected short-lived tokens, and an owner link over WebRTC.

**Architecture:** Most of the work is in `skydive-roborock` (robot app) and `skydive-sim`, with a store and audio input added to the `skydive` facade, Linux builds of the engine's up lane, a new `skydive-windows` add-on and `skydive-cli` binary, and a token-only source in `portos-cloud`. Work runs as tracks; each track is one branch, reviewed, then merged to `main`.

**Tech Stack:** Rust 1.100, edition 2024, workspace crates; clap; serde_json; existing `skydive-rtc` (openh264, opus) and `skydive-turn`; Python 3 for scripts.

**Spec:** `docs/superpowers/specs/2026-12-20-skydive-robot-ux-sessions-and-cloud-design.md` (read it with this plan; section numbers below point there).


**Status (2026-12-23):** every task here is merged on `main`; the live results are in [the Azure test log](../../development/skydive-azure-tests.md).
## Global Constraints

- Finished means `cargo build --workspace`, `cargo test --workspace` (scoped to the crates touched during fix rounds), `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all` pass.
- At most 6 parallel build jobs across all agents: each track agent sets `CARGO_BUILD_JOBS=2`, at most 3 tracks at once.
- No new dependency, network access or telemetry without a line in the commit message saying why. Never hand-edit `Cargo.lock` or `docs/reference/cli.md` (regenerate: `PORTOS_UPDATE_DOCS=1 cargo test -p portos --test docs`).
- Typed errors (`portos_jsonrpc::error_codes`, `data.type`, `data.reason`) mapped to exit codes; a side-effecting call that may have reached the robot fails with `OUTCOME_UNKNOWN`.
- Tests: no fixed sleeps to wait for state (deadline loops), no shared paths (`TestHome`/`tempfile`), no leaked child processes.
- Never send a move, sound or any message to the real robot. Never deploy to Azure. Never put endpoint, route or principal IDs, tokens or local user paths in committed files.
- Secrets (Port OS token, ChatGPT token, PIN) are never in arguments, environment values, logs or recordings; files only.
- No disk write unless `--session`, `--store`, `--macros`, `--record` or a config file asks for it (5.12).
- Keep `portos-jsonrpc` and `portos-domain` free of desktop code. Update `docs/guides/cli.md` and the hand-written reference docs in the same change as the code.
- Spec module names that collide with existing ones: the move-line compiler is `skydive-roborock::line` (3.7 says `script`, which is the click-script runner today), and the driving letter font is `skydive-roborock::letters` (3.7 says `font`, which is the panel's bitmap text font today).

## Review Focus

1. A move line typed while a macro is already queued: the 6 s cap counts what is queued, and a refused line leaves the queue as it was. Test in A3.
2. Stop pressed while a `move-batch` or a chain's reply is still outstanding: the queue is empty afterwards and no further move of that line is sent. Test in A3.
3. A `macros.json` that is missing, empty, truncated or from a newer format: the app starts with built-ins only and names the problem; it never overwrites the bad file until the next save. Test in B1.
4. A session name that is locked by another run, or a store directory that is not writable: refused with "in use by another run" / a typed error before any agent starts. Test in C1.
5. An expired injected token at start: `check` reports it, the run exits with the not-signed-in code, and nothing loops. Test in F1/F3.

---

## Track A — R1: move line, Stop, Go home (branch `track-a-r1`)

### Task A1: The move-line compiler

**Files:** Create `crates/skydive-roborock/src/line.rs`; modify `src/lib.rs`.

**Interfaces — Produces:**
- `pub struct Limits { pub max_velocity: f64, pub max_omega: f64, pub min_ms: u32, pub max_ms: u32, pub step_ms: u32 }` with `impl From<&skydive_sim::Bounds> for Limits`.
- `pub enum Item { Move(MoveCmd), Wait(u32), Macro { name: String, scale: f64 }, Sound(String) }`.
- `pub struct LineError { pub index: usize, pub token: String, pub reason: String }` (Display: `token 3 "F9x": <reason>`).
- `pub fn parse_line(text: &str, limits: &Limits) -> Result<Vec<Item>, LineError>`; at most 12 tokens (`MAX_TOKENS`).
- `pub fn compile_token(tok: &str, limits: &Limits) -> Result<Vec<Item>, String>`.
- `pub fn fit(distance_m: f64, angle_rad: f64, limits: &Limits) -> Vec<MoveCmd>`: shortest time within limits, rounded up to `step_ms`, speed lowered to land exactly, split into moves of at most `max_ms`.

- [x] **Step 1: Write failing tests** in `line.rs`, `limits(step)` = ±0.3, ±0.8, min = step, max 5000:
  - `rows_of_the_table_on_a_half_second_route` (step 500): `F0.6`→`[(0.3,0,2000)]`; `F0.5`→`[(0.25,0,2000)]`; `F0.1`→`[(0.2,0,500)]`; `B0.3`→`[(-0.3,0,1000)]`; `F2`→`[(0.2857,0,5000),(0.2857,0,2000)]` (velocity within 1e-3); `L45`→`[(0,0.785,1000)]`; `R90`→`[(0,-0.785,2000)]`; `AL0.5`→`[(0.262,0.524,3000)]`; `AR0.5`→`[(0.262,-0.524,3000)]`; `M0.2,0,0.5`→`[(0.2,0,500)]`; `W2`→`Wait(2000)`; `@square`→`Macro{name:"square",scale:1.0}`; `@PORTOS*0.5`→ scale 0.5; `♪twinkle`→`Sound("twinkle")`. Angles and speeds within 1e-3.
  - `whole_second_route`: step 1000, `F0.1`→`[(0.1,0,1000)]`.
  - `nothing_exceeds_the_limits`: for distances 0.01..3 m and angles 1..720°, every move has |v|≤max, |ω|≤max, duration a multiple of step within [min,max].
  - `a_bad_token_refuses_the_line`: `"F0.6 X1 L45"` → `Err(LineError{index:1, token:"X1", ..})`; `M0.5,0,1` (over speed) and `M0.2,0,0.3` (off step) refused; 13 tokens refused.
- [x] **Step 2:** `cargo test -p skydive-roborock line` fails (module missing).
- [x] **Step 3:** Implement. Arcs: `AL r`/`AR r` are quarter circles (angle π/2, length r·π/2), one move when within `max_ms`, else split equally. Lowercase tokens accepted.
- [x] **Step 4:** Tests pass. **Step 5:** Commit `skydive-roborock: the move line compiles tokens into robot moves`.

### Task A2: Robots that stop, go home and take over

**Files:** Modify `crates/skydive-roborock/src/robot.rs`, `src/portos.rs`, `src/sim.rs`, `crates/skydive-sim/src/robot.rs`; tests in `crates/skydive-roborock/tests/portos.rs`, `tests/sim_controls.rs`.

**Interfaces — Produces** (on `trait Robot`, default bodies where noted):
- `fn send_move(&self, seq: u64, m: MoveCmd) -> Result<(), RobotError>` — answers on accept; a newer move takes over a running one. (`move_and_wait` stays for the buttons.)
- `fn stop(&self) -> Result<(), RobotError>` — `remote-control/stop-session`, sent at once, never waits for a move.
- `fn go_home(&self) -> Result<(), RobotError>` — `stop-session`, `end-session`, `robotic-vacuum-cleaner/return-to-dock`, in that order.
- `fn docked(&self) -> Result<Option<bool>, RobotError>` — default `Ok(None)`.
- `fn supports_batch(&self) -> bool` — default `false`; `fn send_batch(&self, seq: u64, moves: &[MoveCmd]) -> Result<(), RobotError>` — default `Err(RobotError::Unavailable("no move-batch".into()))`.

- [x] **Step 1: Failing tests.** In `tests/portos.rs` against the fake Port OS: `stop_is_sent_while_a_move_is_running` (the fake holds a move's reply; `stop()` returns before it and the fake saw `stop-session`); `go_home_sends_three_messages_in_order`; `seq_keeps_counting_after_idle` (fake answers one move with "not active", next move re-enters without `start-session`, seq strictly increases). In `skydive-sim`: `a_newer_move_takes_over` (second move accepted mid-move, pose follows the second); `stop_halts_within_one_step`; `go_home_returns_to_the_dock_pose`.
- [x] **Step 2:** Run; they fail.
- [x] **Step 3:** Implement. The simulator drops `MoveInProgress` for a new move (takeover), keeps it nowhere else, gains `stop()`, `go_home()` (drives to the start pose, `docked()` true on arrival) and a `start_delay_ms` field in its config (default 0; R0 sets it later). `portos.rs` sends `move-batch` only when the endpoint's remote-control capability lists it (store a flag when reading bounds) — body `{"seqNum", "elements":[{"velocity","omega","duration"}]}`.
- [x] **Step 4:** `cargo test -p skydive-sim -p skydive-roborock` passes. **Step 5:** Commit.

### Task A3: The controller's queue

**Files:** Modify `crates/skydive-roborock/src/controls.rs`.

**Interfaces — Consumes:** A1 `Item`, `parse_line`; A2 trait methods. **Produces:**
- `pub fn run_line(&self, text: &str) -> Result<(), LineError>` on `Controls` (moves only; `Macro`/`Sound` items resolved through a `Resolver` set by Track B, default refuses `@name` with "no macro named …").
- `pub trait Resolver: Send + Sync { fn moves(&self, name: &str, scale: f64) -> Result<Vec<Item>, String>; fn sound(&self, name: &str) -> Result<Vec<i16>, String>; }` and `pub fn set_resolver(&self, r: Arc<dyn Resolver>)`.
- `pub fn run_macro(&self, items: Vec<Item>) -> Result<(), String>` (60 s cap instead of 6 s, no idle drop).
- `pub fn stop(&self)` (clear queue, then `robot.stop()` at once), `pub fn go_home(&self)`.
- `ControlStatus` gains `queued_ms: u32`, `going_home: bool`, `last_error: Option<String>`.
- Constants `QUEUE_CAP_MS = 6000`, `MACRO_CAP_MS = 60_000`, `IDLE_DROP = 10 s`, lead 150 ms (existing `HOLD_LEAD`).

- [x] **Step 1: Failing tests** with a recording fake robot (in `controls.rs` tests): `a_line_is_sent_in_order_with_the_lead` (each `send_move` 150 ms ± a tick before the previous one ends, by the fake's clock); `a_line_goes_as_one_batch_when_offered`; `the_queue_refuses_past_six_seconds_and_keeps_what_it_had` (Review Focus 1); `stop_empties_the_queue_and_sends_nothing_more` (Review Focus 2: stop during an outstanding reply; afterwards no move of that line is sent); `idle_drop_after_ten_seconds_without_an_action` (injectable clock, no sleeps); `go_home_clears_and_sends_go_home`; `a_click_while_going_home_drives_again`.
- [x] **Step 2–4:** Fail, implement (one worker thread draining a `VecDeque<Item>`, a monotonic `Clock` trait for tests), pass.
- [x] **Step 5:** Commit.

### Task A4: Panel, keys and guide for the line, Stop and Go home

**Files:** Modify `src/panel.rs`, `src/app.rs`, `src/keys.rs`, `src/bin/skydive-roborock.rs`, `tests/panel_call.rs`, `docs/guides/skydive-library.md` (robot section).

- [x] **Step 1: Failing tests** in `tests/panel_call.rs`: clicking the MOVE field, typing `F0.6 L45`, pressing Enter runs the line on the simulator (pose moved ~0.6 m, turned ~45°); Esc stops mid-line; the GO HOME button docks the simulator; a bad token shows `token 1 "X1"` on the status line; `PANEL_GUIDE.len() < 600` and it names the grammar and "STOP when unsure".
- [x] **Step 2–4:** Layout per `skydive-part2/panel-driving.svg` (sound buttons stay until Track B replaces them with the macro row): MOVE line + Go, NOTES line + ▶ (plays notes via existing synth), STOP, GO HOME, status line with queue and error. `--script` lines gain `line <text>`, `stop`, `home`.
- [x] **Step 5:** Commit. **Track gate:** workspace build/test/clippy/fmt; reviewer; merge.

## Track B — R2: macros, writer, letters, songs (branch `track-b-r2`, after A merges)

### Task B1: The macro book and its file

**Files:** Create `crates/skydive-roborock/src/macros.rs`.

**Interfaces — Consumes:** A1, A3 `Resolver`. **Produces:**
- `pub enum Kind { Moves, Sound }`; `pub struct Macro { pub name: String, pub kind: Kind, pub text: String, pub moves: Vec<[f64; 3]>, pub builtin: bool }` (serde, JSON as 3.4: `moves` as `[velocity, omega, duration_ms]`).
- `pub struct Book` with `Book::new(builtins: Vec<Macro>)`, `Book::load(rw: Option<&Path>, ro: Option<&Path>) -> (Book, Vec<String>)` (problems listed, never fatal), `save(&mut self, m: Macro, replace: bool) -> Result<(), MacroError>`, `delete(&mut self, name) -> Result<Vec<String>, MacroError>` (returns names of macros that used it), `pin(&mut self, name, on: bool)`, `page(&self, filter: Filter, page: usize) -> Page`, `get`, `names()`.
- `pub enum Filter { All, Moves, Sounds, Letters }`; `pub struct Page { pub items: Vec<String>, pub page: usize, pub pages: usize, pub total: usize }`; `PAGE_SIZE = 8`, `MAX_PINS = 8`, `MAX_MACROS = 200`, `MAX_NAME = 16`, `MAX_MOVES_MS = 60_000`, `MAX_NESTED_MS = 120_000`, `MAX_DEPTH = 4`.
- `impl Resolver for Book` (behind a `Mutex` in the app): scale applies to distances, not angles, times recomputed by `line::fit`.
- File: `<session dir>/macros.json` = `{"version":1,"pinned":[names],"macros":[…]}`; written atomically (temp file + rename) only on save/delete/pin when a path was given.

- [x] **Step 1: Failing tests:** `save_play_delete_round_trip`; `reading_back_gives_the_same_moves`; `replace_needs_the_flag`; `names_are_checked` (`a-Z0-9-`, ≤16); `order_is_pins_then_a_to_z_and_stable`; `letters_only_under_their_filter`; `pages_of_eight_and_a_filter_resets_to_page_one`; `nine_pins_refused`; `cycles_and_depth_over_four_refused_on_save`; `deleting_p_names_portos_and_portos_then_refuses_with_p_is_missing`; `builtins_cannot_be_deleted_or_changed`; `nothing_written_without_a_path`; `a_bad_file_starts_with_builtins_and_is_not_overwritten_until_save` (Review Focus 3: missing, empty, truncated, `version: 99`).
- [x] **Step 2–5:** fail, implement, pass, commit.

### Task B2: Letters: strokes, path compiler, font, trail test

**Files:** Create `crates/skydive-roborock/src/letters.rs`, `crates/skydive-roborock/assets/letters.json` (generated), `crates/skydive-roborock/tests/letters.rs`; modify `crates/skydive-sim` (trail rendering helper).

**Interfaces — Produces:** `pub enum Stroke { Line { len_m: f64, heading_deg: f64 }, Arc { radius_m: f64, sweep_deg: f64 } }`; `pub fn strokes(c: char) -> Option<Vec<Stroke>>`; `pub fn compile(strokes: &[Stroke], limits: &Limits) -> Vec<MoveCmd>`; `pub fn font(limits: &Limits) -> Vec<Macro>` (A–Z, 0–9, `gap`, builtin, Letters filter); `skydive_sim::trail(moves) -> Vec<(f64, f64)>` and `skydive_sim::overlap(a, b, thickness_m) -> f64`.

- [x] **Step 1: Failing tests:** `every_letter_ends_at_the_next_start` (end pose x = width+0.2 gap, y = 0, heading up, within 1 cm/1°); `every_move_within_limits`; `p_matches_the_spec` (P's line is `F0.6 R90 F0.1 AR0.15 AR0.15 F0.1 L90 F0.3 L90 F0.45 L90`, about 2 m and 15 s at full size); `trail_overlap_at_least_0_7` for every letter and for `PORTOS` at 1.0 and 0.5 scale (5 cm thickness); `letters_json_is_up_to_date` (regenerate with `SKYDIVE_UPDATE_FONT=1`).
- [x] **Step 2–5.**

### Task B3: Notes, glides, droid phrases; built-in sound macros

**Files:** Modify `crates/skydive-roborock/src/sounds.rs`.

**Interfaces — Produces:** `pub fn parse_notes(text: &str) -> Result<NoteLine, String>`; `pub fn render(line: &NoteLine) -> Vec<i16>` (48 kHz mono); `pub fn droid(mood: Mood, seconds: f64, seed: u64) -> Vec<i16>`; `pub enum Mood { Happy, Sad, Curious, Alarm }`; `pub fn builtin_sounds() -> Vec<Macro>` (happy, sad, alarm, twinkle, pinned: happy, sad, alarm). `NoteLine` exposes notes for the piano roll: `Vec<Note { midi_from: u8, midi_to: u8, ms: u32 }>` (rest: `midi_from == 0`).

- [x] **Step 1: Failing tests:** `notes_c4_to_c7_sharps_flats_rests_tempo` (`/slow` 400, `/normal` 250, `/fast` 150 ms; `C5:2` twice; `-:1` rest); `glide_sweeps_between_two_notes`; `at_most_16_notes_and_4_s`, sounds capped at 10 s; `renders_are_stable` (checksums of a fixed note line and `droid happy 1.5 #7`); `same_seed_same_sound_other_seed_differs`.
- [x] **Step 2–5.**

### Task B4: Macro row and the writer

**Files:** Create `crates/skydive-roborock/src/panel/writer.rs` (turn `panel.rs` into `panel/mod.rs`); modify `app.rs`, `tests/panel_call.rs`.

**Interfaces — Consumes:** B1 `Book`, `Page`; B2 `skydive_sim::trail`; B3 `parse_notes`, `render`. **Produces:** `PanelButton` gains `MacroNew, MacroEdit, MacroRec, Filter(Filter), PagePrev, PageNext, Macro(usize)` and writer buttons `Tab(Kind), Preview, Try, Save, Cancel, Delete, Pin`.

- [x] **Step 1: Failing tests** (driving the panel through `PanelInput` on the simulator): `new_type_preview_save_adds_a_button` (wiggle from the spec; summary `5 moves · 0.2 m · 2.0 s · ends at start`); `bad_token_named_in_the_summary`; `save_over_an_existing_name_asks_first`; `edit_then_delete_needs_two_clicks` and Delete is absent for a new draft; `try_on_robot_plays_without_saving`; `rec_records_driving_into_a_draft`; `filters_and_pages`; `pin_moves_a_macro_to_page_one`; `sound_tab_piano_roll_has_one_bar_per_note`; `at_name_and_note_name_play_from_the_move_line`; `the_guide_names_pinned_macros_and_the_count` (still < 600 chars).
- [x] **Step 2–4:** Layout per `skydive-part2/writer-*.svg`. The happy/sad/alarm buttons become built-in macros on the row. Writer text box takes typed text and Enter = Preview.
- [x] **Step 5:** Commit. **Track gate**, review, merge.

## Track C — R3: saved sessions (branch `track-c-r3`)

### Task C1: The facade's store

**Files:** Create `crates/skydive/src/store.rs`; modify `crates/skydive/src/config.rs`, `src/call.rs`, `src/lib.rs`, `src/error.rs`; test `crates/skydive/tests/store.rs`.

**Interfaces — Produces:** `pub struct Store`; `Store::on(dir: &Path) -> Result<Store, SkydiveError>` (opens the engine's disk store in `dir/store`, taking its `state.lock`; locked → `SkydiveError::StoreInUse` "in use by another run"); `store.summary() -> Summary { tasks_open, tasks_done, notes, items, last_saved: Option<SystemTime> }`; `store.fresh_start(&mut self)` (keep tasks and notes, drop conversation); `pub fn list(dir: &Path) -> Vec<(String, Summary)>`; `Configuration::store(Store)` builder method; default stays memory.

- [x] **Step 1: Failing tests:** `a_second_open_is_refused_while_the_first_holds_it` (Review Focus 4); `an_unwritable_dir_is_a_typed_error`; `summary_of_a_fresh_store_is_empty`; `fresh_start_keeps_tasks_and_notes`; `list_reads_every_session_dir`; a fake-call test where a run writes a task and a second run on the same store sees it.
- [x] **Step 2–5.**

### Task C2: Sessions in the robot CLI

**Files:** Create `crates/skydive-roborock/src/sessions.rs`; modify `src/bin/skydive-roborock.rs`, `docs/guides/skydive-library.md`.

**Interfaces — Produces:** flags `--session <name>`, `--new`, `--fresh`, `--store <dir>` (env `SKYDIVE_STORE`); subcommands `sessions`, `sessions show <name>`, `sessions rm <name> [--yes]`; `pub fn session_dir(store: &Path, name: &str) -> Result<PathBuf, String>` (names `[a-z0-9-]{1,40}`); `pub fn default_store() -> PathBuf` (`%LOCALAPPDATA%\Skydive\sessions`, `~/.local/share/skydive/sessions`, `~/Library/Application Support/Skydive/sessions`); `session.json` `{name, created, runs, format:1}`; `runs.jsonl` lines `{start, seconds, end_reason, moves, reaction_ms, recording}`. Track B's macro file path is `session_dir(..)/macros.json`.

- [x] **Step 1: Failing tests** (process tests with `TestHome`, `--robot sim --no-agent --seconds 2`): `session_continues` (second run's banner says `continuing "t": 1 runs`); `new_refuses_an_existing_name`; `a_refused_history_is_reported` (fake server refuses saved items: the run says "the saved conversation was dropped; tasks and notes kept"); `new_without_session_makes_run_yyyymmdd_hhmm`; `no_session_writes_nothing` (temp store dir empty); `sessions_lists_and_shows_and_rm_asks`; `a_locked_session_is_refused_before_starting`.
- [x] **Step 2–5.** **Track gate**, review, merge.

## Track D — R4: the agent hears; the owner sees (branch `track-d-r4`)

### Task D1: Up lane and Opus on Linux, host-pushed audio, facade `audio_in`

**Files:** Modify `crates/portos-skydive-audio` (cfg gates), `crates/portos-skydive-session/src/edge/audio.rs`, `crates/skydive/src/call.rs`, `src/config.rs`, `src/lib.rs`; create `crates/skydive/src/audio.rs`.

**Interfaces — Produces:** `pub struct AudioIn` (`push(&self, samples: &[i16])`, mono, the rate given; resampled to 48 kHz inside); `pub fn audio_in(rate: u32) -> (AudioIn, Samples)`; `Configuration::audio_in(Samples)`. The lanes and Opus build on Linux (`cfg(any(windows, target_os = "macos", target_os = "linux"))`); system devices stay Windows-only. No down lane.

- [x] **Step 1: Failing tests:** in `skydive`: `pushed_samples_reach_the_fake_server_as_audio` (fake call sees `input_audio_buffer.append` or the engine's equivalent with non-silent audio); `resampling_16k_to_48k_keeps_length`. Build check: `cargo build -p skydive` in WSL `pe-ci` (`wsl -d pe-ci`) succeeds with audio.
- [x] **Step 2–5.**

### Task D2: The mixer, robot mic and owner mic

**Files:** Create `crates/skydive-roborock/src/mixer.rs`; modify `src/mic.rs`, `src/app.rs`, bin.

**Interfaces — Produces:** `pub struct Mixer` with `source(name) -> SourceHandle` (`push(&[i16])`, `set_gain(f32)`, `set_mute(bool)`, optional `set_gate(level: i16)`), 20 ms blocks to an `AudioIn`; soft limiter. Flags `--hear robot,owner,ours` (default `robot,owner`), `--owner-mic on|hold|off` (default `on` on Windows, `off` elsewhere), `--robot-mic-gate <level>` (default off). Owner mic on Windows via the existing system capture in the engine.

- [x] **Step 1: Failing tests:** `two_sources_sum_and_limit` (no sample clips past ±32767; a 0.9-full sine plus another stays under); `mute_and_gain`; `gate_passes_only_above_the_level`; `blocks_are_20_ms`; `hold_sends_only_while_the_key_is_held`.
- [x] **Step 2–5.**

### Task D3: `--view`

**Files:** Modify bin and `app.rs`; reuse `skydive-rtc` viewer pieces if they open a window, else draw with what the workspace already has.

- [x] **Step 1:** Test: with `--view` in a headless test, a frame tap receives the same frames the call encodes (count > 0, same size). The window itself is checked by hand.
- [x] **Step 2–5.** If a window needs a new dependency, say why in the commit (and prefer one already in `Cargo.lock`). **Track gate**, review, merge.

## Track E — R5: one CLI on every OS, CI (branch `track-e-r5`, after C and D merge)

### Task E0: The two flaky tests (can run first, any time)

**Files:** `crates/skydive-roborock/src/controls.rs` tests (`start_moves_and_stop_go_in_order`), the `portos-agent` `wifedive_cards` test.

- [x] Find why each flakes (systematic-debugging), fix the cause (no longer timeouts), loop each test 200 times locally green.

### Task E1: `skydive-windows` and a facade with no direct Windows edge

**Files:** Create `crates/skydive-windows`; modify `crates/skydive` (move desktop surface/input out), the dependency-rule test.

- [x] Tests: no direct Windows edge from the facade now (`skydive` has no `portos-windows-desktop` dependency; `skydive-windows` has it for `cfg(windows)` only); the allowlist reaches empty with the engine carve (library steps 1, 3, 4), a separate track, and each entry names the step that removes it; `skydive` builds on Linux; existing desktop tests pass from the new crate.

### Task E2: `skydive-cli`, binary `skydive`

**Files:** Create `crates/skydive-cli`; add exit code for `PLATFORM_UNSUPPORTED` in its own exit map and `docs/guides/cli.md` section.

**Interfaces — Produces:** `skydive run --desktop|--grid`, `skydive check`, `skydive sessions [show|rm]` (reusing C2's functions moved to a shared module in `skydive`), `[target.'cfg(windows)'.dependencies] skydive-windows`. On Linux/macOS `--desktop` exits with "desktop control is not available on Linux yet" (`data.reason = "PLATFORM_UNSUPPORTED"`). With the model, `--desktop` is refused (`DESKTOP_POLICY_MISSING`) until Permission/Activity land (controller ruling); `--desktop --no-agent` stays.

- [x] Tests: process tests for `--grid --no-agent` smoke, `--desktop` refusal off Windows (cfg-gated test), `sessions` listing.

### Task E3: CI

**Files:** `.github/workflows/ci.yml`.

- [x] Add a simulator smoke step `skydive-roborock --robot sim --no-agent --seconds 10` on all three OSes, a `skydive run --grid --no-agent` smoke step, and a Linux `docker build` of `docker/skydive-roborock` (no push). **Track gate**, review, merge.

## Track F — R6: the cloud image and injected tokens (branch `track-f-r6`)

### Task F1: `portos cloud token --export` and a token-only source

**Files:** `crates/portos` (CLI), `crates/portos-cloud` (source), `docs/guides/cli.md`, regenerated `docs/reference/cli.md`.

**Interfaces — Produces:** `portos cloud token --export` prints the access token alone (refreshing first if within 10 minutes of `expires_at`); `portos_cloud::TokenSource::file(path)` that reads a bearer token, never refreshes, and on expiry fails with the existing not-signed-in error; the principal comes from the token's `sub`.

- [x] Tests: export prints exactly one line, no other output; the token-only source never calls the refresh endpoint (fake server counts); an expired token gives not-signed-in (Review Focus 5).

### Task F2: `scripts/skydive-signin.py`

- [x] Reads `$CODEX_HOME/auth.json` (or `~/.codex/auth.json`), writes `{"access_token","account_id"}` JSON to stdout, nothing else; refuses (exit 2, stderr) if fields are missing. Test in `tests/python/test_skydive_signin.py` with a temp file; never prints a refresh token.

### Task F3: `check`, `--config`, JSON logs, exit codes, PIN file

**Files:** robot bin (after A and C merge), `docs/guides/skydive-library.md`.

**Interfaces — Produces:** `skydive-roborock check` (link or token file, endpoint bounds, chatgpt.com reachable, STUN public address, TURN relay; prints each round trip and the ChatGPT token's time left from its `exp`), `--config <robot.toml>` (endpoint, instructions, step sizes, session; CLI flags win), `--portos-token-file <path>`, `--log json`, `SKYDIVE_ROBOROCK_PIN_FILE`; exit codes: call ended 0, robot unavailable, not signed in, link revoked (distinct, documented).

- [x] Tests: `check` against fakes prints every rung OK; an expired token makes `check` say so and the run exit with the not-signed-in code; JSON log lines parse and contain no token/ID strings; config file values apply and flags override.

### Task F4: The image and the deploy guide

**Files:** `docker/skydive-roborock/Dockerfile`, `docs/guides/skydive-cloud-vm.md`.

- [x] Read-only root, non-root, `/data` and `/config` volumes, secrets at `/run/secrets/portos/token` and `/run/secrets/codex/auth.json`; `docker build` locally succeeds and `docker run … --version` exits 0; image under 150 MB (or the guide says the measured size). The guide holds the 7.3 `docker run`, the injection commands, and the 7.4 ladder. **Track gate**, review, merge.

## Track G — R7: the owner and the VM over WebRTC (branch `track-g-r7`, after D merges)

### Task G1: `answer` and `join`

**Files:** Create `crates/skydive-roborock/src/relay.rs`; modify bin.

**Interfaces — Produces:** `skydive-roborock answer` (reads one offer line from stdin, writes one answer line to stdout, then sends the panel frames and receives the owner's audio into the mixer's `owner` source over TURN), `skydive-roborock join <ssh-target> [--ssh <program>]` (runs `ssh <target> docker exec -i <container> skydive-roborock answer`, swaps the offer, shows the picture in the `--view` window, sends the local mic). `--ssh` exists so tests use a local program instead of ssh.

- [x] Tests: loopback with `skydive-turn`'s fake relay: `join` with `--ssh` pointing at the test binary running `answer` locally; the joiner receives frames and the answerer's owner source receives audio. No real network.
- [x] **Track gate**, review, merge.

## Track H — R0 tooling (branch `track-h-r0`, after A merges)

### Task H1: `skydive-roborock measure <check>`

- [x] Scripted checks from 8.1 (start time, stop mid-move, takeover, short moves, turn accuracy, square, chain smoothness, idle re-entry, go home) that record camera-frame differences and message times to a JSON report. Runs against the simulator in tests (`measure stop --robot sim` reports a stop time); on the robot only when the owner runs it. Not run on the robot here.

---

## Order and parallelism

Wave 1 (3 agents): A, C, F (F3 waits for A and C; F1, F2, F4 first).
Wave 2: B (after A), D, E0.
Wave 3: E1–E3 (after C, D), F3, G (after D), H (after A).
Each track: implementer agent in its own worktree → spec and quality review agent → fixes → workspace gate → merge into `main` and push.
