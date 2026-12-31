# Wifedive CLI quickstart

Use `wifedive` to run a camera controller, lights or a local workspace. The
agent sees the active panel. It can switch tabs, but it cannot see your Mac
desktop through an application run.

## Install and try it offline

The Port OS release archive puts `wifedive` next to `portos` and this guide
(`WIFEDIVE.md`). Extract the whole directory and add it to PATH. Keep
`portos-mac-backend` beside the CLI on macOS. The installers put the CLI in
`/usr/local/bin` on macOS, `/usr/bin` on Debian and
`%LOCALAPPDATA%\Programs\PortOS` on Windows.

For a per-user Mac build from a checkout, install Rust and the Xcode command
line tools, then run these commands from the repository root.

```sh
scripts/install_wifedive_mac.sh
export PATH="$HOME/.local/bin:$PATH"
open "$HOME/Applications/Wifedive.app"
```

Double-clicking the app opens the local Notes board named `workspace`.
To try a simulated Ring with no account, run the following in a terminal.

```sh
wifedive --version
wifedive check
wifedive run --application ring --simulate --session-id demo --no-agent --view
```

Close the window, press Escape or use Ctrl-C to finish. Omit `--view` for
headless use. The panel renders independently of the monitor refresh rate.

## Use Grok on your computer

Use the **full Port OS desktop package** on Windows or macOS. The standalone
Skydive CLI archive lacks the droid. Keep `portos`, the tray and the plugins
installed together. If you built the Mac app from
source, run `sh scripts/install_wifedive_mac.sh --grok` to include them.
The local development app opens the droid when double-clicked and uses
`~/.portos-grok` by default. The full desktop package uses your normal
Port OS profile. Pass `--home PATH` to choose another.

1. Run `wifedive grok` or choose **Continue with Grok** in first-time
   desktop setup. Leave **Use Grok for background tasks** checked for
   computer controls. Clear it for a voice-only key or account. On an
   existing profile, select **Grok Voice (xAI)** under **Talk to** and
   choose your **Background agent** before verifying. Your previous
   runtime stays selected until you save.
2. Sign in with **X or Grok** and confirm the code on xAI's site. If the
   build offers only API keys, choose **API key** and verify an xAI key.
   Neither path requires a ChatGPT account. In first-time setup, choose your
   character and click **Finish**. You can skip the practice call.
3. Open **Droid settings…** or run `wifedive grok --settings`. Pick a voice
   and speed, review **Background agent**, then **Save**. The next time you
   run `wifedive grok`, it shows the droid without starting a call.
4. In **Computer access**, select just the apps you want the droid to see
   and control, acknowledge the scope and click **Allow selected apps**.
   This permission covers all local Port OS MCP clients. On Mac, use the
   shortcuts for any missing Screen Recording and Accessibility permissions
   and choose **Check again**. Only you can grant access in System Settings.
5. Open a new document in an approved app such as TextEdit. Type a request
   in **Ask Grok** and press **Enter**, or click the microphone and ask
   Grok to type a short line into the document. Click **Stop** to end the
   session. You can revoke access from the same panel at any time.

To check the installation without starting a call, or to type a task, use

```sh
wifedive grok --status --json
wifedive grok --settings
wifedive grok --ask "What can you help me with?"
```

The last command sends a task to xAI and may incur a charge. Omit its text
to read the task from standard input. The agent can use configured Port OS
tools. A shared window image or a requested, enabled camera snapshot can
reach xAI. For a voice-only setup choose **Off** for the background agent.
See [Grok Voice](agent-avatar.md#grok-voice) for all controls and for
`portos` commands that use the Mac development app's isolated profile.

## Connect a Ring camera

Use your linked Port OS account or sign in with the separate `port` CLI.
List endpoints, then copy the camera's full ID into the variable below.
Use an endpoint ID, not an account token or a temporary WebRTC session ID.

```sh
port endpoint list --json
export RING_ID='replace-with-the-camera-endpoint-id'
wifedive run --application ring --endpoint-id "$RING_ID" --session-id room --view --no-agent
```

**Live runs can move the camera and make sounds in the room.** Ring plays
a short start and end cue by default when it has speaker access. Toggle
each cue beside **Init** and **End**. Tap a direction for a step or hold
to pan. Release to stop. Arrow keys work too. Click **Sweep L 2s** or
**Sweep R 2s** for one smooth turn. **STOP** clears movement and sound.
After a missing receipt, check the picture before using **Set origin**.

## Ask the agent to operate it

Sign in to Codex first. Removing `--no-agent` sends the active panel and
live camera audio to Skydive, including camera audio while on other tabs.
The application path does not open the computer microphone.

```sh
wifedive run --application ring --endpoint-id "$RING_ID" --session-id room \
  --view --timings --seconds 300 --thinking high --return-home \
  --instructions "Pan slowly, save an image, then insert it on the Notes board."
```

`--return-home` estimates the starting position from movement receipts.
Add `--snapshot` to save the first picture or `--record` for a clip.
**Save image**, **Record** and **Stop rec** work in the panel too.
`--timings` writes local, action, network and estimated model timings to
`memories/timings.jsonl`. The server does not report exact inference time.

## Compare voice requests and camera actions

With permission from everyone in earshot, add `--record-voice` to a camera run.

```sh
wifedive run --application ring --endpoint-id "$RING_ID" --session-id room --view --record-voice
wifedive sessions show room
```

While **CAM + VOICE REC** is visible, incoming audio from the camera,
including background conversations, goes to a local `memories/voice-*.wav`.
End the run to stop. The file stays in the session until deleted.
Timings turn on automatically. Use the WAV sample offsets in
`memories/timings.jsonl` to line up speech with button presses, pan
receipts and errors. See [recording details](cli.md).

## Macros and MIDI

Run a preset or save and run a named movement and sound. Use `--simulate`
in place of `--endpoint-id "$RING_ID"` to rehearse without a live camera.

```sh
wifedive run --application ring --endpoint-id "$RING_ID" --session-id room --no-agent --macro hello
wifedive run --application ring --endpoint-id "$RING_ID" --session-id room --no-agent \
  --define-macro 'wink=R0.2 L0.2|pop|80|50' --macro wink
```

The example turns right and left for 0.2 seconds each. Pop starts after
80 ms at 50% gain. **New** opens the writer. **Preview** checks the draft
locally. **Try Ring** sends it to the camera. **Save** keeps it.

- **Session** is the default. Macros and pins live with Notes in
  `<store>/<session-id>/memories/board.json`.
- **Device** shares macros and cue settings across sessions for that camera
  in `<store>/.ring/<endpoint-uuid>.json`. Removing a session leaves them intact.
- Choose **Delete**, then tap a saved macro twice to confirm. **Done** exits
  delete mode. A built-in is hidden for this session. **Restore** brings
  back hidden presets. Reassign a cue or edit a dependent macro first.

Open **MIDI** from Ring or Roborock to play drums, sound macros and keys through
the connected speaker when available. Click a pad, then the steps it plays at,
then **PLAY**. On macOS choose **Local** for the Mac or **Both** for both
outputs: there a pattern plays once, up to 10 s. Local playback uses macOS
`afplay`. A standalone MIDI run opens without a camera. See the
[MIDI tab](cli.md#agent-and-media-settings).

## Reopen a session and organize Notes

```sh
wifedive sessions
wifedive sessions show room
wifedive run --application notes --session-id room --view --no-agent
```

Use the same session ID for the board, media, counter and saved agent
history. Reuse the Ring command and endpoint ID to reconnect the camera.
On macOS the default store is `~/Library/Application Support/Skydive/sessions`.
Use `--store PATH` consistently to keep data elsewhere. Local files are unencrypted.

Use **+ Page** and the arrows beside the page number to manage pages.
Text continues on a new page when full. **Prev** and **Next** browse saved
images. Choose **Insert image**, then drag it in **Text** mode. **Draw**
adds strokes. **Erase** removes the tapped stroke, picture or line of text.
Press **Clear** or **Delete page** twice to confirm. **Undo** restores the
last edit before you switch pages or close. Removing a picture from the
board keeps its original in the session library.

## More applications

```sh
wifedive run --application midi --session-id room --view --no-agent
wifedive run --application clicker --session-id room --view --no-agent
wifedive run --application roborock --simulate --session-id robot --view --no-agent
wifedive run --application lights --endpoint-id "$LIGHT_ID" --session-id lamp --view --no-agent
```

Set `LIGHT_ID` from the endpoint list first. To drive a real Roborock,
replace `--simulate` with its endpoint flag. A live run starts remote control.

## Mac window control

Use a separate local JSON-RPC process for computer control. This example
checks permissions for a TextEdit session and exits.

```sh
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"status","params":{}}' | \
  wifedive computer-use --app-id com.apple.TextEdit
```

Grant Screen Recording and Accessibility to the invoking app for window
capture and input. For an interactive session, keep the process open,
send `start-session`, then use its session ID for `list-windows`,
`focus-window`, `observe` and `end-session`. Only the listed bundle IDs
are allowed. Run `wifedive run --help` for all application flags.
