# PortOS Desktop — documentation plan

**Status:** Proposed · 2 December 2026
**Companions:** [Architecture](architecture-plan.md) · [Release plan](release-plan.md) · [Test plan](test-plan.md) (§5.4 docs validation, §8a docs-driven installation)

Documentation ships with the product and is tested like it. A release is not done until its docs are merged, versioned and verified by the docs checks and the docs-driven install tests.

## 1. Audiences and where their docs live

| Audience | Needs | Home |
|---|---|---|
| Desktop customers | Install, permissions, connect, use with AI assistants, stop/uninstall, privacy | Port OS website docs (monolith `frontend/website/site/content/docs/guides/devices/`, alongside the existing `android-tv.mdx`), linked from the app |
| Headless / CLI customers | Install the archive or package, run as daemon or service, pair Hue, control devices from the shell, local MCP with Codex/Claude Code | Website docs + `portos --help` + generated CLI reference |
| AI agents using Port OS | How to find and operate a computer endpoint safely: observe before acting, stale observations, BASE64 images | Agent skills in the monolith (`plugins/portos/skills/`, e.g. a new `computer-use` skill) and generated capability docs from `api/ci` via the reference-data pipeline (`bun run reference:generate`) |
| Integration developers | Plugin protocol, manifest, Python SDK, testing a plugin | This repo's `docs/` + generated protocol/SDK reference. Published when the SDK goes public. |
| Contributors | Build, architecture, ADRs, testing, releasing | This repo: `README.md`, `CONTRIBUTING.md`, `AGENTS.md`/`CLAUDE.md`, `docs/` |
| Support / operators | Diagnostics, log locations, known issues, rollback | `docs/operations/` runbooks + `portos doctor` output |

## 2. Repository documentation layout

```text
README.md                      # what it is, install links, 60-second quickstart (GUI and CLI), components, links
CONTRIBUTING.md                # dev setup per OS, build, coding standards, PR rules (docs-with-code rule)
AGENTS.md / CLAUDE.md          # agent working rules: commands, test levels, generated files not to hand-edit
SECURITY.md                    # disclosure process, supported versions
CHANGELOG.md                   # keep-a-changelog, per release; release notes are drafted from it (format checked by docs.rs)
docs/
  architecture-plan.md  computer-use-contract.md  test-plan.md  release-plan.md  docs-plan.md
  adr/                         # one decision per file (e.g. device-code enrollment, generic device routes,
                               #   single `portos` binary, portos-rs shared crates)
  how-it-works/                # explainers with diagrams:
    overview.md                #   processes, run modes, what talks to what
    cloud-connection.md        #   device-code link, gateway socket, replies, reconnect
    computer-use.md            #   consent, sessions, observe/act, stale-observation rules, privacy
    plugins.md                 #   plugin lifecycle, stdio JSON-RPC, instances, environments
    configuration.md           #   files, reconcile, last-known-good
  guides/                      # task-oriented, mirrored to the website for customer-facing ones
    install-windows.md  install-macos.md  install-linux.md  install-cli-archive.md
    connect-to-port-os.md  computer-use-permissions.md  use-with-ai-assistants.md
    wifedive-quickstart.md     #   standalone CLI, camera controls, sessions and Notes
    quick-start.md             #   install, link with a device code, share a device
    getting-started.md         #   daemon, CLI and plugins in one path
    run-as-daemon.md  embed-app-server.md  local-mcp-codex-claude.md
    add-an-integration.md      #   adding a new device integration to the runtime
    philips-hue.md (R2)  troubleshooting.md  uninstall-and-data.md  upgrade.md
  reference/                   # drift-checked in CI against the code
    cli.md                     #   generated from clap command definitions; never hand-edited
    config.md                  #   hand-written: portos.toml, instances.d, policies.d, layout.toml and the plugin manifest
    local-api.md               #   hand-written: embedded app-server / IPC methods
    plugin-protocol.md         #   hand-written: plugin protocol v1
    errors.md                  #   hand-written: unified error codes and meanings
  development/
    TESTING.md                 # how to run L0–L7, fixtures, scenario DSL, adding a test, flaky-test policy
    RELEASING.md               # release runbook (implements release-plan.md checklist)
    plugin-authoring.md        # native and Python plugin walkthrough with the mock-light fixture
    shared-crates.md           # working with portos-rs (local path override, bumping pins)
    skydive-platform-tests.md  # Skydive functional matrix F01-F13 (also skydive-resource-tests, skydive-azure-tests,
                               #   skydive-macos-reference, skydive-linux-sessions)
  operations/
    diagnostics.md             # portos doctor, log locations per OS, diagnostic export
    known-issues.md            # per release
    rollback.md                # operator steps; links release-plan §8
```

The plan files live under `docs/` (moved from the repository root), which the README links point to.

## 3. Document inventory by release

| Doc | R1 | R2 | Notes |
|---|---|---|---|
| README quickstart (GUI + CLI) | ✓ | update | Product README replaces the "proposed" banner at R1 GA |
| Install guides: Windows, macOS | ✓ | | Include OS permission screenshots captured by the GUI test run |
| Install guide: CLI archive (per-user, no admin) | ✓ (preview) | GA | |
| Install guide: Linux `.deb` / APT, Raspberry Pi | | ✓ | |
| Connect to Port OS (device-code link, unlink) | ✓ | | Explains what the code and website approval mean |
| Computer use: permissions, consent, stop, lock behaviour, privacy (what is captured, retention) | ✓ | | Must match the computer-use contract exactly |
| Use with AI assistants via Port OS MCP (ChatGPT, Claude) | ✓ | | Website guide + agent skill |
| Run modes: daemon, service install, embedded app-server, one-shot | ✓ | update | `embed-app-server.md` includes a minimal host example |
| Local MCP with Codex / Claude Code | preview | ✓ | Computer use excluded by default; how to opt in |
| Philips Hue: pair, control, multiple bridges, offline | | ✓ | |
| Troubleshooting + `portos doctor` | ✓ | update | Every typed error a user can see links to an entry |
| Uninstall and data removal (keep vs purge, unlink) | ✓ | | |
| Upgrade notes | ✓ | ✓ | Per release, especially R1 → R2 |
| Generated references (CLI, config, local API, protocol, manifest, errors) | ✓ | update | |
| How-it-works explainers | ✓ | update | |
| TESTING.md, RELEASING.md, CONTRIBUTING.md, SECURITY.md | ✓ | update | TESTING.md lands with M1 |
| Plugin authoring + Python SDK reference | internal | public when SDK is public | |
| ADRs for every decision in the plan-validation list | ✓ | | Written as decisions are ratified in M0 |
| Monolith: capability docs for `computer-use`, agent skill, website device guide | ✓ | | Shipped with the backend prerequisite changes |

*Checked at release (test plan DOC08):* the inventory for the train is `docs` in [`scripts/release-gates.json`](../scripts/release-gates.json). The release's evidence manifest fails when a document in it is missing and not listed as not written yet, with its reason. A test keeps the list in step with this plan.

## 4. Docs-as-code rules

1. **Same change.** A behaviour change and its docs change land in the same PR. Reviewers block PRs that change CLI flags, config, permissions, error codes or user-visible flows without docs.
2. **Generated references are never hand-edited.** `make docs` regenerates them, and CI fails on drift. This follows the monolith's generated-docs practice. *Implemented differently:* only the CLI reference is generated (`PORTOS_UPDATE_DOCS=1 cargo test -p portos --test docs`). The others are written by hand, because there are no JSON Schemas to generate them from, and `crates/portos/tests/docs.rs` and `crates/portos-config/tests/reference_docs.rs` fail when the code has a method, field, key or error the page lacks, or the page names one the code does not have.
3. **Every command in a guide is executable.** Shell blocks tagged `test` in guides run in CI against a temporary home with fixture plugins and a mock gateway (test plan DOC03). Install guides run literally in the installation VMs (test plan §8a). *Implemented for development builds:* `sh test` and `toml file=<path>` blocks run as one walkthrough per guide from an empty home, and `# -> text` asserts output. See [TESTING.md](development/TESTING.md#testable-docs). The CLI quickstart is tagged. There is no mock gateway yet, because cloud commands are M3.
4. **Every config example validates** against the shipped JSON Schema (DOC04). *Implemented:* every TOML example in the user docs passes `portos config validate` (config model, manifest model and the plugin's schema), and JSON examples must parse.
5. **Links and style are checked.** Link checking uses `lychee`, as Echo does. Markdown lint uses the monolith's markdown linter conventions.
6. **Screenshots are produced by the GUI test suite** for the release candidate, not captured by hand, so they match the shipped UI.
7. **Versioning.** Docs are versioned per release (website shows latest stable, with an archive for the previous minor). Beta-only features carry a visible "beta" label.
8. **Typed errors link to a troubleshooting entry.** Every user-facing typed error includes a stable docs anchor, checked by DOC06. *Implemented:* [`reference/errors.md`](reference/errors.md) has an entry per `data.type` and per `data.reason` from the computer-use engine and the plugins in this repository. A test fails when the code gains one without an entry, and relative links, including `#anchors`, must resolve. Error messages do not carry the anchor yet; that waits for the website's docs URL.

## 5. Ownership and review

- Each milestone in the architecture plan names its docs deliverables. The docs owner reviews customer-facing guides.
- Engineering owns the explainers, references and development docs.
- Monolith owners review the capability docs and agent skills that land in the monolith.
- The release checklist ([release plan](release-plan.md) §5) has a docs-ready gate.
