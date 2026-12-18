# Synthetic Skydive goldens

**SYNTHETIC.** Every trace here is hand-written. None is a recording of a real call, and the ids,
times and texts are invented.

Each folder is one scenario with one recording, in the layout of the private recorded goldens:

- `manifest.json`: the scenario's checks, tagged `synthetic`;
- `recordings/<recording>/client-trace.jsonl`: the client's side of the call, one data-channel event per line.

| Scenario | What happens |
|---|---|
| `synthetic-click` | Typed text, then a move and a left click, acknowledged with results. |
| `synthetic-key-press` | A character and a named key pressed. |
| `synthetic-memory-ack` | Four memory updates, each acknowledged after its commit. |

They always run (`tests/goldens.rs`, `tests/wire_goldens.rs`, `tests/budgets.rs`), with or
without the recorded goldens. How the recorded ones are found, and what happens when they are not,
is in [TESTING.md](../../../../docs/development/TESTING.md#skydive-goldens).
