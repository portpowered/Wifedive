# Skydive milestones M1–M4 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** Build the `skydive` facade over today's engine (M1), a simulated robot in a simulated world driven through an on-screen panel (M2), the agent driving it (M3), and the agent driving the owner's real Roborock through Port OS Cloud from a container (M4).

**Architecture:** Five tracks in five new or separate units, so they can be built in parallel and merged one by one: `crates/skydive` (facade over `portos_skydive::session::Session::start` and its `SessionDeps` seam), `crates/skydive-sim` (pure world, robot rules and first-person renderer), `crates/skydive-rtc` (str0m camera peers with openh264 and Opus), `crates/skydive-turn` (sans-IO TURN client), `crates/portos-cloud` `controller` module (send a capability message to a route and wait for its reply). `crates/skydive-roborock` joins them: the `Robot` trait, the simulated and Port OS robots, the panel, sounds, recorder, timeline, CLI and Dockerfile.

**Tech Stack:** Rust 1.100 (edition 2024), str0m 0.25 (`rust-crypto`), openh264 0.9 (already in `Cargo.lock`), opus 0.4 (already in `Cargo.lock`), serde_json, reqwest (rustls), tracing.

**Spec:** `docs/superpowers/specs/2026-12-19-skydive-embeddable-library-design.md` (sections 5, 11, 11.1, 12 milestones, 15.3).


**Status (2026-12-23):** every task here is merged on `main`; the live results are in [the Azure test log](../../development/skydive-azure-tests.md).
## Global Constraints

- Build, test, clippy (`-D warnings`) and fmt (width 140) green on every merge; each track runs tests only for the crates it changed; the controller runs the full `cargo test --workspace` once at merge. At most about 6 cargo builds at once.
- Wifedive's behaviour and its tests do not change. `portos-skydive` gets at most visibility changes (`pub(crate)` to `pub`) and no behaviour change.
- No new crates downloaded: every dependency must already be in `Cargo.lock` (openh264, opus, str0m, reqwest, serde, hmac/sha1/crc32fast only if already locked; otherwise hand-write). `Cargo.lock` changes only through cargo.
- Workspace lints: `unsafe_code = "forbid"`, no `unwrap`/`expect`/`panic` outside tests.
- Credentials (Codex tokens, Port OS tokens, TURN passwords, ICE ufrag/pwd, SDP) are never logged or printed; real Codex credentials go only to `https://chatgpt.com`.
- No file is written unless a path was passed in (recording directory, store directory).
- Tests: no fixed sleeps to wait for state (deadline loops), no shared paths (tempdirs), no leaked threads or child processes.

## Review Focus

1. A frame pushed with a different size from the surface's: scaled into the surface's picture, never a panic or a refused call.
2. A move sent while another runs (model double-clicks, hold repeat racing a reply): `MoveInProgress`, the panel stays consistent, no second move queued.
3. The robot's camera drops mid-call: the panel shows "camera lost" over the last picture and the call goes on; moves still work.
4. Ctrl-C during a move: the call ends, no new move is sent, the remote-control session is ended, nothing is left running.
5. A refused or expired Port OS token: a typed error naming sign-in, never a token in the message.

---

## Track A: `crates/skydive` — the facade (M1, controller)

### Task A1: Crate, errors, credentials, config, start and the call handle

**Files:** Create `crates/skydive/Cargo.toml`, `src/lib.rs`, `src/error.rs`, `src/config.rs`, `src/call.rs`, `src/credentials.rs`; Test `crates/skydive/tests/fake_call.rs`.

**Interfaces — Produces:**
- `pub struct Error { pub kind: ErrorKind, pub reason: Option<String>, message: String }`; `pub enum ErrorKind { InvalidConfig, NotSignedIn, Unavailable, Transport, OutcomeUnknown, Ended, Internal }`; `impl From<portos_jsonrpc::RpcError> for Error`.
- `pub enum Credentials` with `Credentials::codex()`, `codex_file(path)`, `token(access: String, account: String)`, and `#[doc(hidden)] fake()` for tests.
- `Config::builder() -> ConfigBuilder` with `.surface(Surface)`, `.input(impl InputSink)`, `.instructions(impl Into<String>)`, `.credentials(Credentials)`, `.endpoint(String)` (test servers only), `.loopback()` (test transport on 127.0.0.1), `.recording(PathBuf)`, `.build() -> Result<Config, Error>`.
- `pub fn start(config: Config) -> Result<Call, Error>`; `pub fn run(stop: &Stop, config: Config) -> Result<Report, Error>` (blocks until the call ends or `stop.stop()`).
- `Call::say(&self, text: &str) -> Result<(), Error>`, `Call::status(&self) -> Status`, `Call::poll_events(&mut self, out: &mut Vec<Event>)`, `Call::is_finished(&self) -> bool`, `Call::end(self) -> Report`.
- `pub enum Event { Connecting, Open, Thinking(bool), Action(ActionEvent), Closed { reason: String } }`; `pub struct ActionEvent { pub kind: String, pub received: Instant, pub done: Option<Instant>, pub frame_captured: Option<Instant> }`.

- [x] Write `tests/fake_call.rs::a_call_through_the_facade_opens_and_ends` against `portos_testkit::skydive::FakeSkydive`: build a config with a 640×360 surface, a recording sink, `Credentials::fake()`, `.endpoint(fake.endpoint())`, `.loopback()`; push frames while `wanted()`; assert `Event::Open` within the deadline, then `call.end()` returns a report with `reason == "user_stop"`.
- [x] Run it: fails (crate missing).
- [x] Implement `start` by building `SessionDeps` as `crates/portos-skydive-session/tests/call/mod.rs::deps` does (memory store, `NoHooks`, `NoDesktop`, `FakeOverlay`), with the profile's `context` set from `instructions`, media from the surface (Task A2) and input from the sink (Task A3). Status and events come from `SessionHandle::status()` on a small watcher thread.
- [x] Run the test: passes. Run `cargo test -p skydive`, clippy, fmt.
- [x] Commit.

### Task A2: Surface, `Frames`, and the pushed-frames video lane

**Files:** Create `crates/skydive/src/surface.rs`, `src/encode.rs`; Modify `crates/portos-skydive-session/src/edge/mod.rs` (visibility of `MediaCtx`, `MediaStart`, `MediaSignals`, `InspectCell`, `MediaCounts`, `tell_capture` and the media helpers only, if not already public). Test: `crates/skydive/src/surface.rs` unit tests.

**Interfaces — Produces:** `pub fn surface(size: Size) -> (Surface, Frames)`; `pub struct Size { pub width: u32, pub height: u32 }`; `Frames::wanted(&self) -> bool`, `Frames::push(&self, Frame<'_>)`, `push_at(&self, Frame<'_>, captured: Instant)`, `push_seen(&self, Frame<'_>, captured: Instant, seen: u64)`, `Frames::latest_seen(&self) -> u64`; `pub enum Frame<'a> { Rgba { width, height, stride, pixels: &'a [u8] }, Bgra { .. } }`.

- [x] Unit tests: `newest_frame_wins` (two pushes, one taken), `a_frame_of_another_size_is_scaled_into_the_surface` (Review Focus 1), `an_older_capture_time_is_dropped`.
- [x] Implement the lane as `edge::media::Synthetic` does (wait for `signals.connected`, pace on the session clock at up to 10 fps, STIME and `CaptureMark` from one instant, keyframe on `signals.keyframe` and on inspect), but the picture comes from the newest pushed frame, converted to I420 and encoded with openh264 (`openh264::encoder::Encoder`, constrained baseline, no B-frames, one frame in flight, bitrate capped). The access unit goes out as Annex B with the STIME SEI first, built with `portos_skydive_transport::synthetic::{stime_sei, annex_b}`. Surface sizes for `MediaStart::sizes` come from `portos_skydive_media::geom` rules with a long side of at least 1024 (design 5.3).
- [x] Tests pass; commit.

### Task A3: Public input: `InputSink`, `Key`, `Button`

**Files:** Create `crates/skydive/src/input.rs`. Test: unit tests in the same file.

**Interfaces — Produces:** `pub trait InputSink: Send + 'static { fn pointer(&mut self, x: u32, y: u32) -> Result<(), InputError>; fn button(&mut self, b: Button, down: bool) -> Result<(), InputError>; fn wheel(&mut self, dx: i32, dy: i32) -> Result<(), InputError>; fn key(&mut self, key: Key, down: bool) -> Result<(), InputError>; fn text(&mut self, text: &str) -> Result<(), InputError>; fn acknowledged(&self) -> u64 { 0 } }`; `pub enum Button { Left, Right, Middle }`; `pub struct Key(u16)` with `ARROW_UP`, `ARROW_DOWN`, `ARROW_LEFT`, `ARROW_RIGHT`, `SPACE`, `ENTER`, `ESCAPE`, `TAB`, `BACKSPACE`, `Key::digit(u8)`, `Key::letter(char)`, `Key::vk(self) -> u16`; `pub struct InputError(pub String)`.

- [x] Tests: `pointer_positions_are_surface_pixels` (the adapter maps the engine's `ScreenPx` on a `DisplayRect(0,0,w,h,96)` straight through), `char_key_becomes_a_key_or_text`, `arrow_keys_round_trip_their_vk`.
- [x] Implement an adapter `SinkAdapter<S: InputSink>` that implements `portos_skydive_input::sink::InputSink` (`char_key` maps letters and digits to `key`, anything else to `text`; `pause` sleeps), and plug it into `SinkLane` with `FixedMap(Mapper::new(DisplayRect::new(0,0,w,h,96)))`.
- [x] Tests pass; commit.

### Task A4: Audio in and out (needed by M4)

**Files:** Create `crates/skydive/src/audio.rs`.

**Interfaces — Produces:** `pub fn audio_in() -> (AudioIn, Samples)`; `Samples::push(&self, pcm: &[i16])` (48 kHz mono); `pub trait AudioOut: Send + 'static { fn play(&mut self, pcm: &[i16]); }`; `ConfigBuilder::audio_in(AudioIn)`, `.audio_out(impl AudioOut)`.

- [x] Test `pushed_samples_reach_the_server` with `FakeSkydive`'s audio counters.
- [x] Implement an `AudioStart` over the engine's audio edge (`edge::audio`), fed from a ring the host pushes into, and handing the speaker lane's PCM to `AudioOut`.
- [x] Commit.

**Merge M1:** full gate, PR, merge to main.

---

## Track B: `crates/skydive-sim` — simulated world and robot (subagent)

**Interfaces — Produces:**
- `pub struct World` with `World::demo() -> World` (an 8 m × 6 m room: walls, a couch, a table, a dock at (0.5, 0.5), a red ball at (6.5, 4.5)); `World::is_free(&self, x: f64, y: f64, radius: f64) -> bool`.
- `pub struct Bounds { min_velocity: f64 (-0.3), max_velocity: f64 (0.3), min_omega: f64 (-1.57), max_omega: f64 (1.57), min_duration_ms: u32 (100), max_duration_ms: u32 (10_000), duration_increment_ms: u32 (100) }` (all `pub`).
- `pub struct Pose { pub x: f64, pub y: f64, pub heading: f64 }` (radians, 0 = +x, positive = left/counter-clockwise).
- `pub struct SimRobot` with `new(world: World, bounds: Bounds) -> Self`, `start_session(&mut self, now: Duration) -> Result<(), SimError>`, `end_session(&mut self)`, `begin_move(&mut self, now: Duration, velocity: f64, omega: f64, duration_ms: u32, seq: u64) -> Result<(), SimError>`, `advance(&mut self, now: Duration) -> Option<MoveOutcome>` (integrates in 10 ms steps, stops at obstacles, returns the outcome when the move's duration has passed), `pose(&self) -> Pose`, `moving(&self) -> bool`, `begin_sound(&mut self, now: Duration, len: Duration) -> Result<(), SimError>`, `render(&self, width: u32, height: u32, out: &mut Vec<u8>)` (RGBA, first-person view from the robot's camera, 70° field of view; walls by colour, floor and ceiling gradients, the ball and the dock as sprites, distance shading).
- `pub enum SimError { MoveInProgress, NotActive, OutOfRange(String), NotCarriedOut { distance_m: f64, turned_deg: f64, pose: Pose }, SoundBusy }`; `pub struct MoveOutcome { pub seq: u64, pub result: Result<MoveResult, SimError> }`; `pub struct MoveResult { pub pose: Pose, pub distance_m: f64, pub turned_deg: f64 }`.
- Rules from the Port OS remote-control spec: a move while another runs is `MoveInProgress` and changes nothing; duration not a multiple of `duration_increment_ms` or outside bounds is `OutOfRange`; a move with velocity must cover at least 0.05 m and a turn in place at least 5° or it is `NotCarriedOut` with measured values; 30 s without a move drops remote control and the next move re-enters it (adds 2 s); `begin_move` before `start_session` is `NotActive`.

Tasks (each TDD, commit after each): B1 world and collision; B2 robot rules and kinematics (tests for every rule above, including `forward 0.2 m/s for 5000 ms covers about 1 m` and `omega 0.785 for 2000 ms turns about 90°`); B3 renderer (tests: `render` fills exactly `w*h*4` bytes; facing the ball puts red pixels near the centre column; a wall in front fills the centre column with the wall colour; deterministic output for the same pose).

## Track C: `crates/skydive-rtc` — camera peers (subagent)

**Interfaces — Produces:**
- `pub struct IceServer { pub urls: Vec<String>, pub username: Option<String>, pub credential: Option<String> }` (`Debug` hides the credential).
- `pub trait PacketPath: Send + 'static { fn candidates(&self) -> Vec<str0m::Candidate>; fn send(&mut self, from: SocketAddr, to: SocketAddr, data: &[u8]) -> io::Result<()>; fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<Option<(SocketAddr, SocketAddr, usize)>>; }` with `UdpPath::bind(host: IpAddr) -> io::Result<UdpPath>` (host candidate).
- Viewer (controller side, offerer): `Viewer::offer(path: Box<dyn PacketPath>, opts: ViewerOptions) -> Result<(Viewer, String), RtcError>` (H.264 recvonly video, Opus sendrecv audio, `SINGLE_PEER`, full ICE in the offer); `Viewer::accept(self, answer_sdp: &str) -> Result<ViewerSession, RtcError>`; `ViewerSession::frames(&self) -> Receiver<VideoFrame>` (`VideoFrame { rgba: Vec<u8>, width: u32, height: u32, received: Instant, rtp_time: u32 }`, decoded with openh264, newest wins when the receiver is slow); `audio(&self) -> Receiver<AudioChunk>` (`AudioChunk { pcm: Vec<i16>, received: Instant }`, 48 kHz mono, 20 ms); `send_audio(&self, pcm: &[i16])`; `on_packet(&self, f: impl FnMut(MediaPacket) + Send + 'static)` (`MediaPacket { kind: MediaKind, at: Instant, rtp_time: u32, data: Vec<u8> }`, H.264 Annex B access units and Opus packets as received, for recording); `stats(&self) -> RtcStats { rtt_ms: Option<f64>, video_frames: u64, audio_packets: u64, bytes_in: u64, bytes_out: u64 }`; `connected(&self) -> bool`; `close(self)`.
- Streamer (simulated robot side, answerer): `Streamer::answer(path: Box<dyn PacketPath>, offer_sdp: &str) -> Result<(StreamerSession, String), RtcError>`; `StreamerSession::push_frame(&self, rgba: &[u8], width: u32, height: u32)` (openh264 encode, low-latency settings), `push_audio(&self, pcm: &[i16])`, `audio(&self) -> Receiver<AudioChunk>`, `connected(&self) -> bool`, `close(self)`.
- `pub enum RtcError { Sdp(String), Io(io::Error), Codec(String), Closed }`.

Tasks: C1 codecs (openh264 encode/decode round trip of a test pattern: decoded size equals input size and mean error small; Opus encode/decode round trip of a 440 Hz tone); C2 Streamer and Viewer over loopback (test: a Viewer and a Streamer on 127.0.0.1 connect, 30 pushed frames arrive decoded, audio flows both ways, `on_packet` sees H.264 access units; no thread left after `close`); C3 stats (RTT from ICE/RTCP when str0m exposes it).

## Track D: `crates/skydive-turn` — TURN client (subagent)

**Interfaces — Produces:** sans-IO `TurnClient::new(server: SocketAddr, username: String, password: String) -> TurnClient` with `poll_transmit(&mut self) -> Option<(SocketAddr, Vec<u8>)>`, `handle_input(&mut self, from: SocketAddr, data: &[u8], now: Instant) -> Option<TurnEvent>`, `handle_timeout(&mut self, now: Instant)`, `poll_timeout(&self) -> Option<Instant>`, `allocate(&mut self, now: Instant)`, `create_permission(&mut self, peer: IpAddr, now: Instant)`, `send_to(&mut self, peer: SocketAddr, data: &[u8]) -> Result<(), TurnError>` (Send indication, or ChannelData once a channel is bound), `relayed_addr(&self) -> Option<SocketAddr>`; `pub enum TurnEvent { Allocated(SocketAddr), PermissionCreated(IpAddr), Data { peer: SocketAddr, data: Vec<u8> }, Failed(TurnError) }`. Plus a blocking `TurnSocket::allocate(local: UdpSocket, server: SocketAddr, username, password, timeout) -> Result<TurnSocket, TurnError>` with `relayed_addr()`, `send_to(data, peer)`, `recv_from(buf, timeout) -> io::Result<Option<(usize, SocketAddr)>>`, background refresh of allocation (600 s lifetime, refresh at half) and permissions (300 s).
- RFC 8656 subset: long-term credentials (401 with REALM and NONCE, then MESSAGE-INTEGRITY with key = MD5(username:realm:password), 438 stale nonce retry), FINGERPRINT, XOR-RELAYED-ADDRESS, REQUESTED-TRANSPORT UDP, LIFETIME, CreatePermission, Send/Data indications, ChannelBind and ChannelData, Refresh. Hand-write MD5/HMAC-SHA1/CRC32 only if those crates are not already in `Cargo.lock`.

Tasks: D1 STUN codec (encode/decode, MESSAGE-INTEGRITY and FINGERPRINT against RFC 5769 test vectors); D2 the client state machine (tests against an in-process fake TURN server: 401 then success, stale nonce, permission, data both ways, refresh timers); D3 `TurnSocket` over UDP loopback with the fake server relaying to a peer socket.

## Track E: `crates/portos-cloud` controller client (subagent)

**Interfaces — Produces:** `pub mod controller` with `Controller::from_link(paths: &portos_config::Paths?) -> Result<Controller, ControllerError>` (this computer's stored Port OS link and token refresh, as `portos-cloud`'s gateway uses), `Controller::send(&self, route: &str, interface: &str, message: &str, body: serde_json::Value, timeout: Duration) -> Result<serde_json::Value, ControllerError>` (synchronous reply, as the Go CLI's `port message send` with waitForResult), `Controller::endpoint(&self, endpoint_id: &str) -> Result<serde_json::Value, ControllerError>` (to read the remote-control configuration bounds), `pub enum ControllerError { NotLinked, Unauthorized, Refused { code: String, message: String }, Timeout, OutcomeUnknown, Http(String) }`. The Go CLI (`portos-backend/cli/internal/commands/command_message.go`, `command_move.go`, `internal/transport`) and `portos-backend/api` are the reference. Tests against a scripted HTTP server; tokens never in errors or logs.

## Track F: `crates/skydive-roborock` — the robot controller (M2–M4, controller)

**Interfaces — Consumes:** A1–A4, B, C, D, E. **Produces:** `pub trait Robot: Send + Sync { fn bounds(&self) -> Bounds; fn start_session(&self) -> Result<(), RobotError>; fn move_and_wait(&self, m: MoveCmd) -> Result<MoveResult, RobotError>; fn end_session(&self) -> Result<(), RobotError>; fn open_camera(&self, offer_sdp: &str) -> Result<CameraAnswer, RobotError>; fn close_camera(&self) -> Result<(), RobotError>; }`; `CameraAnswer { sdp: String, ice_servers: Vec<IceServer> }`; `SimulatedRobot` (B + C's Streamer, rendering at 15 fps), `PortOsRobot` (E + C's Viewer + D).

Tasks: F1 panel (compose camera picture, buttons, status line "move #N running · last done #M · clock", hit-testing, a 5×7 bitmap font; tests on hit-testing and the status line pixels); F2 controls (click = one step, hold = back-to-back moves until release, keys arrows/1–3, `MoveInProgress` handling, `acknowledged()` = last finished move; tests with `SimulatedRobot`); F3 sounds (Happy/Sad/Alarm synthesized at 48 kHz, mixed into the camera session's outgoing audio, mic gated while playing); F4 recorder (into a directory passed in: `camera.h264`, `camera-audio.opus.jsonl`, `sent.h264`, `agent-audio.wav`, `timeline.jsonl`, all stamped on one clock) and timeline (per action: frame captured, sent, action received, move sent, reply, pose change, first frame after; network RTTs; model time estimated); F5 CLI `skydive-roborock --robot sim|portos --route <id> --instructions <file> --record <dir> --script <file> --no-agent` (M2: script or keyboard drives the panel; M3: the agent drives); F6 `PortOsRobot` and live run (M4); F7 `Dockerfile` and `docker/README.md` (M4).

**Merges:** M1 after Track A; M2 after B, C, F1–F5 (no agent); M3 after a live agent run in the simulator; M4 after D, E, F6–F7 and a live run on the Roborock.
