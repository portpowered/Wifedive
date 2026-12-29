# The Skydive protocol

What a client says to Skydive, for writing one in any language. This page tells the story. The
[reference](../reference/skydive-protocol.md) has every field, and the source of both is three files that
code generators can read:

| File | What it describes |
|---|---|
| [`api/skydive/openapi.json`](../../api/skydive/openapi.json) | The one HTTP call, which creates or re-establishes a session (OpenAPI 3.1) |
| [`api/skydive/asyncapi.json`](../../api/skydive/asyncapi.json) | Every message on the data channel, both ways (AsyncAPI 3.0) |
| [`api/skydive/webrtc.json`](../../api/skydive/webrtc.json) | The WebRTC connection, the audio and video, limits and deadlines |

The service has no public documentation. These files were made from recordings of the macOS app and from
the client in this repository, which presents itself as that app. The service can change, or refuse a client,
without notice. `x-status` in the files marks what is only inferred, old, or not in use.

## A session from start to end

1. Make a WebRTC offer with one audio track, one video track and one data channel ([below](#the-webrtc-connection)).
   Wait for the ICE candidates: there is no way to send them later.
2. `POST https://chatgpt.com/realtime/sd` with the session's settings and the offer. A 201 has the answer.
3. Apply the answer and start sending video at once. The data channel must open within 8 s.
4. The first event is `session.created`, within 1.553 s of the channel opening. It only comes once video
   arrives. Check that it repeats your `history` and your state's revision.
5. Send the startup `telemetry.report`, then your [instructions](#set-the-instructions).
6. The server asks for saved history with `memory.history.request`, if you said there is some.
7. The model watches the video and sends `computer.commands`. Run each `ready` command, answer it with
   `computer.command.results`, and follow that with its `command` telemetry.
8. The server sends `memory.update` when there is something to remember. Save it, then answer
   `memory.updated`.
9. Send `session.close` to end, or react to `computer.hangup` or `session.closed`.

## Set the effort

Effort is `session.computer.reasoning_effort` in the HTTP request: `minimal`, `low`, `medium`, `high` or
`xhigh`. The macOS app always asks for `xhigh`.

```json
{ "session": { "computer": { "reasoning_effort": "low" } } }
```

It holds for the whole session. No event changes it, so to change it, end the session and
[continue it](#re-establish-a-session) in a new one. In Rust: `Config::builder().effort(Effort::Low)`. On the
command line: `--effort low`.

## Set the instructions

There is no field for instructions. They are the first text you send once the session is open:

```json
{
  "type": "input.text.append",
  "event_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301",
  "submission_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301",
  "source": "typed",
  "text": "You are playing chess in the browser. Play white, and stop when the game ends."
}
```

- `submission_id` is the same as `event_id`. The server answers `input.accepted`, and the task the text
  becomes carries the id, so you can tell when it is `done`.
- Send more of them at any time, to change course or to ask for something else. This client sends at most
  8,192 bytes in one.
- `session.context` in the HTTP request is not for instructions. It tells the model the size of the picture
  and a few defaults, in a fixed form.

In Rust: `Config::builder().instructions("...")` for the first text, and `Call::say` for later ones.

## Re-establish a session

A dropped connection cannot be picked up again. Make a new session that continues the old one, with the same
HTTP call and a new offer:

| Field | New conversation | Continue |
|---|---|---|
| `history.id` | A new UUID | A new UUID |
| `history.number` | The next number | The next number |
| `history.resume` | `false` | `false` |
| `history.remaining_items` | 0 | The items you did not put in the snapshot |
| `state_snapshot` | Revision 0, `next_task_id` 1, empty lists | What you saved |

There are two ways to hand over the history. When it fits the 8 MiB limit, put the items in
`state_snapshot.items` and say 0 remain. Otherwise name the tasks in `deferred_tasks`, count the files in
`deferred_files` and the items in `remaining_items`, and the server fetches them in pages with
`memory.history.request`. Leave `deferred_tasks` out when there are none: an empty list is refused.

What to do when it goes wrong:

- The request never reached the server: send it again.
- 401: refresh the token and send the same request once more.
- A timeout, a 5xx, or another 2xx: the session may exist. Do not send the offer again. Tell the user.
- `error` and `session.closed` with `protocol_error` within 5 s of opening: the saved history was refused.
  Try again without the history items, and then with an empty state.

`history.resume: true` and `transport.instant_connect: true` are what the macOS app uses for its own quick
reconnect. They are in the schemas, but this client has not seen the live server accept a resume, so its
products do not use them.

## The WebRTC connection

| | Audio | Video | Data |
|---|---|---|---|
| Direction | `sendrecv`, but the server only listens | `sendonly` | Both ways |
| Codec | Opus, payload type 111, 48 kHz, 20 ms packets, in-band FEC | H.264 constrained baseline, payload type 98, 90 kHz, packetization mode 1, `42e01f` | JSON text, and binary history frames |
| Extras | | RTX on payload type 99; NACK, PLI, FIR, transport-cc and REMB | Stream 0, negotiated, ordered, reliable, empty label |

Everything is on one bundled transport: `UDP/TLS/RTP/SAVPF` with rtcp-mux. The server is ICE-lite and answers
`a=setup:active`, so the client makes the ICE checks and is the DTLS server. SCTP messages can be 256 KiB,
but an event can be 65,536 bytes at most.

Video is about 30 pictures a second, scaled to about 768 blocks of 32×32 pixels (1024×576 for a 16:9
screen). Send a keyframe at the start, when the server asks with PLI or FIR, when the screen changes size and
for `computer.inspect`. There is no regular keyframe and no B-frame.

### Are there special SSRC or RTP extensions?

No. The offer has the usual `cname` and `msid` SSRC lines and one `FID` group for retransmissions. Its RTP
header extensions are the standard ones that this client's WebRTC library offers by itself
([list](../reference/skydive-protocol.md#rtp-header-extensions)). There is no simulcast. We have not recorded which
extensions the live server accepts.

### The one special thing: the capture time in the video

Every picture carries the time it was captured, inside the H.264 stream. It is an SEI message
(`user_data_unregistered`) in front of every access unit, also those that are not keyframes:

| Bytes | Content |
|---|---|
| 0 to 15 | The UUID `768bb58b-6d65-473f-a68d-5354494d4503` |
| 16 to 23 | The capture time as a 64-bit NTP timestamp |
| 24 to 31 | The capture time in microseconds, on your monotonic clock |
| 32 to 39 | The time the source made the picture, in microseconds, on the same clock |

All numbers are big-endian, and the usual H.264 emulation prevention applies. The server sends the first time
back, in NTP milliseconds, as `input_video_capture_ntp_ms`: it says which picture the model was looking
at when it decided on a command. Most WebRTC libraries do not add this by themselves, so plan for a hook
between the encoder and the packetizer.

### Refuse stale commands

Before you run a command, check its `input_video_capture_ntp_ms`. It must not be earlier than the first picture
of the present view, nor later than the newest one, with 50 ms to spare on each side. The view starts again
when the display changes, and pictures up to 50 ms after the end of the last view no longer count. Answer a
command that fails this, or has no time, with `skipped` and `stale_context`. `computer.stop` never has a time:
answer it the same way, but let go of every key and button.

## Port the client

1. Generate types from `openapi.json` and `asyncapi.json`, or read the JSON and write them by hand: each schema
   says what it is for, and each message has an example you can test with.
2. Read events one command at a time. One malformed command must only fail itself, with
   `failed`/`invalid_command`; a generated type that reads the whole batch fails all of it.
3. Close the session on an event `type` you do not know. The list is closed.
4. Keep the fields you do not know in tasks, files and history items, and send them back as they came. Much of
   their content is encrypted.
5. Write the clock values in results as seconds with six decimals.
6. Never log the token, the account id, the session id, the SDP or the text of an error.

## Change the protocol in this repository

`crates/skydive-protocol` holds the Rust types, and the client's names, values, limits and messages come from
it. Edit the JSON, then write the Rust and the reference again:

```sh
PORTOS_UPDATE_PROTOCOL=1 cargo test -p skydive-protocol --test generate
cargo test -p skydive-protocol
```

The tests fail when the generated files are out of date, when something has no description, and when the
client's own reader, its messages, its HTTP request or its SDP offer do not fit the files.
