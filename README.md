# WifeDive

An open source client for [OpenAI Skydive](https://openai.com/index/meet-skydive/) on Windows, using the real OpenAI Skydive API.

![WifeDive: open-source Skydive client](docs/media/wifedive-open-source.gif)

As of this writing, it is the only open source client we know of that can actually use the Skydive API.

Wifedive is also faster than skydive by about ~60ms (446 vs 515ms).

See the [landing page](https://portoperatingsystem.com/products/wifedive/).

## How to install

1. [Download the installer](https://github.com/portpowered/Wifedive/releases/latest/download/portos-windows-x64.msi)
2. Run it
3. Click the microphone

## Required

- Windows 11
- A ChatGPT subscription, signed in on this PC

## Compared with Skydive

![Click race over 60 seconds. Human: 68 clicks a minute, 866 ms average reaction. Skydive (default): 115 clicks a minute, 515 ms. WifeDive (Windows): 131 clicks a minute, 446 ms.](docs/media/click-race.gif)

| | Clicks a minute | Average reaction | Accuracy |
|---|---|---|---|
| Human | 68 | 866 ms | 98.6% |
| Skydive (default) | 115 | 515 ms | 100% |
| WifeDive (Windows) | 131 | 446 ms | 100% |

## Application timing graph

You can see in the timing graph above that Wifedive is faster than Skydive by about 60 ms. Why? 

Wifedive is near the theoretical limit of optimality for frame latency achieving sub < 5 ms latency for client runtime on avg, with 7ms at p90. Wifedive achieves this by using a highly optimized runtime. See [#architecture](#architecture) for details.

![One click cycle as one application of model, network and computer. A cycle is about 521 ms: model inference 422 ms, network about 33 ms each way, and the computer 34 ms, of which our own code is 3.5 ms on average and 5.0 ms at p90.](docs/media/timing/application-timing.svg)

Treat the model, the network and the computer as one application. A click cycle runs: the computer captures a frame, the network carries it up, the model decides, the network carries the command back, the computer acts and captures the next frame, and around again.

Of a 521 ms cycle, the model takes about 81% and the network about 12%. The computer's share is 34 ms, and only 3.5 ms of that is our own code: under 1% of the cycle. The rest of the computer's time is waiting:

- **Mouse-down wait, 11.4 ms:** Windows holds each mouse-down until every app's input hook has seen it, and another app's hook answers once per display frame.
- **App redraw, 9.5 ms:** the app draws the click and Windows shows it at the next display refresh.
- **Send-slot wait, 9.8 ms:** the changed frame waits for our next 30 fps send slot. This one is ours, and we are removing it.

So there is little left to cut on the client. What is left belongs to the model, the network and Windows.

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

Skydive's agent makes about 3 to 5 decisions a second, in real time, so WifeDive is built like a game loop.

Think of it as a multiplayer video game: your computer is the game server, and the AI is a remote player.

### Components

![WifeDive components by data type: video, audio, control feed, character, inputs, history](docs/media/architecture.svg)
Its a bit hard to understand so the way to think of it is: 
### Parts: 
1. Game loop
2. Game state
3. Buffers
4. Buffer consumer threads
5. Video stream
6. Audio stream
7. Skydive server

There's a game loop thing that keeps running all the time and has a loop state. Each loop it does stuff, and reads/writes to a bunch of buffers. The buffers are consumed by separate consumer threads that then do other stuff like displaying things, reading things, writing things, making the AI waifu look like its asleep/thinking/dead etc.

The game loop, is paired with a video capture stream of your screen renderer, as well as an audio stream of your microphone. 
The game loop, video capture, and audio capture are all paired to a single webRTC connection each with its own separate stream so they run concurrently. 

### Logical flow: 
1. Start loop
2. Connect video/audio/loop to webRTC stream. 
3. Each time a frame is captured and sent over to skydive's server, the server runs at a fixed interval to run the model.
4. As skydive's agent runs, it receives the pictures and audios and then decides to either act on it or not. 
5. If the agent does, then the skydive server sends a message down through the webRTC connection to our client. 
6. Our client on receiving the message, sends it ot the core loop buffer. 
7. The core loop reads the message from the buffer and then decides what to do on it.
8. The core loop runs a bunch of subsystems (action, telemetry, history, etc) that processes data in buffers and its global state.
9. The core loop writes out to the appropriate buffers for writing actions to the computer, history files, etc. 
10. Separate actor threads for each input then perform writes to the hsitory store, update the screen ink overlays, update the droids, etc.



### Network synchronization

With a remote player, the server has to know when the player is out of sync with it. So WifeDive runs at fixed logical ticks, and every event is stamped with a hybrid timestamp: the tick it was handled in and its real time.

Every message to Skydive carries those timestamps.

### Lag compensation

The agent runs on a server far from your computer, so everything it does arrives late: about 20 ms if you are close to its relay, hundreds of milliseconds if you are far.

So each frame of your screen that WifeDive sends carries its capture time, and each command Skydive sends back names the capture time `t` of the frame it decided from. WifeDive keeps three times for the display it shows the agent:

- **A**, the first frame it sent of this display,
- **B**, the newest frame it sent,
- **C**, when the agent was moved to this display from another: the old display's last frame.

A command is acted on only if `A − 50 ms ≤ t ≤ B + 50 ms`, and `t > C + 50 ms` when there is a C. Any other command was decided from a screen that is no longer there, and is skipped as stale. The 50 ms of slack covers rounding to whole milliseconds and the jitter of mapping video time to real time on both sides.

Your own mouse and keyboard win too: while you move or type, the agent's desktop commands are skipped, and each new frame tells Skydive that you are using it, until you stop.

### Fixed tick speed

Each tick is 5 ms, so all slow work runs outside the core loop. For example:

#### No memory allocations on the hot path

The loop does not allocate memory in a tick: everything it needs is allocated up front, in arenas, slabs and other preallocated pools. Tests count every allocation the loop's own thread makes, over every golden recording.

#### Separate decoder, memory and device paths

Device work, system calls and other slow work run on their own threads and loops, which exchange buffers with the main loop.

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

They talk to the loop through fixed-size queues and buffers allocated once at the start and passed by index. When a queue is full the loop never waits: the call ends as overloaded instead.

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

Wifedive uses typical agentic development. 
Namely it uses verification methods and agentic factory, ala industrial engineering. 

#### Formal verification 
- **TLA+ models** of the call's rules ([`docs/spec/tla`](docs/spec/tla)) are used to ensure that things are logically consistent. 
- the session's lifecycle
- memory updates, inspection and how they combine.

Seeded random walks of each model run against the Rust core and check the invariants after every tick and tested via TLC.

#### Replay tests

- **Golden replays**: recordings of real calls replayed through the core, which must make the same decisions. This includes client/server side replay. 

- **A fake Skydive server** ([`portos-testkit`](crates/portos-testkit/src/skydive/mod.rs)): A real skydive server is written to be able to test client side behavior, through which we allocated

#### Performance tests
- **No allocation in a tick**: a counting allocator watches the loop's thread over every golden recording to ensure that there are 0 allocations during runtime 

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

### Single click

![One click cycle: command to result, result to visible, visible to the frame the agent used, and that frame to the next command](docs/media/timing/one-click-cycle-intervals.svg)

### Clicks over a second

![Skydive click cycles: the agent waits and thinks; WifeDive acts in 22 ms](docs/media/timing/skydive-click-cycle-timing.svg)

### Click misfires
Sometimes, the time when a command appears on the screen buffer isn't synced up to when the message gets sent to the agent, so the tick gets lost.

![A click's true time to the screen against the time we measure](docs/media/timing/click-to-screen-true-timing.svg)

### From click to the frame the agent gets

![From a click to the screen, the next captured frame and the agent](docs/media/timing/click-to-screen-to-agent-timing.svg)

### More detail

- [Windows plan](docs/skydive-windows-plan.md): the components and how they fit
- [Core spec](docs/skydive-core-spec.md): the loop, its rules and its budgets
- [Testing](docs/development/TESTING.md): fixtures, the fake server and how to run the tests
- [User guide](docs/guides/agent-avatar.md): settings and what each one does

## License

WifeDive is licensed under either of

- [Apache License, Version 2.0](LICENSE-APACHE)
- [MIT license](LICENSE-MIT)

at your option. The characters' artwork and the reading dictionaries have their own terms: see [`assets/agents/NOTICE.md`](assets/agents/NOTICE.md) and [`third_party/`](third_party/). Unless you say otherwise, any contribution you submit for inclusion in WifeDive is licensed the same way, without any other terms or conditions.

"Skydive", "OpenAI" and "ChatGPT" are OpenAI's names. WifeDive is not made or endorsed by OpenAI.
