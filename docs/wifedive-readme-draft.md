# Draft: README for the wifedive repository

Status: draft (2026-12-15). This is what `README.md` in the open-source wifedive fork would say. Its
links point to where these documents live in this repository today. Before it is published, the open
questions in the [PRFAQ](wifedive-prfaq.md#internal-faq) must be closed, above all written agreement from
OpenAI.

---

# wifedive

**Talk to an AI that can see your Windows screen and use your mouse and keyboard.**

wifedive is an open-source Windows client for OpenAI's Skydive realtime computer-use service. Click your
agent, the Port OS droid that sits on your desktop, say what you want done, and watch it happen. It
wakes up while it works and goes back to sleep when you end the call. It can point and draw on your screen
to show you something, ask before a risky click, and keep a list of what it is working on. Move your
mouse and it stops.

> **Status: early preview.** wifedive needs a ChatGPT account with Skydive access. Releases are unsigned
> pre-releases. It reports itself to the service as a macOS client (see
> [Why does it say macOS?](#why-does-it-say-macos)).

## What it does

- **Sees your whole screen.** It streams one display to the model while a session runs, and nothing
  when no session is running.
- **Uses your mouse and keyboard.** Clicks, typing, shortcuts, scrolling and dragging on that display.
- **Points and draws.** It can circle, underline, highlight or write on a see-through layer above
  your apps, without changing them.
- **Asks before it acts, when it should.** A card shows what it is about to do; press Tab to let it go
  ahead.
- **Remembers what it is doing.** Its tasks and notes are kept on your computer between sessions.
- **Stops when you do.** Moving the mouse or typing interrupts it; **End call** or
  locking the screen ends the session.

It cannot see or control the lock screen, UAC prompts, or apps running as administrator.

## Install

1. Download `wifedive-<version>-windows-x64.msi` from [Releases](https://github.com/OWNER/wifedive/releases).
2. Run it. While releases are unsigned, Windows SmartScreen warns you: choose **More info**, then
   **Run anyway**. It installs for you only, with no administrator prompt.
3. The MSI includes wifedive, and the tray sets it up when it starts. If you use the Windows archive,
   unpack it and open `portos-tray.exe` for the same setup.
4. Choose your agent. If Setup shows a sign-in code, follow the link and sign in with the ChatGPT
   account that has Skydive access. Check your microphone and grant a display in **Your screen**.
   Review the usage statistics choice, then press **Talk** to try a call.

Windows 10 (22H2) or Windows 11, x64. Headphones are recommended.

Updates keep your settings and apply the new bundled worker version on startup. Older bundles without a receipt are upgraded when their files match the release history built into the CLI. If startup was interrupted, **Try again** checks the installed version before continuing.

## Use

| To | Do |
|---|---|
| Start a session | click your agent, press **Talk**, or say its wake word |
| End it | **End call** (or your configured shortcut, with Ctrl+Alt+W offered in Settings) |
| Talk | just speak; or type in the droid's text box |
| Take over | move the mouse or type; it waits until you stop |
| Let a reviewed action go ahead now | **Tab** while the review card shows |
| See its tasks and notes | tray menu → **Tasks and notes** |
| Change the hotkey, microphone or display | tray menu → **Settings** |

The [customer experience document](wifedive-cx.md) describes every screen and every error message.

## Privacy

- While a session runs, wifedive sends the chosen display's video, your microphone audio, anything you
  type to it, and its own saved tasks and notes (when the service asks) to OpenAI under your ChatGPT
  account. OpenAI's terms and privacy policy apply to that data.
- Nothing goes to OpenAI when no session is running.
- Official releases send one anonymous ping to Google Analytics when installed or updated, using a
  random id that is never stored. Usage statistics (setup steps, session length, error codes, kinds of
  tools used) are sent too, unless you turn them off during setup or in Settings. Never your screen, voice, text or notes. Turn
  everything off in Settings, with `WIFEDIVE_NO_ANALYTICS=1` or `DO_NOT_TRACK=1`, or install with
  `msiexec /i wifedive.msi ANALYTICS=0`. Builds from source send nothing.
- Your sign-in, tasks, notes and settings are kept in `%LOCALAPPDATA%\wifedive`. **Settings → Delete my
  data** removes them.
- Close apps you don't want it to see, such as a password manager, before starting a session.

## Why does it say macOS?

The Skydive service was built for a macOS client. wifedive reports a macOS client profile so that the
service behaves as it was recorded and tested, and translates Mac habits to Windows: Cmd shortcuts
become Ctrl shortcuts, Spotlight brings the named app forward or opens it, and so on (the
[alternatives table](skydive-windows-plan.md#72-macos-concepts-and-their-windows-alternatives-w10-w19)
lists them all). This is done with OpenAI's agreement, and it will change when the service offers a
Windows profile.

## How it works

wifedive is a fork of [Port OS Desktop](../README.md). A small Rust worker connects to the service
over WebRTC: your screen goes up as H.264 video and your voice as Opus audio (nothing comes
back as audio: the model acts rather than speaks), and its commands and your results go over a data channel. A protocol core with no I/O
decides what to do with each message; Windows-specific parts (capture, encoding, input, the overlay)
sit around it. The [architecture plan](skydive-windows-plan.md) describes every component.

## Build from source

Rust (the version in `rust-toolchain.toml`) on Windows 10 or 11 x64.

```sh
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Tests do not need network access or a ChatGPT account: they replay recorded sessions (goldens) against
the protocol core and against a fake desktop. Live tests against the service need an account with
Skydive access and are opt-in.

## Contributing

Issues and pull requests are welcome. Read [CONTRIBUTING.md](../CONTRIBUTING.md) first. Every tool the
model can call has a test case in the tool catalogue, and a change that adds a tool without one fails
the build.

Please do not post recordings, traces or screenshots of real sessions in issues: they can contain your
screen, your voice and your account details. **Report a problem** in the tray makes a trace without
them.

## Security

Report vulnerabilities privately through GitHub's security advisories, not in an issue.

## License

Apache-2.0, like Port OS Desktop. "Skydive", "OpenAI" and "ChatGPT" are OpenAI's names; wifedive is not
made or endorsed by OpenAI.
