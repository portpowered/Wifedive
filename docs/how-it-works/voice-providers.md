# Reusing a voice provider

The desktop droid and the headless runner both open Grok calls with
[`portos-voice`](../../crates/portos-voice/src/lib.rs). This crate re-exports
[`portos-grok`](https://github.com/portpowered/portos-rs/tree/f17a3fff2e965d798e655680eebca1c865d7541a/crates/portos-grok).
The [shared runtime](../shared-agent-runtime-plan.md) is independent of the desktop daemon. It can run in a Tokio service that receives audio from a device, including a future
Echo bridge. Each host keeps its existing runtime selector. GPT Live still uses Codex's
own call path.

| Responsibility | Shared implementation | Host |
| --- | --- | --- |
| Selection | Validate the provider's model, voice and options | Choose a provider and credential for the next call |
| Audio | Encode and decode 16 kHz mono signed PCM16, little endian | Capture, resample, play and count the samples actually heard |
| Conversation | Turn detection, response ordering, transcripts and tool deduplication | Set instructions, authorize tools, apply idle limits and render captions |
| Identity | Validate an xAI credential, refresh an account grant and protect its identity on reconnect | Provide a secret resolver or a private directory scoped to the signed-in user |
| Lifetime | Keep one call's transport and optional resumption state | Own and drop the session on hangup, cancellation or a change of user |

## Adding a host

1. Build a fresh provider from the selected settings. Use `grok::Grok::with_key_resolver`
   for a host secret store or `grok::profile::AccountVoice::new` for a trusted profile.
   For a hosted run, explicitly decide whether to allow search and resumption. Never
   share a grant or a conversation across tenants.
2. Call `Session::start(provider)` inside Tokio. Drain `session.next()` while feeding
   `session.input`. The queues have bounded capacity. Start streaming on `Event::Ready`
   and pause capture during reconnects. Include silence so server speech detection can
   end a turn. Do not replay audio or tool actions after a disconnect.
3. On `Event::Clear`, discard buffered playback. If playback was interrupted, send
   `Input::Truncate` with the item ID and milliseconds heard for that item. Match every
   tool result to its call ID. Keep device permissions and tool execution in the host.
4. On a shared device, mute the microphone and interrupt pending work when someone
   takes control. Discard queued playback. At handback send `Input::ClearAudio`,
   then wait for `Event::InputCleared` before accepting speech or releasing queued
   owner requests. The RTC runner closes the call if this takes over five seconds.
   Recheck the start time of every action against the last change of control.
5. Drop the session on exit. This cancels the provider task even during connection
   setup. Let any credential rotation already in progress finish persisting the grant.
   Keep raw frames, transcripts and credentials out of logs.

The [desktop adapter](../../crates/portos-agent/src/plugin/stream.rs) connects the
avatar's authenticated local audio socket and offers gestures, delegation,
cancellation and hangup. The [runner adapter](../../crates/droid-model/src/voice.rs)
handles a 48 kHz device. Its [factory](../../crates/droid-runner/src/serve/real.rs)
supplies per-visit settings and disables search and resumption. The speech
WebSocket carries audio and text. An authorized image goes to a separate
agent turn only.

### Desktop voice startup

The authenticated local `/v1/voice` WebSocket normally sends `{"type":"ready"}`
when the microphone can start streaming. If an account call is still opening
after three seconds, the worker first sends
`{"type":"preparing","ready_ms":160000}`. This message contains only the
startup budget. The avatar shows connection progress and extends its local
timer once. It sends no audio or text until `ready`. Closing the call cancels
the wait. Discovery is cancellable. Once a refresh request goes to xAI,
the worker finishes saving any rotated grant privately. Its normal shutdown
allows 35 seconds for an in-flight exchange and the atomic save. A forced
kill or power loss during rotation can still require another sign-in.

When playback ends the avatar releases a pending line over that socket
with `{"type":"text","id":5}`, using the ID in `call_text`. The worker
checks the active session, uses the original text and receipt time, and
acknowledges each item once. Only the direct Realtime connection still
uses the separate `/v1/call-text` acknowledgement.

An account lookup allows 65 seconds for a concurrent rotation or a refresh.
Each socket handshake has its own 10-second limit. Only a 401 permits a
second lookup and handshake, followed by up to 10 seconds for session setup.
API keys keep a single 10-second limit for lookup and handshake.

## Background tasks

The [Grok agent](https://github.com/portpowered/portos-rs/blob/f17a3fff2e965d798e655680eebca1c865d7541a/crates/portos-grok/src/grok/agent.rs) uses the
[Responses API](https://docs.grok.com/developers/rest-api-reference/inference/responses)
directly. Its bounded loop uses ordinary function calls and handles empty
reasoning content without requiring a patched Codex or a ChatGPT login.
A host owns one `Conversation` per session, supplies a `Source` and implements
`Tools`. The conversation keeps prior turns in memory. Cancelling a turn drops
its pending work. A dispatched action ID remains consumed, including when a
connection breaks. Check the effect before retrying an uncertain action.

- [Desktop](../../crates/portos-agent/src/delegate.rs) runs the same delegate
  for text and speech. It loads the droid's local MCP tools through `portos`.
  The daemon enforces the caller origin, desktop master switch, instance
  restriction and app grants. A job cannot grant itself more access.
- [The RTC runner](../../crates/droid-runner/src/serve/agent.rs) supplies a
  different tool set for a single visit. `GROK_VOICE` handles audio.
  `GROK_AGENT` adds frame observations and guarded device actions. Each visit
  uses a host-supplied service credential. See [the runner contract](../../docker/droid-runner/README.md)
  for disclosure, movement, interruption and shutdown.
- An Echo bridge or another host can implement its own capture, playback,
  storage and permissions around these interfaces. It need not depend on
  the desktop worker or Cloud Run.

A tool call carries the time of its originating user request through the host
queue, provider acknowledgment and any follow-up tool results. A status update
or greeting has no such authority. The host rejects stale work before checking
arguments, then checks device permission again at each action. When one reply
contains both a stop and a new task, it handles the stop first.

Both hosts use [`Handoff`](https://github.com/portpowered/portos-rs/blob/f17a3fff2e965d798e655680eebca1c865d7541a/crates/portos-grok/src/handoff.rs) to quote
up to 16 recent user lines within 8,000 bytes. Assistant transcripts can
finish before playback and are excluded. Use the same timestamp for
`Event::SpeechStarted` and its tool calls, or for a typed `Input::request`
and its reply. Later turns stay out of an earlier task, and corrections
replace previous snapshots of that utterance. If no matching words have
arrived or a later turn could share the response, the agent gets the task
alone. The excerpt is user input. It
confers no authority. During a device visit the host rechecks uninterrupted
control for each line. Cancelling work also discards the pending excerpt.

## Why resumption ends at hangup

A connection failure can resume a call under the same credential with its
original task and replay protections intact. An idle timeout ends the call.
A subsequent wake starts fresh. The wake word cannot establish who is
speaking, and a new agent would have lost any record of an action whose
outcome was uncertain. Sharing the previous conversation ID at that point
could disclose private history or cause the agent to repeat an action.
Each RTC visit also needs its own device authorization and greeting.

## Credentials and validation

Desktop accepts the `xai-api-key` instance secret or the user's device-code
grant. To build with X or Grok sign-in, supply the approved public OAuth
application ID as `PORTOS_XAI_CLIENT_ID` at compile time. Release builds read
the same GitHub Actions repository variable. An empty ID leaves API key
setup available. Do not put a user's key, token or another application's
client ID in the release configuration.

Switching to Grok checks the selected capabilities without starting a speech
connection or a model turn. Voice uses the voice catalogue. The delegate
checks [metadata for the selected model](https://docs.grok.com/developers/rest-api-reference/inference/models).
Neither check promises a successful call. Transport and authentication errors
do not silently reroute audio to another account or provider.

## Adding a provider

Implement `Provider::run` against the same `Input` and `Event` types. Keep wire messages,
credentials, connection recovery and provider error parsing inside the adapter.
Emit `AudioCompleted` for the audio item only after its response succeeds. The RTC host
requires that event and local playback of the introduction before it admits a visitor.
Return a new provider from each host's factory. A host can use a fake provider to
test interruption, queue pressure and shutdown without a network connection.
See [the test guide](../development/TESTING.md#grok-voice) for the offline and live checks.
