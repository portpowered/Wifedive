# Formal specs

These `.tla` and `.cfg` files are reference models of a Skydive client, kept as written. Their
comments name a Python model checker and client that are not part of this repository; here the
models are checked in two ways:

- `crates/portos-skydive-core/tests/tla_walks.rs` runs seeded random walks of each model's actions
  over the Rust core and asserts the invariants after every tick.
- `crates/portos-skydive-core/tests/tlc.rs` (ignored by default) runs TLC on the models when `java`
  and `TLA2TOOLS_JAR` are available.

TLA+ modules and TLC configs:

- `SkydiveSession.tla`: session lifecycle, close suppression, input pending/accept, batch sequence.
- `SkydiveMemory.tla`: update apply/ack, revision continuity, chunk assembly.
- `SkydiveInspect.tla`: pending inspect, start correlation, success/timeout resolution.
- `SkydiveClient.tla`: combined cross-FSM reference model.
