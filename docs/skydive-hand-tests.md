# Skydive hand tests

The steps the [coverage matrix](skydive-test-matrix.md) could not automate, for the owner's hand
pass (wire Task 29). Each step says what to do, what to expect, and why no test does it. A step for
something not built yet says so: it records what the build does today, and becomes a real check
when the feature lands. Task 29 adds the whole-product pass to this file.

Run them on a Windows 11 computer at its own desktop (not over Remote Desktop), signed in with a
ChatGPT account that has Skydive access, unless a step says otherwise.

The [owner-run response comparison](development/TESTING.md#wifedive-response-latency)
records voice and typed scroll and click trials on an isolated display. Automated tests cover
the timing arithmetic, fake scene, transport and replay.

## H1. Install from the MSI

CX §3.0, items 1 and 3.

1. Download `wifedive-<version>-windows-x64.msi` from the GitHub releases page.
2. Run it as a standard user.

Expect: no administrator prompt, no UAC, no wizard pages. It installs under
`%LOCALAPPDATA%\Programs\wifedive`, adds a **wifedive** Start-menu entry, turns on start at
sign-in (Settings → Apps → Startup lists it), and starts the tray, which opens its first window.

Why by hand: the published download and interactive Windows Installer flow need a release MSI and
a clean Windows user. The offline package and tray tests cover bundling and instance setup.

## H2. SmartScreen on an unsigned download

CX §3.0, item 2.

1. Download the MSI with a browser, so the file carries the mark of the web, and open it.

Expect: "Windows protected your PC". **More info**, then **Run anyway**, installs it. The README
shows those two clicks and says why (an unsigned pre-release).

Why by hand: SmartScreen judges real downloads only; nothing can fake its reputation check.


## H4. Microphone access off in Windows

CX §5.1 A1.

1. Turn off Settings → Privacy & security → Microphone → "Let desktop apps access your microphone".
2. Open the setup window's microphone step.

Expect: **Couldn't use the microphone** (`MICROPHONE_UNAVAILABLE`) with **Open settings**, which
opens `ms-settings:privacy-microphone`. Turn access back on and return to the window: the step
checks again on focus and the level meter moves.

Why by hand: the privacy switch is a Windows setting a test must not change for the whole computer.

## H5. The echo check with speakers that leak

CX §5.1 A3.

1. In the microphone step, unplug headphones so sound comes out of the speakers, turn the volume
   up, and run the echo check.
2. Run it again with headphones on.

Expect: with speakers, "Your speakers are leaking into your microphone. Use headphones, or your
agent may interrupt itself.", and **Next** still works. With headphones, no echo is heard.

Why by hand: the tests' fake microphone hears nothing the page plays; a leak needs a real speaker
and microphone in one room.

## H6. A real microphone chosen in Settings

Config key `microphone`.

1. With two microphones plugged in, pick the second in the Droid settings window and save.
2. Start a call and speak a question.

Expect: the call hears the chosen microphone (its level moves when you speak into it, not the
other). Unplug it during a call: the call goes on, using no microphone until it is back.

Why by hand: a call to a test server opens no microphone, so a test can only see the name stored.

## H7. The wake word starts a call

CX §4.1, "Say the wake word".

1. Enroll a wake word (`portos agent wake-enroll`), with the droid's voice set to `wifedive`.
2. Say it.

Expect: the rising tone, the character wakes, and a call starts as if Talk was pressed. A failure
shows an error card.

Why by hand: it needs the person's own enrolled voice and a real microphone.

## Owner-run shortcut check (H8)

The [coverage matrix](skydive-test-matrix.md) links the automated checks for shortcut actions, registration and input handling. The Windows delivery check uses the real droid window, Ctrl+Alt+W and a local FakeSkydive call. Run it from Windows PowerShell at the desktop.

```powershell
$env:PORTOS_SKYDIVE_LIVE = "1"
$env:PORTOS_SKYDIVE_DESKTOP = "1"
cargo build --workspace; if ($?) { cargo test -p portos-skydive --test live_hotkey live_hotkey_starts_and_ends_a_fake_call -- --ignored }
Remove-Item Env:PORTOS_SKYDIVE_LIVE, Env:PORTOS_SKYDIVE_DESKTOP
```

## H9. Speaking and call tones

CX §4.2, Speaking, and the tones in §4.1.

1. Start a call and ask something that takes the model a moment.
2. Listen to the tones as the call starts, connects, ends, and fails (for example, offline).

Expect: the rising two-note tone on the click, the chime when the call connects, the falling tone
when it ends, the low falling tone when it fails. Skydive sends no audio back, so **Speaking**
never shows.

Listen for the tones by hand because their sound needs a person's judgement. There is no incoming
speech to trigger **Speaking**.

## H10. What only a Skydive call shows

The border and cursor badge in CX §4.3 are pending.

1. Start a call and ask the agent to move the pointer.

Expect the border around the granted display to brighten while commands run and a badge beside
the moving pointer. The [offline catalogue](skydive-test-matrix.md) covers ink, Spotlight and review outcomes.
Offscreen tests check the Spotlight box, review card, countdown and per-group close control.
Automated tests cover Tab, expiry, cancellation and interruption during review.

The [worker test](skydive-test-matrix.md) checks continuous pointer input and interruption with a fake desktop. How the overlay looks and how its controls feel are checked on a real display.

The ink window has its own owner-run test. On an interactive Windows desktop, leave an app or
the desktop underneath the primary monitor's centre and keep the foreground window steady.

```powershell
$env:PORTOS_SKYDIVE_LIVE='1'
$env:PORTOS_SKYDIVE_DESKTOP='1'
cargo build --workspace; if ($?) { cargo test -p portos-skydive --test window -- --ignored }
Remove-Item Env:PORTOS_SKYDIVE_LIVE, Env:PORTOS_SKYDIVE_DESKTOP
```

## H11. Report a problem

CX §4.5, **Report a problem**; §5.3 C2's Report a problem; §6, problem reports.

When built, **Report a problem** in the ⋯ menu saves a trace with no tokens, screen images or typed
text, and shows the file before it goes anywhere.

For a failed call, check `logs/daemon.log` in the Port OS home, or `logs/app-server.log` for an
app-server. `portos wifedive history` shows the end reason from the local call journal.

Why by hand: not built.

## H14. A window that hides itself from capture

CX §5.3 C7.

1. Open an app that hides its window from screen capture (a password manager, or a DRM video in a
   browser) and ask the model what it sees there.

Expect: no card; the model sees black where the window is and says so.

Why by hand: it needs another vendor's protected window on the real display.

## H16. The wifedive worker crashes during a call

CX §5.3 C9.

1. Start a call, then end the `portos-skydive-worker` process in Task Manager.

Expect (CX): **Couldn't reach the droid** (`DROID_UNREACHABLE`), "Your keyboard and mouse were
released."; no key or button stays held; the call does not restart by itself. Today the droid goes
back to sleep with no card (`plugin/tests/call.rs` pins "no error card"): record that.

Why by hand: the card is not built; once it is, a test can pin it like the other call cards.
The loopback process tests cover the daemon's `worker_crashed` record, exit code and recovered call checkpoint.

## H17. Talk while the screen is locked or a UAC prompt is up

CX §5.2 B7.

1. Start a UAC prompt (for example, **Run as administrator** on any app) and, while it is up,
   start a call with the wake word; or lock the screen and do the same from a
   script (`portos wifedive say` over SSH).

Expect (CX): nothing shows; the character stays asleep until the user is back. Today the worker
refuses (`SKYDIVE_NOT_INTERACTIVE`) and the droid, which has no case for that reason, shows the
generic **Couldn't connect** card: record what shows when you are back.

Why by hand: the droid's handling is not built; the secure desktop and the lock screen need a real
session.

## H18. A real sleep and resume during a call

CX §4.4 (the computer sleeps); [`SKYDIVE_SUSPENDED`](reference/errors.md#skydive_suspended).

1. Start a call and ask the agent to hold a key down (for example: "hold shift").
2. While it holds it, put the computer to sleep (**Start** → **Power** → **Sleep**, or close the lid).
3. Wake the computer and sign in.

Expect: no key or button stays held (type a few letters: they are not capitals); the call has ended
(`portos wifedive status --json` shows `callState` `idle` and `reason` `SKYDIVE_SUSPENDED`, or
`user_stop` if Windows locked the screen first); the character is asleep with no error card;
nothing reconnects by itself, and the next **Talk** starts a new call.

Why by hand: a test cannot put the owner's computer to sleep; the tests feed the sleep notice to
the session watch instead (`tests/release.rs`, `tests/release_sleep.rs`).

## H19. Probe a dropped call and a reserved answer (M5, owner only)

Run from the workspace root in Windows PowerShell 5.1 with a Codex sign-in that can use
Skydive. This opens real calls. Each sends a synthetic still and the fixed prompt “Press the
letter a once and then stop.” Input goes to a fake sink. There is no microphone, desktop
capture or desktop control. Each probe uses an empty temporary store.

```powershell
$out = Join-Path $env:TEMP ("skydive-reconnect-" + [guid]::NewGuid().ToString("N"))
$env:PORTOS_SKYDIVE_PROBE_DIR = $out
$env:PORTOS_SKYDIVE_LIVE = "1"
try {
    cargo build --workspace
    if (-not $?) { throw "Build failed. Do not run the probe." }
    cargo test -p portos-skydive --all-features --test g3_reconnect -- --ignored --exact live_g3_reconnect --nocapture
    if ($LASTEXITCODE -ne 0) { throw "Probe failed. Do not vendor an incomplete run." }
} finally {
    Remove-Item Env:PORTOS_SKYDIVE_LIVE, Env:PORTOS_SKYDIVE_PROBE_DIR -ErrorAction SilentlyContinue
}
```

Look in `$out\resume\client-trace.jsonl` and `$out\reuse\client-trace.jsonl`. The console
reports timings only. A passing test means the observations were saved. A refused request
is a valid observation.

1. Check that `initial.results` matches the `initial.press` command and was written to the
   data channel. The subsequent `initial.done` must name the accepted prompt's submission
   and `initial.committed` must acknowledge that update before `probe.dropped`. Earlier saves
   do not count. If the server omits the inline completion, the probe times out without
   collecting reconnect evidence. The first socket disappears without a close.
   The second `probe.offer` uses the original history number
   and id, the latest saved revision and `history.resume = true`. In `resume` the new POST
   follows a 4 s backoff.
2. In `reuse` the probe requests a reservation with `transport.instant_connect = true` during
   the last second of backoff. It holds the unused answer with its matching socket until
   at least 4 s after the drop. `probe.reserved` marks answer-body receipt. At `probe.reuse`,
   `cached_ms` includes preparation since receipt and must be below 5,000. Activation makes
   no further POST. Check `probe.result` for `answer_to_dc_ms` and `within_budget` (5 s including
   time cached). A missing channel time means it never opened.
3. Check `session.created`, its echoed history and revision, and `probe.result.accepted` (the
   core validated the handshake). If the server closes in the same tick, acceptance can be
   true with no UI opening timestamp (`dc_to_created_ms` is null).
   Note every `memory.history.request` origin revision, page
   index and stream during the first 3 s after opening. No stream field means legacy JSON.
   Report whether the server accepts resume or explicitly refuses it and needs continuation
   (number +1). Flag a conflicting resume echo. A timeout, access failure or unknown outcome
   leaves question 10 open. Only the live service can settle this.

To vendor a reviewed run, scan both files for credentials, ids, SDP, text and item data.
Keep only the scrubbed files. Recordings go in the private goldens folder, never in this
repository ([TESTING](development/TESTING.md#skydive-goldens)). From the same shell, stage the
two immutable traces there and obtain the SHA-256 hashes for the manifest.

```powershell
$root = if ($env:PORTOS_SKYDIVE_GOLDENS) { $env:PORTOS_SKYDIVE_GOLDENS } else { "..\portos-wifedive-goldens\goldens" }
$golden = "$root\reconnect"
if (Test-Path $golden) { throw "Keep the existing golden intact." }
foreach ($name in "resume", "reuse") {
    $dest = New-Item -ItemType Directory -Path "$golden\recordings\$name" -Force
    Copy-Item -LiteralPath "$out\$name\client-trace.jsonl" -Destination $dest.FullName
    Get-FileHash -Algorithm SHA256 -LiteralPath "$($dest.FullName)\client-trace.jsonl"
}
```

Use `session-continuation/manifest.json` as the layout for `reconnect/manifest.json`.
Record each relative path and `files_sha256.client`, the observed outcome and checks for
the handshake and requested pages. The first leg is metadata so each replay has one handshake.
Add the scenario to `index.json` and the G0 tests in `tests/goldens.rs`, and account for the new
traces and event counts in `tests/wire_goldens.rs`. Keep the original reference scores separate.
Run `cargo test -p portos-skydive-core --all-features --test goldens --test wire_goldens` before
committing the golden to the private goldens. Never promote loopback recordings or edit an existing recording.
