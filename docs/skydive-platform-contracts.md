# Skydive platform contracts

The interfaces between the roles in the [platform plan](skydive-platform-plan.md): the library host
(embedding program), the robot CLI, the operator's desktop and the desktop worker. Each section says
where the contract lives; the code and the linked guides win over this page if they disagree.

## 1. The `skydive` library host API

Source: [`crates/skydive/src/lib.rs`](../crates/skydive/src/lib.rs); behaviour in the
[library guide](guides/skydive-library.md). The host owns the pixels, the hands and the ears; the library
owns the call.

| Part | What the host supplies or gets | Rules |
| --- | --- | --- |
| Surface | `skydive::surface(Size)` returns a `Surface` and a `Frames` handle. The host pushes `Frame::Rgba` with `push`, `push_at` or `push_seen`. | Each side even, 64 to 4096. The newest picture wins; an older one than already pushed is dropped. `Frames::wanted()` says whether a call takes pictures. Sent at 30 fps, fitted to about 768 blocks of 32×32 ([guide](guides/skydive-library.md#the-surface)). |
| Input sink | The host implements `InputSink`: `pointer`, `button`, `wheel`, `key`, `text`. | Pointer in surface pixels. `Key` is portable (a virtual-key code). An `InputError` refuses a step and the model is told. Held input is released when the sink is dropped. |
| Pushed audio | `audio_in(rate)` returns an `AudioIn` and `Samples`; the host calls `push(&[i16])` about 20 ms at a time at the audio's own pace. | Mono, any rate; resampled to 48 kHz Opus. At most one second waits; `AudioIn::dropped` counts losses. No audio device is needed, so it works in a container. The library has no voice. |
| Store | `Store::on(dir)` (optional) holds the agent's tasks, notes and conversation in `dir/store`. | Takes `state.lock`; a second opener gets `StoreInUse`. A folder that cannot be written gives `StoreUnwritable`. Both before any call starts. Only the agent writes it ([guide](guides/skydive-library.md#saved-stores)). |
| Call | `start(config)` returns a `Call`; `run(&Stop, config)` blocks and returns a `Report`. | Errors carry an `ErrorKind`: `InvalidConfig`, `NotSignedIn`, `Unavailable`, `OutcomeUnknown`, `Transport`, `Ended`, `StoreInUse`, `StoreUnwritable`, `Internal`. |

Direction of dependency (target state, plan P1): the library takes frames, input and audio from the host
and depends on no desktop package. A host that wants a screen adds a desktop package for its own OS
(today `skydive-windows`); a host that wants a microphone adds a device package (today `skydive-sound`,
WASAPI on Windows). `skydive::microphone` is Windows-only today: it opens `skydive-sound`'s microphone,
which the facade pulls in on Windows only, and is to move out of the facade at a version boundary (plan
section 3).
The dependency guard is [`dependency_rule.rs`](../crates/skydive/tests/dependency_rule.rs).

## 2. The robot CLI: config, token files, exit codes

Source: [`exit.rs`](../crates/skydive-roborock/src/exit.rs) and the
[settings and exit-code section](guides/skydive-library.md#checks-settings-and-exit-codes) of the library
guide; deployment in the [cloud VM guide](guides/skydive-cloud-vm.md).

**Config file** (`--config robot.toml`): every key optional, a flag wins over the file, relative paths are
relative to the file, unknown keys are refused, and secrets are never values, only the files that hold
them.

| File | Key or flag | Holds | Handling |
| --- | --- | --- | --- |
| Port OS token | `portos_token_file`, `--portos-token-file` | The short-lived Port OS access token, from `portos cloud token --export` | Re-read when it changes, so a supervisor can replace it atomically. Expired or refused: exit 11. |
| ChatGPT sign-in | `codex_auth`, `CODEX_HOME` | `auth.json` | Re-read once on a 401. Expired or missing: exit 11. |
| Camera PIN | `pin_file`, `SKYDIVE_ROBOROCK_PIN_FILE` | The camera PIN, only if Port OS has none saved | Never an argument; `SKYDIVE_ROBOROCK_PIN` is refused (exit 2). |
| Relay credentials | `turn_credentials` | `{"username", "password"}` for the TURN relay | Static today. Unreadable or refused: exit 3. |

Logs with `--log json` are one object per line and never hold tokens, the PIN, or endpoint, route or
principal IDs.

| Exit | Meaning | Supervisor action |
| --- | --- | --- |
| 0 | Call ended, stopped before first picture, or `check` passed | none |
| 1 | Other failure (network, model service, recording) | restart |
| 2 | Usage error | fix the command |
| 3 | Config or a file it names unreadable or invalid | fix the file |
| 6 | Outcome unknown: a robot message may have arrived | inspect the robot first; no restart |
| 10 | Robot unreachable, remote control refused, or camera did not start | restart |
| 11 | Not signed in | inject a fresh token |
| 12 | Port OS link revoked | `portos cloud link` |
| 13 / 14 / 15 | Session in use / store unwritable / saved by a newer version | no restart |
| 130 | Second Ctrl-C | none |

Every failure is a typed error with `data.type` and `data.reason`; the last JSON line is an `exit` event
carrying them. A side-effecting call that may have reached the robot is exit 6, never a retry-safe code.

## 3. `join` and `answer` signalling

Source: [`relay.rs`](../crates/skydive-roborock/src/relay.rs); behaviour in the
[library guide](guides/skydive-library.md#talking-to-a-run-far-away-join-and-answer) and the
[cloud VM guide](guides/skydive-cloud-vm.md#talk-to-the-run-from-your-desktop). Signalling is one JSON line
each way over the SSH pipe; media goes only through the TURN relay.

| Direction | Line | Notes |
| --- | --- | --- |
| `join` to `answer` | `{"skydive":"offer","v":1,"sdp":...}` | Read by `answer` within 30 s. |
| `answer` to `join` | `{"skydive":"answer","v":1,"sdp":...,"hears_owner":bool}` | A missing `hears_owner` means false. |
| `answer` to `join`, last | `{"skydive":"stopped","v":1,"reason":"relay_lost"\|"relay_not_connected"}` | Written when the relay watch stopped the run. |

A line of another version is refused. Lines carry SDP and the stop reason only, never a token or the relay
password. Any other standard-output line from the far run is passed through as a `remote` event. Timings:
10 s of silence after connecting is `relay_lost`; no media 30 s after the answer is
`relay_not_connected`. Failure reasons on the `join` side: `RELAY_NO_ANSWER`, `RELAY_NO_OFFER`,
`RELAY_SSH_FAILED`, `RELAY_LOST`, `RELAY_NOT_CONNECTED`, `RELAY_REMOTE_FAILED`; the exact exit codes are in
`exit.rs`.

## 4. The desktop contract package

[`portos-desktop-contract`](../crates/portos-desktop-contract/src/lib.rs) (plan P1 step 2, PR 99) has no
dependencies, OS code or policy. With it, the engine and input packages build without the Win32 package on
other OSes. `portos-windows-desktop` re-exports its items. Screen geometry has not moved.

| Module | Public items |
| --- | --- |
| `keys` | `Key`, `virtual_key`, `chord`, `shortcut`, `shortcut_keys`, `HeldPress`, `SHORTCUT_MODIFIERS`, `DEFAULT_SHORTCUT`, `PRESS_KEYS`. Codes are Windows virtual-key codes; another OS's adapter maps them. |
| `input_timing` | `StepTimes`, `STEP_BUCKETS`: how long each input step took. |

Policy stays in the plugin engine
([computer-use contract](computer-use-contract.md)); an OS adapter only reports what it sees and does what
it is told.
