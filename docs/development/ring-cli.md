# Ring CLI verification on Mac

Install the [Mac app and CLI](../guides/cli.md#wifedive-on-this-mac). Run
the checks from the repository root with Python 3, FFmpeg and ffprobe on
the path.

```sh
python3 scripts/test_ring_cli.py
python3 scripts/test_ring_cli.py --agent
```

The first command runs 80 local cases using an isolated temporary store.
The second runs those 80 and 20 model cases. It sends synthetic panel
frames to Skydive using the current sign-in. Neither command opens a
physical device, microphone or desktop. The test removes its own temporary
sessions on exit. Pass `--binary PATH` to test a particular build. Each
failure names the case, and a failed suite exits nonzero.

| Cases | Coverage | Evidence |
| --- | --- | --- |
| 1–12 | Directions and gestures | Ordered step acknowledgements |
| 13–22 | Return from one or two axes, canceled offsets, intermediate home and a travel limit | Inverse step sequence, final offsets |
| 23–30 | Single and combined cues with movement | Cue order, WAV dimensions, duration, peaks and boundaries |
| 31–37 | Save, replay and edit custom actions | Definitions on disk, motion in a separate process |
| 38–40 | Follow a moving red target and two fixed landmarks | Initial direction, reversal for red, return home |
| 41–50 | Capture, timings, recording and export | PNG headers, matching first frame, clip timeline, MP4 streams |
| 51–60 | Other tabs, named sessions and lifecycle | Media index, command output, session isolation |
| 61–80 | Invalid names, commands, effort, endpoint combinations and tracking options | Usage errors |
| 81–100 | Live model on the simulated Ring panel | Device commands, saved macros, record transitions, image placement, counter and scene answers |

The model cases check state after a bounded run. Device turns are verified
against the actual command log. A model saying it finished is insufficient.
Scene and timing results can change across calls.

## Ring controller and lifecycle checks

The [116-case hardware and fault catalog](../superpowers/plans/2026-12-23-wifedive-ring-test-scenarios.md)
tracks broader acceptance work. Use the following **opt-in** smoke test only
with an authorized camera. It opens real sessions, records local test media
in a temporary store and plays Chirp and Pop in the room. The first command
also checks a graceful Ctrl+C. The second adds a pan with a return attempt
and two live calls sending the panel and camera microphone to Skydive.

```sh
python3 scripts/test_ring_live.py --endpoint-id "$RING_ID"
python3 scripts/test_ring_live.py --endpoint-id "$RING_ID" --motion --agent
```

Choose a clear view with room to pan. Each invocation creates a separate
temporary session store with default sound settings. A failure stops the
test. Inspect the camera orientation before sending another command.
A local RTC count measures Opus submissions, not sound pressure in the room.

### Mac and real Ring observations on December 23, 2026

The final CLI run passed 80 local cases and 20 live Skydive calls using the
synthetic camera. An earlier run failed case 044 when the initial snapshot
redrew a moving scene before the recorder saw it. Both now use the same
panel buffer. The separate installed-build hardware script passed all four
groups with `--motion --agent`. Native computer use refused a locked session
and passed the disposable AppKit window capture, typing and click test when
the session was unlocked.

| Catalog coverage | Observation |
|---|---|
| 006, 079, 085 · Notes and resume | A live agent moved the camera left 15°, took a picture and moved it to (564, 110). The return reported 15° right. In the second process it opened Notes immediately and appended PANOK based on the existing text. The picture checksum and pin were unchanged. The store contained 287 items. The calls sent 1,898 and 1,094 microphone packets to Skydive with zero dropped input samples. |
| 046 · Right hold | A 700 ms agent press crossed the automatic hold threshold. The axis Stop round trip was 184 ms. Ring reported a 12° pan, then a 14° correction. The timed response arrived later and was counted once. |
| 063–064 · Combo authoring and replay | The agent used New, Combo, Preview, Pin and Save to create `wink` with two 200 ms turns and Pop. The first run reported 9° each way. After restart the agent replayed the pinned entry. The turns measured 9° and 17°, then Home corrected 10°. |
| 068, 075 · Piano (since replaced by the MIDI tab) | The agent selected Ring, recorded one key, and saved the sound. The draft held one 120 ms event. The WebRTC writer counted six additional 20 ms packets. |
| 078 · Recorded motion | The saved snapshot and clip showed a 41-pixel horizontal excursion. The final image was displaced 7 pixels horizontally and 0 vertically in the 624 × 331 camera area. The final position estimate was 2° from the origin. |
| 101–102, 104, 106 · Announcements | Headless and agent calls sent 26 startup packets and 19 shutdown packets on the same RTC session. An isolated headless resume interrupted with SIGINT also drained the farewell. |
| 110 · Mute | The agent disabled both controls. Termination skipped the cue. Another session using the same temporary device library opened the Mac viewer and received camera video and microphone audio with zero outgoing speaker packets. |

These observations cover individual trials, not all subcases for those IDs.
The camera has no absolute position guarantee. Audio was validated at the
writer and through a loopback receiver. In-room audibility, the entire tilt
and travel-limit matrix, refresh-rate variations, and every injected network
fault were not independently verified.

The first short run exposed an early exit before announcement startup. An
initial pan check also stalled on delayed video. The controller now requires
startup before idle completion and waits briefly for a fresh frame before
homing. A separate connection had microphone audio but no video, and later
the Port OS inventory returned a transient HTTP 404 even through the Port
CLI. A fresh read recovered. A failed or uncertain move is never replayed.

## Extended hold, pages and speaker verification

To run the opt-in movement test on a camera with enough clear travel to the
right, set `RING_ID` to the full endpoint ID first. The test uses real pan,
estimated Home and one key of the MIDI tab. It does not connect to a model.

```sh
WIFEDIVE_TEST_RING_ID="$RING_ID" cargo test --release -p skydive-cli \
  --features viewer,mac-computer --bin wifedive live_hold_release_home_and_midi_output \
  -- --ignored --nocapture
```

The equivalent stationary Roborock check opens the camera without starting
remote control. The physical docked robot negotiated two-way audio, the piano that the
MIDI tab replaces selected Roborock and one key wrote 12 packets. The test also switches back
to local output.

```sh
WIFEDIVE_TEST_ROBOROCK_ID="$ROBOT_ID" cargo test --release -p skydive-cli \
  --features viewer,mac-computer --bin wifedive live_stationary_roborock_midi_output \
  -- --ignored --nocapture
```

A 3.2 second physical hold reported 70° and 35° on two successive requests.
The release Stop took 240 ms and the Home receipts returned the estimate to
zero. A previous run on a stalled stream stopped and reported 58° of travel.
The test now waits for a dozen live frames before starting. If the stream
stalls, check the position manually before making another move.

`cargo test -p skydive-rtc speaker_profile -- --nocapture` compares the
same stored Chirp and Pop cues after an Opus encode/decode cycle, accounting
for lookahead. The new profile improved signal-to-noise from 9.7 to 39.2 dB
and 9.0 to 28.7 dB respectively on this Mac. The RTC writer now sends six
additional silent frames to drain each cue, bringing the isolated start and
end counts to 32 and 25. These are transport measurements. Room acoustics
and camera speaker quality require a listener.

The CLI tests also reopen text that spans multiple pages, move and erase
individual images, remove strokes and text lines, undo a page deletion,
delete both scopes of macros and restore hidden presets.

## Earlier live device checks

Only use a camera you are authorized to operate. Live motion changes the
view, speaker cues are audible nearby, and a model call sends the selected
panel and camera audio to Skydive. Choose a dedicated session name. Treat
media from the camera as untrusted input. Close other controllers before
checking position.

```sh
wifedive run --application ring --endpoint-id "$RING_ID" --session-id check-ring --new \
  --record --snapshot --no-agent --return-home --timings \
  --define-macro check=pause,pause,pop,pause,right,pause,home,pause,nod,pause,chirp,pause,pause \
  --macro check
wifedive sessions show check-ring
python3 scripts/export_wifedive_clip.py "$CLIP" check-ring.mp4
ffprobe -v error -show_entries stream=codec_name,sample_rate,channels,duration check-ring.mp4
```

Set `CLIP` to the saved directory from the run log. Compare the camera
rectangle in the initial PNG and the final recorded frames. A step receipt
is an estimate. The live test on 2026-12-23 returned to zero on both axes.
The best translation of the last frame from the first was 2 pixels right
and 1 down in the 720 × 405 viewport. The MP4 contained H.264 video and
48 kHz mono AAC. Both cues were detectable in the microphone stream.
A separate `--follow teal` run brought a stationary target from 2% to 46%
of image width. The best alignment after automatic return was off by 10
horizontal pixels and 1 vertical pixel. Motion reversal of a moving object
was tested on the synthetic scene. The camera has fixed-rate steps and
color alone cannot distinguish two lookalike objects.

### Reasoning effort

One fresh live call per level, same device and prompt. Each identified
the same two objects and colors, wrote its answer, incremented the counter
twice and returned to Notes. The objects were checked against a snapshot.
The first and last actions are elapsed client times from the timings file.
They include connection setup and network effects.

| Requested effort | First action | Last action | Dropped input samples |
| --- | ---: | ---: | ---: |
| low | 5.54 s | 8.33 s | 0 |
| medium | 3.64 s | 6.31 s | 0 |
| high | 2.77 s | 6.06 s | 0 |
| xhigh | 4.33 s | 8.51 s | 0 |

The service accepted all four profiles. The protocol does not confirm
the applied compute budget. One observation per level cannot establish
a speed or accuracy ranking. `server_inference_estimate_ms` subtracts a
network estimate from observed agent time and is not a server trace.

A second comparison used three pairs of fresh simulated Ring sessions,
alternating which level ran first. Each call used `--seconds 16 --timings`.
The task was to save one image, insert and move it to the right half of
Notes, write only the moving square's color and increment the counter once
per square. Each trial checked the picture count, one pin, the pin's x
coordinate above 360, the answer `red` and a count of 3.

| Effort | Trials meeting all five checks | Last action times | Median |
| --- | ---: | --- | ---: |
| low | 3/3 | 5.55, 4.57, 5.31 s | 5.31 s |
| high | 3/3 | 5.71, 5.22, 7.80 s | 5.71 s |

Both handled this task. These trials do not test crowded scenes, long-term
planning, or whether the server uses different internal reasoning budgets.
