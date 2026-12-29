# Agent working rules

Rules for coding agents (Codex, Claude Code and others) working in this repository. People should read [CONTRIBUTING.md](CONTRIBUTING.md); everything there applies here too.

## Commands

```sh
cargo build --workspace                                  # required before tests: process tests run the built binaries
cargo test --workspace                                   # all L0–L2 tests
cargo test -p <crate> <name>                             # one test
cargo clippy --workspace --all-targets -- -D warnings    # must be clean
cargo fmt --all                                          # rustfmt.toml: width 140
```

A task is finished only when build, test, clippy and fmt all pass. If you could not run one, say so.

## Where things are

- **Plans (source of truth for intended behaviour):** `docs/architecture-plan.md`, `docs/computer-use-contract.md`, `docs/test-plan.md`, `docs/release-plan.md`, `docs/docs-plan.md`. If the code and a plan disagree, flag it rather than silently picking one.
- **User-facing behaviour:** `docs/guides/cli.md` (commands, exit codes, local API, MCP). Update it in the same change as the code.
- **The Skydive protocol:** `api/skydive/` (OpenAPI, AsyncAPI, WebRTC) is the source; the guide is `docs/guides/skydive-protocol.md`.
- **Test fixtures:** `crates/portos-testkit` and `crates/portos-computer-use/src/fake.rs`. See `docs/development/TESTING.md`.

## Rules

- Do not hand-edit generated files: `Cargo.lock` (change it only through cargo) and `docs/reference/cli.md` (regenerate with `PORTOS_UPDATE_DOCS=1 cargo test -p portos --test docs`). Nor `crates/skydive-protocol/src/generated/` and `docs/reference/skydive-protocol.md`: change `api/skydive/*.json` and regenerate with `PORTOS_UPDATE_PROTOCOL=1 cargo test -p skydive-protocol --test generate`. `docs/reference/config.md`, `errors.md`, `local-api.md` and `plugin-protocol.md` are hand-written, but tests fail when they miss a key, error, method or protocol field the code has. Update them in the same change.
- Keep `portos-jsonrpc` and `portos-domain` free of desktop-specific code; they are moving to the shared `portos-rs` repository.
- Every new error path returns a typed JSON-RPC error (`portos_jsonrpc::error_codes`) with `data.type` and, where useful, `data.reason`. Map it to an exit code in `crates/portos/src/exit.rs`.
- A side-effecting call that may have reached a worker must fail with `OUTCOME_UNKNOWN`, never a retry-safe error.
- Computer-use policy lives in the plugin engine (`portos-computer-use/src/lib.rs`), not in backends. A backend only reports what it sees and does what it is told.
- Tests: no fixed sleeps to wait for state, no shared paths, no leaked child processes. Use `TestHome` and a deadline loop.
- Do not add network access, telemetry or new dependencies without saying why in the change description.
- Do not push, tag or publish releases unless asked.
