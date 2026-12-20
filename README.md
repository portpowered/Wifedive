# [WifeDive](https://portoperatingsystem.com/products/wifedive/): 10x faster open source client for [OpenAI Skydive](https://openai.com/index/meet-skydive/) on Windows

![WifeDive: open-source Skydive client](docs/media/wifedive-open-source.gif)

As of this writing, 

- [Wifedive](https://portoperatingsystem.com/products/wifedive/) is only open source client to use Skydive API.
- [Wifedive](https://portoperatingsystem.com/products/wifedive/) is ~10x skydive client (10ms vs ~100 ms). 

In our [60-second click race](#compared-with-skydive), WifeDive hit 123 targets and Skydive (Default) hit 104.

## How to install

1. [Download the installer](https://github.com/portpowered/Wifedive/releases/latest/download/portos-windows-x64.msi)
2. Run it
3. Click the microphone

## Required

- Windows 11
- A ChatGPT subscription, signed in on this PC

## Compared with Skydive

In the December 19 [Click Trials](https://wifedive-click-trials.usefulfrond16.chatgpt.site/) replay, WifeDive hit **19 more targets in 60 seconds** (18% more). Both agents finished with 100% accuracy.

![Side-by-side replay of WifeDive and Skydive clicking blue squares on matching 16 by 16 grids.](docs/media/click-race.gif)

[Full-speed replay (MP4)](docs/media/click-race.mp4) · [All 227 click timings (CSV)](docs/media/click-reactions.csv)

| Client | Hits in 60 s | Hits/s | Mean reaction | Median | 95th percentile | Misses |
|---|---:|---:|---:|---:|---:|---:|
| WifeDive (Windows) | 123 | 2.05 | 477 ms | 444 ms | 617 ms | 0 |
| Skydive (Default) | 104 | 1.73 | 570 ms | 548 ms | 736 ms | 0 |

Reaction time runs from when the game shows a target to when it registers the correct click. Each dot represents one hit. The bars group hits by reaction time, so the **400** bar covers 400 to under 500 ms. The last bar includes all hits at 900 ms or longer.

![WifeDive recorded 68.3% of hits between 400 and 500 ms. Skydive’s most common range was 500 to 600 ms at 41.3%. Both runs had occasional reactions over one second.](docs/media/click-reactions.svg)

Both runs used the same target sequence. The replay scales the grids to match. The original grids measured 352 CSS pixels across for WifeDive and 464 for Skydive. These end-to-end times include screen capture, network, model, and input delays.

For context, an earlier human run recorded 68 hits in 60 seconds, 866 ms average reaction time, and 98.6% accuracy.

### Optimization breakdown

We measured these median times for one click in a separate WifeDive call.

- ~367 ms is the model
- ~40 ms is network (round trip)
- ~16 ms is the app and Windows drawing the click
- ~10 ms is Wifedive (12.5 ms on average), including up to 33 ms of waiting for the next 30 FPS frame (~6 ms on average)

## Application timing graph

The race measures the full response to a visible target. The diagram below uses a separate call to show where time goes within one WifeDive cycle. See [Architecture](#architecture) for details.

![Computer use cycle graph, to scale: a 32 ms frame on the computer, about 20 ms of network each way and about 367 ms of model inference, with frames at 30 FPS, so a cycle is about 439 ms. In a single click our own code is 12.5 ms on average (20.6 ms at p90); the rest is the app and the screen's refresh at 60 Hz.](docs/media/timing/application-timing.svg)

Treat the computer, the network and the model as one application. Each cycle, the computer sends a frame, the network carries it up, the model decides, and the network carries the command back for the computer to act on and send the next frame.

Of a cycle of about 439 ms, the model takes about 84% and the network about 9%. Client sends to cloud at 30FPS, so best latency achievable is at best ~367+40+33 = 440. 

Increased FPS can optimize further, but bounded by monitor refresh rate/application update time.

[Reported latency](https://openai.com/index/meet-skydive/#a-new-era-of-computing) is 270ms/170 on model, so theoretical optimal is about ~340 Actions per minute.

There is little left on client side. What is left belongs to the model, the network, the screen refresh, Windows and the application side.

## Known issues

1. There are still memory issues I haven't tracked down yet.
2. It may not work on Windows on Arm.
3. It builds for macOS and Linux, but neither is tested.
4. The latency of the main tick spikes now and then; we still need to trace why.

## Operating systems

- Windows

## For developers

[Docs](docs/) · [Changelog](CHANGELOG.md) · [Building from source](CONTRIBUTING.md)

## Architecture

Skydive functionally has human level reaction times, and faker level reaction times at fastest mode.
This means Skydive's agent makes 3 to 5 batch decisions / second. In real time. So WifeDive is built like a game loop.

Think of wifedive as a multiplayer video game server: your computer is the game server, and the AI is a remote player.

### Architecture diagram

Note the arrows, they're all running concurrently and in parallel.

The core loop is one thread.
Each row is basically a separate computer thread. 


![WifeDive components by data type: video, audio, control feed, character, inputs, history](docs/media/architecture.svg)

#### Parts
Its a bit hard to understand so the way to think of it is: 

1. Core loop
2. Loop state
3. Buffers
4. Buffer consumer threads
5. Video stream
6. Audio stream
7. Skydive server

There's a core loop thing that keeps running all the time and has a loop state. At a specific tick rate, the loop does stuff, and reads/writes to a bunch of buffers. 

The buffers store stuff. The buffers are consumed by buffer consumer threads. The threads then do other stuff like displaying things, reading things, writing things, making the AI waifu look like its asleep/thinking/dead etc.

The game loop, is paired with a video capture stream of your screen renderer, as well as an audio stream of your microphone. The game loop timestamps each video capture and audio capture on device.

The game loop, video capture, and audio capture are all paired to a single webRTC connection. This webRTC connection connects to the Skydive server.


#### Logical flow of how the engine works: 

1. Build loop, video streamer, and audio stream.
2. Connect video/audio/loop to webRTC connection. 
3. Run the loop and start video/audio streams.
4. Skydive server's receives, chooses to act.
5. If skydive agent chooses to act, then sends down message to WebRTC connection. 
6. Client receives message from connection, sends to loop message buffer.
7. The core loop reads the message from the buffer and then decides what to do on it.
8. The core loop runs a bunch of subsystems (action, telemetry, history, etc) that processes data in buffers and its global state.
9. The core loop writes out to the appropriate buffers for writing actions to the computer, history files, etc. 
10. Separate actor threads for each input then perform writes to the history store, update the screen ink overlays, update the droids, etc.

### Networking
#### Network synchronization

With a remote player, the server has to know when the player is out of sync with it. So WifeDive runs at fixed logical ticks, and every event is stamped with a hybrid timestamp: the tick it was handled in and its real time.

Every message to Skydive carries those timestamps.

#### Lag compensation
The agent runs on a server far from your computer, so everything it does arrives late: about 20 ms if you are close to its relay, hundreds of milliseconds if you are far.

So each frame of your screen that WifeDive sends carries its capture time, and each command Skydive sends back names the capture time `t` of the frame it decided from. WifeDive keeps three times for the display it shows the agent:

- **A**, the first frame it sent of this display,
- **B**, the newest frame it sent,
- **C**, when the agent was moved to this display from another: the old display's last frame.

A command is acted on only if `A − 50 ms ≤ t ≤ B + 50 ms`, and `t > C + 50 ms` when there is a C. Any other command was decided from a screen that is no longer there, and is skipped as stale. The 50 ms of slack covers rounding to whole milliseconds and the jitter of mapping video time to real time on both sides.

Your own mouse and keyboard win too: while you move or type, the agent's desktop commands are skipped, and each new frame tells Skydive that you are using it, until you stop.

### Core loop optimization
#### Fixed tick speed
Each tick is 5 ms, so all slow work runs outside the core loop. For example:

#### No memory allocations on the hot path
The loop does not allocate memory in a tick: everything it needs is allocated up front, in arenas, slabs and other preallocated pools. Tests count every allocation the loop's own thread makes, over every golden recording.

#### Separate decoder, memory and device paths
Device work, system calls and other slow work run on their own threads and loops, which exchange buffers with the main loop.

##### breakdown of threads
| Thread | What it does |
|---|---|
| `skydive-loop` | The 5 ms tick: reads Skydive's commands, checks they are fresh, acknowledges them and hands out the work |
| `skydive-rtc`, `skydive-rtc-rx`, `skydive-rtc-out` | The WebRTC connection: receive, send and keep it alive |
| `skydive-signal` | Sends the call's offer when a call starts |
| `skydive-media` | Captures the screen in time with its refresh and encodes it |
| `skydive-audio` | Sends the microphone, every tick; Skydive sends no audio back |
| `skydive-input`, `skydive-input-pump` | Carry out mouse and keyboard commands and report back |
| `skydive-hooks` | Watches your own mouse and keyboard, so yours win |
| `skydive-overlay` | Draws the droid's ink |
| `skydive-store` | Saves the call's history and writes it to disk before it is acknowledged |
| `skydive-job` | Puts together memory updates that arrive in pieces |
| `skydive-desktop` | Ends the call when the screen locks, the user switches or the PC sleeps |
| `skydive-latency`, `skydive-trace` | Timing records and logs, written off the loop |

They talk to the loop through fixed-size queues and buffers allocated once at the start and passed by index. 

### Screen capture and send timing

The image the agent sees should match what is on your screen. So WifeDive times its screen capture to your display's refresh rate, and sends at most 30 frames a second: on a 60 Hz screen, every other refresh.

### History

Skydive remembers across calls, with its history. The history is composedof: 
- its tasks
- its files
- the conversation so far. 

Skydive sends that memory as numbered updates, and WifeDive saves each one under the droid's data folder. 

Wifedive writes the file updates in one go to reduce disk pressure/mem pressue. 

When you start a new call, wifedive offers up the history. Skydive may refuse if the session is non synced with the server side history. In such a case, Wifedive rebuilds a new session history. 

History can be purged and its left on disk in sqlite.

### Latency targets

Wifedive attempts to meet things fast. 

- **Acknowledge** a command within one tick, 5 ms.
- **Show** its effect on screen within 33 ms, one frame at 30 fps.

Every command is stamped when it arrives, when it is handled, when it is carried out and when it shows on screen.

### Testing

Wifedive uses typical agentic development methods for testing, along the lines of formal verification, golden files, functional tests, etc.

#### Formal verification 

- **TLA+ models** of the call's rules ([`docs/spec/tla`](docs/spec/tla)) are used to ensure that things are logically consistent. 
- the session's lifecycle
- memory updates, inspection and how they combine.

Seeded random walks of each model run against the Rust core and check the invariants after every tick and tested via TLC.

#### Replay tests

- **Golden replays**: recordings of real calls replayed through the core, which must make the same decisions. This includes client/server side replay. 


#### Functional tests

- **A fake Skydive server** ([`portos-testkit`](crates/portos-testkit/src/skydive/mod.rs)): A real skydive server is written to be able to test client side behavior, through which we allocated. We use this to test system behavior on mocked out network protocol stuff, like webRTC SDP receives/sends, etc. 

#### Performance tests
- **No allocation in a tick**: a counting allocator watches the loop's thread over every golden recording to ensure that there are 0 allocations during runtime.


#### Coverage tests
- **A coverage matrix** ([`docs/skydive-test-matrix.md`](docs/skydive-test-matrix.md)) links each setting to the tests that cover it, and a test fails when one is missing.

### Safety and privacy

- Your ChatGPT sign-in is only ever sent to `https://chatgpt.com`; the connection refuses any other address.
- The agent sees and acts on only the display you chose in setup.
- Your mouse and keyboard always win, and locking the screen, switching user or putting the PC to sleep ends the call.
- Recording is off by default. When it is on, recordings stay on your PC.
- What Skydive says in free text is never written to the logs.
- Anonymous install analytics are on by default; turn them off in **Settings > Analytics**.

## Timings

In here we put a bunch of timing diagrams. Its a bit onerous to understand but you can see it as sort of understanding what you should do to build optimal timings for a real time system. 

### Single click

![One click cycle: command to result, result to visible, visible to the frame the agent used, and that frame to the next command](docs/media/timing/one-click-cycle-intervals.svg)

### Clicks over a second

![Skydive click cycles: the agent waits and thinks; WifeDive acts in 22 ms](docs/media/timing/skydive-click-cycle-timing.svg)

### Click misfires
Sometimes, the time when a command appears on the screen buffer isn't synced up to when the message gets sent to the agent, so the tick gets lost.

![A click's true time to the screen against the time we measure](docs/media/timing/click-to-screen-true-timing.svg)

### From click to the frame the agent gets

![From a click to the screen, the next captured frame and the agent](docs/media/timing/click-to-screen-to-agent-timing.svg)

## FAQ

### How does wifedive compare to other open source alternatives? 

- It runs skydive API, in a reverse engineered format
- Its fast due to choice in architecture

### Is this from OpenAI?
no

### Can i choose my waifu? 
yes

### Can i turn off the waifu? 
No

### How do you know its actually faster client? 
Measures. 

20x tests on skydive vs wifedive concurrent, averaged to ~100ms.

### Do you record my data? 

Yes. 

See the settings page to modify. 
You can do recordings of your clients and client/server times for fun. 

### Are the rust packages stable? 

No. 

Not yet.

### Does wifedive work with linux/mac? 

No. 

Not yet.


### References

- [Windows plan](docs/skydive-windows-plan.md): the components and how they fit
- [Core spec](docs/skydive-core-spec.md): the loop, its rules and its budgets
- [Testing](docs/development/TESTING.md): fixtures, the fake server and how to run the tests
- [User guide](docs/guides/agent-avatar.md): settings and what each one does

## License

WifeDive is licensed under [Apache License, Version 2.0](LICENSE-APACHE).

- The characters' artwork and the reading dictionaries have their own terms: see [`assets/agents/NOTICE.md`](assets/agents/NOTICE.md) and [`third_party/`](third_party/). Unless you say otherwise, any contribution you submit for inclusion in WifeDive is licensed the same way, without any other terms or conditions.

"Skydive", "OpenAI" and "ChatGPT" are OpenAI's names. WifeDive is not made or endorsed by OpenAI.
