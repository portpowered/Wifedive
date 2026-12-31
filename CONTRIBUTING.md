# Contributing to PortOS Desktop

## Set up

You need Rust from [rustup](https://rustup.rs). `rust-toolchain.toml` pins the toolchain (1.100) with clippy and rustfmt, and rustup installs it on first use. The Python plugin tests also need Python 3.9 or newer on `PATH` (`python3`, or `python` on Windows); the SDK itself uses only the standard library. The platform packaging tools arrive with their milestones.

- **Windows:** the MSVC build tools (the "Desktop development with C++" workload).
- **macOS:** the Xcode command-line tools (`xcode-select --install`).
- **Linux:** a C toolchain (`build-essential` or the equivalent).

```sh
cargo build --workspace
cargo test --workspace
```

## Repository layout

| Crate | Role |
|---|---|
| `portos` | The single binary: CLI, daemon, app-server, local MCP |
| `portos-runtime` | Runtime: reconcile, routes, dispatch, origin policy, local API, IPC, config watcher |
| `portos-config` | Home layout, `portos.toml` and instance loading, validation, reconcile planning |
| `portos-plugin-host` | Spawning and supervising plugin workers |
| `portos-plugin-sdk` | Rust SDK for writing a plugin worker |
| `portos-jsonrpc` | Newline-delimited JSON-RPC peer used by every stdio and IPC link |
| `portos-domain` | Shared types: names, routes, messages, the plugin protocol |
| `portos-desktop-contract` | Types the call engine and each OS's desktop package share: keys and input timing. No OS code, no policy |
| `portos-local-mcp` | MCP server mapping tools onto the local API |
| [`portos-voice`](docs/how-it-works/voice-providers.md) | Realtime voice sessions shared by the desktop droid and the headless runner |
| `portos-computer-use` | The bundled computer-use plugin (policy engine, backends, worker) |
| `portos-testkit` | Test fixtures; never shipped |

| Directory | Role |
|---|---|
| `sdk/python/` | Python SDK (`portos_sdk`) for plugin workers, with its protocol tests |
| `tests/fixtures/plugins/` | Plugin fixtures used by tests (the Python mock light); never published |

`portos-jsonrpc`, `portos-domain` and the protocol types are planned to move to the shared `portos-rs` repository (see the architecture plan). Keep them free of desktop-specific code.

Plans and design documents are in [`docs/`](docs/). User guides are in [`docs/guides/`](docs/guides/).

## Before you open a pull request

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
python -m unittest discover -s sdk/python/tests
cargo build --workspace
cargo test --workspace
```

CI runs the same checks on Linux, Windows and macOS. See [TESTING.md](docs/development/TESTING.md) for test levels, fixtures and how to write tests.

## Rules

- **Docs change with code.** A change to a command, flag, exit code, config key, protocol method or error code updates [the CLI guide](docs/guides/cli.md) or the relevant plan in the same pull request. A user-visible change also adds a line under `## [Unreleased]` in [CHANGELOG.md](CHANGELOG.md); changes to permissions, network behaviour, stored data or cloud sharing go under **Security and privacy**.
- **Behaviour changes come with tests** at the lowest level that proves them.
- **No `unsafe`** (the workspace forbids it). The exceptions are two Windows-only crates of Win32 calls: `crates/portos-ipc-security` (the named pipes' access list and peer) and `crates/portos-windows-desktop` (windows, capture and input for computer use). Each `unsafe` block there makes one call or pointer access and says why it is sound (`clippy::undocumented_unsafe_blocks`, `clippy::multiple_unsafe_ops_per_block`). No `unwrap`/`expect` outside tests, and no new clippy allows without a reason in a comment.
- **Errors are typed.** Return the JSON-RPC error codes and `data.type` / `data.reason` values documented in the guide; never ask callers to parse message text.
- **Keep local use offline.** Outside a Port OS Cloud link, explicit Grok sign-in, credential and model verification, voice calls and delegated tasks connect directly to xAI. See [Grok Voice](docs/guides/agent-avatar.md#grok-voice) for the data sent. The other exception is anonymous install and usage statistics (GA4), which are on by default and can be turned off in setup, in Settings, with `portos wifedive analytics` or with `DO_NOT_TRACK`. They never carry screen, audio, text, tokens or account ids. Local use must keep working offline.
- **Commits:** one logical change each, with an imperative subject line ("Add …", "Fix …").
