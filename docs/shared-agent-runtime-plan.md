# Shared agent inference for Port OS

The [shared Rust workspace](https://github.com/portpowered/portos-rs/tree/f17a3fff2e965d798e655680eebca1c865d7541a)
supplies two private Cargo packages. Desktop and the hosted runner use the same Grok implementation.
Echo takes just the tool admission code. Adding an adapter gives a host a way to run it. Each product
still chooses which providers to expose and which actions each account may take.

## What runs where

| Host | Shared code | Host code |
| --- | --- | --- |
| Desktop | Grok voice and Responses, request history, replay protection, handoff, Codex transport | [Settings](../crates/portos-agent/src/settings.rs), [avatar](../crates/portos-agent/src/plugin/stream.rs), [Codex client tools](../crates/portos-agent/src/codex/tools.rs), [MCP and grants](../crates/portos-agent/src/delegate.rs), Skydive worker |
| Hosted agents | The same Grok provider, runtime registry and live call contract | [Runner factories](../crates/droid-runner/src/serve/real.rs), [device permits](../crates/droid-runner/src/serve/agent.rs), WebRTC, surface input, visit lifetime and reports |
| Echo | Codex transport, thread and turn checks, call IDs and idempotency keys | [Dispatcher](https://github.com/portpowered/portos-echo/blob/main/crates/echo-delegation/src/codex_dispatch.rs), embedded process, audio, tool catalog, confirmations and daily budget |

The Go backend launches the [runner job](../docker/droid-runner/README.md) as before. Its API,
billing rules and credential boundary stay unchanged. A worker that only needs a task can use the
library without a daemon, window, microphone or device. No new inference server is required.

## Running a task

Use [`portos-inference`](https://github.com/portpowered/portos-rs/tree/f17a3fff2e965d798e655680eebca1c865d7541a/crates/portos-inference) with feature `turn` for a provider
that returns tool requests. Implement `Turn` for one provider exchange and `Tools` for a scoped
executor. See the [standalone test host](https://github.com/portpowered/portos-rs/blob/f17a3fff2e965d798e655680eebca1c865d7541a/crates/portos-inference/tests/turn.rs).
For [`portos-grok`](https://github.com/portpowered/portos-rs/tree/f17a3fff2e965d798e655680eebca1c865d7541a/crates/portos-grok) the adapter already exists.

```rust
use portos_grok::grok::agent;

let mut conversation = agent::Conversation::new(source, config)?;
let first = conversation.turn(prompt, &mut tools).await?;
let next = conversation.turn(follow_up, &mut tools).await?;
```

Use `agent::run(source, config, prompt, &mut tools)` for one independent task. The host binds
tools to the principal and original request, validates the arguments and checks the permit at
each action. The driver checks the whole batch for duplicates, tool names, argument shape and
budgets before the first call. It reserves each ID before dispatch. Only a complete answer
commits history. Dropping the future cancels pending work and leaves consumed IDs in memory.
A lost response after dispatch can mean the action took effect. Surface `OUTCOME_UNKNOWN`
and verify before any retry. Retire the conversation on a change of identity.
The ledger cannot prevent repeats across process restarts. Keep durable idempotency in the host.

Codex drives its own turn loop. Echo uses `dispatch::TurnGuard` per generation. Desktop receives
realtime tool requests even without a turn-start notification. It checks the thread and uses
`CallLedger` for turn and call pairs until that thread retires. Both use the same core ledger.
Echo enables no voice provider as part of this extraction.

## Selecting a live model

Enable `live` for the common `ModelCall`, usage, end reasons and errors. Register the host's
factories in `runtime::Registry`. Call `prepare(id, &available)` before `start(setup)`.
Unknown IDs, duplicate registrations and missing interfaces fail before the factory runs.
The runner supplies media interfaces and chooses whether delegation is wired in. A registered
interface never grants access to a particular camera, speaker or device. The host still checks
credentials, consent, remaining time and control. Never fall back to another account or provider.

| Profile | Host supplies | Adapter and behavior to preserve |
| --- | --- | --- |
| GPT Live | Audio and playback, a negotiated media path and a call authorizer. The hosted camera path also supplies video. | Desktop launches Codex and Echo embeds it. Both can use `portos-codex` signaling. Hosted [GptLiveModel](../crates/droid-model/src/gpt_live/mod.rs) uses `PlaceCall` and WebRTC. Go retains the service key and issues the scoped MCP grant. An uncertain call placement must never start a second call. |
| Grok Voice | xAI credential resolver, audio source, playback and interruption feedback | Reuse [Provider and Session](https://github.com/portpowered/portos-rs/blob/f17a3fff2e965d798e655680eebca1c865d7541a/crates/portos-grok/src/lib.rs) with 16 kHz PCM. The host handles resampling. Hosted `GROK_VOICE` offers no device delegate. |
| Grok Agent | Grok Voice plus an explicit task provider and authorized tool host | Compose voice and delegation, as [VoiceModel](../crates/droid-model/src/voice.rs) already does. Only the task receives permitted observations. The audio socket gets no images. |
| Skydive | Authorized frame source, guarded action sink, credentials, optional microphone and scoped memory | Hosted runs use [skydive](../crates/skydive/src/lib.rs) with the runner's panel. Desktop uses the [Wifedive worker](../crates/portos-agent/src/wifedive.rs) and local display grants. Keep action acknowledgments, stop, key release and provider-specific saves. |
| Text or tools only | Task provider, instructions and optionally a tool executor | Use a single turn or a retained conversation. No media dependencies. |

For example, adding Grok Voice to Echo would require linking its provider, adapting Echo audio and
playback notifications, configuring a scoped xAI credential and passing interruption tests. It would
give Echo speech. Letting it operate devices would require a separate tool grant. A headless machine
could run Skydive on a synthetic surface with an input sink limited to that surface.

### Adding another runtime

1. Implement a task provider, live session factory or both. Use a stable adapter ID with separate model
   configuration. A model version change alone should not need a new runtime.
2. Declare the supported media and tools, cancellation behavior, limits and persistence rules. Provide
   fake sessions for readiness, missing permissions, overload, stop during startup, lost connection,
   duplicate actions and cleanup. New forms of input or output may need a new optional interface.
3. Register the factory only in supported hosts. Expose the selection after host-specific integration
   tests pass. Adding an existing capability should leave the shared driver and unrelated hosts unchanged.
4. For a new hosted runtime ID, extend the source API schema, regenerate clients, add Go validation,
   job routing, access, usage and expiry rules, and teach the runner the profile. Deploy compatible
   server and image versions before advertising it through `GET /agent-defaults`. A library registration
   alone cannot make an arbitrary provider available to customers.

## Follow-up work and rollout

- GPT Live and Skydive currently share selection and the live call contract. Their media and
  transport implementations still live here. Extract a transport when another host can exercise
  it with a fake peer, including cancellation, interruption, cleanup and uncertain call placement.
- Preserve [Skydive's protocol source](../api/skydive/), action acknowledgments and key release.
  Keep the Desktop computer-use policy in the plugin engine. Verify that stopping a session
  prevents further actions and that no retry replays an earlier input.
- Keep the Git revisions in Cargo manifests aligned and regenerate lockfiles with Cargo.
  Run the [offline tests](development/TESTING.md) in both workspaces and Echo's delegation tests.
  Compare tool counts, exit reasons and usage with the previous runner before deploying.
  Promote a new image only for new sessions. Keep the old digest for rollback and reconcile any
  uncertain action separately. Never replay a live task to compare versions.
