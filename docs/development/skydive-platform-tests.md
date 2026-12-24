# Skydive platform functional tests

The functional matrix the [platform plan](../skydive-platform-plan.md) refers to as F01–F13. The plan
defines F01 and F07 in words; the rest are **proposed** here, chosen to fit the plan's tables (P1 asks for
F01–F05 and F11, P2 for F06–F09, P4 for F10, F12 and F13). Resource criteria are in
[skydive-resource-tests.md](skydive-resource-tests.md), cloud trials in
[skydive-azure-tests.md](skydive-azure-tests.md).

Baseline commands for every change: `cargo build --workspace`, then `cargo test --workspace`,
`cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --all -- --check`.

| ID | Proves | How it runs | Status |
| --- | --- | --- | --- |
| F01 | The default customer build (SDK and robot graphs) contains no desktop package | [`dependency_rule.rs`](../../crates/skydive/tests/dependency_rule.rs), `cargo test -p wifedive --test dependency_rule` | Runs; it flags all ten current graphs, so it fails until P1 removes the exceptions |
| F02 (proposed) | The portable keys and input timing types compile and behave the same on every OS | Unit tests of `portos-desktop-contract`, in the per-OS CI jobs | Not yet recorded; the package has its key tests (PR 99) |
| F03 (proposed) | The session library builds and runs with fake surface, input and audio on every target | `cargo test` for the session package on macOS, Linux and Windows jobs | Partly; the engine is its own package, `portos-skydive-session`, whose tests run in the Windows and Linux jobs (macOS excludes them with the other Wifedive crates) |
| F04 (proposed) | Windows behaviour is unchanged after the split | Existing Windows suite plus the hand tests ([hand tests](../skydive-hand-tests.md)) | Passing today; re-run per P1 step |
| F05 (proposed) | The recorded protocol profile is unchanged | Replay of the catalogue fixtures ([test matrix](../skydive-test-matrix.md)) | Passing today; re-run per P1 step |
| F06 (proposed) | The operator path works with no desktop permission: `--view`, `join`, owner audio, every way to stop | Loopback [panel](../../crates/skydive-roborock/tests/panel_call.rs) and [relay](../../crates/skydive-roborock/tests/relay.rs) tests; native Mac view by hand | Loopback passing; native Mac and real relay with a Mac operator not yet |
| F07 | The CLI depends on the installed worker plugin at run time only, with no Skydive library dependency | Dependency check on the `portos` package; process test with an installed fake worker | Not yet |
| F08 (proposed) | One CLI and worker pair per OS and CPU builds and packages | Build and package matrix in CI; [`scripts/package.py`](../../scripts/package.py) | Partial: macOS and Ubuntu build the workspace; per-role packages not yet |
| F09 (proposed) | The headless robot image starts with no display, microphone, GPU or home directory and runs the simulator | Docker smokes in [the platform plan](../skydive-platform-plan.md#1-prove-the-worker-locally) | Passing by hand on Linux ARM64 and the Azure VM; the Docker CI job builds only |
| F10 (proposed) | Capture-only per OS: the chosen display only, with permission removal, unplug and overlay exclusion handled | Per-OS fixture test plus `wifedive run --desktop --no-agent` | Linux X11: capture and `--no-agent` pass against a private Xvfb (`portos-linux-desktop`, `skydive-cli` tests); one display grant, but unplug and overlay exclusion are not tested yet. macOS not yet |
| F11 (proposed) | A desktop-less worker never links a desktop package and starts without a graphical session | Dependency check plus `--network none` container start | Container start passing; dependency part is F01 |
| F12 (proposed) | Guarded input: grant, physical interruption, held-input release, and revocation end access | Fixture app per OS, disposable target | Windows covered. Linux X11 passes on Xvfb (`skydive-linux` tests, D2): grant and own-window refusal, the person's key (a non-XTEST device) lets go of held input and refuses steps until 1.5 s of quiet, revocation lets go and ends access. A real keyboard and mouse are not tried yet (needs hardware). macOS not yet |
| F13 (proposed) | The Linux session resolver binds to the interactive login and refuses a service without one | Local Ubuntu VMs, per [Linux sessions](skydive-linux-sessions.md) | Resolver rules pass in unit tests (`portos-linux-desktop` `session.rs`), and on the Azure VM over SSH it refuses with `NO_INTERACTIVE_SESSION`. Binding to a real graphical login is not tried yet (needs a desktop VM) |

Evidence for each pass records the commit, OS, CPU, compositor and whether the run was native or
translated. Keep existing failures (the continuation-test timeout) as separate records.
