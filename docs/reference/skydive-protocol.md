# Skydive protocol reference

<!-- Generated from api/skydive/ by crates/skydive-protocol/tests/generate.rs. Do not edit. -->

Every field, message and setting of the Skydive protocol. Read the [guide](../guides/skydive-protocol.md)
first: it says how a session goes, and how to set the effort and the instructions. This page is
written from the machine-readable files, which you can also generate a client from:

- [`openapi.json`](../../api/skydive/openapi.json): the HTTP call that creates or re-establishes a session
- [`asyncapi.json`](../../api/skydive/asyncapi.json): the messages on the data channel
- [`webrtc.json`](../../api/skydive/webrtc.json): the connection, the media, limits and deadlines

Contents: [HTTP](#http) · [Server events](#server-events) · [Commands](#commands) ·
[Client events](#client-events) · [History frames](#history-frames) · [Shared types](#shared-types) ·
[WebRTC](#webrtc)

## HTTP

`POST https://chatgpt.com/realtime/sd`

Exchanges a WebRTC offer for an answer. Allow 45 s for the whole request. The recorded app also sends `accept: */*`.

Retrying: a request that never reached the server (the connection could not be made) is safe to send again. After a 401, refresh the token and send the same body once more. After a timeout, a 5xx or a 2xx other than 201 the session may exist, so do not send the offer again: tell the user the outcome is unknown.

Re-establishing: send `history` with a new `id`, `number` plus 1, `resume` false, and the saved `state_snapshot`. If the server then refuses the history (it sends `error` with code `protocol_error` and `session.closed` within about 5 s of the channel opening), start again without the history items, and then with an empty first-run snapshot.

| Header | Value | Description |
|---|---|---|
| `content-type` | `application/json` | The body is JSON. |
| `accept-language` | `en-GB,en;q=0.9` | The user's languages. |
| `priority` | `u=3` | The HTTP priority the recorded app sends. |
| `oai-client-version` | `26.1213.1002518` | The version of the recorded macOS app. The server may refuse versions it no longer supports. |
| `user-agent` | `Skydive/1.0 (macOS) SkydiveEvents/1` | The recorded macOS app's name. |
| `authorization` | `Bearer <token>` | The user's ChatGPT access token. |
| `chatgpt-account-id` | `<account id>` | The id of the user's ChatGPT account. Treat it as a secret. |

| Status | Body | Meaning |
|---|---|---|
| 201 | [CreateSessionResponse](#createsessionresponse) | The session exists. Apply the answer at once: the data channel must open within 8 s of it. |
| 400 | [ErrorResponse](#errorresponse) | The body was refused. Nothing was created. |
| 401 | [ErrorResponse](#errorresponse) | The token is not valid or has expired. Refresh it and send the request once more. |
| 4XX | [ErrorResponse](#errorresponse) | The request was refused. Nothing was created. |
| 5XX | - | The server failed. The session may exist: do not send the offer again. |

The first session of a new installation:

```json
{
  "session": {
    "type": "skydive",
    "dot_id": "00000000-0000-4000-8000-000000000001",
    "frame_telemetry": true,
    "context": "Screen 1024×576, inspect 1376×774.\nDefault text1 SIZE=11.9\nDefault save folder: \"~/Documents/Skydive\"",
    "history": {
      "id": "7F0B9C2E-3A51-4C0B-9E43-0C1D2E3F4A5B",
      "number": 1,
      "resume": false,
      "retention_days": 30,
      "remaining_items": 0
    },
    "computer": {
      "platform": "macos",
      "reasoning_effort": "xhigh",
      "inspect": true,
      "command_extensions": ["confirm", "hangup"],
      "drawing": { "supported": ["ink", "annotations.clear"] },
      "timing": {
        "client_monotonic": true,
        "sleep_mode": "relative",
        "client_action_freshness": true
      },
      "previews": ["label_text"],
      "keyboard": {
        "symbolic_hotkeys": ["space_left", "space_right"],
        "keys": [
          "f1",
          "f2",
          "f3",
          "f4",
          "f5",
          "f6",
          "f7",
          "f8",
          "f9",
          "f10",
          "f11",
          "f12",
          "f13",
          "f14",
          "f15",
          "f16",
          "f17",
          "f18",
          "f19",
          "f20",
          "help"
        ]
      }
    },
    "input": [],
    "state_snapshot": {
      "version": 1,
      "revision": 0,
      "next_task_id": 1,
      "tasks": [],
      "files": [],
      "deferred_files": []
    }
  },
  "transport": { "type": "webrtc", "dcid": 0, "sdp": "v=0\r\n..." }
}
```

The same, asking for low reasoning effort:

```json
{
  "session": {
    "type": "skydive",
    "dot_id": "00000000-0000-4000-8000-000000000001",
    "frame_telemetry": true,
    "context": "Screen 1024×576, inspect 1376×774.\nDefault text1 SIZE=11.9\nDefault save folder: \"~/Documents/Skydive\"",
    "history": {
      "id": "7F0B9C2E-3A51-4C0B-9E43-0C1D2E3F4A5B",
      "number": 1,
      "resume": false,
      "retention_days": 30,
      "remaining_items": 0
    },
    "computer": {
      "platform": "macos",
      "reasoning_effort": "low",
      "inspect": true,
      "command_extensions": ["confirm", "hangup"],
      "drawing": { "supported": ["ink", "annotations.clear"] },
      "timing": {
        "client_monotonic": true,
        "sleep_mode": "relative",
        "client_action_freshness": true
      },
      "previews": ["label_text"],
      "keyboard": {
        "symbolic_hotkeys": ["space_left", "space_right"],
        "keys": [
          "f1",
          "f2",
          "f3",
          "f4",
          "f5",
          "f6",
          "f7",
          "f8",
          "f9",
          "f10",
          "f11",
          "f12",
          "f13",
          "f14",
          "f15",
          "f16",
          "f17",
          "f18",
          "f19",
          "f20",
          "help"
        ]
      }
    },
    "input": [],
    "state_snapshot": {
      "version": 1,
      "revision": 0,
      "next_task_id": 1,
      "tasks": [],
      "files": [],
      "deferred_files": []
    }
  },
  "transport": { "type": "webrtc", "dcid": 0, "sdp": "v=0\r\n..." }
}
```

Re-establishing: a new session that continues a saved conversation, with its history inline:

```json
{
  "session": {
    "type": "skydive",
    "dot_id": "00000000-0000-4000-8000-000000000001",
    "frame_telemetry": true,
    "context": "Screen 1024×576, inspect 1376×774.\nDefault text1 SIZE=11.9\nDefault save folder: \"~/Documents/Skydive\"",
    "history": {
      "id": "0A6E1D54-92B7-4B7E-8F6B-5D1C2B3A4958",
      "number": 2,
      "resume": false,
      "retention_days": 30,
      "remaining_items": 0
    },
    "computer": {
      "platform": "macos",
      "reasoning_effort": "xhigh",
      "inspect": true,
      "command_extensions": ["confirm", "hangup"],
      "drawing": { "supported": ["ink", "annotations.clear"] },
      "timing": {
        "client_monotonic": true,
        "sleep_mode": "relative",
        "client_action_freshness": true
      },
      "previews": ["label_text"],
      "keyboard": {
        "symbolic_hotkeys": ["space_left", "space_right"],
        "keys": [
          "f1",
          "f2",
          "f3",
          "f4",
          "f5",
          "f6",
          "f7",
          "f8",
          "f9",
          "f10",
          "f11",
          "f12",
          "f13",
          "f14",
          "f15",
          "f16",
          "f17",
          "f18",
          "f19",
          "f20",
          "help"
        ]
      }
    },
    "input": [],
    "state_snapshot": {
      "version": 1,
      "revision": 7,
      "next_task_id": 2,
      "last_update_id": "upd_example_7",
      "tasks": [
        {
          "id": 1,
          "request": "Open the calculator.",
          "source": "typed",
          "state": "done",
          "hidden": false,
          "title": "Open the calculator",
          "submission_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301"
        }
      ],
      "files": [
        { "id": "file_1", "owner_task_id": 1, "revision": 1, "ciphertext": "ZXhhbXBsZQ==" }
      ],
      "items": [
        {
          "id": "session1/window0/item000001",
          "kind": "user_text",
          "task_ids": [1],
          "revision": 1,
          "created": 1798500000.5,
          "expires_at": 1801092000.5,
          "ciphertext": "ZXhhbXBsZQ=="
        }
      ],
      "deferred_files": []
    }
  },
  "transport": { "type": "webrtc", "dcid": 0, "sdp": "v=0\r\n..." }
}
```

Re-establishing with more history than fits: the server fetches it over the data channel:

```json
{
  "session": {
    "type": "skydive",
    "dot_id": "00000000-0000-4000-8000-000000000001",
    "frame_telemetry": true,
    "context": "Screen 1024×576, inspect 1376×774.\nDefault text1 SIZE=11.9\nDefault save folder: \"~/Documents/Skydive\"",
    "history": {
      "id": "0A6E1D54-92B7-4B7E-8F6B-5D1C2B3A4958",
      "number": 2,
      "resume": false,
      "retention_days": 30,
      "remaining_items": 240
    },
    "computer": {
      "platform": "macos",
      "reasoning_effort": "xhigh",
      "inspect": true,
      "command_extensions": ["confirm", "hangup"],
      "drawing": { "supported": ["ink", "annotations.clear"] },
      "timing": {
        "client_monotonic": true,
        "sleep_mode": "relative",
        "client_action_freshness": true
      },
      "previews": ["label_text"],
      "keyboard": {
        "symbolic_hotkeys": ["space_left", "space_right"],
        "keys": [
          "f1",
          "f2",
          "f3",
          "f4",
          "f5",
          "f6",
          "f7",
          "f8",
          "f9",
          "f10",
          "f11",
          "f12",
          "f13",
          "f14",
          "f15",
          "f16",
          "f17",
          "f18",
          "f19",
          "f20",
          "help"
        ]
      }
    },
    "input": [],
    "state_snapshot": {
      "version": 1,
      "revision": 7,
      "next_task_id": 2,
      "last_update_id": "upd_example_7",
      "tasks": [],
      "files": [],
      "deferred_tasks": {
        "ids": [1],
        "submission_ids": ["3F2504E0-4F89-41D3-9A0C-0305E82C3301"],
        "visible_count": 1,
        "wire_bytes": 190
      },
      "deferred_files": [{ "task_id": 1, "count": 1 }]
    }
  },
  "transport": { "type": "webrtc", "dcid": 0, "sdp": "v=0\r\n..." }
}
```

### CreateSessionRequest

The body of `POST /realtime/sd`: the session to make and the WebRTC offer for its connection.

| Field | Type | Required | Description |
|---|---|---|---|
| `session` | [SessionConfig](#sessionconfig) | yes | What the session is: the device, the conversation, what the client can do and what it remembers. At most 8 MiB as JSON. There is no field for instructions: send them as the first `input.text.append` once `session.created` has arrived. |
| `transport` | [TransportOffer](#transportoffer) | yes | The client's half of the connection. |

### SessionType

The kind of realtime session.

| Value | Meaning |
|---|---|
| `skydive` | A computer-use session: the model watches a video of a screen and sends input commands. |

### SessionConfig

What the session is: the device, the conversation, what the client can do and what it remembers. At most 8 MiB as JSON. There is no field for instructions: send them as the first `input.text.append` once `session.created` has arrived.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | [SessionType](#sessiontype) | yes | The kind of realtime session. |
| `dot_id` | string | yes | The device's id: a UUID that stays the same for one installation. |
| `frame_telemetry` | boolean | yes | Asks for `telemetry.frame` events. The recorded app sends true. |
| `context` | string | yes | Facts about the screen, as lines of plain text. The first line gives the size of the video picture and of inspect stills, in pixels: `Screen W×H, inspect W×H.` (the sign is U+00D7). Then come the default size of `text1` ink and the default save folder. It is not the place for instructions. |
| `history` | [HistoryCursor](#historycursor) | yes | Which conversation a session starts or continues. The client sends it when it creates the session, and `session.created` must echo every field unchanged. |
| `computer` | [ComputerConfig](#computerconfig) | yes | What the client can do on the computer. The server only sends commands the client says it supports, and replies in `session.created` with the profile it will really use. |
| `input` | list of object | yes | Input that was waiting when the session was made. The recorded app always sends an empty list, so the shape of an entry is not known. Send `[]` and use `input.text.append`. |
| `state_snapshot` | [StateSnapshot](#statesnapshot) | yes | What the client remembers: the tasks, notes and, when they fit, the history items of earlier sessions. Send tasks, files and items exactly as the server wrote them. A first run sends revision 0, `next_task_id` 1 and empty lists. |

### ComputerPlatform

The computer the client says it is. The model picks its shortcuts by it.

| Value | Meaning |
|---|---|
| `macos` | macOS key names and shortcuts (`cmd`, `option`). The only value ever recorded, so clients on other systems send it too and translate the keys. |

### ComputerConfig

What the client can do on the computer. The server only sends commands the client says it supports, and replies in `session.created` with the profile it will really use.

| Field | Type | Required | Description |
|---|---|---|---|
| `platform` | [ComputerPlatform](#computerplatform) | yes | The computer the client says it is. The model picks its shortcuts by it. |
| `reasoning_effort` | [ReasoningEffort](#reasoningeffort) | yes | How hard the model thinks before it acts. This is the one place effort is set. |
| `inspect` | boolean | yes | The client can answer `computer.inspect` with one larger, sharper picture. |
| `command_extensions` | list of [CommandExtension](#commandextension) | yes | Optional commands the client supports beside the basic ones. |
| `drawing` | [DrawingConfig](#drawingconfig) | yes | What the client can draw over the screen. |
| `timing` | [TimingConfig](#timingconfig) | yes | How the client treats time. |
| `previews` | list of [PreviewKind](#previewkind) | yes | Parts of a command the client wants while the model is still writing it. |
| `keyboard` | [KeyboardConfig](#keyboardconfig) | yes | Keys beyond the basic set. The basic set (letters, digits, `cmd`, `enter`, arrows and so on, see `KeyName`) is always allowed. |

### CommandExtension

An optional command.

| Value | Meaning |
|---|---|
| `confirm` | `computer.confirm` and `computer.confirm.cancel`: show the user an action before it happens. |
| `hangup` | `computer.hangup`: the model may end the session. |

### DrawingConfig

What the client can draw over the screen.

| Field | Type | Required | Description |
|---|---|---|---|
| `supported` | list of [DrawingFeature](#drawingfeature) | yes | The kinds of drawing. |

### DrawingFeature

A kind of drawing.

| Value | Meaning |
|---|---|
| `ink` | `computer.ink` and `computer.angle`: pens, text, highlighter, selection and eraser. |
| `annotations.clear` | `computer.annotations.clear`: remove every drawing. |

### TimingConfig

How the client treats time.

| Field | Type | Required | Description |
|---|---|---|---|
| `client_monotonic` | boolean | yes | Times in results and refusals are seconds of the client's own monotonic clock. The recorded app sends true. |
| `sleep_mode` | [SleepMode](#sleepmode) | yes | What `computer.sleep` counts from. |
| `client_action_freshness` | boolean | yes | The client itself checks that a command was decided on a recent enough picture, and answers `skipped/stale_context` when it was not. The recorded app sends true. |

### SleepMode

What `computer.sleep` counts from.

| Value | Meaning |
|---|---|
| `relative` | From the moment the client starts the sleep. |

### PreviewKind

A part of a command that can be previewed.

| Value | Meaning |
|---|---|
| `label_text` | The text of a label as the model writes it. |

### KeyboardConfig

Keys beyond the basic set. The basic set (letters, digits, `cmd`, `enter`, arrows and so on, see `KeyName`) is always allowed.

| Field | Type | Required | Description |
|---|---|---|---|
| `symbolic_hotkeys` | list of [SymbolicHotkey](#symbolichotkey) | yes | System shortcuts the client can perform by name. |
| `keys` | list of [ExtraKey](#extrakey) | yes | More named keys the client can press. |

### SymbolicHotkey

A system shortcut with a name of its own.

| Value | Meaning |
|---|---|
| `spotlight` | Open the system's search. Not requested by the recorded app; the server allows it anyway and lists it in its answer. |
| `space_left` | Go to the desktop on the left. |
| `space_right` | Go to the desktop on the right. |

### ExtraKey

A named key beyond the basic set. The server's answer keeps `f1` to `f12` and drops the others.

| Value | Meaning |
|---|---|
| `f1` | The F1 key. |
| `f2` | The F2 key. |
| `f3` | The F3 key. |
| `f4` | The F4 key. |
| `f5` | The F5 key. |
| `f6` | The F6 key. |
| `f7` | The F7 key. |
| `f8` | The F8 key. |
| `f9` | The F9 key. |
| `f10` | The F10 key. |
| `f11` | The F11 key. |
| `f12` | The F12 key. |
| `f13` | The F13 key. |
| `f14` | The F14 key. |
| `f15` | The F15 key. |
| `f16` | The F16 key. |
| `f17` | The F17 key. |
| `f18` | The F18 key. |
| `f19` | The F19 key. |
| `f20` | The F20 key. |
| `help` | The Help key. |

### StateSnapshot

What the client remembers: the tasks, notes and, when they fit, the history items of earlier sessions. Send tasks, files and items exactly as the server wrote them. A first run sends revision 0, `next_task_id` 1 and empty lists.

| Field | Type | Required | Description |
|---|---|---|---|
| `version` | integer | yes | The version of this shape. Always 1. |
| `revision` | integer | yes | The revision of the client's state: how many memory updates it has committed. 0 on a first run. `session.created` echoes it as `state_revision`, and the first `memory.update` builds on it. |
| `next_task_id` | integer | yes | The number the next new task takes. 1 on a first run. |
| `last_update_id` | string | no | The `update_id` of the last committed update. Leave it out when there has never been one; do not make one up. |
| `tasks` | list of [Task](#task) | yes | Tasks sent with the snapshot. |
| `files` | list of [MemoryFile](#memoryfile) | yes | Notes sent with the snapshot. |
| `items` | list of [HistoryItem](#historyitem) | no | History items sent with the snapshot. Use it when they fit the 8 MiB session limit and nothing is deferred; then `history.remaining_items` is 0 and the server fetches no item pages. |
| `deferred_tasks` | [DeferredTasks](#deferredtasks) | no | Tasks the client has but did not put in the snapshot. The server fetches them as history page 0. Leave the whole object out when there are none: the server refuses an empty `ids` with `invalid_session`. |
| `deferred_files` | list of [DeferredFiles](#deferredfiles) | no | Files the server must fetch. May be empty. |

### TransportType

How media and events travel.

| Value | Meaning |
|---|---|
| `webrtc` | One WebRTC peer connection. |

### TransportOffer

The client's half of the connection.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | [TransportType](#transporttype) | yes | How media and events travel. |
| `dcid` | integer | yes | The SCTP stream id of the data channel, which both sides open without in-band negotiation. Always 0. It must match `data_channel.id` in `webrtc.json`. |
| `sdp` | string | yes | The SDP offer, with every ICE candidate already in it (there is no trickle ICE). At most 10 MiB. It holds the ICE password: never log it. |
| `instant_connect` | boolean | no | True only when reconnecting, to reserve an answer ahead of time. Leave it out on a first connection. |

### CreateSessionResponse

The session that was made and the server's half of the connection.

| Field | Type | Required | Description |
|---|---|---|---|
| `session` | [CreatedSession](#createdsession) | yes | The new session. |
| `transport` | [TransportAnswer](#transportanswer) | yes | The server's half of the connection. |

### CreatedSession

The new session.

| Field | Type | Required | Description |
|---|---|---|---|
| `id` | string | yes | The session's id, not empty. The first event on the data channel must name the same id. Treat it as a secret: never log it. |

There may be more fields. Keep them.

### TransportAnswer

The server's half of the connection.

| Field | Type | Required | Description |
|---|---|---|---|
| `sdp` | string | yes | The SDP answer. It starts with `v=0` and has an `m=application` line. It holds the ICE password: never log it. |

There may be more fields. Keep them.

### ErrorResponse

Why a request was refused. Some errors carry `code` at the top level in place of an `error` object.

| Field | Type | Required | Description |
|---|---|---|---|
| `error` | [ApiError](#apierror) | no | The error. |
| `code` | string | no | The code, when there is no `error` object. |

There may be more fields. Keep them.

### ApiError

The error.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | string | no | The class of error. |
| `code` | string | no | The error's code. |
| `message` | string | no | A text for people. It may quote the request, so do not log it. |
| `param` | string | no | The field at fault. |

There may be more fields. Keep them.

## Data channel

Every message on the data channel of a Skydive session, in both directions. This document takes the client's side: it receives server events and sends client events. `openapi.json` makes the session, and `webrtc.json` describes the connection and the media.

Rules for every message: one JSON object per text message, at most 65536 bytes, with a `type`. Ids are at most 64 bytes of UTF-8. The only binary messages are history frames. An event with an unknown `type`, or over the limit, closes the session with a protocol error.

Order the client keeps: the startup telemetry is its first event; `memory.updated` events leave in the order of their updates; each command result is followed at once by its telemetry; results leave in the order of their commands, except inspect and confirm; history frames leave in (page, chunk) order; nothing leaves after `session.close`.

`x-status` marks what is not in everyday use: `legacy` (an older form that is still supported), `unadvertised` (known, but only sent to clients that ask for it) and `inferred` (seen, without knowing who sends it). These schemas were made from recordings of the macOS app and from this repository's client; the service has no public documentation and can change without notice.

## Server events

Every event the server sends. The list is closed: an event with any other `type` is a protocol error, and the client closes the session.

### SessionCreated

`session.created`

The session is open. Always the first event, within 1.553 s of the data channel opening. The server sends it only once video is arriving, so start the video first. Check that `id`, `state_revision` and `history` match the request, and close if they do not. Then send the startup `telemetry.report`, and after it the instructions.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `session.created` | yes | Always `session.created`. |
| `event_id` | string | no | The event's id. The server puts one on every event; the client does not need it. |
| `session` | [SessionInfo](#sessioninfo) | yes | The session as the server opened it. |

```json
{
  "type": "session.created",
  "event_id": "event_1",
  "session": {
    "id": "sess_example",
    "state_revision": 0,
    "window_index": 0,
    "history": {
      "id": "7F0B9C2E-3A51-4C0B-9E43-0C1D2E3F4A5B",
      "number": 1,
      "resume": false,
      "retention_days": 30,
      "remaining_items": 0
    },
    "computer": { "platform": "macos", "keyboard": { "layout": "en-US" }, "previews": [] }
  }
}
```

### ComputerCommands

`computer.commands`

A batch of input commands, or previews of commands the model is still writing. Run the `ready` ones in order and answer each with its own `computer.command.results`. One command that fails does not stop the batch; real input from the user stops the rest of it. A batch that cannot be read closes the session. A single malformed command only fails itself, with `failed/invalid_command`.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.commands` | yes | Always `computer.commands`. |
| `event_id` | string | no | The event's id. The server puts one on every event; the client does not need it. |
| `batch_seq` | integer | yes | The batch's number, rising. |
| `updates` | list of [CommandUpdate](#commandupdate) | yes | The changes, in order. At most 128 `ready` commands are kept waiting. |

```json
{
  "type": "computer.commands",
  "event_id": "event_1",
  "batch_seq": 1,
  "updates": [
    {
      "op": "ready",
      "command_id": "cmd_1",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.move", "x": { "absolute": 512 }, "y": { "absolute": 288 } }
    },
    {
      "op": "ready",
      "command_id": "cmd_2",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.click", "button": "left" }
    },
    { "op": "ready", "command_id": "cmd_3", "command": { "type": "computer.stop" } }
  ]
}
```

```json
{
  "type": "computer.commands",
  "event_id": "event_2",
  "batch_seq": 2,
  "updates": [
    {
      "op": "ready",
      "command_id": "cmd_4",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.drag", "button": "left" }
    },
    {
      "op": "ready",
      "command_id": "cmd_5",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.move", "x": { "relative": 40 }, "y": { "relative": -12 } }
    },
    {
      "op": "ready",
      "command_id": "cmd_6",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.release" }
    }
  ]
}
```

```json
{
  "type": "computer.commands",
  "event_id": "event_3",
  "batch_seq": 3,
  "updates": [
    {
      "op": "ready",
      "command_id": "cmd_7",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.hold", "key": "shift" }
    },
    {
      "op": "ready",
      "command_id": "cmd_8",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.press", "character": "a" }
    },
    {
      "op": "ready",
      "command_id": "cmd_9",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.release" }
    },
    {
      "op": "ready",
      "command_id": "cmd_10",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.press", "key": "enter" }
    },
    {
      "op": "ready",
      "command_id": "cmd_11",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.text", "text": "héllo" }
    },
    {
      "op": "ready",
      "command_id": "cmd_12",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.hotkey", "name": "cmd+shift+z" }
    },
    {
      "op": "ready",
      "command_id": "cmd_13",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.hotkey", "name": "spotlight", "argument": "notes" }
    }
  ]
}
```

```json
{
  "type": "computer.commands",
  "event_id": "event_4",
  "batch_seq": 4,
  "updates": [
    {
      "op": "ready",
      "command_id": "cmd_14",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.scroll", "dx": 0, "dy": -120 }
    },
    {
      "op": "ready",
      "command_id": "cmd_15",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.sleep", "ms": 300 }
    },
    {
      "op": "ready",
      "command_id": "cmd_16",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.wait", "timestamp": 12.5 }
    },
    {
      "op": "ready",
      "command_id": "cmd_17",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.inspect" }
    },
    {
      "op": "ready",
      "command_id": "cmd_18",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": {
        "type": "computer.confirm",
        "at": [400, 300],
        "ms": 1500,
        "action": "Delete the file"
      }
    },
    {
      "op": "ready",
      "command_id": "cmd_19",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.confirm.cancel" }
    }
  ]
}
```

```json
{
  "type": "computer.commands",
  "event_id": "event_5",
  "batch_seq": 5,
  "updates": [
    {
      "op": "ready",
      "command_id": "cmd_20",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": {
        "type": "computer.ink",
        "tool": "text1",
        "points": ["120,80"],
        "color": "red",
        "size": 11.9,
        "text": "Look here"
      }
    },
    {
      "op": "ready",
      "command_id": "cmd_21",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": {
        "type": "computer.ink",
        "tool": "pen",
        "points": ["10,10", "+30,0", "-5,20"],
        "gesture": "stroke",
        "speed": 800
      }
    },
    {
      "op": "ready",
      "command_id": "cmd_22",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.angle", "degrees": -45 }
    },
    {
      "op": "ready",
      "command_id": "cmd_23",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.annotations.clear" }
    }
  ]
}
```

```json
{
  "type": "computer.commands",
  "event_id": "event_6",
  "batch_seq": 6,
  "updates": [
    {
      "op": "ready",
      "command_id": "cmd_24",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.task.activate", "task_id": 1 }
    },
    {
      "op": "ready",
      "command_id": "cmd_25",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.task.dismiss", "task_id": 2 }
    },
    {
      "op": "ready",
      "command_id": "cmd_26",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.task.finish", "task_id": 1 }
    },
    {
      "op": "ready",
      "command_id": "cmd_27",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.hangup" }
    }
  ]
}
```

```json
{
  "type": "computer.commands",
  "event_id": "event_7",
  "batch_seq": 7,
  "updates": [
    { "op": "begin", "command_id": "cmd_28", "command_type": "computer.text" },
    { "op": "delta", "command_id": "cmd_28", "field": "text", "append": "hel" },
    { "op": "cancelled", "command_id": "cmd_28" }
  ]
}
```

```json
{
  "type": "computer.commands",
  "event_id": "event_8",
  "batch_seq": 8,
  "updates": [
    {
      "op": "ready",
      "command_id": "cmd_29",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.box", "points": ["1,2", "3,4"] }
    },
    {
      "op": "ready",
      "command_id": "cmd_30",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.fill", "points": ["1,2", "3,4"] }
    },
    {
      "op": "ready",
      "command_id": "cmd_31",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.rect", "points": ["1,2", "3,4"] }
    },
    {
      "op": "ready",
      "command_id": "cmd_32",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.line", "points": ["1,2", "3,4"] }
    },
    {
      "op": "ready",
      "command_id": "cmd_33",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.circle", "points": ["1,2", "3,4"] }
    },
    {
      "op": "ready",
      "command_id": "cmd_34",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.arc", "points": ["1,2", "3,4"] }
    },
    {
      "op": "ready",
      "command_id": "cmd_35",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.polyline", "points": ["1,2", "3,4"] }
    },
    {
      "op": "ready",
      "command_id": "cmd_36",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.label", "points": ["1,2", "3,4"], "text": "A label" }
    },
    {
      "op": "ready",
      "command_id": "cmd_37",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.canvas", "points": ["1,2", "3,4"] }
    },
    {
      "op": "ready",
      "command_id": "cmd_38",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.platter", "points": ["1,2", "3,4"] }
    },
    {
      "op": "ready",
      "command_id": "cmd_39",
      "input_video_capture_ntp_ms": 4007488800000,
      "command": { "type": "computer.canvas.list" }
    }
  ]
}
```

### InspectStarted

`computer.inspect.started`

The server has the larger picture and is looking at it. It ends the client's wait for a `computer.inspect`.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.inspect.started` | yes | Always `computer.inspect.started`. |
| `event_id` | string | no | The event's id. The server puts one on every event; the client does not need it. |
| `input_video_capture_ntp_ms` | integer | yes | The capture time of the picture. A value below 1 is ignored. NTP milliseconds (milliseconds since 1900-01-01 UTC, which is Unix milliseconds plus 2208988800000). |

```json
{
  "type": "computer.inspect.started",
  "event_id": "event_9",
  "input_video_capture_ntp_ms": 4007488800000
}
```

### SafetyStarted

`computer.safety.started`

The server has begun a safety check, which may hold the model back. Show it to the user if you like.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.safety.started` | yes | Always `computer.safety.started`. |
| `event_id` | string | no | The event's id. The server puts one on every event; the client does not need it. |
| `check_id` | string | yes | The check's id. At most 64 UTF-8 bytes. |

```json
{
  "type": "computer.safety.started",
  "event_id": "event_10",
  "check_id": "check_1"
}
```

### SafetyFinished

`computer.safety.finished`

A safety check has ended. Answer with a `guardian` record in a `telemetry.report`.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.safety.finished` | yes | Always `computer.safety.finished`. |
| `event_id` | string | no | The event's id. The server puts one on every event; the client does not need it. |
| `check_id` | string | yes | The check's id. At most 64 UTF-8 bytes. |
| `outcome` | [SafetyOutcome](#safetyoutcome) | yes | How a safety check ended. |
| `explanation` | string | no | Why it was blocked. Always there when `outcome` is `blocked`. |

```json
{
  "type": "computer.safety.finished",
  "event_id": "event_11",
  "check_id": "check_1",
  "outcome": "allowed"
}
```

```json
{
  "type": "computer.safety.finished",
  "event_id": "event_12",
  "check_id": "check_2",
  "outcome": "blocked",
  "explanation": "Example."
}
```

### LabelUpdated

`computer.label.updated`

A label's title has changed. This client only counts it.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.label.updated` | yes | Always `computer.label.updated`. |
| `event_id` | string | no | The event's id. The server puts one on every event; the client does not need it. |
| `label_id` | string | yes | The label's id. At most 64 UTF-8 bytes. |
| `title` | string | no | The new title. |

```json
{
  "type": "computer.label.updated",
  "event_id": "event_13",
  "label_id": "label_1",
  "title": "Example"
}
```

### MemoryUpdate

`memory.update`

A change to the client's state: tasks, notes and history items. It has exactly one of `update` and `chunk`; both or neither closes the session. Save the change first, then answer with `memory.updated`.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `memory.update` | yes | Always `memory.update`. |
| `event_id` | string | no | The event's id. The server puts one on every event; the client does not need it. |
| `update` | [MemoryUpdateBody](#memoryupdatebody) | no | One change, applied as a whole or not at all. An entry in a list replaces the stored one with the same id. The live server names the lists `tasks`, `files` and `items`; the macOS app also reads `upsert_tasks`, `upsert_files` and `upsert_items`. Accept both, and use the short name when both are there. A tasks list and a files list are always there. |
| `chunk` | [MemoryUpdateChunk](#memoryupdatechunk) | no | One piece of a change too large for one event. Join the decoded pieces in order; together they are the JSON of a `MemoryUpdateBody` with the same `update_id`. Drop an unfinished change when no piece has come for 10 s. |

```json
{
  "type": "memory.update",
  "event_id": "event_14",
  "update": {
    "update_id": "upd_1",
    "base_revision": 0,
    "next_task_id": 2,
    "tasks": [
      {
        "id": 1,
        "request": "Open the calculator.",
        "source": "typed",
        "state": "active",
        "submission_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301"
      }
    ],
    "files": [],
    "items": [
      {
        "id": "session1/window0/item000001",
        "kind": "user_text",
        "task_ids": [1],
        "revision": 1,
        "created": 1798500000.5,
        "expires_at": 1801092000.5,
        "ciphertext": "ZXhhbXBsZQ=="
      }
    ],
    "delete_task_ids": [],
    "delete_file_ids": []
  }
}
```

```json
{
  "type": "memory.update",
  "event_id": "event_15",
  "chunk": { "update_id": "upd_2", "index": 0, "count": 2, "data": "eyJ1cGRhdGVfaWQi" }
}
```

### HistoryRequest

`memory.history.request`

The server wants saved history. It asks early in most sessions. Page 0 holds the deferred tasks, highest id first. Page 1 holds the deferred files, in the order of `deferred_files` and then by id. Pages 2 and up hold the history items, newest first (`created`, then `id`, both descending), split at 262144 bytes of JSON. Each page is a JSON list. A wrong answer closes the session.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `memory.history.request` | yes | Always `memory.history.request`. |
| `event_id` | string | no | The event's id. The server puts one on every event; the client does not need it. |
| `origin_revision` | integer | yes | The revision to answer from: the snapshot's, or a later committed one. At a later one, pages 0 and 1 hold every task and file. |
| `page_index` | integer | yes | The page, from 0. With `gzip-binary-v1`, page 0 asks for every page in one go. |
| `stream` | [HistoryStream](#historystream) | no | How to answer. When it is absent, answer with `memory.history.page` events. |

```json
{
  "type": "memory.history.request",
  "event_id": "event_16",
  "origin_revision": 7,
  "page_index": 0,
  "stream": "gzip-binary-v1"
}
```

```json
{
  "type": "memory.history.request",
  "event_id": "event_17",
  "origin_revision": 7,
  "page_index": 2
}
```

### AttachmentRequest

`memory.attachment.request`

The server wants a file the client has. This client keeps none and answers `memory.attachment.unavailable`.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `memory.attachment.request` | yes | Always `memory.attachment.request`. |
| `event_id` | string | no | The event's id. The server puts one on every event; the client does not need it. |
| `transfer_id` | string | yes | The transfer's id. At most 64 UTF-8 bytes. |
| `attachment_id` | string | yes | The attachment's id. At most 64 UTF-8 bytes. |
| `update_id` | string | no | The memory update that mentioned it. At most 64 UTF-8 bytes. |

```json
{
  "type": "memory.attachment.request",
  "event_id": "event_18",
  "transfer_id": "transfer_1",
  "attachment_id": "attachment_1",
  "update_id": "upd_1"
}
```

### AttachmentChunk

`memory.attachment.chunk`

One piece of a file the server sends. This client ignores it.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `memory.attachment.chunk` | yes | Always `memory.attachment.chunk`. |
| `event_id` | string | no | The event's id. The server puts one on every event; the client does not need it. |
| `transfer_id` | string | yes | The transfer's id. At most 64 UTF-8 bytes. |
| `attachment_id` | string | yes | The attachment's id. At most 64 UTF-8 bytes. |
| `index` | integer | yes | The piece's place, from 0. |
| `count` | integer | yes | How many pieces there are. |
| `data` | string | yes | The piece in base64. |

```json
{
  "type": "memory.attachment.chunk",
  "event_id": "event_19",
  "transfer_id": "transfer_1",
  "attachment_id": "attachment_1",
  "index": 0,
  "count": 1,
  "data": "ZXhhbXBsZQ=="
}
```

### AttachmentUnavailable

`memory.attachment.unavailable`

The sender does not have the attachment. Either side can send it.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `memory.attachment.unavailable` | yes | Always `memory.attachment.unavailable`. |
| `event_id` | string | no | The event's id. The client always sends one: an upper-case UUID v4. At most 64 UTF-8 bytes. |
| `transfer_id` | string | yes | The transfer's id. At most 64 UTF-8 bytes. |
| `attachment_id` | string | yes | The attachment's id. At most 64 UTF-8 bytes. |

```json
{
  "type": "memory.attachment.unavailable",
  "event_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301",
  "transfer_id": "transfer_1",
  "attachment_id": "attachment_1"
}
```

### ToolCall

`tool.call`

The model calls a tool. This client declares none, so it answers every call with `tool.result.submit`, status `failed`.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `tool.call` | yes | Always `tool.call`. |
| `event_id` | string | no | The event's id. The server puts one on every event; the client does not need it. |
| `call_id` | string | yes | The call's id. At most 64 UTF-8 bytes. |
| `name` | string | no | The tool's name. |
| `tool` | string | no | The tool's name, in an older spelling. |

```json
{
  "type": "tool.call",
  "event_id": "event_20",
  "call_id": "call_1",
  "name": "example"
}
```

### InputAccepted

`input.accepted`

The server has taken an `input.text.append`.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `input.accepted` | yes | Always `input.accepted`. |
| `event_id` | string | no | The event's id. The server puts one on every event; the client does not need it. |
| `delivery` | [InputDelivery](#inputdelivery) | yes | How far a text got. |
| `client_event_id` | string | yes | The `event_id` of the text. At most 64 UTF-8 bytes. |
| `submission_id` | string | no | The `submission_id` of the text. At most 64 UTF-8 bytes. |

```json
{
  "type": "input.accepted",
  "event_id": "event_21",
  "delivery": "inference_transport",
  "client_event_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301",
  "submission_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301"
}
```

### TelemetryFrame

`telemetry.frame`

The server has received a video picture. It comes when the session asked for `frame_telemetry`. This client only measures with it.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `telemetry.frame` | yes | Always `telemetry.frame`. |
| `event_id` | string | no | The event's id. The server puts one on every event; the client does not need it. |
| `frame_id` | integer | no | The picture's number. |
| `input_video_capture_ntp_ms` | integer | no | The capture time the client wrote into the picture. NTP milliseconds (milliseconds since 1900-01-01 UTC, which is Unix milliseconds plus 2208988800000). |

```json
{
  "type": "telemetry.frame",
  "event_id": "event_22",
  "frame_id": 31,
  "input_video_capture_ntp_ms": 4007488800000
}
```

### ServerError

`error`

The server refused something. It does not end the session by itself; a `session.closed` follows when it does.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `error` | yes | Always `error`. |
| `event_id` | string | no | The event's id. The server puts one on every event; the client does not need it. |
| `error` | [ServerErrorDetail](#servererrordetail) | yes | The error. |

```json
{
  "type": "error",
  "event_id": "event_23",
  "error": {
    "type": "invalid_request_error",
    "code": "invalid_event",
    "message": "Example.",
    "client_event_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301"
  }
}
```

### SessionClosed

`session.closed`

The session is over. Nothing comes after it. Start a new session to go on.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `session.closed` | yes | Always `session.closed`. |
| `event_id` | string | no | The event's id. The server puts one on every event; the client does not need it. |
| `reason` | string | yes | Why. Treat it as an open list: any other text is a normal close too. |
| `client_event_id` | string | no | The client event that caused it. At most 64 UTF-8 bytes. |

Known values of `reason`:

| Value | Meaning |
|---|---|
| `client_closed` | The client sent `session.close`. |
| `idle_timeout` | Nothing happened for too long. |
| `session_expired` | The session reached its longest life. |
| `policy_violation` | The server ended it for what was asked or done. |
| `protocol_error` | The client sent something the server could not accept. Within 5 s of opening, it means the saved history was refused. |

```json
{ "type": "session.closed", "event_id": "event_24", "reason": "idle_timeout" }
```

### AudioClear

`audio_clear`

Status: inferred.

Drop audio that is waiting to play. The recordings do not show which side sends it, and this client has no audio to drop, so it ignores the event.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `audio_clear` | yes | Always `audio_clear`. |
| `event_id` | string | no | The event's id. The server puts one on every event; the client does not need it. |

```json
{ "type": "audio_clear" }
```

## Commands

A command from the model. A command with any other `type`, or with a field missing or malformed, is answered `failed/invalid_command`, and the batch goes on.

### MoveCommand

`computer.move`

Move the pointer. With a button held by `computer.drag`, this drags.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.move` | yes | Always `computer.move`. |
| `x` | [Coordinate](#coordinate) | yes | One axis of a pointer move, in pixels of the video picture the command was decided on, not of the screen. The client scales it to the screen. When both forms are given, `absolute` wins. |
| `y` | [Coordinate](#coordinate) | yes | One axis of a pointer move, in pixels of the video picture the command was decided on, not of the screen. The client scales it to the screen. When both forms are given, `absolute` wins. |

### ClickCommand

`computer.click`

Press and let go of a mouse button where the pointer is.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.click` | yes | Always `computer.click`. |
| `button` | [MouseButton](#mousebutton) | yes | A mouse button. |

### DragCommand

`computer.drag`

Press a mouse button where the pointer is and keep it down. Moves then drag, and `computer.release` lets go.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.drag` | yes | Always `computer.drag`. |
| `button` | [MouseButton](#mousebutton) | yes | A mouse button. |

### PressCommand

`computer.press`

Press and let go of one key, together with any held modifiers. Give `key` or `character`; when both are there, `key` wins.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.press` | yes | Always `computer.press`. |
| `key` | string | no | A named key: one of `KeyName`, or an extra key the session offered. Not empty. |
| `character` | string | no | A character to type. Not empty. |

### HoldCommand

`computer.hold`

Press one key and keep it down until `computer.release`. Give `key` or `character`; when both are there, `key` wins.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.hold` | yes | Always `computer.hold`. |
| `key` | string | no | A named key: one of `KeyName`, or an extra key the session offered. Not empty. |
| `character` | string | no | A character to type. Not empty. |

### ReleaseCommand

`computer.release`

Let go of every key and button the client holds. It succeeds when nothing is held.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.release` | yes | Always `computer.release`. |

### TextCommand

`computer.text`

Type a text into whatever has the focus.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.text` | yes | Always `computer.text`. |
| `text` | string | yes | The text, in any script. |

### HotkeyCommand

`computer.hotkey`

Press a shortcut.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.hotkey` | yes | Always `computer.hotkey`. |
| `name` | string | yes | A name of `SymbolicHotkey`, or modifiers and one key joined with `+`. Case does not matter. Modifiers: `cmd` (`command`, `meta`, `super`), `option` (`alt`), `ctrl` (`control`), `shift`, `fn`. An unknown name fails with `invalid_command`. |
| `argument` | string | no | With `spotlight`, a text to search for. Ignored otherwise. |

### ScrollCommand

`computer.scroll`

Turn the wheel where the pointer is.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.scroll` | yes | Always `computer.scroll`. |
| `dx` | integer | yes | Pixels. Positive scrolls right. |
| `dy` | integer | yes | Pixels. Positive scrolls up, so the usual scroll down is negative. |

### SleepCommand

`computer.sleep`

Wait before the next command.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.sleep` | yes | Always `computer.sleep`. |
| `ms` | number | yes | Milliseconds from now. |

### WaitCommand

`computer.wait`

Wait until a moment before the next command.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.wait` | yes | Always `computer.wait`. |
| `timestamp` | number | yes | Seconds on the client's monotonic clock, the one results carry. A moment that has passed does not wait. |

### StopCommand

`computer.stop`

Stop. The live server ends its batches with one. It comes without a capture time, so it is answered `skipped/stale_context`, but the client still lets go of every held key and button.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.stop` | yes | Always `computer.stop`. |

### HangupCommand

`computer.hangup`

End the session. Let go of everything held, answer `succeeded`, then send `session.close`. The server does not close by itself.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.hangup` | yes | Always `computer.hangup`. |

### InspectCommand

`computer.inspect`

Send one larger, sharper picture: a keyframe on the video track. Later commands go on meanwhile. Answer `succeeded` once `computer.inspect.started` has come for it, `failed/inspection_timeout` after 3 s without it, or `skipped/inspection_pending` when another inspect is open. It has no other field.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.inspect` | yes | Always `computer.inspect`. |

### ConfirmCommand

`computer.confirm`

Show the user an action before it happens, with a countdown. It never clicks. Answer `succeeded` with `output.review` when the user lets it go on or the time runs out. The server refuses a success without that output.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.confirm` | yes | Always `computer.confirm`. |
| `at` | list of number | yes | The point `[x, y]` the action is about, in pixels of the video picture, each 0 to 32768. |
| `ms` | number | yes | How long to show it, in milliseconds: above 0, at most 10000. |
| `action` | string | yes | What is about to happen, on one line. Not empty. |

### ConfirmCancelCommand

`computer.confirm.cancel`

Take the open review away. The review ends `interrupted/review_cancelled`; this command succeeds even when none is open.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.confirm.cancel` | yes | Always `computer.confirm.cancel`. |

### InkCommand

`computer.ink`

Draw over the screen, without touching the app below. Answer `succeeded` as soon as the drawing is handed over; do not wait for an animation to end.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.ink` | yes | Always `computer.ink`. |
| `tool` | [InkTool](#inktool) | yes | What ink does. |
| `points` | list of string | yes | Points as `"x,y"` in pixels of the video picture. A sign in front of the first number (`"+10,0"`, `"-4,8"`) makes the point relative to the tool's last one. May be empty. |
| `gesture` | [InkGesture](#inkgesture) | no | What a tool does with the points. |
| `color` | string | no | A name (black, blue, cyan, gray, green, orange, primary, purple, red, secondary, white, yellow) or a hex value. |
| `size` | number | no | The width of the line, or the size of the text. Above 0. |
| `speed` | number | no | How fast to animate the drawing. Above 0. Without it, a stroke appears at once. |
| `text` | string | no | The text of `text1`. |

### AngleCommand

`computer.angle`

Turn the drawn pointer at its place.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.angle` | yes | Always `computer.angle`. |
| `degrees` | number | yes | Degrees. May be negative. |

### AnnotationsClearCommand

`computer.annotations.clear`

Remove every drawing. It has no other field.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.annotations.clear` | yes | Always `computer.annotations.clear`. |

### TaskActivateCommand

`computer.task.activate`

The model now works on this task. Nothing to do on the desktop: answer `succeeded`.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.task.activate` | yes | Always `computer.task.activate`. |
| `task_id` | integer | yes | The task. |

### TaskDismissCommand

`computer.task.dismiss`

The task is dropped. Nothing to do on the desktop: answer `succeeded`.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.task.dismiss` | yes | Always `computer.task.dismiss`. |
| `task_id` | integer | yes | The task. |

### TaskFinishCommand

`computer.task.finish`

The task is done. Nothing to do on the desktop: answer `succeeded`.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.task.finish` | yes | Always `computer.task.finish`. |
| `task_id` | integer | yes | The task. |

### BoxCommand

`computer.box`

Status: unadvertised.

Draw a box. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.box` | yes | Always `computer.box`. |
| `points` | list of string | no | Points as `"x,y"`. |

There may be more fields. Keep them.

### FillCommand

`computer.fill`

Status: unadvertised.

Draw a filled area. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.fill` | yes | Always `computer.fill`. |
| `points` | list of string | no | Points as `"x,y"`. |

There may be more fields. Keep them.

### RectCommand

`computer.rect`

Status: unadvertised.

Draw a rectangle. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.rect` | yes | Always `computer.rect`. |
| `points` | list of string | no | Points as `"x,y"`. |

There may be more fields. Keep them.

### LineCommand

`computer.line`

Status: unadvertised.

Draw a line. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.line` | yes | Always `computer.line`. |
| `points` | list of string | no | Points as `"x,y"`. |

There may be more fields. Keep them.

### CircleCommand

`computer.circle`

Status: unadvertised.

Draw a circle. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.circle` | yes | Always `computer.circle`. |
| `points` | list of string | no | Points as `"x,y"`. |

There may be more fields. Keep them.

### ArcCommand

`computer.arc`

Status: unadvertised.

Draw an arc. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.arc` | yes | Always `computer.arc`. |
| `points` | list of string | no | Points as `"x,y"`. |

There may be more fields. Keep them.

### PolylineCommand

`computer.polyline`

Status: unadvertised.

Draw a line through several points. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.polyline` | yes | Always `computer.polyline`. |
| `points` | list of string | no | Points as `"x,y"`. |

There may be more fields. Keep them.

### LabelCommand

`computer.label`

Status: unadvertised.

Draw a label. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.label` | yes | Always `computer.label`. |
| `points` | list of string | no | Points as `"x,y"`. |
| `text` | string | no | The label's text. |

There may be more fields. Keep them.

### CanvasCommand

`computer.canvas`

Status: unadvertised.

Draw a canvas. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.canvas` | yes | Always `computer.canvas`. |
| `points` | list of string | no | Points as `"x,y"`. |

There may be more fields. Keep them.

### PlatterCommand

`computer.platter`

Status: unadvertised.

Draw a platter. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.platter` | yes | Always `computer.platter`. |
| `points` | list of string | no | Points as `"x,y"`. |

There may be more fields. Keep them.

### CanvasListCommand

`computer.canvas.list`

Status: unadvertised.

List the canvases. The server only sends it to clients that say they draw shapes. This client does not, and answers `failed/invalid_command`. The fields are not confirmed.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.canvas.list` | yes | Always `computer.canvas.list`. |

## Client events

Every text event the client sends. History also goes out as binary messages (`historyFrame`).

### TelemetryReport

`telemetry.report`

Timings from the client. Three kinds: `startup` is the client's first event of all, `command` follows each command result at once, and `guardian` follows each safety check.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `telemetry.report` | yes | Always `telemetry.report`. |
| `event_id` | string | yes | A new id for this event: an upper-case UUID v4. The server's `error` and `input.accepted` events name it as `client_event_id`. At most 64 UTF-8 bytes. |
| `records` | list of [TelemetryRecord](#telemetryrecord) | yes | The records. The recorded app sends one per event. |

```json
{
  "type": "telemetry.report",
  "event_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301",
  "records": [
    {
      "type": "startup",
      "observed_at_ntp_ms": 4007488800000,
      "data": {
        "offer_to_data_channel_open_ms": 1687,
        "data_channel_open_to_session_created_ms": 12
      }
    }
  ]
}
```

```json
{
  "type": "telemetry.report",
  "event_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301",
  "records": [
    {
      "type": "command",
      "observed_at_ntp_ms": 4007488800900,
      "data": {
        "command_id": "cmd_1",
        "input_video_capture_ntp_ms": 4007488800000,
        "capture_to_ready_ms": 717,
        "ready_to_start_ms": 1,
        "execution_ms": 3
      }
    }
  ]
}
```

```json
{
  "type": "telemetry.report",
  "event_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301",
  "records": [
    {
      "type": "guardian",
      "observed_at_ntp_ms": 4007488800900,
      "data": { "check_id": "check_1", "client_wait_ms": 240 }
    }
  ]
}
```

### MemoryUpdated

`memory.updated`

The answer to a `memory.update`. Send it only once the change is safely saved, and in the order the updates came.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `memory.updated` | yes | Always `memory.updated`. |
| `event_id` | string | yes | A new id for this event: an upper-case UUID v4. The server's `error` and `input.accepted` events name it as `client_event_id`. At most 64 UTF-8 bytes. |
| `update_id` | string | yes | The update. At most 64 UTF-8 bytes. |
| `outcome` | [UpdateOutcome](#updateoutcome) | yes | What the client did with a memory update. |
| `revision` | integer | no | The client's revision after a committed update: `base_revision` plus 1. |
| `reason` | string | no | Why it was rejected. |

```json
{
  "type": "memory.updated",
  "event_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301",
  "update_id": "upd_1",
  "outcome": "committed",
  "revision": 1
}
```

```json
{
  "type": "memory.updated",
  "event_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301",
  "update_id": "upd_1",
  "outcome": "rejected",
  "reason": "Example."
}
```

### CommandResults

`computer.command.results`

How a command ended. Send one event per command, in the order of the commands (inspect and confirm answer when they are done), each followed at once by its `command` telemetry record.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.command.results` | yes | Always `computer.command.results`. |
| `event_id` | string | yes | A new id for this event: an upper-case UUID v4. The server's `error` and `input.accepted` events name it as `client_event_id`. At most 64 UTF-8 bytes. |
| `held_modifiers` | list of string | yes | The keys the client holds down now, in the order they were pressed: names of `KeyName`, or one printable ASCII character. |
| `results` | list of [CommandResult](#commandresult) | yes | The results. The recorded app sends one per event. |

```json
{
  "type": "computer.command.results",
  "event_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301",
  "held_modifiers": ["shift"],
  "results": [{ "command_id": "cmd_7", "status": "succeeded", "timestamp": 12.345678 }]
}
```

```json
{
  "type": "computer.command.results",
  "event_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301",
  "held_modifiers": [],
  "results": [{ "command_id": "cmd_3", "status": "skipped", "code": "stale_context" }]
}
```

```json
{
  "type": "computer.command.results",
  "event_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301",
  "held_modifiers": [],
  "results": [
    {
      "command_id": "cmd_18",
      "status": "succeeded",
      "timestamp": 14.5,
      "output": { "review": "elapsed" }
    }
  ]
}
```

### InputNack

`computer.input.nack`

The user is using the mouse or keyboard, so the client is not running commands. Send it once per video picture while the user is active, for each scope, with the same `since` and a later `latest`, and stop when the user stops. Never send it without real input.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `computer.input.nack` | yes | Always `computer.input.nack`. |
| `event_id` | string | yes | A new id for this event: an upper-case UUID v4. The server's `error` and `input.accepted` events name it as `client_event_id`. At most 64 UTF-8 bytes. |
| `nack` | string | yes | `NACK user-input scope=<scope> since=<seconds> latest=<seconds>`. The scope is a `NackScope`. The times are the first and the last real input, in seconds on the client's monotonic clock with exactly six decimals; the server refuses another form with `invalid_event`. |
| `held_modifiers` | list of string | yes | The keys the client holds down now, as in `computer.command.results`. |

```json
{
  "type": "computer.input.nack",
  "event_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301",
  "nack": "NACK user-input scope=pointer since=3.150000 latest=3.183000",
  "held_modifiers": []
}
```

### InputTextAppend

`input.text.append`

Text for the model: a request from the user, or the instructions of a program. This is how instructions are set: send them as the first text, right after the startup telemetry. Every text becomes a task.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `input.text.append` | yes | Always `input.text.append`. |
| `event_id` | string | yes | A new id for this event: an upper-case UUID v4. The server's `error` and `input.accepted` events name it as `client_event_id`. At most 64 UTF-8 bytes. |
| `submission_id` | string | yes | The text's id. Use the same value as `event_id`. The task it makes carries it. At most 64 UTF-8 bytes. |
| `source` | [TextSource](#textsource) | yes | Where a piece of user text came from. |
| `text` | string | yes | The text. This client sends 1 to 8192 bytes of UTF-8. |

```json
{
  "type": "input.text.append",
  "event_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301",
  "submission_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301",
  "source": "typed",
  "text": "Open the calculator and add 2 and 2."
}
```

### ToolResultSubmit

`tool.result.submit`

The answer to a `tool.call`. A client that declares no tools answers `failed` with the output `Tool not declared by Skydive.`

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `tool.result.submit` | yes | Always `tool.result.submit`. |
| `event_id` | string | yes | A new id for this event: an upper-case UUID v4. The server's `error` and `input.accepted` events name it as `client_event_id`. At most 64 UTF-8 bytes. |
| `call_id` | string | yes | The call. At most 64 UTF-8 bytes. |
| `status` | [ToolStatus](#toolstatus) | yes | How a tool call ended. |
| `output` | string | yes | What the tool returned. |

```json
{
  "type": "tool.result.submit",
  "event_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301",
  "call_id": "call_1",
  "status": "failed",
  "output": "Tool not declared by Skydive."
}
```

### SessionClose

`session.close`

End the session. Send nothing after it. The server answers `session.closed`.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `session.close` | yes | Always `session.close`. |
| `event_id` | string | yes | A new id for this event: an upper-case UUID v4. The server's `error` and `input.accepted` events name it as `client_event_id`. At most 64 UTF-8 bytes. |

```json
{ "type": "session.close", "event_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301" }
```

### ClientErrorReport

`client.error`

Something went wrong in the client. Sent after the result of a failed command. Skipped commands do not get one.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `client.error` | yes | Always `client.error`. |
| `event_id` | string | yes | A new id for this event: an upper-case UUID v4. The server's `error` and `input.accepted` events name it as `client_event_id`. At most 64 UTF-8 bytes. |
| `code` | [ClientErrorCode](#clienterrorcode) | yes | What went wrong in the client. |
| `message` | string | yes | A fixed text: `Command failed.`, `Invalid Skydive command.` or `Client command queue is full.` |
| `observed_at_ntp_ms` | integer | yes | When it happened. NTP milliseconds (milliseconds since 1900-01-01 UTC, which is Unix milliseconds plus 2208988800000). |
| `command_id` | string | no | The command. At most 64 UTF-8 bytes. |

```json
{
  "type": "client.error",
  "event_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301",
  "code": "command_failed",
  "message": "Invalid Skydive command.",
  "observed_at_ntp_ms": 4007488800000,
  "command_id": "cmd_40"
}
```

### HistoryPage

`memory.history.page`

Status: legacy.

One piece of a history page, for a `memory.history.request` without `stream`. The page's JSON is cut into pieces of at most 32768 bytes; a character may be split between two.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `memory.history.page` | yes | Always `memory.history.page`. |
| `event_id` | string | yes | A new id for this event: an upper-case UUID v4. The server's `error` and `input.accepted` events name it as `client_event_id`. At most 64 UTF-8 bytes. |
| `origin_revision` | integer | yes | From the request. |
| `page_index` | integer | yes | From the request. |
| `chunk_index` | integer | yes | The piece's place, from 0. |
| `chunk_count` | integer | yes | How many pieces the page has. |
| `data` | string | yes | The piece in base64, with padding. |

```json
{
  "type": "memory.history.page",
  "event_id": "3F2504E0-4F89-41D3-9A0C-0305E82C3301",
  "origin_revision": 7,
  "page_index": 2,
  "chunk_index": 0,
  "chunk_count": 1,
  "data": "W10="
}
```

## History frames

One binary message of a `gzip-binary-v1` history answer: a 24-byte header, then a piece of the page's gzip data. Each page is one gzip stream, cut into pieces; an empty page is still one frame. Send the frames of an answer in (page, chunk) order.

| Offset | Field | Type | Description |
|---|---|---|---|
| 0 | `origin_revision` | u64 | From the request. Big-endian, like every number here. |
| 8 | `page_index` | u64 | The page this frame belongs to. |
| 16 | `chunk_index` | u32 | The piece's place in the page, from 0. |
| 20 | `chunk_count` | u32 | How many pieces the page has. |
| 24 | `data` | bytes | The gzip bytes: at most 32768. |

## Shared types

### ReasoningEffort

How hard the model thinks before it acts. Less thinking answers sooner. It is set when the session is created and cannot be changed during a session: start a new one to change it.

| Value | Meaning |
|---|---|
| `minimal` | The least thinking and the fastest reaction. |
| `low` | A little thinking. In single measured runs it reacted 50 to 60 ms sooner than `xhigh`. |
| `medium` | A middle setting. |
| `high` | More thinking. |
| `xhigh` | The most thinking. The recorded macOS app always asks for this, and so does this client when no effort is given. |

### HistoryCursor

Which conversation a session starts or continues. The client sends it when it creates the session, and `session.created` must echo every field unchanged.

| Field | Type | Required | Description |
|---|---|---|---|
| `id` | string | yes | The history's id: an upper-case UUID v4 the client makes. A new conversation, and every continuation of an earlier one, takes a new id. |
| `number` | integer | yes | The session's number on this device. Add 1 for each new session. The ids of history items start with it (`session91/window0/item000012`). |
| `resume` | boolean | yes | True only to resume the same history after a dropped connection, with the same `id` and `number`. A new or continued conversation sends false. This client has never had a `true` accepted by the live server, so its products always send false. |
| `retention_days` | integer | yes | How many days the client keeps history items. The recorded app sends 30. |
| `remaining_items` | integer | yes | How many history items the server must still fetch with `memory.history.request`. 0 when there are none, or when they are all inline in `state_snapshot.items`. |
| `last_item_sequence` | integer | no | Only with `resume: true`: the highest item number the client holds of this history (the N of `session<number>/window0/item<N>`). Leave it out otherwise. |

### TextSource

Where a piece of user text came from.

| Value | Meaning |
|---|---|
| `typed` | The user, or the program using the client, typed it. |
| `spoken_summary` | The server wrote it down from the user's speech. |

### TaskState

Where a task is in its life.

| Value | Meaning |
|---|---|
| `queued` | Waiting for the model to start it. |
| `active` | The model is working on it. |
| `done` | Finished. |

### Task

One thing the user asked for. The server writes tasks; the client stores and returns them. Keep fields you do not know: they must come back unchanged.

| Field | Type | Required | Description |
|---|---|---|---|
| `id` | integer | yes | The task's number, unique in the client's state. New tasks take `next_task_id`. |
| `request` | string | no | What the user asked for, in words. |
| `source` | [TextSource](#textsource) | no | How the request was given. |
| `state` | [TaskState](#taskstate) | no | Where the task is. |
| `hidden` | boolean | no | True when the task should not be shown to the user. |
| `title` | string | no | A short title the model gave the task. |
| `submission_id` | string | no | The `submission_id` of the `input.text.append` that made the task. Match it to know which of your texts is done. The server may send it back without the UUID's hyphens or in another case. |
| `origin_item_id` | string | no | The id of the history item the request came from. |

There may be more fields. Keep them.

### MemoryFile

A note the model keeps for itself. Its text is usually encrypted by the server and opaque to the client, which must store and return it byte for byte. Keep fields you do not know.

| Field | Type | Required | Description |
|---|---|---|---|
| `id` | string | yes | The file's id. |
| `owner_task_id` | integer | no | The task the file belongs to. |
| `revision` | integer | no | The file's own revision. A later update with the same id replaces the file. |
| `title` | string | no | A title, when it is readable. |
| `body` | string | no | The text, when it is readable. |
| `ciphertext` | string | no | The text, encrypted by the server. The client cannot read it. |
| `referenced_task_ids` | list of integer | no | Tasks the file mentions. |
| `referenced_item_ids` | list of string | no | History items the file mentions. Keep those items even after they expire. History page 1 leaves this field out. |

There may be more fields. Keep them.

### HistoryItemKind

What a history item records.

| Value | Meaning |
|---|---|
| `user_text` | Something the user said or typed. |
| `assistant_text` | Something the model said. |
| `reasoning` | The model's thinking. Encrypted. |
| `command` | A command the model sent. |
| `command_result` | What a command returned. |
| `observation` | What the model saw. Short lived: do not keep it between sessions. |
| `image_header` | The header of a picture. Short lived: do not keep it between sessions. |
| `system_prompt` | The server's own prompt. Short lived: do not keep it between sessions. |

### HistoryItem

One entry of the conversation. The server writes it and usually encrypts it; the client stores it and returns it byte for byte. Keep fields you do not know.

| Field | Type | Required | Description |
|---|---|---|---|
| `id` | string | yes | The item's id: `session<number>/window<index>/item<sequence>`. |
| `kind` | [HistoryItemKind](#historyitemkind) | yes | What a history item records. |
| `task_ids` | list of integer | no | The tasks the item belongs to. |
| `revision` | integer | no | The item's own revision. |
| `created` | number | no | When it was made, in Unix seconds. History pages are sorted by it, newest first. |
| `expires_at` | number | no | When the client should forget it, in Unix seconds. |
| `text` | string | no | The text, when it is readable. |
| `ciphertext` | string | no | The content, encrypted by the server. |

There may be more fields. Keep them.

### DeferredTasks

Tasks the client has but did not put in the snapshot. The server fetches them as history page 0. Leave the whole object out when there are none: the server refuses an empty `ids` with `invalid_session`.

| Field | Type | Required | Description |
|---|---|---|---|
| `ids` | list of integer | yes | The task ids, highest first. Never empty. |
| `submission_ids` | list of string | yes | The `submission_id`s of those tasks. |
| `visible_count` | integer | yes | How many of them are shown to the user. |
| `wire_bytes` | integer | yes | How many bytes those tasks take as JSON. |

### DeferredFiles

How many files of one task the client has but did not put in the snapshot. The server fetches them as history page 1.

| Field | Type | Required | Description |
|---|---|---|---|
| `task_id` | integer | yes | The task that owns the files. |
| `count` | integer | yes | How many files. |

### SessionInfo

The session as the server opened it.

| Field | Type | Required | Description |
|---|---|---|---|
| `id` | string | yes | The session's id, the one the HTTP answer gave. At most 64 UTF-8 bytes. |
| `state_revision` | integer | yes | The revision of the snapshot the client sent. |
| `window_index` | integer | yes | Which context window of the history this is. |
| `history` | [HistoryCursor](#historycursor) | yes | The `history` of the request, unchanged. |
| `computer` | [EffectiveComputer](#effectivecomputer) | no | What the server will really use, which can differ from the request. In the recordings the keyboard `layout` is `en-US`, `keys` holds the basic set plus `f1` to `f12`, `symbolic_hotkeys` gains `spotlight`, `drawing.style_profile` is `ink` with 12 named colours, and `previews` is empty. This client does not read it. |
| `tools` | list of object | no | Tools the server may call with `tool.call`. This client declares none. |

There may be more fields. Keep them.

### EffectiveComputer

What the server will really use, which can differ from the request. In the recordings the keyboard `layout` is `en-US`, `keys` holds the basic set plus `f1` to `f12`, `symbolic_hotkeys` gains `spotlight`, `drawing.style_profile` is `ink` with 12 named colours, and `previews` is empty. This client does not read it.

| Field | Type | Required | Description |
|---|---|---|---|
| `platform` | string | no | The platform. |
| `keyboard` | object | no | The keyboard: `layout`, `keys` and `symbolic_hotkeys`. |
| `drawing` | object | no | The drawing profile. |
| `previews` | list of string | no | The previews that will be sent. |

There may be more fields. Keep them.

### UpdateOp

What a command update says. Any other value closes the session.

| Value | Meaning |
|---|---|
| `ready` | The command is complete: run it. |
| `begin` | The model has started writing a command. Nothing to run. |
| `delta` | More of the command's text or points. Nothing to run. |
| `cancelled` | The model gave up a command it had begun. Nothing to run. |

### CommandUpdate

One change to one command.

| Field | Type | Required | Description |
|---|---|---|---|
| `op` | [UpdateOp](#updateop) | yes | What a command update says. Any other value closes the session. |
| `command_id` | string | yes | The command's id. Results name it. At most 64 UTF-8 bytes. |
| `input_video_capture_ntp_ms` | integer | no | The capture time of the picture the model decided on. See the freshness rule in the guide: a command decided on too old a picture is not run. `computer.stop` comes without one. A value below 1 counts as absent. NTP milliseconds (milliseconds since 1900-01-01 UTC, which is Unix milliseconds plus 2208988800000). |
| `command` | [Command](#commands) | no | The command. Always there with `ready`. |
| `command_type` | string | no | The type of the command being written, on `begin` and `delta`. A `begin` of `computer.text` means the model has started typing. |
| `field` | string | no | Which field `append` adds to: `text` or `points`. |
| `append` | [PreviewAppend](#previewappend) | no | What a `delta` adds. |
| `preview` | object | no | The command so far. For `computer.ink` it has the fields of that command. |

### PreviewAppend

What a `delta` adds.

- Text: More text, when `field` is `text`.
- Points: More points as `"x,y"`, when `field` is `points`.

### SafetyOutcome

How a safety check ended.

| Value | Meaning |
|---|---|
| `allowed` | The model may go on. |
| `blocked` | The model may not do it. `explanation` says why. |
| `cancelled` | The check was dropped. |
| `unavailable` | The check could not be made. |

### MemoryUpdateBody

One change, applied as a whole or not at all. An entry in a list replaces the stored one with the same id. The live server names the lists `tasks`, `files` and `items`; the macOS app also reads `upsert_tasks`, `upsert_files` and `upsert_items`. Accept both, and use the short name when both are there. A tasks list and a files list are always there.

| Field | Type | Required | Description |
|---|---|---|---|
| `update_id` | string | yes | The update's id. At most 64 UTF-8 bytes. |
| `base_revision` | integer | yes | The revision the change builds on: the client's current one. Applying the update raises the revision by 1. Anything else is a protocol error. |
| `next_task_id` | integer | yes | The number the next new task takes. |
| `tasks` | list of [Task](#task) | no | Tasks to add or replace. |
| `upsert_tasks` | list of [Task](#task) | no | The same as `tasks`, under the app's name. |
| `files` | list of [MemoryFile](#memoryfile) | no | Notes to add or replace. |
| `upsert_files` | list of [MemoryFile](#memoryfile) | no | The same as `files`, under the app's name. |
| `items` | list of [HistoryItem](#historyitem) | no | History items to add or replace. |
| `upsert_items` | list of [HistoryItem](#historyitem) | no | The same as `items`, under the app's name. |
| `delete_task_ids` | list of integer | yes | Tasks to forget. |
| `delete_file_ids` | list of string | yes | Notes to forget. |
| `delete_item_ids` | list of string | no | History items to forget. |
| `origin_event_id` | string | no | The client event that caused the change. |
| `deferred_tasks` | [DeferredTasks](#deferredtasks) | no | Tasks the client has but did not put in the snapshot. The server fetches them as history page 0. Leave the whole object out when there are none: the server refuses an empty `ids` with `invalid_session`. |
| `deferred_files` | list of [DeferredFiles](#deferredfiles) | no | Files left out of the update. |

There may be more fields. Keep them.

### MemoryUpdateChunk

One piece of a change too large for one event. Join the decoded pieces in order; together they are the JSON of a `MemoryUpdateBody` with the same `update_id`. Drop an unfinished change when no piece has come for 10 s.

| Field | Type | Required | Description |
|---|---|---|---|
| `update_id` | string | yes | The update's id, the same on every piece. At most 64 UTF-8 bytes. |
| `index` | integer | yes | The piece's place, from 0. Pieces come in order. |
| `count` | integer | yes | How many pieces there are, 1 to 255. |
| `data` | string | yes | The piece in base64. At most 32768 bytes when decoded. |

### HistoryStream

How to send a history page.

| Value | Meaning |
|---|---|
| `gzip-binary-v1` | Binary frames of gzip data: see the `historyFrame` message. |

### InputDelivery

How far a text got.

| Value | Meaning |
|---|---|
| `inference_transport` | It is on its way to the model. The only value; any other closes the session. |

### ServerErrorDetail

The error.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | string | no | The class of error: `server_error` or `invalid_request_error`, for example. At most 64 UTF-8 bytes. |
| `code` | string | yes | The error's code: `invalid_event`, `invalid_result`, `invalid_session` or `protocol_error`, for example. At most 64 UTF-8 bytes. |
| `message` | string | yes | A text for people. It may quote what the client sent, so do not log it. |
| `param` | string | no | The field at fault. |
| `client_event_id` | string | no | The client event at fault. At most 64 UTF-8 bytes. |

### AbsoluteCoordinate

A position in the picture.

| Field | Type | Required | Description |
|---|---|---|---|
| `absolute` | integer | yes | Pixels from the left or top edge of the video picture. |

### RelativeCoordinate

A step from where the pointer is.

| Field | Type | Required | Description |
|---|---|---|---|
| `relative` | integer | yes | Pixels of the video picture. Positive is right or down. |

### Coordinate

One axis of a pointer move, in pixels of the video picture the command was decided on, not of the screen. The client scales it to the screen. When both forms are given, `absolute` wins.

- [AbsoluteCoordinate](#absolutecoordinate): A position in the picture.
- [RelativeCoordinate](#relativecoordinate): A step from where the pointer is.

### MouseButton

A mouse button.

| Value | Meaning |
|---|---|
| `left` | The main button. |
| `right` | The context menu button. |
| `middle` | The wheel button. |

### KeyName

The basic named keys. The client reports held keys by these names.

| Value | Meaning |
|---|---|
| `backspace` | Delete the character to the left. |
| `cmd` | Command. Clients on Windows and Linux use Ctrl, except where the shortcut differs. |
| `ctrl` | Control. |
| `delete` | Delete: on a Mac, the character to the left. |
| `down` | Arrow down. |
| `end` | End. |
| `enter` | Enter. |
| `escape` | Escape. |
| `fn` | The Fn key. |
| `home` | Home. |
| `left` | Arrow left. |
| `option` | Option, which is Alt elsewhere. |
| `pagedown` | Page down. |
| `pageup` | Page up. |
| `right` | Arrow right. |
| `shift` | Shift. |
| `space` | The space bar. |
| `tab` | Tab. |
| `up` | Arrow up. |
| `f1` | The F1 key. |
| `f2` | The F2 key. |
| `f3` | The F3 key. |
| `f4` | The F4 key. |
| `f5` | The F5 key. |
| `f6` | The F6 key. |
| `f7` | The F7 key. |
| `f8` | The F8 key. |
| `f9` | The F9 key. |
| `f10` | The F10 key. |
| `f11` | The F11 key. |
| `f12` | The F12 key. |

### InkTool

What ink does.

| Value | Meaning |
|---|---|
| `pen` | Draw a line. |
| `pen2` | Pen 2: a separate pen with its own colour, size and last point. |
| `pen3` | Pen 3: a separate pen with its own colour, size and last point. |
| `pen4` | Pen 4: a separate pen with its own colour, size and last point. |
| `pen5` | Pen 5: a separate pen with its own colour, size and last point. |
| `pen6` | Pen 6: a separate pen with its own colour, size and last point. |
| `pen7` | Pen 7: a separate pen with its own colour, size and last point. |
| `text1` | Write a text at a point. |
| `bg` | The highlighter behind text and strokes: `gesture` turns it on and off or moves it. |
| `selection` | Outline a part of the drawing, then copy, cut or paste it. |
| `eraser` | Rub out along the points. |
| `erase` | The same as `eraser`. |

### InkGesture

What a tool does with the points.

| Value | Meaning |
|---|---|
| `outline` | `selection`: mark an area. |
| `stroke` | Draw the points as one stroke. |
| `hold` | Keep the pen down after the points. |
| `lift` | Take the pen or highlighter up. |
| `move` | Move without drawing. |
| `down` | Put the pen or highlighter down. |
| `on` | `bg`: turn the highlighter on. |
| `off` | `bg`: turn the highlighter off. |
| `copy` | `selection`: copy the marked area. |
| `cut` | `selection`: cut the marked area. |
| `paste` | `selection`: paste at the point. |

### StartupRecord

`startup`

How long the connection took.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `startup` | yes | Always `startup`. |
| `observed_at_ntp_ms` | integer | yes | When it was measured. NTP milliseconds (milliseconds since 1900-01-01 UTC, which is Unix milliseconds plus 2208988800000). |
| `data` | [StartupTimings](#startuptimings) | yes | The timings. |

### StartupTimings

The timings.

| Field | Type | Required | Description |
|---|---|---|---|
| `offer_to_data_channel_open_ms` | integer | yes | Milliseconds from sending the offer to the data channel opening. |
| `data_channel_open_to_session_created_ms` | integer | yes | Milliseconds from the data channel opening to `session.created`. |

### CommandRecord

`command`

How long one command took.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `command` | yes | Always `command`. |
| `observed_at_ntp_ms` | integer | yes | When it was measured. NTP milliseconds (milliseconds since 1900-01-01 UTC, which is Unix milliseconds plus 2208988800000). |
| `data` | [CommandTimings](#commandtimings) | yes | The timings. |

### CommandTimings

The timings.

| Field | Type | Required | Description |
|---|---|---|---|
| `command_id` | string | yes | The command. At most 64 UTF-8 bytes. |
| `input_video_capture_ntp_ms` | integer | yes | The capture time the command came with. NTP milliseconds (milliseconds since 1900-01-01 UTC, which is Unix milliseconds plus 2208988800000). |
| `capture_to_ready_ms` | integer | yes | Milliseconds from that picture to the command's arrival. |
| `ready_to_start_ms` | integer | yes | Milliseconds from its arrival to its start. |
| `execution_ms` | integer | yes | Milliseconds it ran. |

### GuardianRecord

`guardian`

How long the client waited for a safety check.

| Field | Type | Required | Description |
|---|---|---|---|
| `type` | `guardian` | yes | Always `guardian`. |
| `observed_at_ntp_ms` | integer | yes | When it was measured. NTP milliseconds (milliseconds since 1900-01-01 UTC, which is Unix milliseconds plus 2208988800000). |
| `data` | [GuardianTimings](#guardiantimings) | yes | The timings. |

### GuardianTimings

The timings.

| Field | Type | Required | Description |
|---|---|---|---|
| `check_id` | string | yes | The check. At most 64 UTF-8 bytes. |
| `client_wait_ms` | integer | yes | Milliseconds from `computer.safety.started` to `computer.safety.finished`. |

### TelemetryRecord

One measurement.

- [StartupRecord](#startuprecord): How long the connection took.
- [CommandRecord](#commandrecord): How long one command took.
- [GuardianRecord](#guardianrecord): How long the client waited for a safety check.

### UpdateOutcome

What the client did with a memory update.

| Value | Meaning |
|---|---|
| `committed` | It is saved. |
| `rejected` | It is not saved. |

### ResultStatus

How a command ended.

| Value | Meaning |
|---|---|
| `succeeded` | It ran. |
| `failed` | It could not run. `code` says why. |
| `skipped` | It was not run, on purpose. `code` says why. |
| `interrupted` | It was stopped. `code` says why. |

### ResultCode

Why a command did not succeed.

| Value | Meaning |
|---|---|
| `stale_context` | With `skipped`: the command was decided on too old a picture, or came without a capture time. |
| `user_input` | With `interrupted`: the user moved the mouse or pressed a key. |
| `invalid_command` | With `failed`: the type is unknown, or a field is missing or malformed. |
| `execution_failed` | With `failed`: the desktop refused it, a position was outside the picture, or too many commands were waiting. |
| `inspection_timeout` | With `failed`: no `computer.inspect.started` came in time. |
| `inspection_pending` | With `skipped`: another inspect was open. |
| `review_cancelled` | With `interrupted`: the review was cancelled or replaced. |
| `no_more_detail` | The inspect would show nothing the video does not. Known from the macOS app; this client never sends it. |

### ReviewOutcome

How a review ended.

| Value | Meaning |
|---|---|
| `continued` | The user let it go on (the Tab key). |
| `elapsed` | The time ran out. |

### ReviewOutput

The output of `computer.confirm`.

| Field | Type | Required | Description |
|---|---|---|---|
| `review` | [ReviewOutcome](#reviewoutcome) | yes | How a review ended. |

### CommandOutput

What a command returned. Only `computer.confirm` returns something, and must; the server refuses an output on any other command.

- [ReviewOutput](#reviewoutput): The output of `computer.confirm`.
- Text: A text. Known from the macOS app; this client never sends it.

### CommandResult

How one command ended.

| Field | Type | Required | Description |
|---|---|---|---|
| `command_id` | string | yes | The command. At most 64 UTF-8 bytes. |
| `status` | [ResultStatus](#resultstatus) | yes | How a command ended. |
| `code` | [ResultCode](#resultcode) | no | Why it did not succeed. Leave it out with `succeeded`. |
| `timestamp` | number | no | When it ended, with `succeeded` only: seconds on the client's monotonic clock, written with six decimals. |
| `output` | [CommandOutput](#commandoutput) | no | What a command returned. Only `computer.confirm` returns something, and must; the server refuses an output on any other command. |

### NackScope

Which real input a refusal is about.

| Value | Meaning |
|---|---|
| `pointer` | The mouse moved. |
| `keyboard` | A key or modifier. |
| `all` | A button, a drag, the wheel or a gesture. |

### ToolStatus

How a tool call ended.

| Value | Meaning |
|---|---|
| `succeeded` | It ran. |
| `failed` | It did not. |

### ClientErrorCode

What went wrong in the client.

| Value | Meaning |
|---|---|
| `command_failed` | A command could not run. |

## WebRTC

What the peer connection of a Skydive session must look like: one connection with one audio track, one video track and one data channel. Any standard WebRTC stack can make it. Two things need care: the data channel is negotiated out of band, and every video picture starts with an SEI message that carries its capture time (`stime_sei`). There is no Skydive-specific SSRC attribute or RTP header extension.

### peer

The peer connection as a whole. The client makes the offer; the server answers in the HTTP response.

| Setting | Value | Description |
|---|---|---|
| `protocol` | `UDP/TLS/RTP/SAVPF` | The transport protocol of the media lines: RTP and RTCP over DTLS-SRTP. |
| `media_lines` | `audio`, `video`, `application` | The m-lines of the offer, in order. All three are bundled on one transport (`a=group:BUNDLE`), with RTP and RTCP on the same port (`a=rtcp-mux`). |
| `trickle_ice` | false | There is no channel for late candidates: gather first, then send the offer with every candidate in it. |

### ice

Finding a path.

| Setting | Value | Description |
|---|---|---|
| `server_is_lite` | true | The server is ICE-lite, so the client is the controlling side and makes the checks. One host candidate is enough. No STUN or TURN server is given. |
| `gather_timeout_ms` | 8000 ms | The longest to gather candidates before sending the offer anyway. |

### dtls

Keys.

| Setting | Value | Description |
|---|---|---|
| `offer_setup` | `actpass` | `a=setup` in the offer. |
| `answer_setup` | `active` | `a=setup` in the server's answer. The server starts the handshake, so the client is the DTLS server. |
| `preferred_version` | `1.3` | The version the macOS app insists on. This client also takes 1.2. |

### sctp

The data channel's transport (`m=application … UDP/DTLS/SCTP webrtc-datachannel`).

| Setting | Value | Description |
|---|---|---|
| `port` | 5000 | `a=sctp-port`. |
| `max_message_size` | 262144 bytes | `a=max-message-size` in the client's offer. |
| `init_in_sdp` | true | The offer carries the SCTP INIT as `a=sctp-init` (SNAP), which saves a round trip. It is optional: without it, SCTP starts the usual way. |

### data_channel

The one data channel. `asyncapi.json` describes its messages.

| Setting | Value | Description |
|---|---|---|
| `id` | 0 | The SCTP stream id. The same number is `transport.dcid` in the HTTP request. |
| `label` | (empty) | The label is empty. |
| `protocol` | (empty) | The subprotocol is empty. |
| `negotiated` | true | Both sides create the channel themselves with this id. No DCEP open message is sent. |
| `ordered` | true | Messages arrive in order. |
| `reliable` | true | Nothing is dropped: no retransmit limit and no lifetime. |
| `event_max_bytes` | 65536 bytes | The largest event, in either direction. A larger one from the server ends the session. |
| `id_max_bytes` | 64 bytes | The longest id in an event, in UTF-8 bytes. |
| `text_max_bytes` | 8192 bytes | The longest `input.text.append` text this client sends. |

### audio

The microphone. The line is `sendrecv`, but in every recording the server only listens: it sends no audio back, and answers with commands, ink and text.

| Setting | Value | Description |
|---|---|---|
| `direction` | `sendrecv` | The direction in the offer. |
| `codec` | `opus` | The codec. |
| `payload_type` | 111 | The RTP payload type. |
| `clock_rate` | 48000 Hz | The RTP clock. |
| `channels` | 2 | The channels in `a=rtpmap`, which Opus always gives as 2. The sound itself may be mono. |
| `min_ptime_ms` | 10 ms | `minptime` in `a=fmtp`. |
| `inband_fec` | true | `useinbandfec=1` in `a=fmtp`. |
| `packet_ms` | 20 ms | The length of a packet, so 50 packets a second and 960 clock ticks each. |
| `rtcp_feedback` | `transport-cc` | `a=rtcp-fb` for the codec. |

### video

The screen, from the client to the server. The server sends no video.

| Setting | Value | Description |
|---|---|---|
| `direction` | `sendonly` | The direction in the offer. |
| `codec` | `H264` | The codec. |
| `payload_type` | 98 | The RTP payload type. |
| `rtx_payload_type` | 99 | The payload type of retransmissions (`apt=98`). |
| `clock_rate` | 90000 Hz | The RTP clock. |
| `profile_level_id` | `42e01f` | `profile-level-id` in `a=fmtp`: constrained baseline, level 3.1. |
| `sps_profile_level_id` | `42001f` | The profile bytes in the recorded app's own SPS: baseline, level 3.1. The level follows the picture size. |
| `packetization_mode` | 1 | `packetization-mode` in `a=fmtp`: single NAL units, STAP-A and FU-A. |
| `level_asymmetry_allowed` | true | `level-asymmetry-allowed=1` in `a=fmtp`. |
| `rtcp_feedback` | `transport-cc`, `goog-remb`, `ccm fir`, `nack`, `nack pli` | `a=rtcp-fb` for the codec. Answer PLI and FIR with a keyframe. |
| `frame_rate` | 30 fps | Pictures a second while the screen is watched. |
| `keyframe_interval` | 0 | 0: there are no periodic keyframes. Send one at the start, on PLI or FIR, when the display or the encoder changes, and for `computer.inspect`. No B-frames. |
| `block_size` | 32 px | The model's picture budget is counted in square blocks of this side. |
| `context_blocks` | 768 | The budget of an ordinary picture: scale the screen to about this many blocks and keep its shape. A 16:9 screen gives 1024×576. |
| `inspect_blocks` | 2048 | The budget of the larger picture a `computer.inspect` asks for. Not confirmed by the server. Status: inferred. |

### stime_sei

The capture time inside the video. Every access unit, not only keyframes, starts with an SEI NAL unit (type 6) that holds one `user_data_unregistered` message. The server reads the time back to the client as `input_video_capture_ntp_ms` on commands, inspects and frame telemetry, and the client uses it to tell how old the picture behind a command is. Without it, commands carry no capture time and every one is stale. In RTP, the SEI travels in a STAP-A together with the SPS and PPS on a keyframe, or with the slice when it fits.

| Setting | Value | Description |
|---|---|---|
| `payload_type` | 5 | The SEI payload type, `user_data_unregistered`. |
| `payload_len` | 40 bytes | The length of the message: the UUID and three 64-bit numbers. |
| `uuid` | `768bb58b6d65473fa68d5354494d4503` | The message's UUID, in hex. Its last six bytes are the letters `STIME` and version 3. |

The message's bytes, before the usual emulation prevention:

| Offset | Field | Type | Description |
|---|---|---|---|
| 0 | `uuid` | bytes | The UUID above. |
| 16 | `capture_ntp64` | u64 | The capture time as a 64-bit NTP timestamp, big-endian: whole seconds since 1900 in the high 32 bits, the fraction in the low 32. In milliseconds, rounded down, it is `input_video_capture_ntp_ms`. |
| 24 | `capture_us` | u64 | The capture time in microseconds on the client's monotonic clock, big-endian. |
| 32 | `source_us` | u64 | When the source made the picture, in microseconds on the same clock, big-endian. |

### history_frame

The binary history messages. `asyncapi.json` gives the header's fields.

| Setting | Value | Description |
|---|---|---|
| `header_len` | 24 bytes | The header. |
| `chunk_max_bytes` | 32768 bytes | The most gzip data in one frame, and the most raw bytes in one `memory.history.page`. |
| `page_split_bytes` | 262144 bytes | History items are split into pages of at most this much JSON. |
| `stream` | `gzip-binary-v1` | The name of the format in `memory.history.request`. |

### memory_chunk

Large memory updates.

| Setting | Value | Description |
|---|---|---|
| `max_count` | 255 | The most pieces of one update. |
| `max_bytes` | 32768 bytes | The most decoded bytes in one piece. |
| `stall_timeout_ms` | 10000 ms | Drop an unfinished update when no piece has come for this long. |

### request

The HTTP request (`openapi.json`).

| Setting | Value | Description |
|---|---|---|
| `timeout_ms` | 45000 ms | The longest for the whole request. |
| `max_offer_bytes` | 10485760 bytes | The largest SDP offer the macOS app sends. |
| `max_session_bytes` | 8388608 bytes | The largest `session` object the macOS app sends. |

### timing

Deadlines and clocks.

| Setting | Value | Description |
|---|---|---|
| `channel_open_timeout_ms` | 8000 ms | From the answer to the data channel opening. |
| `reserved_channel_open_timeout_ms` | 5000 ms | The same when the answer was reserved ahead of time (`instant_connect`). |
| `session_created_timeout_ms` | 1553 ms | From the data channel opening to `session.created`, which must be the first event. It only comes once video is arriving. |
| `inspect_timeout_ms` | 3000 ms | From a `computer.inspect` to its `computer.inspect.started`. |
| `freshness_slack_ms` | 50 ms | The tolerance of the freshness rule: a command's capture time must lie between the first and the last picture of the current view, give or take this much. |
| `ntp_unix_offset_ms` | 2208988800000 ms | Add this to Unix milliseconds to get NTP milliseconds. |

### RTP header extensions

These are the standard extensions this client's WebRTC stack offers, with the ids it gives them. None is made for Skydive, and an answer may accept fewer. Another stack may offer other ids or leave them out. Which ones the live server accepts is not recorded.

| Id | Media | URI | Description |
|---|---|---|---|
| 1 | audio | `urn:ietf:params:rtp-hdrext:ssrc-audio-level` | How loud the packet is (RFC 6464). |
| 2 | both | `http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time` | When the packet left. |
| 3 | both | `http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01` | The packet's number for congestion control. |
| 4 | both | `urn:ietf:params:rtp-hdrext:sdes:mid` | Which m-line the packet belongs to (RFC 9143). |
| 10 | both | `urn:ietf:params:rtp-hdrext:sdes:rtp-stream-id` | The stream's id (RFC 8852). There is no simulcast, so it is not used. |
| 11 | both | `urn:ietf:params:rtp-hdrext:sdes:repaired-rtp-stream-id` | The stream a retransmission repairs (RFC 8852). |
| 13 | video | `urn:3gpp:video-orientation` | How the picture is turned. Always upright. |

### SSRC attributes

All standard. None is made for Skydive.

| Attribute | Description |
|---|---|
| `a=ssrc:<id> cname:<name>` | The usual source name, for each stream. |
| `a=ssrc:<id> msid:<stream> <track>` | The usual stream and track. This client names them `skydive audio` and `skydive screen`; the names carry no meaning. |
| `a=ssrc-group:FID <video> <rtx>` | Ties the retransmission stream to the video stream (RFC 5576). The only SSRC group. |
