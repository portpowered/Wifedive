# PortOS Desktop — release and distribution plan

**Status:** Proposed · 2 December 2026
**Companions:** [Architecture](architecture-plan.md) · [Test plan](test-plan.md) (§8 installation, §9 release engineering) · [Docs plan](docs-plan.md) · [Computer-use contract](computer-use-contract.md)

This plan covers what we release, in which order, through which channels, and what must be true before each release. Mechanics such as signing, the evidence manifest and promotion of exact artifacts are specified in the [test plan](test-plan.md) §9 and are not repeated here.

## 1. What is released

| Component | Versioned as | Shipped in | Notes |
|---|---|---|---|
| `wifedive` CLI | Product semver | Archives and installers | Includes `WIFEDIVE.md` and, on macOS, the sibling `portos-mac-backend`. |
| `portos` binary (runtime, CLI, embedded app-server, local MCP) | Product semver `v0.x.y` | Every distribution | One binary per target. Run modes in [architecture §11a](architecture-plan.md). |
| Desktop app (Tauri UI + user-session helper) | Same product version | MSI / PKG | Requires the matching `portos` binary. Never shipped separately. |
| Bundled native plugins (`computer-use`; `rtc-receiver` and `agent` on Windows and macOS) | Plugin semver | Inside product packages | Upgraded with the product. Signed manifest (architecture §7). |
| Catalog plugins (`philips-hue`, later others) | Plugin semver, independent | Signed plugin catalog | Can be released without a product release if compatible with the product's plugin protocol range. |
| Managed Python runtime builds | Runtime build id | Signed catalog (downloaded on first need) | Release 2 onwards. |
| Plugin protocol | Integer (`1`) | Declared by host and manifests | Host supports N and N-1 once N=2 exists. |
| Shared Rust crates (`portos-rs`: types, auth, device, jsonrpc) | Crate semver | Git tags (registry later) | Consumed by Echo and Desktop at pinned revisions. Breaking changes need a migration in both consumers. |
| Python SDK (`portos-sdk`) | SDK semver | Wheel inside catalog plugins; public index when the SDK goes public | Locked per plugin. |
| Port OS backend changes | Monolith deploys | Port OS cloud | Always released **before** the Desktop release that needs them (§4). |

## 2. Release trains

### Release 1 — Computer Use + Connect

- **GUI targets:** Windows x64 (MSI) and macOS arm64 (PKG). Others are advertised only after their gates pass.
- **CLI:** the `portos` binary ships inside both installers. Standalone CLI archives for Windows x64, macOS arm64 and Linux amd64/arm64 are published on the **beta** channel only, labelled preview. Linux has nothing useful to control headless until Release 2.
- **Prerequisite backend changes:**
  - the desktop OAuth client
  - generic device-declared routes
  - device → cloud WebSocket messages with acks
  - the `computer-use` capability interface
  - MCP image handling for `observe`
- **Docs:** see the [docs plan](docs-plan.md) Release 1 set.

### Release 2 — Philips Hue + headless CLI GA

- **Hue:** `philips-hue` catalog plugin and managed Python runtime.
- **Standalone CLI:** archives go GA on all targets whose install tests pass, including Linux arm64 (Raspberry Pi class hardware).
- **Package managers:** winget, Homebrew tap and a signed APT repository, each once its install test passes.
- **AI tools:** `portos mcp` local MCP documented for Codex and Claude Code.
- **Upgrades:** Release 1 → Release 2 upgrade path for both installer and archive users.

### Later trains (not committed)

- Additional catalog plugins (system telemetry, Sonos, MQTT).
- A public plugin SDK.
- An optional container image for Linux home servers. Distribution only: the runtime never requires Docker.

## 3. Channels and updates

| Channel | Audience | Source | Cadence | Update behaviour |
|---|---|---|---|---|
| `dev` | Engineering | Every green `main` build (unsigned or test-signed, isolated test trust) | Continuous | Manual install in test VMs only. Never on customer machines. |
| `beta` | Opt-in customers, internal dogfood | Release candidates | Per RC | Desktop app prompts. CLI: `portos update check` reports. Package managers use a pre-release track where supported. |
| `stable` | Everyone | Promoted beta digests (no rebuild) | Per release | Desktop app prompts and installs the signed update. Package managers update normally. Archive users run `portos update` (verifies signature, swaps the binary atomically, restarts the service if one is registered). |

- **Updates never grant permissions.** Computer-use consent, cloud sharing and local MCP opt-ins carry over unchanged (test plan I08, R05).
- **Plugins update separately.** Catalog plugins update through signed catalog metadata (TUF or equivalent), independently of the product, and only within the host's supported plugin-protocol range.
- **Downgrades** are allowed only to a signed, still-supported version, through the documented rollback path (test plan §9).
- **Archive updates (implemented).** `portos update --from <dir>` verifies `release.json` (product, version, `expires`, and each platform's archive name and SHA-256, written by `scripts/release.py metadata`) against its Ed25519 signature `release.json.sig` and the keys built into the binary at compile time (`PORTOS_RELEASE_PUBLIC_KEYS`). It refuses expired metadata and older versions, checks the archive hash, unpacks it beside the binary with the system `tar` (bsdtar reads `.zip` on Windows), and swaps the binary (renaming the running one on Windows, using an atomic rename elsewhere). The swap includes `wifedive`, `WIFEDIVE.md`, `plugins/`, the tray on Windows and macOS when present, `portos-mac-backend` on macOS and `portosw.exe` on Windows. The updater restores the originals if any replacement fails. It keeps each previous copy as `<name>.old` and restarts a registered per-user service. Development builds have no release key and trust only `PORTOS_UPDATE_TEST_PUBLIC_KEY`, the `dev` channel's isolated test trust. `portos update --url <url>` (or `[update] url`) takes the same files from a release channel over HTTPS (plain HTTP only on loopback, redirects held to the same rule, size caps per file): it verifies the signed metadata before downloading the archive beside the binary, checks the archive's signed hash, and removes the download afterwards. `portos update check` downloads and verifies only the metadata and reports whether it is newer. An older release on the channel is reported but never installed. `portos update --rollback` restores the previous binary and its saved companions, keeps the newer copies as `.old` and restarts the service. Not done: the release key and signing step, the hosted `beta` and `stable` channels and their URLs (none is built in, so `[update] url` has no default), signed rollback metadata, and reinstalling an updated bundled plugin into the home, which stays a manual `portos plugin install --from` so an update never grants a plugin new permissions (test plan §9).
- **Support window:** the current stable release and the previous minor release. Older versions are told to upgrade by `portos doctor` and the app.

## 3a. Skydive bundles and image

Skydive (the model drives a robot or a desktop) ships apart from the `portos` archives, one bundle per OS and CPU: the generic `skydive` CLI and the robot CLI `skydive-roborock` together, built on a runner of that OS and CPU (`release.yml`, job `skydive-bundles`; `scripts/skydive_bundle.py`).

| Target | Bundle |
|---|---|
| `x86_64-unknown-linux-gnu` | `skydive-<version>-x86_64-unknown-linux-gnu.tar.gz` |
| `aarch64-unknown-linux-gnu` | `skydive-<version>-aarch64-unknown-linux-gnu.tar.gz` |
| `aarch64-apple-darwin` | `skydive-<version>-aarch64-apple-darwin.tar.gz` |
| `x86_64-pc-windows-msvc` | `skydive-<version>-x86_64-pc-windows-msvc.zip` |

Each bundle holds the two executables and both licences, with a `.sha256` file beside it. There is no Intel Mac and no Windows ARM64 bundle. The bundles are attached to the draft release but are not in `SHA256SUMS`, the provenance or the evidence manifest, and they are unsigned (Windows and macOS signing covers the `portos` files only). A pull request that touches the workflow builds them as a dry run.

The headless robot image (`docker/skydive-roborock/Dockerfile`, distroless, under 150 MB on disk, checked by `ci.yml`'s docker job) is built for `linux/amd64` and `linux/arm64` for a pushed tag only (job `skydive-image`). Each CPU builds natively, since an emulated arm64 Rust build takes hours, and exports an OCI archive as a workflow artifact. Nothing is pushed to a registry; joining the two into one multi-platform index is the publisher's step.

## 4. Ordering with the Port OS backend

Desktop depends on monolith changes (see the plan validation). Each release follows this order:

1. **Ship backend changes first, compatible.** Every backend change ships behind compatibility rules: new capability interfaces and device-protocol features are additive, existing Echo, Android TV, CLI and MCP clients are unaffected, and device features are negotiated at connect.
2. **Deploy to staging.** Run the staging contract and E2E suites (test plan L5) against the RC.
3. **Deploy to production.** Confirm the production prerequisites (§5 checklist) before the Desktop beta goes out.
4. **Promote Desktop.** Desktop beta, then stable.
5. **Backend rollback must not strand Desktop.** Desktop handles a missing feature with a typed "cloud feature unavailable" state and keeps local control working.

## 5. Release checklist (per release)

Tracked as an issue template in the repo (`.github/ISSUE_TEMPLATE/release.md`), owned by the release owner for that train.

- [ ] **Scope frozen.** Release notes drafted, and the supported-platform and capability matrix updated.
- [ ] **Backend prerequisites in production** (§4). Desktop OAuth client present, capability schema digests match the pinned fixture pack.
- [ ] **Single tagged build.** RC built once per target, signed and notarized, with SBOM, provenance and checksums (test plan §9).
- [ ] **Required gates pass on the exact artifacts.** Test plan §10: Core, Cloud, Desktop, Install, Run modes, Docs, Release, plus Hue/Python for Release 2.
- [ ] **Docs ready.** Docs for the release merged and versioned. Docs-driven install tests pass (test plan §8a).
- [ ] **Beta soak complete.** Defined soak period on beta with crash, setup-failure, gateway-error and unauthorized-action rates within thresholds (numbers set after Release 1 baseline).
- [ ] **Human approval.** Recorded in the evidence manifest.
- [ ] **Promotion.** Stable promotion of the same digests, published as a full release marked latest (never a pre-release), with the fixed-name `portos-windows-x64.msi` beside the versioned MSI so the website's `releases/latest/download/portos-windows-x64.msi` link serves it with no website change; package-manager manifests updated.
- [ ] **Post-release smoke.** Fresh public install on clean VMs following the published guide (test plan R07). Evidence manifest archived.
- [ ] **Announcement.** Changelog and announcement published. Support runbook updated for new failure modes.

## 6. Artifacts per release

| Artifact | Release 1 | Release 2 |
|---|---|---|
| Windows x64 MSI (app + service + `portos` on PATH; `packaging/windows/portos.wxs`, CLI only so far; see below) | stable | stable |
| macOS arm64 PKG (app + LaunchDaemon/Agent + `portos`; built by `scripts/package_pkg.py`, CLI and LaunchDaemon so far; see below) | stable | stable |
| `portos` archives: windows-x64 `.zip`, macos-arm64 `.tar.gz`, linux-amd64/arm64 `.tar.gz` (built by `scripts/package.py`, unsigned so far; see below) | beta (preview) | stable for passing targets |
| Linux `.deb` (built by `scripts/package_deb.py`, unsigned; see below) + signed APT repo | — | stable for passing targets |
| winget / Homebrew manifests (written by `scripts/package_managers.py`; see below) | — | stable once install tests pass |
| Signed plugin catalog (`computer-use` metadata; `philips-hue`, runtime builds in Release 2) | yes | yes |
| `SHA256SUMS`, signatures, SBOM, provenance, evidence manifest | yes | yes |
| Release notes, upgrade notes, versioned docs snapshot | yes | yes |

**Archive layout (implemented, unsigned).** `scripts/package.py` builds `portos-<version>-<platform>.{zip,tar.gz}` from a cargo build on the target system. It contains one top-level directory holding:

- `portos`, and on Windows `portosw.exe`, which the logon task from `portos service install` runs the daemon through without a console window;
- `wifedive` (`wifedive.exe` on Windows), `WIFEDIVE.md` and, on macOS, the sibling `portos-mac-backend` helper
- the tray launcher `portos-tray` on macOS or `portos-tray.exe` on Windows
- `plugins/computer-use/` (manifest, schema, `bin/portos-computer-use-worker` and the same helper beside it on macOS), for `portos plugin install --from`;
- on Windows and macOS, `plugins/rtc-receiver/` (manifest, schema and `bin/portos-rtc-receiver-worker[.exe]`), laid out the same way. Both decode its H.264 video with the decoder the system ships (Media Foundation, VideoToolbox). Linux leaves it out for now: there it decodes with an OpenH264 built from source, which Cisco's H.264 patent licence (it covers only Cisco's own binaries) does not cover, and it has no audio yet;
- on Windows and macOS, `plugins/agent/` (manifest, schema, `bin/portos-agent-worker[.exe]` and `bin/portos-avatar[.exe]`), which `portos agent setup` installs. The avatar window (a native webview: WebView2, WKWebView) sits beside the worker, which starts it from its own directory; a plugin install copies the whole folder, so it stays there. The worker serves the avatar's page from assets built into it. The droid's Codex ships beside them: OpenAI's release binaries `bin/codex[.exe]` and `bin/codex-code-mode-host[.exe]`, with Codex's `LICENSE` and `NOTICE` in `licenses/codex/`. `codex.release` pins the GitHub release tag, its commit and the SHA-256 of every asset and notice; `scripts/codex_release.py` downloads them at packaging time (the only network access packaging has), refuses a digest that differs, and caches them in `target/codex/`. `scripts/lint_codex_pin.py` (the CI lint job) checks the pin and that no other file names a Codex version; `python scripts/codex_bump.py check|write` compares it with, or moves it to, the newest stable release GitHub publishes. Codex adds about 155 MB (Windows), 133 MB (macOS arm64) and 144 MB (macOS x64) to the download, and 447, 340 and 361 MB unpacked. The droid uses this Codex ahead of any on `PATH`, so it runs the version it was tested with; `codex_path` still overrides it (the patched Codex `voice = "realtime"` needs). Linux leaves it out: the avatar is a stub that exits 2 there and the wake word has no microphone backend, so the plugin could not do anything yet. `bundled_plugins` in `scripts/package.py` is the one list of which plugins each platform ships, and of each plugin's binaries; the macOS package and the Windows installer take their plugins from it too;
- on Windows, `plugins/wifedive/` (manifest, schema and `bin/portos-skydive-worker.exe`), provisioned by the tray at startup;
- `README.md` and any `LICENSE*` file.

It also adds the archive's line to `SHA256SUMS`, and `--verify <dir>` checks a release directory against it: every listed file present and matching, every archive listed. Entries are sorted and stamped with `SOURCE_DATE_EPOCH`, so rebuilding the same binaries gives the same bytes. `tests/python/test_package.py` checks the layout, the checksum and reproducibility, then installs from the extracted archive and controls the plugin on each CI OS. **Release workflow (implemented, unsigned; v0.2.0, v0.3.0 and v0.4.0 were released with it).** A pushed `v*` tag runs `.github/workflows/release.yml`: `scripts/release.py check-tag` checks the tag against the workspace version and requires a `CHANGELOG.md` section with a `Security and privacy` part (§7); each target's Rust and Python test gates are its `ci.yml` test job for the tagged commit (`main`'s run, which runs the same commands; `release.py ci-tests` waits for it and records the run and job URLs as the gate's evidence, and no run or a failed one fails the gate), and each target builds and packages the archive, recording each result (`pass`, `fail` or `skip`) instead of stopping; `release.py collect` merges the archives and their `SHA256SUMS`; `release.py manifest` writes `evidence.json` (commit, archive digests, gate results per target with their evidence, and the features not shipped yet, from `scripts/release-gates.json`) and fails on any skipped, failed or missing required gate (test plan R08); and the workflow creates a **draft** pre-release with the changelog section as notes. A person publishes the draft after the checklist in `.github/ISSUE_TEMPLATE/release.md`, so promotion is of the same bytes (R02). Each target also writes its SBOM (below), and the manifest fails a target without one. `release.py provenance` writes `provenance.intoto.json`, an in-toto Statement with a SLSA v1 provenance predicate: its subjects are every file in `SHA256SUMS`, built from the tagged commit by this workflow on a GitHub-hosted runner, with the run as the invocation. The manifest fails when it is missing, names other files or another commit, and records its digest. It is unsigned until release signing exists. Still to do: signing the SBOM, the provenance and `release.json`, the desktop helper once it is native, and stable promotion to package managers.

**Signing (implemented; off until its credentials exist).** For a pushed tag only, the release workflow's `sign-windows` and `sign-macos` jobs run in the GitHub environment `release-signing`, which required reviewers approve, and never on a developer machine or a pull-request runner (a pull request's dry run skips them before they reach the environment). Each signs only when the environment has its secrets, checked as a step output; without them it does nothing and the release is built unsigned, as before. Windows signs with Azure Trusted Signing (now Artifact Signing) through Azure's `artifact-signing-action`, pinned to a commit: every shipped `.exe` (`scripts/signing.py binaries`) before the archive and the MSI are packed again from them, then the MSI, which the MSI install test then installs. macOS imports the Developer ID Application and Installer certificates into a temporary keychain (always deleted), signs every shipped executable with the hardened runtime and a secure timestamp (the agent worker and the avatar with the microphone and camera entitlements in `packaging/macos/entitlements`), packs the archive and the PKG again, signs the PKG with `productsign`, notarizes both with `notarytool` and an App Store Connect API key (the archive as a zip of its files) and staples the PKG. `scripts/signing.py verify` then checks what the OS sees (Get-AuthenticodeSignature; codesign, spctl, pkgutil `--check-signature`, `stapler validate` and notarytool's answer) and writes a record bound to each file's SHA-256. The draft job uses the signed files in place of the unsigned ones, and `release.py manifest` marks each artifact `signed`, `notarized` and `stapled` with its `verification`, from `signing` in `scripts/release-gates.json`: `notShipped.signing` lists what is still unsigned and is dropped when nothing is, and `release.prerelease` is `false`, so the draft is a full release, only when every Windows and macOS archive and installer is signed (and on macOS notarized, the PKG stapled) and the version is not a pre-release version. Signing that was set up but failed fails the release. The setup steps are in [RELEASING.md](development/RELEASING.md#4-sign).

**Debian package (implemented, unsigned, not yet published).** `scripts/package_deb.py` builds `portos_<version>_<arch>.deb` (amd64, arm64) from a Linux cargo build with the standard library only, and adds its `SHA256SUMS` line. It installs `/usr/bin/portos`, `/usr/bin/wifedive`, the computer-use plugin under `/usr/lib/portos/plugins/`, and `portos.service`, which runs the daemon as the `portos` system user on `/var/lib/portos`. The maintainer scripts in `packaging/debian` create that user and home, run `portos init`, and start the service; `remove` keeps the home and `purge` deletes it. A pre-release `1.2.3-rc.1` becomes Debian version `1.2.3~rc.1`, so it sorts before `1.2.3`. It needs `--maintainer "Name <address>"` (or `PORTOS_DEB_MAINTAINER`); no address is assumed. The release workflow builds it on Linux only when the `PORTOS_DEB_MAINTAINER` repository variable is set. The evidence manifest records it with `"kind": "deb"`, it does not stand in for the target's archive, and `release.json` leaves it out, since APT updates a package install. `tests/python/test_package_deb.py` reads the package back (member order, control fields, `md5sums`, modes and owners, the unit) and checks reproducibility, with `dpkg-deb` where installed. Configuration goes in `/etc/portos`, state in `/var/lib/portos` and the cache in `/var/cache/portos` (architecture plan §6): the postinst writes the home's `layout.toml`, which names the other two, so `--home /var/lib/portos` finds all three. A home that already has `config/` keeps its single-directory layout. Still to do: the signed APT repository and the install tests I17 and I18 on a clean VM.

**macOS package (implemented, unsigned; built by the release workflow since v0.2.0).** `scripts/package_pkg.py` stages the payload and the scripts in `packaging/macos` with the standard library and runs `pkgbuild` (macOS only) to write `portos-<version>-macos-<arch>.pkg`, adding its `SHA256SUMS` line; `--stage-only` stops after staging on any host. It installs `portos`, `wifedive` and `portos-mac-backend` in `/usr/local/bin`, the bundled plugins (computer-use, the RTC receiver, and the agent with its avatar; the archive's macOS list) under `/usr/local/lib/portos/plugins/`, and the LaunchDaemon `com.portoperatingsystem.portos.daemon`, which runs the daemon at boot as the hidden `_portos` user on `/Library/Application Support/PortOS` (the architecture plan §5 system home), restarting it on failure and logging to `/Library/Logs/PortOS`. `postinstall` creates that user and group (the highest free id below 500), the home and the log directory, runs `portos init`, and bootstraps the daemon; `preinstall` stops a running one first. A package has no uninstaller, so it installs `/usr/local/lib/portos/uninstall.sh`, which keeps the home unless `--purge`. The release workflow builds it on the macOS runner. `tests/python/test_package_pkg.py` checks the layout and modes, that the plist, scripts and uninstaller agree on label, home, user and paths, `sh -n` and shellcheck where installed, and builds it with `pkgbuild` on macOS. **Differs from the architecture plan §11**, which installs the Tauri app and a per-user LaunchAgent too: neither exists yet. Signing with `productsign`, notarization and stapling are the release workflow's signing job's (above), once its credentials exist. Still to do: the app, and the macOS install checks (I14, test plan §8) on a clean VM.

**Windows installer (implemented, unsigned; built and install-tested by the release workflow).** `packaging/windows/portos.wxs` (WiX v4 schema; the workflow installs WiX 5.0.2) is a per-user MSI: no administrator rights and no UAC prompt, no wizard pages, one cabinet compressed with MSZIP (`package_msi.py --compression`; LZX `high` took minutes once the MSI carried Codex). It installs `portos.exe`, `wifedive.exe`, `portosw.exe`, the tray launcher `portos-tray.exe` and the computer-use, RTC receiver, wifedive and agent plugins (the agent with `portos-avatar.exe` and the pinned Codex beside its worker) under `%LOCALAPPDATA%\Programs\PortOS`, appends that directory to the user's `PATH`, adds a **Port OS** Start-menu shortcut to the tray, has the tray turn on its start at sign-in (the `HKCU` Run value, which only the tray writes: on after a first install, off before an uninstall, left as the user set it by an upgrade or repair), and starts the tray after an interactive install (`LAUNCH=1`/`LAUNCH=0` override). Before it changes files it runs `portos-tray --quit` and `portos stop`; uninstalling removes all of it and keeps the home. The release workflow's Windows `package` job builds it and installs, checks and uninstalls it silently on the runner (`tests/python/test_package_msi.py`, `InstallTests`, behind `PORTOS_MSI_INSTALL_TEST=1`). The per-machine MSI this replaces was never published, so nothing upgrades from it. Its `UpgradeCode` is fixed so a newer MSI replaces an older one; a pre-release shares its release's `major.minor.patch`, so same-version upgrades are allowed. `scripts/package_msi.py` stages the files the source names and runs `wix build`, which needs the WiX toolset on `PATH` and `--manufacturer` (or `PORTOS_MSI_MANUFACTURER`): the publisher is passed in, never assumed. `tests/python/test_package_msi.py` reads the source as XML (every `File` is staged and every staged file is installed, in the directory its path names; per-user key paths; unique, fixed GUIDs; the `PATH` entry, the shortcut, the Run value and the custom actions) and, where `wix` is installed, builds it and runs `wix msi validate`. **Differs from the architecture plan §11**, which registers the SCM service `PortOS`: the daemon has no service host yet, so the MSI installs per user and the tray starts the daemon at sign-in; `portos service install` registers the per-user logon task, which uninstalling the MSI does not remove. Authenticode signing is the release workflow's signing job's (above), once its credentials exist. Still to do: the SCM service, the Tauri app, and the rest of the Windows install checks (I14, test plan §8: upgrade, repair).

The CLI embeds `packaging/windows/wifedive-history.json` at compile time. Before building an upgrade for a preview installed without a bundle receipt, add the Wifedive bundle from each earlier Windows archive that the upgrade supports. Use the exact archive that was distributed and its SHA-256 from the release's verified checksum manifest.

```powershell
python scripts/wifedive_history.py $previousArchive --sha256 $verifiedSha256 --plugin-version $previousWifediveVersion
```

Commit the generated catalog and build the CLI before packaging the Windows archive or MSI. The tray compares the installed files against the embedded history before moving a version pin without a receipt. The catalog starts empty because the published release baseline did not bundle Wifedive. Preview archives need their own entries from the release tool.

**Package-manager manifests (implemented, not submitted).** `scripts/package_managers.py homebrew` writes a Homebrew formula for a tap with the macOS and Linux archives, and `winget` writes the three winget manifests (version, installer, `en-US` locale) for the Windows archive as a zip of three portable commands, `portos`, `portosw` and `wifedive`. Both read the archives and their hashes from the release directory's `SHA256SUMS`, after checking it, so a manifest names exactly the promoted bytes; the download URL must be HTTPS. winget needs `--identifier` and `--publisher`; neither is assumed. The release workflow's draft job writes the formula, and the winget manifests when the `PORTOS_WINGET_IDENTIFIER` and `PORTOS_WINGET_PUBLISHER` repository variables are set, as the `package-manager-manifests` artifact. Release engineering opens the tap and `winget-pkgs` pull requests once that target's install test passes (I17). `tests/python/test_package_managers.py` checks the formula's platform blocks, URLs and hashes, and parses the winget YAML.

Ship changed Wifedive release files under a new plugin manifest version. The tray installs that version
in a new directory and moves the bundled instance's pin to it. The daemon applies the pin change,
restarting the worker with its existing settings. The previous release can stay on disk. The receipt
records what was installed so a development pin stays as set. Bundled trust still checks the installed
files against the current application bundle.

**SBOM (implemented, unsigned).** `scripts/sbom.py` writes `portos-<version>-<platform>.cdx.json`, a CycloneDX 1.5 JSON SBOM (test plan R01 allows SPDX or CycloneDX), from `cargo metadata --locked --filter-platform <target>`. It lists every crate reachable from `portos`, `skydive-cli` (the `wifedive` binary with its release features) and the bundled plugins (`portos-computer-use`, and on Windows and macOS `portos-rtc-receiver` and `portos-agent`) through normal dependencies (dev- and build-only crates are not in the binaries), each with its package URL, declared license and the SHA-256 that `Cargo.lock` pins, plus the dependency graph. On Windows and macOS it also lists the Codex the agent ships (`pkg:github/openai/codex@<tag>`), with the pinned SHA-256 of each release asset. The Python SDK and the bundled plugins use the standard library only, so they add no components. Workspace crates are named by package URL only, never by local path. Components are sorted, the timestamp comes from `SOURCE_DATE_EPOCH` and the serial number from the content, so the same graph gives the same bytes. Each release target writes its SBOM next to its archive and records it in `SHA256SUMS`; `release.py manifest` records it as kind `sbom`, names it under `sbom` in `evidence.json`, and fails a target without one. `release.json` leaves it out. Signing it with the other artifacts waits for release signing.

**Release docs (implemented).** `release.py docs-snapshot` writes `portos-<version>-docs.tar.gz`, the user docs as they are at the tag (README, CHANGELOG, `docs/guides`, `docs/how-it-works`, `docs/reference`), for the website's versioned archive, and records it in `SHA256SUMS`. `release.py manifest` records the release docs under `docs` in `evidence.json` and fails the release (test plan DOC08) without the version's `CHANGELOG.md` section, without its `### Upgrade notes` part when an earlier release exists, without the snapshot, or when a document of the train's docs inventory (`docs` in `scripts/release-gates.json`, from the [docs plan](docs-plan.md) §2–§3) is missing and not listed under `notWritten` with its reason. A listed document that now exists fails too, so the list stays true.

**Installer-owned installs.** Package-owned files are updated through their package channel (test plan §9). Each installer marks its binary: `portos.managed` beside it (the MSI) or `lib/portos/managed` under its prefix (the macOS and Debian packages, Homebrew), naming the installer. winget unpacks the archive unchanged and cannot add a marker, so a binary under a `WinGet\Packages` folder counts as winget's. `portos update` and `portos update --rollback` refuse such an install with `UPDATE_MANAGED_INSTALL` and say how to update it; `portos update check` still reports new releases, with `managedBy`. The evidence manifest records the PKG and MSI as `"kind": "pkg"` and `"msi"`; like the `.deb`, they do not stand in for the target's archive and `release.json` leaves them out.

## 7. Versioning and compatibility rules

- **Product semver.** The product is pre-1.0 until the local API and config schema are declared stable. Until then, minor versions may change the local API or config with an automatic migration and release-note entry. Config `schema_version` migrations are never silent: `portos config migrate --dry-run` shows the change.
- **Local API (embedded app-server).** Versioned through the `initialize` handshake. A host app built against API version N keeps working for the support window.
- **Release notes call out:**
  - every change to permissions, data retention, network behaviour or cloud sharing
  - every new advertised capability
  - every dropped platform

## 8. Rollback and incident response

- **Rollback procedure.** Defined in test plan §9 (rollback drills are a release gate). Product rollback re-promotes the previous stable digests. Plugin rollback is a signed catalog update. Neither re-enables remote control or widens permissions.
- **Kill switches.**
  - Revoke a bad plugin release in the catalog.
  - Disable the desktop OAuth client's new device authorizations in the backend. Existing links keep working unless revoked.
  - Feature-flag device protocol features on the backend.
- **Security issues:** stop distribution, publish an advisory and fixed version through `SECURITY.md` process, and never auto-downgrade to an insecure version.

## 9. Ownership

| Area | Owner (to assign) |
|---|---|
| Release owner per train (checklist, approval request) | Desktop team |
| Signing keys, notarization, catalog root keys | Release engineering (protected environment) |
| Backend prerequisites and their production deploy | Monolith owners |
| Docs readiness | Docs owner per [docs plan](docs-plan.md) |
| Shared `portos-rs` crate releases | Shared-crates owner, with Echo and Desktop sign-off |
