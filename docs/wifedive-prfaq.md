# wifedive — PRFAQ

Status: draft (2026-12-15)
Companions: [architecture plan](skydive-windows-plan.md), [customer experience](wifedive-cx.md),
[README draft](wifedive-readme-draft.md).

## Press release

**wifedive brings OpenAI's realtime computer-use agent to Windows, as open source**

*Talk to an AI that sees your screen and uses your mouse and keyboard on any Windows PC.*

Until now, Skydive, OpenAI's realtime agent that watches your screen and acts on it while you talk, has
run only on the Mac. Today we are releasing wifedive, an open-source Windows client that connects to
the same service. Install it, sign in with ChatGPT, click the Port OS droid on your desktop and say what you want: "file
these invoices into the Q4 folder", "show me where the export setting is", "fill this form from the
PDF on the left".

Most computer-use agents take a screenshot, think, act and take another screenshot. Skydive streams
your screen as video and your voice as audio and talks back while it works, so it feels like someone
sitting next to you. wifedive keeps that feel on Windows: it captures at 30 frames a second,
interrupts the moment you touch the mouse, and draws on a see-through layer to show you what it means
before it clicks.

"I wanted to try it on the computer I actually work on, which runs Windows," said a member of the
wifedive team. "We built it as a fork of Port OS Desktop, which already knew how to capture Windows
screens and send input safely, and we test it against hundreds of recorded sessions so that it behaves
like the Mac client does."

wifedive works on the whole screen by default, because that is how people work: switching apps,
dragging files, answering a dialog that pops up. It says so up front, asks once, and shows a border and
an awake character whenever it is connected; asleep, it sends nothing. It cannot touch the lock screen, admin prompts or elevated
apps, and moving the mouse always wins.

wifedive is free, licensed under MIT or Apache-2.0, at your choice. It needs a ChatGPT account with Skydive access. Download it
from GitHub.

## External FAQ

**What do I need?** Windows 10 (22H2) or 11 on x64, a microphone (headphones help), and a ChatGPT account
with Skydive access.

**Is it made by OpenAI?** No. It is an independent open-source client, built with OpenAI's permission to
use and test the service. OpenAI runs the model and the service.

**What does it send, and to whom?** While a session runs: video of the display you chose, your
microphone, anything you type to it, and the tasks and notes it saved, to OpenAI. Nothing when no
session runs. To us: one anonymous install or update ping to Google Analytics, and usage statistics
(setup steps, session length, error codes), on by default and easy to turn off. Never your screen, voice, text or notes.

**Can it see everything on my screen?** Everything on the display you chose, while a session runs,
except windows that protect their contents (some video and banking apps) and wifedive's own controls.
Close what you don't want seen. A list of apps it never sees is planned.

**Can I limit it to one window?** Not in the first release. Window-only sessions are planned: you will
pick one app window, and the AI will see and act only there.

**How do I stop it?** Move the mouse, press End call, or lock the screen. Any key it
was holding is released at once.

**Why does it identify as a Mac?** The service was built and recorded with a Mac client. Reporting the
same profile makes it behave as tested; wifedive translates Mac shortcuts to Windows ones. It will
switch when a Windows profile exists.

**What happens when the AI wants "Spotlight"?** It types the app's name into a small wifedive search box
and presses Enter; wifedive brings that app's window forward, or opens the app. It does not use Windows
Search, which also offers web, settings and file results and can send what is typed to Bing.

**Can it run commands or read my files?** Only through the screen, like a person would. It has no shell
and no file access of its own.

**Does it work with several monitors?** It works on one display per session, the one you choose.

**Is it signed?** Not yet; Windows SmartScreen warns on install. Signing is planned.

## Internal FAQ

**Why build this at all?** We have permission to use and test Skydive, and our users are on Windows.
Recorded sessions show the protocol well enough to build a client that replays them exactly, which is
the fastest way to learn whether the realtime feel survives on Windows.

**Why open source?** Users are trusting a client with their whole screen and their input. They should be
able to read what it sends and what it can do. The fork also keeps Port OS Desktop's license.

**What has to be true before the repository is public?** These are blockers, not nice-to-haves:

1. **Written agreement from OpenAI** to publish a client for a service that has no public
   documentation, under a name they accept, that uses ChatGPT credentials obtained through Codex, and
   that reports a macOS profile. Our current permission is to use and test it; publishing is a
   different thing.
2. **The goldens stay private unless cleared.** The recordings contain real screens, voices, account
   IDs and tokens. Public CI uses synthetic fixtures generated from the tool catalogue; the recorded
   goldens run only in a private CI job. Any golden that is published is scrubbed and reviewed first.
3. **The product name.** "wifedive" is a working name. Check that it is one we want public before
   launch, and that it does not suggest OpenAI made it.
4. **The README states plainly** that it is not an OpenAI product and needs Skydive access.

**Why full desktop and not window-only by default?** Window-only would stop the agent from switching
apps, using the taskbar or answering a dialog from another process, which covers much of what people
ask for. Skydive on the Mac works on the whole screen, and the goldens were recorded that way. We
mitigate with a one-time explicit consent, a visible border and an awake character, user-wins interruption,
the Windows boundaries we cannot cross (secure desktop, elevated apps), and no input while locked.
Window-only and a never-see list are P1.

**Does full desktop contradict Port OS Desktop's computer-use contract?** Yes, partly. The contract binds
input to an approved app or window. wifedive adds a `display` grant mode to the computer-use engine and
updates the contract in the same change ([plan §9.2](skydive-windows-plan.md#92-the-full-desktop-grant)).

**Why pretend to be a Mac, and what does it cost?** It is the cheapest way to make the service behave
like the recordings: same prompts, same tool set, same coordinate conventions. The cost is that the
model expects a Mac (menu bar, Cmd shortcuts, Spotlight) and sees Windows. Keyboard translation and the Spotlight
query cover most of it; the rest is measured at G3 as task success, and is the main argument for a
Windows profile later.

**Did we consider alternatives?**

| Alternative | Why not now |
|---|---|
| Identify as Windows | The service has no recorded Windows behaviour; we could not tell our bugs from the service's. Revisit once OpenAI offers one. |
| Port the Python reference client | It is headless (no input monitor, no overlay, no NACKs) and has no Windows capture or input. |
| A C#/.NET client | We would rebuild WebRTC, capture, input and the policy engine that portos-desktop already has in Rust ([plan §12](skydive-windows-plan.md#12-why-not-the-cnet-plan)). |
| Windows Search for `spotlight` | The model only uses Spotlight to bring an app forward. Doing that directly is faster, behaves the same on every Windows version, shows no web results, and sends nothing to Bing. Kept as the fallback if G3 shows the model needs files or settings. |
| Window-only by default | See above. |
| A new UI of its own | We reuse the droid's window and character instead: Talk starts a Skydive call, the character is awake during it and asleep otherwise. Only the brain and the media differ: the model is the server's, not Codex, and the call runs in the native worker because a webview cannot send H.264 with STIME. |

**What are the biggest risks?**

| Risk | Mitigation |
|---|---|
| OpenAI changes the protocol without notice | Goldens in CI catch it; the wire codec is the only place wire types live; version check with a clear "needs an update" message. |
| str0m cannot match what the server expects (ice-lite, DTLS role, H.264 packetisation) | Milestone M1 (first session established) is a go/no-go on this before any desktop work. |
| The agent acts somewhere it should not | Consent, visibility, user-wins, freshness checks, secure-desktop and UIPI boundaries; window-only and a never-see list in P1. |
| Echo makes the agent interrupt itself | AEC on by default; an echo check in the first run that recommends headphones. |
| Publishing data we should not | Goldens stay private; traces have no tokens, images or typed text. |

**How do we know it works?** Every tool the model can call is in a catalogue with test cases. A coverage
test fails the build if a tool has none. The protocol core replays every golden byte for byte, the worker
runs every tool against a fake desktop, and a small set of live runs measures task success and latency.
See the [plan](skydive-windows-plan.md#8-tool-catalogue-and-per-tool-coverage).

**What does success look like at launch?** A new user goes from install to a working practice session
in under 3 minutes; the hotkey reaches "Listening" in under 2 s at p50; stop releases all input in
under 100 ms; and the G3 scenarios succeed as often on Windows as the recordings did on the Mac.

**What is not in the first release?** Window-only sessions, the never-see list, more than one display, a signed installer, and a Windows client profile.
