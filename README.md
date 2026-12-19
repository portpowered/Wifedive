# WifeDive

An open source client for [OpenAI Skydive](https://openai.com/index/meet-skydive/) on Windows, using the real OpenAI Skydive API.

![WifeDive drawing the cat at the table in Paint](docs/media/wifedive-launch.gif)

As of this writing, it is the only open source client we know of that can actually use the Skydive API.

See the [landing page](https://portoperatingsystem.com/products/wifedive/).

## How to install

1. [Download the installer](https://github.com/portpowered/Wifedive/releases/latest/download/portos-windows-x64.msi)
2. Run it
3. Click the microphone

## Required

- Windows 11
- A ChatGPT subscription, signed in on this PC

## Compared with Skydive on Mac

A full click cycle runs marginally faster than Skydive on a Mac. Both are on the same time scale below: the agent's thinking time per command is about 350 to 420 ms with us, against 576 to 890 ms on the Mac reference, and each gap between commands is about 390 to 430 ms, against about 450 ms. The Mac client carried out its three commands in 10 ms; we take 24 ms for a move and a click.

![Mac reference and WifeDive, one agent cycle each, on the same time scale](docs/media/timing/mac-vs-ours-agent-cycle.svg)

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

### Screen capture and send timing

The image the agent sees should match what is on your screen. So WifeDive times its screen capture to your display's refresh rate, and sends at most 30 frames a second: on a 60 Hz screen, every other refresh.

## Timings

One click, from the agent's command to the screen and back to the agent:

![One click cycle: command to result, result to visible, visible to the frame the agent used, and that frame to the next command](docs/media/timing/one-click-cycle-intervals.svg)

The same cycle over a second, and our share of it (about 22 ms of each 575 ms cycle):

![Skydive click cycles: the agent waits and thinks; WifeDive acts in 22 ms](docs/media/timing/skydive-click-cycle-timing.svg)

When a click really reaches the screen (about 25 ms), and when we can measure it (about 61 ms, because we sample the screen at 30 fps):

![A click's true time to the screen against the time we measure](docs/media/timing/click-to-screen-true-timing.svg)

And from the click to the frame the agent gets:

![From a click to the screen, the next captured frame and the agent](docs/media/timing/click-to-screen-to-agent-timing.svg)
