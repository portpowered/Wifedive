# Releasing Port OS Desktop

The runbook for one release. It carries out the checklist in the [release plan](../release-plan.md#5-release-checklist-per-release); open a "Release" issue from `.github/ISSUE_TEMPLATE/release.md` and tick it as you go. What is not set up yet is marked **Not set up**, and the release cannot be published to customers until it is.

Every step below runs locally as well as in CI. The scripts need Python 3.9 or later and the standard library only.

## 1. Prepare the version

1. Set the version in `[workspace.package]` in `Cargo.toml`, and let cargo update `Cargo.lock` (`cargo build --workspace`). Never edit `Cargo.lock` by hand.
2. In `CHANGELOG.md`, rename `## [Unreleased]` to `## [X.Y.Z] - YYYY-MM-DD` and start a new empty `## [Unreleased]` above it. The section needs:
   - `### Security and privacy`: every change to permissions, data retention, network behaviour or cloud sharing (release plan §7);
   - `### Upgrade notes`: what someone upgrading from the previous release must know or do. The first release has none.
3. Check the docs inventory: `scripts/release-gates.json` lists, under `docs.notWritten`, every document the train needs that is not written yet. Remove an entry once its document exists, and agree the rest with the docs owner.
4. Check the tag before you push it:

   ```sh
   python scripts/release.py check-tag vX.Y.Z
   python scripts/release.py notes X.Y.Z
   ```

5. Merge the change to `main` with the usual review, and wait for its `ci` run on `main` to pass: the release takes its test gates from that run (step 2).

## 2. Tag and build

The release workflow runs `sh scripts/build_wifedive.sh release --workspace`.
Use that build for local packaging too. It enables the viewer and builds
the Swift computer-control helper on macOS. Check `wifedive --version` and
the offline Ring example in [the quickstart](../guides/wifedive-quickstart.md)
from an extracted archive. Verify the archive contains `WIFEDIVE.md` and
only the `wifedive` command for the standalone controller. The Windows
daemon plugin has its own worker and version.

The standalone camera transport links the workspace's source build of
OpenH264 on every platform. Include this in the release review for codec
distribution, independently of the RTC receiver plugin's system decoder.

Push an annotated tag on the merged commit:

```sh
git tag -a vX.Y.Z -m "Port OS Desktop X.Y.Z"
git push origin vX.Y.Z
```

The tag starts `.github/workflows/release.yml`, once. Do not re-run it for the same tag; fix the problem and release a new version instead. It:

1. checks the tag and the changelog;
2. records each target's `rust-tests` and `python-tests` gates from `ci.yml`'s `test (<os>)` job for the tagged commit, `main`'s push run, instead of running the tests again (`python scripts/release.py ci-tests`). A target passes only when its job concluded success; the gate files and `evidence.json` (`gateEvidence`) carry the run and job URLs. The `tests` job waits up to 30 minutes for that run to finish; a tag on a commit with no `ci` run on `main`, or one that failed or was cancelled, fails the release (re-run `ci` for the commit, or tag a commit that passed); A gate listed under `waived` in `scripts/release-gates.json`, with its reason, is recorded as waived rather than passing, and its job is not waited for; remove the waiver once that release is out.
3. on Windows, macOS and Linux runners, side by side, builds the release archive, the macOS `.pkg`, the `.deb` (when the `PORTOS_DEB_MAINTAINER` repository variable is set) and one CycloneDX SBOM per target, and records each `package` gate's result;
4. signs the Windows and macOS files in the `release-signing` environment, once its reviewers approve, when that environment has the signing secrets (step 4 below); without them it signs nothing;
5. merges the targets' files (the signed ones where a signing job signed them) and `SHA256SUMS`, writes the docs snapshot (`portos-X.Y.Z-docs.tar.gz`) and the unsigned build provenance (`provenance.intoto.json`);
6. writes `evidence.json`, which fails the run on a missing, skipped or failed gate, a missing archive, SBOM or provenance, incomplete release docs, or signing that was set up but failed;
7. writes `release.json`, the update metadata, and the Homebrew and winget manifests (winget only when `PORTOS_WINGET_IDENTIFIER` and `PORTOS_WINGET_PUBLISHER` are set);
8. creates a **draft** release with the changelog section as its notes: a pre-release unless every Windows and macOS file is signed (and notarized) and the version is not a pre-release version (`release` in `evidence.json`).

Nothing is published by the workflow.

**macOS is paused for now.** GitHub has not had macOS arm64 runners free for the macOS jobs, so `release.yml`'s `PAUSED_TARGETS` names `macos-arm64`: the run builds, signs and bundles no macOS files, `release.py ci-tests` and `manifest` take `--paused` and neither wait for nor require them, and `evidence.json` says so under `notShipped.paused`. `ci.yml` and `release-cache.yml` run no macOS job either. To bring macOS back, empty `PAUSED_TARGETS` and put `macos-latest` back where its comments say.

The whole run takes about 30 to 45 minutes without signing, most of it waiting for `ci` on `main` and the Windows release build; signing adds the reviewers' approval, then a few minutes on Windows and Apple's notarization queue (usually minutes) on macOS. A pull request that changes the workflow, `scripts/release.py`, `scripts/release-gates.json`, `scripts/signing.py`, `scripts/package*.py` or `scripts/sbom.py` runs it as a dry run against the workspace version: every step except signing and the draft release, with the test gates from the pull request's own `ci` run for its head commit. Its signing jobs show as skipped, and they never reach the `release-signing` environment.

The Windows `package` job builds the MSI: it installs the WiX toolset 5.0.2 (`dotnet tool install --global wix`; WiX 6 and later need a maintenance-fee EULA accepted first), runs `python scripts/package_msi.py --profile release --manufacturer <name> --out dist`, which adds its line to `dist/SHA256SUMS`, and then installs it silently for the runner's user, checks it, runs the installed `portos-tray --check` in a test home, upgrades it with a second MSI built from the same build (start at sign-in, turned off, stays off) and uninstalls it (`PORTOS_MSI_INSTALL_TEST=1 PORTOS_MSI=<the msi> python -m unittest tests/python/test_package_msi.py`). The publisher is the repository variable `PORTOS_MSI_MANUFACTURER`, or `Port OS` when it is unset. The MSI is per user: it installs to `%LOCALAPPDATA%\Programs\PortOS` with no administrator rights, adds that folder to the user's `PATH`, a **Port OS** Start-menu shortcut to `portos-tray.exe` and the tray's start at sign-in, and starts the tray after an interactive install (`LAUNCH=1` starts it after a silent one, `LAUNCH=0` never). Uninstalling quits the tray, stops the daemon and removes all of it; the home in `%LOCALAPPDATA%\PortOS` is kept. Never set `PORTOS_MSI_INSTALL_TEST` on a computer whose Port OS you use.

## 3. Review the evidence

Download the `evidence` artifact from the workflow run and check:

- `"passed": true`, and `problems` is empty;
- every target has its archive and SBOM, and `provenance` names the commit you tagged;
- `gateEvidence` names, for every target's `rust-tests` and `python-tests`, a `ci.yml` run and job for the commit you tagged that concluded `success`;
- `signing` says, for `windows-x64` and `macos-arm64`, `signed`, or why not (`not set up`, `skipped`, `failed: ...`);
- each Windows and macOS archive, the MSI and the PKG has `signed` (and on macOS `notarized`, and for the PKG `stapled`) as you expect, with `verification`: what each check (Get-AuthenticodeSignature; codesign, spctl, notarytool, pkgutil, stapler) found on the exact bytes;
- `release.prerelease`, and its `reasons`: whether every file is signed, and why not (a record only: an app release is always published as a full release);
- every entry under `notShipped` is something this release does not advertise (test plan R08); `notShipped.signing` lists each file that is still unsigned and is gone when none is;
- `docs` has `releaseNotes`, `upgradeNotes` and `snapshot`, and you accept each `notWritten` entry for this release.

To reproduce a check locally, download the draft's files into a directory and run:

```sh
python scripts/package.py --verify <dir>
python scripts/release.py manifest <dir> --gates <gates-dir> --commit <sha> --version X.Y.Z
```

## 4. Sign

Signing runs only in the release workflow, for a pushed tag, in the protected GitHub environment `release-signing`: never on a developer machine or a pull-request runner (release plan §6). Two jobs do it, `sign (windows-x64)` and `sign and notarize (macos-arm64)`. Each first checks that the environment has its secrets and variables (a step output, never a failure). Until they are there it signs nothing, and the release is built exactly as before signing existed: unsigned, drafted as a pre-release. Windows and macOS switch on separately.

- **Windows** (Azure Trusted Signing, now called Artifact Signing, through Azure's `Azure/artifact-signing-action`): signs every `.exe` the archive and the MSI ship (`python scripts/signing.py binaries windows-x64`), packs the archive and the MSI again from them with the package job's commands, signs the MSI, runs the MSI install test on the signed MSI, and checks every signature with `Get-AuthenticodeSignature` (valid, embedded, timestamped).
- **macOS** (Developer ID and notarytool): imports the Developer ID Application and Installer certificates into a temporary keychain, signs every executable with the hardened runtime and a secure timestamp (`scripts/signing.py codesign`; the agent worker and the avatar get the microphone and camera entitlements in `packaging/macos/entitlements`), packs the archive and the PKG again, signs the PKG with `productsign`, notarizes both (`xcrun notarytool submit --wait`; the archive as a zip of its own files), staples the PKG's ticket, and checks them with `codesign`, `spctl`, `pkgutil --check-signature` and `stapler validate`. The keychain is deleted at the end, whatever happened.

Each job writes a record of what it found (`scripts/signing.py verify`), bound to the files' SHA-256, and the draft job puts the signed files in place of the unsigned ones. A job that was set up but fails (a signature that does not verify, a rejected notarization) fails the release: it never falls back to unsigned files. To release one platform unsigned on purpose, delete that platform's secrets from the environment; the release is then a pre-release.

### Set up signing (once)

Do these in order. Nothing changes in the workflow: the next tag after the secrets are in signs.

**1. The `release-signing` environment.** Do this first: a tag run creates a missing environment, without protection.

1. In the repository, **Settings → Environments → New environment**, named `release-signing`.
2. **Required reviewers:** the people (or team) who approve a release, and **Prevent self-review**.
3. **Deployment branches and tags:** **Selected branches and tags**, with one tag rule `v*`.
4. Put every secret and variable below in this environment (**Environment secrets** and **Environment variables**), never in the repository's: only a job the reviewers approved can then read them.
5. Optional, recommended: a tag ruleset on `v*` so that only release owners can push release tags.

**2. Windows: Azure Trusted Signing.** You need an Azure subscription and the organization's legal details; Microsoft's eligibility rules for public-trust certificates apply.

1. In the subscription, **Resource providers**: register `Microsoft.CodeSigning`.
2. Create the signing account: **Artifact Signing Accounts** (formerly Trusted Signing Accounts) **→ Create**, with a resource group, a name, a region and the Basic tier. Its name is `TRUSTED_SIGNING_ACCOUNT`; its **Account URI** on the Overview page, such as `https://eus.codesigning.azure.net/`, is `TRUSTED_SIGNING_ENDPOINT`.
3. Give yourself the **Artifact Signing Identity Verifier** role (formerly Trusted Signing Identity Verifier) on the account (**Access control (IAM) → Add role assignment**).
4. **Identity validation:** in the account, **Identity validations → New identity → Public**, for the organization, with its legal name, website, e-mail addresses and business identifiers. Microsoft checks them, which can take days; wait for **Completed**.
5. **Certificate profile:** **Certificate profiles → Create → Public Trust**, choosing the completed identity validation. Its name is `TRUSTED_SIGNING_PROFILE`. Its subject is the publisher Windows shows; set the repository variable `PORTOS_MSI_MANUFACTURER` to the same organization name.
6. **App registration:** **Microsoft Entra ID → App registrations → New registration**, single tenant, such as `portos-desktop-release-signing`. Its **Application (client) ID** is `AZURE_CLIENT_ID` and its **Directory (tenant) ID** is `AZURE_TENANT_ID`. Under **Certificates & secrets → New client secret**, create a secret; its **Value** is `AZURE_CLIENT_SECRET`. Note its expiry date: signing fails once it expires, until you replace it.
7. **Role:** on the certificate profile, **Access control (IAM) → Add role assignment → Artifact Signing Certificate Profile Signer** (formerly **Trusted Signing Certificate Profile Signer**), assigned to the app registration. Scoped to the profile, the app can sign with that profile and do nothing else.
8. In `release-signing`: the secret `AZURE_CLIENT_SECRET`, and `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `TRUSTED_SIGNING_ENDPOINT`, `TRUSTED_SIGNING_ACCOUNT` and `TRUSTED_SIGNING_PROFILE` as variables or as secrets (the workflow takes a secret before a variable of the same name).

The workflow signs with the app's client secret. OpenID Connect federation (no stored secret) is not set up.

**3. macOS: Developer ID and notarization.** You need an Apple Developer Program membership for the organization; only its Account Holder can create Developer ID certificates.

1. On a Mac, **Keychain Access → Certificate Assistant → Request a Certificate From a Certificate Authority**, saved to disk.
2. At [developer.apple.com](https://developer.apple.com/account/resources/certificates/list), **Certificates → +**: create a **Developer ID Application** certificate from that request, and then a **Developer ID Installer** certificate. Download both and open them, so Keychain Access adds them beside their private key.
3. In Keychain Access, **My Certificates**: export each certificate with its private key as a `.p12`, each with its own strong password.
4. Encode each: `base64 -i DeveloperIDApplication.p12 | pbcopy`. In `release-signing`, the secrets `APPLE_DEVELOPER_ID_APPLICATION_P12` (the base64) and `APPLE_DEVELOPER_ID_APPLICATION_PASSWORD`, and `APPLE_DEVELOPER_ID_INSTALLER_P12` and `APPLE_DEVELOPER_ID_INSTALLER_PASSWORD` for the installer certificate. Then delete the `.p12` files.
5. **App Store Connect API key:** [App Store Connect](https://appstoreconnect.apple.com/access/integrations/api) **→ Users and Access → Integrations → App Store Connect API → Team Keys → +**, with **Developer** access. Download the `.p8` (it can be downloaded only once). In `release-signing`, the secrets `APPLE_API_KEY_P8` (`base64 -i AuthKey_<id>.p8`), `APPLE_API_KEY_ID` (the key's ID) and `APPLE_API_ISSUER` (the **Issuer ID** above the list of keys). Then delete the `.p8`.

All seven are secrets.

### Cut a signed release

A tag runs once (step 2), so a release that was built unsigned is never signed afterwards: the signed one is a new version.

1. Set signing up as above.
2. Prepare the next version (step 1), merge it and wait for `ci` on `main`.
3. Push its tag. The run waits at the two signing jobs: open it and **Review deployments → release-signing → Approve and deploy**.
4. Review the evidence (step 3): `signing` is `signed` for both, every Windows and macOS file is `signed` (`notarized`, `stapled`) with its `verification`, `notShipped` has no `signing`, and `release.prerelease` is `false`. The run's summary says the same.
5. If a signing job failed, the run fails and makes no draft. When the cause was passing (Apple's notary service, a timeout), **Re-run failed jobs** signs the same build again; otherwise fix it and release a new version.

### Not set up

- **The release key.** No key signs `release.json` into `release.json.sig` yet, so release builds cannot update themselves (`portos update` trusts only signed metadata) even when the files are signed (`notShipped.signatures`). When it exists: sign the exact bytes of `release.json`, in the protected environment, and attach both; `portos update --from <dir>` on the previous release's binary must accept them.
- **The other signatures:** the SBOMs, `provenance.intoto.json`, the Linux archives and the `.deb`.

## 5. Approve and publish

1. Record the approver in the release issue and in the archived evidence.
2. Publish the draft as a full release and the latest: `gh release edit <tag> --draft=false --prerelease=false --latest`. Publishing promotes the same files; never rebuild for promotion. The draft carries `portos-windows-x64.msi`, a fixed-name copy of the versioned MSI, so `https://github.com/portpowered/portos-desktop/releases/latest/download/portos-windows-x64.msi` (the website's download button; GitHub keeps it working after a repository rename) serves the new build as soon as it is published. Check that URL returns the new MSI. Never mark another release (a character pack) latest.
3. Open the Homebrew tap and winget-pkgs pull requests from the `package-manager-manifests` artifact once the install tests pass. **Not set up:** the tap repository, the registered winget publisher identity and the signed APT repository.
4. The website needs no change for a new version: its button uses the `latest` link above. Change it only if the fixed asset name changes.

## 6. After the release

- Run the post-release smoke test: a fresh install on clean VMs following the published install guide (test plan R07).
- Archive `evidence.json` with the release.
- Announce it, and update the support runbook for any new failure modes.

## The agents' models and voice samples

The tray's Choose agent… lists the agents in `assets/agents/agents.json`. Each agent with a model has `assets/agents/<id>/model.vrm`, or a [character pack](../reference/character-pack.md) (`assets/agents/<id>/character.json` and the files it lists, such as Claudia's); the models and the packs' PNG art are in Git LFS (run `git lfs pull` before packaging; only the release workflow's Windows and macOS package jobs fetch LFS files). `scripts/package.py` and `package_msi.py` refuse a model or pack file that is an LFS pointer or not the size and SHA-256 the catalog (or the pack's manifest) names. A new pack file needs a `File` entry in `packaging/windows/portos.wxs`. Licences and sources are in `assets/agents/NOTICE.md`, which ships beside the models.

The agent plugin's worker has dictionaries built in for the subtitles' readings (`crates/portos-ruby`, vendored from Echo's `echo-ruby`). Their licences and sources are in `third_party/portos-ruby-data`, which `scripts/package.py` ships as `plugins/agent/licenses/` in the archives, the MSI and the macOS `.pkg`; a new file there needs a `File` entry in `packaging/windows/portos.wxs`.

Every agent has three sample lines, recorded once in its voice and committed as `assets/agents/<id>/line-<n>.webm` (Opus, mono, about 10 KB each); the tray builds them in. When the lines or the voices change, record them again with

```sh
node scripts/voice_samples.mjs [--only <id>]
```

It needs Node 22, Codex signed in to ChatGPT, Chrome or Edge, and ffmpeg. It talks to OpenAI through Codex, using a copy of your Codex sign-in in a temporary Codex home that it deletes at the end, and checks each recording against the call's transcript. Commit the clips with the catalog change.

Adding an agent: its entry in `agents.json` (with the model's size and SHA-256), its model and clips, its clips in `CLIPS` in `crates/portos-tray/src/agents.rs`, its pose in Choose agent in `crates/portos-tray/assets/poses.js` (check its hands stay inside the slide), a folder and a component in `packaging/windows/portos.wxs`, and a row in `NOTICE.md`.

## Rolling back

Archive installs go back with `portos update --rollback` (see the [upgrade guide](../guides/upgrade.md)). A bad release is withdrawn by re-promoting the previous stable files, never by rebuilding them; see the [release plan](../release-plan.md#8-rollback-and-incident-response). Neither re-enables remote control or widens permissions.
