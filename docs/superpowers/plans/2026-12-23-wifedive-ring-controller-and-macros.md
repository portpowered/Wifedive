# Wifedive implementation plan — Ring controller, macros and audio

December 23, 2026 · Design agreed in principle · [Implementation and measured results](../../development/ring-cli.md#ring-controller-and-lifecycle-checks)

## 1. Goal and operating model

**An agent should be able to teach itself new physical and audio behaviors using the visible interface alone.** It should be able to try a gesture, observe the result, adjust the timing, save it, and reuse it days later. Keep the same controls available to a person and an agent. Preserve the CLI for automation.

Use the Roborock appearance, macro writer and paged library as the baseline. Adapt the movement vocabulary and preview to a camera head. Add synchronized movement and sound, continuous turns, and piano output over the connected device.

Use the [device-first test scenarios and baseline results](2026-12-23-wifedive-ring-test-scenarios.md) for acceptance. Each scenario names its execution environment, action and expected observation.

### Two CLI use cases, one foundation

| | Application control | Mac computer control |
|---|---|---|
| Existing entry point | `wifedive run --application ring-camera --endpoint-id "$RING_ID" --session-id room` | `wifedive computer-use --app-id com.apple.TextEdit` |
| Who drives | A Skydive call, or local operation with `--no-agent` | An agent issuing local JSON-RPC requests to the computer-use engine |
| Visual scope | The active Wifedive panel, rendered into an app-owned pixel buffer | An authorized native Mac window, subject to the computer-use policy |
| Input destination | Application events, UI controls and the selected device adapter | Native window actions through the plugin engine and macOS backend |
| Audio | Selected device stream where available. No Mac microphone or arbitrary system audio | No implicit reuse of the Ring microphone or speaker |
| Display dependency | Headless by default. `--view` adds a local viewer | Requires an appropriate macOS session, window and permissions |
| Authority | Configured device controls, enabled Wifedive tabs and session data | Explicit application grants, OS permissions and policy checks |

Application mode exposes **one active panel at a time**. The selected camera, Piano, Clicker and Notes can share a workspace. Switching tabs changes the visual surface sent to Skydive. The camera connection and incoming audio can remain active on another tab. A pin, recording, saved message or note can expose data previously captured in that workspace. The scope is the Wifedive workspace, not a hard isolation boundary between its tabs.

The current application path creates a 960 × 640 surface, publishes the panel's own RGBA frames on demand and sends input to its internal queue. Desktop screenshots, window occlusion and monitor resolution do not supply those frames. The app currently targets a 33 ms draw interval. The optional local viewer runs in the same loop and targets 30 fps, so it can still slow the loop. Camera frame rate, panel renders, encoded frames, network delivery, recording cadence and physical display refresh are distinct measurements.

The current Mac computer-use command is a separate, window-scoped JSON-RPC channel. A caller must drive it. The generic `run --desktop` model path is unavailable on Mac. Supporting both CLI workflows does not require enabling an unrestricted desktop agent.

### Required architectural boundaries

- Share CLI conventions, typed errors, lifecycle handling, observability and reusable session and media abstractions where appropriate. Use separate frame sources, input sinks, authorization and teardown for each mode.
- Keep a single authoritative application state. Deliver its newest frame independently to the model, optional viewer and recorder. Never let a slow viewer block model input, camera capture, safety stops or audio. Keep UI work on the required Mac thread and use bounded queues or a latest-frame buffer.
- Keep device media on its own clock. A 120 Hz display must not duplicate camera acquisitions. A minimized viewer must not suspend the agent. Expose device, render, encode, send, present and recording rates separately in diagnostics.
- Track the first decoded camera frame and subsequent media health independently of the active tab. Exiting on Notes before the first camera draw currently risks a false video failure. Test immediate tab changes alongside a control that waits for visible video. Distinguish an undrawn feed from a genuinely missing feed.
- Never fall back from a failed app session to real desktop capture or native keyboard and pointer control. A tab switch, macro, session restore or CLI alias must never grant Mac control.
- Keep native policy in [the computer-use engine](../../../crates/portos-computer-use/src/lib.rs). Backends only observe and execute authorized operations. Follow the [computer-use contract](../../computer-use-contract.md).
- Validate both CLI paths independently. Application mode must run without Screen Recording or Accessibility access. Computer use must honor grants and deny out-of-scope actions. Keep explicit device controls separate from desktop permissions.

Current entry points are [CLI dispatch](../../../crates/skydive-cli/src/main.rs), [application loop](../../../crates/skydive-cli/src/apps.rs), [application input](../../../crates/skydive-cli/src/apps/input.rs) and [Mac computer use](../../../crates/skydive-cli/src/computer.rs).

## 2. Controller appearance and layout

Use the existing [Roborock driving panel](../specs/skydive-part2/panel-driving.svg), [movement writer](../specs/skydive-part2/writer-new-moves.svg), [sound writer](../specs/skydive-part2/writer-sound.svg) and [edit/delete state](../specs/skydive-part2/writer-edit-delete.svg) as the visual references. Keep the camera visible while authoring, previewing and playing macros.

```text
┌─────────────────────────────────────────────────────────────────────┐
│ RING CAMERA        Connected      Audio ON      Save image   Record │
├────────────────────────────────────────────┬────────────────────────┤
│                                            │ [   Up   ] [  Down  ] │
│                                            │ [  Left  ] [ Right  ] │
│                                            │ [  Step  ] [  Hold  ] │
│                                            │ [  STOP  ] [  Home  ] │
│                                            │                        │
│              LIVE CAMERA                   │ MACROS  New  Edit  Rec │
│                                            │ All  Moves Sound Combo │
│                                            │                        │
│                                            │ [*~Nod   ] [*~Shake ] │
│                                            │ [*♪Happy ] [*♪Sad   ] │
│                                            │ [ +Hello ] [ ♪Chirp ] │
│                                            │ [ ~Look  ] [ +Think ] │
│                                            │                        │
│                                            │ [ < ]  1 of 4   [ > ] │
├────────────────────────────────────────────┤                        │
│ MOVE   [ R0.3 U0.2 W0.5 HOME       ] [Go]  │ PAN       +12° est.    │
│ NOTES  [ droid curious 1.5       ] [Play]  │ TILT       +5° est.    │
│                                            │ SPEAKER   Camera       │
├────────────────────────────────────────────┴────────────────────────┤
│ Idle · Camera 84 ms · Audio connected · 28 macros                   │
├─────────────────────────────────────────────────────────────────────┤
│   Ring Camera    │   Lights   │   Piano   │  Clicker  │   Notes    │
└─────────────────────────────────────────────────────────────────────┘
```

The sketch shows example data and possible tabs. Only show tabs available in the current workspace. Use the Roborock bitmap typography, borders, spacing and button states. Keep the status line and bottom navigation legible in the encoded agent frame.

| Element | Treatment |
|---|---|
| Directions | Roborock blue |
| Audio macros | Green and a sound marker |
| Movement macros | Teal and a motion marker |
| Combined macros | Purple and a combined marker |
| Stop | Red, always visible during execution |
| Home | Purple, labeled separately from macros |
| Focus, selected filter or active control | Yellow with a visible label |
| Unavailable controls | Gray, with an explanation |
| Camera background | Black |

Use the same geometry for drawing and hit testing. Make names, selection, recording state, page number, speaker destination and errors clear without relying on color alone.

## 3. Movement controls and Port OS capabilities

### Interaction

Default to automatic tap versus hold. Offer explicit Step and Hold overrides if needed for accessibility or deterministic agent input. The labels describe input behavior. Ring has a fixed motor speed.

| Action | Intended behavior |
|---|---|
| Quick click | Release before the hold threshold sends one discrete step |
| Press and hold | Crossing the threshold starts one continuous turn, without an initial step |
| Release or pointer leaving the button | Stop that turn immediately and clear held state |
| Switch tabs, lose focus, close viewer or lose input ownership | Cancel held movement and send Stop |
| Agent disconnect, stale input or session shutdown | Stop active motion, cancel pending actions and release resources |
| STOP | Interrupt playback, clear queued commands and stop active movement and associated audio |
| Home | Use the estimated orientation at connection time as the return target |

Tune the hold threshold from measured local and agent input. In explicit Step mode, each click produces one step. In explicit Hold mode, pressing starts continuous motion and releasing stops it. Do not let an old release event stop a newer gesture.

### Transport and calibration

| Port OS method | Use |
|---|---|
| `camera/step-ptz` | Existing discrete steps, approximately 15° each on the tested camera |
| `camera/move-ptz` | Continuous holds and duration-based macro turns using fractional seconds |
| `camera/stop-ptz` | Stop the active axis or both axes in the same live RTC session |

Read endpoint capabilities before presenting continuous controls. Retain step controls for step-only cameras. The Port OS camera schema allows timed turns of 0.1–60 seconds. The Ring implementation rejects reduced speeds. It estimates position from commands and timing. Do not promise precise absolute positioning, variable motor speed or acceleration control.

The Ring integration's calibration for the tested model uses approximately 34°/s horizontally and 42°/s vertically. These values describe travel during a continuous turn. A 100 ms request is a protocol minimum, not a measured precision guarantee.

| Requested duration | Estimated pan | Estimated tilt |
|---|---:|---:|
| 100 ms | 3.4° | 4.2° |
| 200 ms | 6.8° | 8.4° |
| 300 ms | 10.2° | 12.6° |
| 500 ms | 17° | 21° |
| 1 second | 34° | 42° |

Verify against the deployed adapter. The sibling Port OS repository contains the camera contract in `packages/reference-data/generated/public/docs/references/capability-interfaces/camera.yaml`, the Ring implementation in `integrations/portos-plugins/ring/ptz.go` and calibration notes in `integrations/portos-plugins/ring/internal/pan_tilt/vocabulary.yaml`.

### Reliability and tracking

- Dispatch movement asynchronously. Prioritize release and Stop over queued actions. Keep receiving video, microphone audio and input while waiting for acknowledgements.
- Handle release before the start acknowledgement. Invalidate pending starts, stop a late start, and bound motion if input disappears. Use a provider-enforced duration limit where supported plus a local watchdog. Verify that stop requests can reach Port OS while another request is outstanding.
- Keep the active session ID and a generation for each gesture. Discard stale completions. If a side effect may have occurred without a usable reply, return `OUTCOME_UNKNOWN`. Never blindly replay an uncertain turn.
- Track signed pan and tilt using receipts and actual measured durations. Handle interrupted turns, travel limits and reference changes. Replace the current step-only home calculation when timed and discrete movements are mixed. Display uncertainty and let the user re-establish a reference.
- Compare the starting view with a settled frame after Home. Allow for video lag after motor acknowledgement and capture the final return in recordings. A reconnect establishes a new origin.
- Preserve existing color tracking. Use fresh frames, a central dead zone, target persistence and a bounded correction rate. Test smoother timed corrections against the step baseline. Stop on stale video, lost targets, travel limits or manual override.
- Calibrate the shortest reliable motion, start and stop latency, overshoot, repeated gesture drift and camera feedback delay on the physical device before choosing defaults.

## 4. Paged macro library

Keep the library on the right beneath the drive controls. Reuse the Roborock library's interaction model, including eight slots per page, two columns, four rows, page arrows, a visible page count and pinned entries first.

```text
┌──────────────────────────────┐
│ MACROS    [New] [Edit] [Rec] │
│ [All] [Moves] [Sound] [Combo]│
│                              │
│ [*~Nod   ] [*~Shake    ]     │
│ [*♪Happy ] [*♪Curious  ]     │
│ [ +Hello ] [ ♪Sad      ]     │
│ [ ~Look  ] [ +Excited  ]     │
│                              │
│  [ < ]     1 of 4     [ > ]  │
│           28 macros          │
└──────────────────────────────┘
```

- **New** opens a blank writer. **Edit** makes the next macro click open its definition. **Rec** captures manual actions into a draft.
- A normal click executes once. Highlight the running macro. Explain why unavailable actions are disabled.
- Offer All, Moves, Sound and Combo filters. Reset to a valid page when the filter or contents change. Preserve Roborock's letter filter where applicable.
- Support up to 200 macros and eight pins initially, matching Roborock. Keep existing custom names readable during migration.
- Editing a built-in or read-only entry creates a copy. Confirm destructive replacement and deletion. Warn about dependent macros before removing a referenced entry.
- Save library changes atomically. A failed save should preserve the previous library and leave the draft available for correction.

## 5. Movement macro writer

Opening a draft replaces MOVE and NOTES below the camera. The right-hand library and Stop remain visible.

```text
┌─────────────────────────────────────────────────────────────┐
│ [Moves] [Sound] [Combo]  Name [ CuriousLook ]    [* Pin]   │
├──────────────────────────────────┬──────────────────────────┤
│ R0.3 U0.2 W0.5 D0.2 L0.3        │ Motion preview           │
│                                  │       ┌──────●           │
│                                  │       │                  │
│                                  │       S                  │
├──────────────────────────────────┤                          │
│ 5 actions · 1.5 s · Near start   │ Pan/tilt trajectory      │
├──────────────────────────────────┴──────────────────────────┤
│ [Preview] [Try on camera] [Save] [Cancel]                   │
└─────────────────────────────────────────────────────────────┘
```

Use the compact Roborock text-entry workflow. Keep direct typing and recorded gestures as equivalent ways to produce an editable draft. Display the selected field, insertion point, validation errors and unsaved changes.

| Proposed syntax | Meaning |
|---|---|
| `L0.3`, `R0.5` | Pan left for 300 ms or right for 500 ms |
| `U0.2`, `D0.2` | Tilt up or down for 200 ms |
| `W0.5` | Wait 500 ms |
| `LEFT`, `RIGHT`, `UP`, `DOWN` | One discrete step |
| `HOME` | Return to the estimated starting orientation |
| `@nod` | Invoke a compatible saved macro |
| `STOP` | Stop movement and cancel the remaining sequence |

Preserve existing comma-separated Ring definitions and CLI flags. Resolve references against the current device and session. Reject cycles, unknown commands, invalid durations and expansions beyond the configured limits. Apply bounds after expansion.

**Preview** validates without moving the device. Show duration, action count, estimated trajectory, starting and ending orientation, travel warnings and whether the gesture returns near its start. **Try on camera** executes the draft without saving it. **Save** stores it without running it. **Cancel** closes the draft with a discard check if needed.

## 6. Audio macro writer

Expose the existing Roborock sound engine, note parser and piano-roll preview through Ring. Preserve Pop and Chirp. Use the same editing controls as the movement writer.

```text
┌─────────────────────────────────────────────────────────────┐
│ [Moves] [Sound] [Combo]  Name [ Curious ]       [* Pin]    │
├──────────────────────────────────┬──────────────────────────┤
│ droid curious 1.5                │ Audio preview            │
│                                  │     ▂▅▇▃    ▃▆▅▂         │
│                                  │     0 s         1.5 s    │
├──────────────────────────────────┤                          │
│ 1.5 seconds · Camera speaker     │                          │
├──────────────────────────────────┴──────────────────────────┤
│ [Preview locally] [Try on camera] [Save] [Cancel]           │
└─────────────────────────────────────────────────────────────┘
```

- Include Happy, Sad, Curious, Alarm, Pop and Chirp in the default sound library. Make the existing Roborock droid variations, duration and seed controls available.
- Support the existing syntax for individual tones, pitch glides, rests, note lengths and tempo. Keep the existing saved sound limits of 64 notes and 10 seconds initially.
- Display a piano roll for note events and a waveform or duration view for sampled cues. Report invalid input in the editor.
- Allow gain adjustment. Keep local preview separate from camera playback. The selected output must be visible before sound is sent.
- If the remote speaker is unavailable, report why. Avoid silently switching destinations.

### Default start and end sounds

Each deliberate live Ring run should announce itself through the **camera speaker**. This applies to agent and manual runs, with or without a viewer. Give the two events editable, sound-only macro assignments in the right-hand Sound library. Show each assignment, a local preview, its enabled state and an independent mute option. Persist choices per device. Use short, distinct existing sounds as the initial defaults pending listening tests.

| Event | Proposed default macro | Trigger and ordering |
|---|---|---|
| Initiate | `initiate` using Chirp | Once the live session is ready and outgoing audio is usable, play once before the first requested gesture or sound. Keep Stop available throughout. |
| Terminate | `die` using Pop | On a graceful end, stop motion and cancel queued work first. Complete any explicitly requested safe return, then play once and drain the outgoing audio before closing RTC. |

One logical run owns both events. Deduplicate by run and event, across retries, reconnects, history recovery, tab switches and simultaneous shutdown signals. Explicitly launching a saved session again starts a new run. Restoring a board, opening the Mac viewer, running computer use, simulating, or previewing locally never signals a real camera. Stopping an individual macro does not end a run.

- Use the existing speaker channel, at a conservative gain, without opening the Mac microphone. Keep these cues out of recorded macro actions and Piano performances. A media recording may pick up the actual speaker through the camera microphone.
- Validate assignments as short audio-only macros. A broken reference must never execute motion. Respect mute, show unavailable or skipped status and avoid arbitrary local playback. No retry after an uncertain audio send.
- Treat window close, Ctrl+C, a normal duration limit and orderly agent completion as graceful teardown when the speaker is still available. Keep the shutdown path bounded. The initial target is a one-second maximum cue and a two-second total audio drain budget. A second forced interrupt should cut that wait short.
- Motor safety takes priority. Never delay an emergency Stop for an audio cue. A process kill, lost connection, failed startup or unavailable speaker can prevent playback. Do not reconnect or play a stale farewell on the next launch.
- Record event decisions and timing under `--timings`, including requested, queued, drained, skipped and failed. A successful send alone cannot prove the speaker was audible. See [scenarios 101–116](2026-12-23-wifedive-ring-test-scenarios.md#11-default-initiate-and-terminate-sounds).

## 7. Combined macros and expressiveness

Use two independently timed tracks so movement and audio can overlap. The editor shares a name, pin state and playback clock across both tracks.

```text
┌──────────────────────────────────────────────────────────────┐
│ [Moves] [Sound] [Combo]  Name [ Hello ]          [* Pin]    │
├──────────────────────────────────────────────────────────────┤
│ MOVES   [ U0.2 W0.2 D0.2                         ]          │
│ SOUND   [ droid happy 1.0                        ]          │
│ DELAY   [ 0.1 s ]                                           │
├──────────────────────────────────────────────────────────────┤
│          0 s           0.5 s          1 s           1.5 s   │
│ Motion   [ Up ]       [ Down ]                              │
│ Audio       [       Happy sound        ]                    │
├──────────────────────────────────────────────────────────────┤
│ [Preview] [Try on camera] [Save] [Cancel]                    │
└──────────────────────────────────────────────────────────────┘
```

Schedule events from one monotonic start time. Preview both tracks, including any audio offset, and show total elapsed duration. Keep audio scheduling independent of motion acknowledgements. Define completion when both tracks finish. Stop cancels both. Report partial failures and avoid replaying completed actions.

| Proposed default | Physical behavior | Audio |
|---|---|---|
| Hello | Small nod | Happy |
| Yes | Nod | Pop |
| No | Shake head | Sad |
| Curious | Look sideways and slightly up | Curious |
| Excited | Two quick nods | Happy |
| Thinking | Look up and pause | Optional |
| Confused | Look left, then right | Curious |
| Acknowledge | Small downward movement | Chirp |
| Look around | Continuous horizontal sweep | Silent |
| Return home | Restore estimated original orientation | Silent |

Keep standalone Nod, Shake, Tilt, Scan, Look up and Look down available. Distinguish same-named sounds and gestures in the library and references. Preserve existing user definitions when defaults change.

## 8. Piano through the camera

The Ring session already supports outgoing audio over WebRTC. The current Piano tab plays locally. Add a visible output selector and reuse the existing connection when switching tabs.

```text
┌────────────────────────────────────────────────────────────┐
│ PIANO                                                      │
│ Output   [Mac]  [Ring Camera]  [Both]                       │
│ Volume   ━━━━━━━━━━━●━━━━━━                                │
│                                                            │
│     ┌─┬──┬─┬──┬─┬──┬─┬──┬─┬──┬─┬──┬─┬──┐                  │
│     │ │██│ │██│ │  │ │██│ │██│ │██│ │  │                  │
│     │ └──┘ └──┘ │  │ └──┘ └──┘ └──┘ │  │                  │
│     │ C │ D │ E │ F │ G │ A │ B │ C │                     │
│     └───┴───┴───┴───┴───┴───┴───┴───┘                     │
│                                                            │
│ [Record performance] [Play] [Save as audio macro]           │
└────────────────────────────────────────────────────────────┘
```

- Keep local output available in a standalone Piano session. Enable Ring and Both only when there is a connected, negotiated outgoing audio track.
- Mix simultaneous keys before transmission. Reuse the Roborock mixer and the device's paced 48 kHz mono audio path. The current speaker accepts one sound at a time, so avoid submitting a new competing playback job for each key.
- Keep incoming camera audio available to the agent. Measure echo and feedback, avoid routing received audio back to the speaker, and separate local monitoring from remote playback.
- Support capturing a user's performance as editable timed key events, replaying it and saving it as an audio macro for a combined gesture.
- Stop or release voices on lost input, destination changes, disconnect and shutdown. Prevent stuck notes and stale audio after reconnect.

## 9. Recording behavior

| Control | Captures | Result |
|---|---|---|
| **Record / Stop rec** in the top toolbar | Panel frames, visible camera video and incoming device audio | Existing session clip with timestamps and local export |
| **Rec** in the macro library | Direction presses, hold durations, waits, sound triggers and relative timing | Editable movement or combined draft |
| **Record performance** in Piano | Timed key events | Editable audio draft |

Example workflow for the agent:

1. Select **Rec** in the library.
2. Hold Right briefly, release, then tilt Up.
3. Trigger a sound and return Home.
4. Select **Rec** again.
5. Review the generated commands, duration, trajectory and sound timing.
6. Adjust the draft, try it, name it, pin it and save.
7. Restart the session and execute the saved gesture from its library page.

Recording a macro must not implicitly record camera video or microphone audio. Keep the independent recording indicators unambiguous.

## 10. Shared implementation

```text
Wifedive CLI
├── Application control
│   ├── App-owned surface, input queue and optional viewer
│   ├── Shared controller layout and paged library
│   ├── Movement, Sound and Combo writers
│   ├── Scheduler, previews, macro recording and audio mixer
│   └── Device adapters
│       ├── Roborock drive and speaker
│       └── Ring pan/tilt and speaker
└── Computer control
    └── Computer-use engine, window grants and native Mac backend
```

Start by separating device-independent behavior from robot-specific types. Keep existing Roborock tests passing. Reuse working components directly where practical, with device-specific parsing, capability checks, execution and position estimation behind adapters.

| Responsibility | Starting point |
|---|---|
| Library, pins, filters, paging and saved definitions | [macros.rs](../../../crates/droid-moves/src/macros.rs) |
| Geometry, colors, fields and hit testing | [panel/mod.rs](../../../crates/droid-runner/src/panel/mod.rs), [macros/view.rs](../../../crates/droid-apps/src/macros/view.rs) |
| Drafts, preview, edit and delete | [macros/writer.rs](../../../crates/droid-apps/src/macros/writer.rs) |
| Sound parsing and playback data | [sounds.rs](../../../crates/droid-moves/src/sounds.rs) |
| Concurrent audio sources | [mixer.rs](../../../crates/droid-runner/src/mixer.rs) |
| RTC camera and speaker transport | [rtc.rs](../../../crates/droid-devices/src/rtc.rs) |
| Port OS camera session and messages | [portos.rs](../../../crates/droid-devices/src/portos.rs) |
| Current Ring macros, simulation and tracking | [ring.rs](../../../crates/skydive-cli/src/apps/ring.rs) |
| Current application tabs and input handling | [panel.rs](../../../crates/skydive-cli/src/apps/panel.rs) |
| Current board and media storage | [memory.rs](../../../crates/skydive-cli/src/apps/memory.rs) |

## 11. Persistence and recovery

| Scope | Intended use |
|---|---|
| Built-in | Read-only defaults, available without a saved session |
| Device | Custom gestures that follow a particular camera across sessions |
| Session | Experiments, private drafts and conversation-specific behaviors |

- Keep compatible sound macros shareable across devices. Bind motion to its device type and capabilities. Prevent incompatible combinations from executing.
- Use explicit scope and stable IDs to resolve names and references. Persist definitions, pin state and relevant library preferences. Keep device identity independent of temporary RTC session IDs.
- Version storage and migrate existing Ring text definitions in `memories/board.json` without changing legacy behavior or discarding existing boards, images, clips or history. Preserve a recovery copy during migration.
- Keep macro persistence separate from server conversation history. Switching tabs, reconnecting, starting a new conversation in the same workspace and history rejection must leave saved macros intact. Explain which data a session deletion removes.
- Write atomically under the appropriate lock, preserve readable entries after corruption and surface errors. Do not persist active motor commands, outstanding key presses, replay queues or credentials.
- Reopen in an idle state. Never resume motion, camera playback or a recording automatically from an interrupted session.

## 12. Implementation sequence

| Phase | Work | Exit criterion |
|---|---|---|
| 1 | Extract shared controller components and define the two CLI boundaries | Roborock regression tests pass. App rendering works headlessly and native control remains separately scoped. |
| 2 | Rebuild the Ring layout | Camera, right-side two-column macro library, pagination, fields and bottom tabs work in the agent view. |
| 3 | Implement continuous PTZ and stop priority | Tap, hold, release, cancellation, timeout and emergency stop pass in simulation and bounded device checks. |
| 4 | Add the movement writer | Create, preview, try, save, edit, pin, reference and delete gestures. |
| 5 | Add the sound writer and session cues | Roborock sounds, previews, remote playback, automatic Initiate and Terminate cues and mute controls work on Ring. |
| 6 | Route Piano audio | Local, camera and mixed output work with overlapping keys and clean teardown. |
| 7 | Add combined expressions | Both tracks share a timeline, play concurrently and stop together. |
| 8 | Complete macro recording, migration and persistence | Recorded drafts survive save and restart. Existing sessions and media remain readable. |
| 9 | Calibrate the physical camera | Document reliable movement duration, stop latency, feedback delay, tracking accuracy and home drift. |
| 10 | Validate agent workflows and package the Mac app | Complete regression, CLI, model and physical checks. Verify the installed build and update the user guide. |

## 13. Validation plan

Retain the [existing 100-case Ring CLI suite](../../development/ring-cli.md). The [detailed scenario catalog](2026-12-23-wifedive-ring-test-scenarios.md) adds **116 planned cases**, including the original 100 new cases and 16 lifecycle audio cases. Run on the physical Ring whenever device behavior matters. Record model, hardware, Mac-only and fault-injection evidence separately. A simulated pass never closes a physical acceptance case.

| New coverage | Cases |
|---|---:|
| Controller layout, navigation and application isolation | 10 |
| Pagination, filtering and pinning | 10 |
| Movement macro creation and editing | 12 |
| Audio macro creation and editing | 12 |
| Continuous movement and release | 12 |
| Combined expressive macros | 10 |
| Piano and camera audio routing | 10 |
| Recording and replay | 8 |
| Persistence and recovery | 8 |
| Disconnects and failure handling | 8 |
| Default Initiate and Terminate sounds | 16 |
| **Total** | **116** |

### Acceptance checks

- **Isolation and pacing.** Exercise the app headlessly, with a visible viewer, with a slow or obscured viewer and on different display refresh rates where available. Verify panel frames contain only the selected app surface. Confirm no native input, screenshot or Mac microphone request occurs. Measure frame cadence, dropped samples and action latency independently. Verify a separate computer-use session honors its allowed windows.
- **Agent usability.** Have a model use visible controls to discover a macro, change pages, author a combined gesture, preview, try, edit, pin and save it, then find it after restart. Check command receipts, timestamps and stored state.
- **Movement.** Test quick taps, a sustained sweep, early release, lost focus, lost acknowledgements, late replies, travel limits, manual override and disconnect. Compare settled frames with the starting view. Record residual error in pixels as well as estimated degrees.
- **Audio.** Verify negotiated speaker support, audible output, local-only preview, overlapping keys, silence after Stop, microphone feedback and timing against motion. Distinguish queued packets from confirmed physical playback.
- **Recovery.** Test legacy macros, naming conflicts, malformed references, migration failure, history rejection and clean or interrupted restarts. Confirm photos, pins, Notes, clips and saved macros remain accessible.
- **Regression.** Use isolated test homes and deadline-based waits. Run workspace build before process tests, all workspace tests, Clippy with warnings denied, formatting checks and the Mac feature build. Validate both installed CLI entry points. Update the [CLI guide](../../guides/cli.md) and changelog with actual behavior, storage and permission changes.

### Definition of done

An agent can operate Ring using only the Wifedive surface, create an expressive gesture from visible controls, observe and refine it, save it, reconnect and deliberately invoke it again. The same workflow remains usable without a local viewer. Native computer control stays an independent, explicitly authorized CLI workflow. The physical camera stops reliably and speaker routing is visible. With default settings and a working speaker, a live run plays one Initiate cue when ready and one Terminate cue on graceful shutdown. A retry within a run never repeats the announcement. Document measured limits and outstanding device failures.
