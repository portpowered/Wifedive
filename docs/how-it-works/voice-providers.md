# Reusing a voice provider

The desktop droid and the headless runner both open Grok calls with
[`portos-voice`](../../crates/portos-voice/src/lib.rs). The crate depends on no Port OS
host. It can run in a Tokio service that receives audio from a device, including a future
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
4. Drop the session on exit. This cancels the provider task even during connection
   setup. Let any credential rotation already in progress finish persisting the grant.
   Keep raw frames, transcripts and credentials out of logs.

The [desktop adapter](../../crates/portos-agent/src/plugin/stream.rs) connects the
avatar's authenticated local audio socket and offers gestures and hangup. The
[runner adapter](../../crates/droid-model/src/voice.rs) handles a 48 kHz device.
Its [factory](../../crates/droid-runner/src/serve/real.rs) supplies per-visit settings
and disables search and resumption. Both keep camera frames out of Grok calls.

## Adding a provider

Implement `Provider::run` against the same `Input` and `Event` types. Keep wire messages,
credentials, connection recovery and provider error parsing inside the adapter.
Return a new provider from each host's factory. A host can use a fake provider to
test interruption, queue pressure and shutdown without a network connection.
See [the test guide](../development/TESTING.md#grok-voice) for the offline and live checks.
