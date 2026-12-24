"""Release steps (`scripts/release.py`, release plan §5–§6, test plan R01
and R08): tag and changelog checks, release notes, merging per-target
archives and the evidence manifest that fails on a missing gate.

Needs no cargo build: archives here are stand-in bytes.
"""

import contextlib
import hashlib
import io
import json
import shutil
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts"))
import release  # noqa: E402

CHANGELOG = """# Changelog

## [Unreleased]

### Added

- Something new.

## [1.2.0] - 2026-11-01

### Added

- The gateway connection.

### Security and privacy

- Connects to the device gateway.

### Upgrade notes

- Link again after upgrading.

## [1.1.0] - 2026-10-01

### Added

- Linking.

[1.2.0]: https://example.invalid/1.2.0
"""


COMMIT = "0123456789abcdef0123456789abcdef01234567"
REPOSITORY = "https://github.com/example/portos-desktop"


def run(*args):
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = release.main(list(args))
    return code, out.getvalue(), err.getvalue()


def target_dir(root: Path, target: str, content: bytes = b"archive") -> Path:
    """A per-target release directory as scripts/package.py leaves it."""
    d = root / target
    d.mkdir(parents=True)
    name = f"portos-1.2.0-{target}.zip"
    (d / name).write_bytes(content + target.encode())
    sbom = f"portos-1.2.0-{target}.cdx.json"
    (d / sbom).write_bytes(b'{"bomFormat": "CycloneDX"}')
    lines = [f"{hashlib.sha256((d / f).read_bytes()).hexdigest()}  {f}\n" for f in sorted((sbom, name))]
    (d / "SHA256SUMS").write_text("".join(lines), encoding="utf-8")
    return d


class ChangelogAndTag(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        (self.root / "CHANGELOG.md").write_text(CHANGELOG, encoding="utf-8")
        (self.root / "Cargo.toml").write_text('[workspace]\nmembers = []\n\n[workspace.package]\nversion = "1.2.0"\n', encoding="utf-8")

    def tearDown(self):
        self.tmp.cleanup()

    def test_notes_are_the_version_section_without_link_definitions(self):
        body = release.changelog_section(self.root / "CHANGELOG.md", "1.2.0")
        self.assertTrue(body.startswith("### Added\n\n- The gateway connection."))
        self.assertIn("### Security and privacy", body)
        self.assertNotIn("1.1.0", body)
        self.assertNotIn("example.invalid", release.changelog_section(self.root / "CHANGELOG.md", "1.1.0"))

    def test_a_tag_must_match_the_version_and_call_out_security(self):
        self.assertEqual(release.check_tag("v1.2.0", self.root), "1.2.0")
        for tag, why in [
            ("1.2.0", "not a release tag"),
            ("v1.3.0", "does not match the workspace version 1.2.0"),
        ]:
            with self.subTest(tag=tag), self.assertRaisesRegex(release.Failed, why):
                release.check_tag(tag, self.root)
        (self.root / "Cargo.toml").write_text('[workspace.package]\nversion = "1.1.0"\n', encoding="utf-8")
        with self.assertRaisesRegex(release.Failed, "no `### Security and privacy` part"):
            release.check_tag("v1.1.0", self.root)
        (self.root / "Cargo.toml").write_text('[workspace.package]\nversion = "1.4.0"\n', encoding="utf-8")
        with self.assertRaisesRegex(release.Failed, "no section for 1.4.0"):
            release.check_tag("v1.4.0", self.root)

    def test_the_repository_changelog_has_an_unreleased_section(self):
        # Unreleased may be empty right after a release; the workspace
        # version's own section must be complete.
        self.assertRegex((REPO / "CHANGELOG.md").read_text(encoding="utf-8"), r"(?m)^## \[Unreleased\]\s*$")
        version = release.workspace_version(REPO / "Cargo.toml")
        code, out, err = run("notes", version)
        self.assertEqual(code, 0, err)
        self.assertIn("### Security and privacy", out)


def checkout(root: Path) -> Path:
    """A source checkout with the changelog and every inventory document
    that release-gates.json does not list as not written yet."""
    root.mkdir(parents=True)
    (root / "CHANGELOG.md").write_text(CHANGELOG, encoding="utf-8")
    inventory = json.loads(release.GATES_FILE.read_text(encoding="utf-8"))["docs"]
    for doc in inventory["required"]:
        if doc not in inventory["notWritten"] and not (root / doc).exists():
            (root / doc).parent.mkdir(parents=True, exist_ok=True)
            (root / doc).write_text(f"# {doc}\n", encoding="utf-8")
    return root


class CollectAndManifest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.targets = ["windows-x64", "macos-arm64", "linux-amd64"]
        self.sources = [target_dir(self.root / "in", t) for t in self.targets]
        self.dist = self.root / "dist"
        self.gates = self.root / "gates"
        self.gates.mkdir()
        self.checkout = checkout(self.root / "checkout")

    def manifest(self, out=None):
        return release.manifest(out or self.dist, self.gates, COMMIT, "1.2.0", root=self.checkout)

    def finish(self):
        """The draft job's steps after collect: the docs snapshot and the provenance."""
        release.docs_snapshot(self.dist, "1.2.0", self.checkout, mtime=0)
        release.provenance(self.dist, COMMIT, REPOSITORY, "refs/tags/v1.2.0")

    def tearDown(self):
        self.tmp.cleanup()

    def write_gates(self, target, **results):
        gates = {"rust-tests": "pass", "python-tests": "pass", "package": "pass"} | results
        (self.gates / f"{target}.json").write_text(json.dumps({"target": target, "gates": gates}), encoding="utf-8")

    def test_collect_merges_checksums_and_refuses_a_bad_archive(self):
        self.assertEqual(len(release.collect(self.dist, self.sources)), 6)
        lines = (self.dist / "SHA256SUMS").read_text(encoding="utf-8").splitlines()
        self.assertEqual(
            [line.split("  ")[1] for line in lines], sorted(f"portos-1.2.0-{t}.{ext}" for t in self.targets for ext in ("zip", "cdx.json"))
        )

        tampered = target_dir(self.root / "bad", "linux-amd64")
        (tampered / "portos-1.2.0-linux-amd64.zip").write_bytes(b"changed")
        code, _, err = run("collect", str(self.root / "out2"), str(tampered))
        self.assertEqual(code, 1)
        self.assertIn("portos-1.2.0-linux-amd64.zip", err)

    def test_the_manifest_records_every_artifact_and_gate(self):
        release.collect(self.dist, self.sources)
        for target in self.targets:
            self.write_gates(target)
        self.assertEqual(run("docs-snapshot", str(self.dist), "--version", "1.2.0")[0], 0)
        self.assertEqual(run("provenance", str(self.dist), "--commit", COMMIT, "--repository", REPOSITORY, "--ref", "refs/tags/v1.2.0")[0], 0)
        args = ("manifest", str(self.dist), "--gates", str(self.gates), "--commit", COMMIT, "--version", "1.2.0")
        code, _, err = run(*args, "--root", str(self.checkout))
        self.assertEqual(code, 0, err)
        evidence = json.loads((self.dist / "evidence.json").read_text(encoding="utf-8"))
        self.assertTrue(evidence["passed"])
        self.assertEqual(evidence["commit"], COMMIT)
        self.assertEqual({a["target"] for a in evidence["artifacts"] if a["kind"] != "docs"}, set(self.targets))
        self.assertTrue(all(not a["signed"] and not a["notarized"] and len(a["sha256"]) == 64 for a in evidence["artifacts"]))
        # Not signed: listed as not shipped, and only a pre-release.
        self.assertIn("signing", evidence["notShipped"])
        self.assertTrue(evidence["release"]["prerelease"])
        # Each target's SBOM is recorded by kind and named in `sbom`.
        self.assertEqual(evidence["sbom"], {t: f"portos-1.2.0-{t}.cdx.json" for t in self.targets})
        self.assertEqual(sorted(a["kind"] for a in evidence["artifacts"]), ["archive"] * 3 + ["docs"] + ["sbom"] * 3)
        # DOC08: the release docs, with what is not written yet named.
        docs = evidence["docs"]
        self.assertEqual((docs["releaseNotes"], docs["upgradeNotes"], docs["snapshot"]), (True, "present", "portos-1.2.0-docs.tar.gz"))
        self.assertIn("docs/reference/errors.md", docs["present"])
        self.assertIn("SECURITY.md", docs["notWritten"])
        # Unshipped features are named, never recorded as passing.
        self.assertIn("installers", evidence["notShipped"]["install"])
        self.assertNotIn("install", evidence["gates"]["windows-x64"])
        self.assertIsNone(evidence["approval"])
        self.assertEqual(evidence["provenance"]["name"], "provenance.intoto.json")
        self.assertFalse(evidence["provenance"]["signed"])

    def test_update_metadata_names_every_archive_by_platform(self):
        release.collect(self.dist, self.sources)
        metadata = release.release_metadata(self.dist, "1.2.0", 30, now=1_000_000)
        self.assertEqual(metadata["product"], "portos")
        self.assertEqual(metadata["expires"], 1_000_000 + 30 * 86400)
        self.assertEqual(set(metadata["archives"]), set(self.targets))
        sums = dict(reversed(line.split("  ")) for line in (self.dist / "SHA256SUMS").read_text(encoding="utf-8").splitlines())
        for target, entry in metadata["archives"].items():
            self.assertEqual(entry["name"], f"portos-1.2.0-{target}.zip")
            self.assertEqual(entry["sha256"], sums[entry["name"]])
        self.assertEqual(json.loads((self.dist / "release.json").read_text(encoding="utf-8")), metadata)

        code, _, err = run("metadata", str(self.dist), "--version", "1.3.0")
        self.assertEqual(code, 1)
        self.assertIn("is not a portos 1.3.0 archive", err)

    def test_a_debian_package_is_recorded_but_is_not_an_archive(self):
        linux = self.sources[2]
        deb = linux / "portos_1.2.0_amd64.deb"
        deb.write_bytes(b"deb")
        self.assertIn("portos_1.2.0_amd64.deb is not listed in SHA256SUMS", release.package.verify(linux))
        release.package.record_checksum(linux / "SHA256SUMS", deb)
        release.collect(self.dist, self.sources)
        for target in self.targets:
            self.write_gates(target)
        self.finish()
        evidence = self.manifest()
        self.assertTrue(evidence["passed"], evidence["problems"])
        kinds = {a["name"]: (a["kind"], a["target"]) for a in evidence["artifacts"]}
        self.assertEqual(kinds["portos_1.2.0_amd64.deb"], ("deb", "linux-amd64"))
        # APT updates a package install, so release.json leaves the .deb out.
        metadata = release.release_metadata(self.dist, "1.2.0", 30, now=0)
        self.assertEqual(metadata["archives"]["linux-amd64"]["name"], "portos-1.2.0-linux-amd64.zip")

        # A .deb alone does not stand in for the target's archive.
        only_deb = self.root / "only-deb"
        only_deb.mkdir()
        shutil.copyfile(deb, only_deb / deb.name)
        release.package.record_checksum(only_deb / "SHA256SUMS", only_deb / deb.name)
        evidence = self.manifest(only_deb)
        self.assertIn("no archive for linux-amd64", evidence["problems"])

    def test_installers_are_recorded_by_kind_but_are_not_archives(self):
        windows, macos = self.sources[0], self.sources[1]
        for directory, name in ((windows, "portos-wifedive-1.2.0-windows-x64.msi"), (macos, "portos-1.2.0-macos-arm64.pkg")):
            (directory / name).write_bytes(name.encode())
            self.assertIn(f"{name} is not listed in SHA256SUMS", release.package.verify(directory))
            release.package.record_checksum(directory / "SHA256SUMS", directory / name)
        release.collect(self.dist, self.sources)
        for target in self.targets:
            self.write_gates(target)
        self.finish()
        evidence = self.manifest()
        self.assertTrue(evidence["passed"], evidence["problems"])
        kinds = {a["name"]: (a["kind"], a["target"]) for a in evidence["artifacts"]}
        self.assertEqual(kinds["portos-wifedive-1.2.0-windows-x64.msi"], ("msi", "windows-x64"))
        self.assertEqual(kinds["portos-1.2.0-macos-arm64.pkg"], ("pkg", "macos-arm64"))
        metadata = release.release_metadata(self.dist, "1.2.0", 30, now=0)
        self.assertEqual(metadata["archives"]["windows-x64"]["name"], "portos-1.2.0-windows-x64.zip")
        self.assertEqual(metadata["archives"]["macos-arm64"]["name"], "portos-1.2.0-macos-arm64.zip")

        # An installer alone does not stand in for the target's archive.
        only = self.root / "only-installer"
        only.mkdir()
        shutil.copyfile(macos / "portos-1.2.0-macos-arm64.pkg", only / "portos-1.2.0-macos-arm64.pkg")
        release.package.record_checksum(only / "SHA256SUMS", only / "portos-1.2.0-macos-arm64.pkg")
        evidence = self.manifest(only)
        self.assertIn("no archive for macos-arm64", evidence["problems"])

    def test_provenance_names_every_file_and_the_commit(self):
        release.collect(self.dist, self.sources)
        statement = release.provenance(self.dist, COMMIT, REPOSITORY + "/", "refs/tags/v1.2.0", run=REPOSITORY + "/actions/runs/1")
        written = json.loads((self.dist / "provenance.intoto.json").read_text(encoding="utf-8"))
        self.assertEqual(statement, written)
        self.assertEqual((written["_type"], written["predicateType"]), ("https://in-toto.io/Statement/v1", "https://slsa.dev/provenance/v1"))
        sums = dict(reversed(line.split("  ")) for line in (self.dist / "SHA256SUMS").read_text(encoding="utf-8").splitlines())
        self.assertEqual({s["name"]: s["digest"]["sha256"] for s in written["subject"]}, sums)
        build = written["predicate"]["buildDefinition"]
        self.assertEqual(build["resolvedDependencies"], [{"uri": f"git+{REPOSITORY}@refs/tags/v1.2.0", "digest": {"gitCommit": COMMIT}}])
        self.assertEqual(build["externalParameters"]["workflow"]["path"], ".github/workflows/release.yml")
        self.assertEqual(written["predicate"]["runDetails"]["metadata"], {"invocationId": REPOSITORY + "/actions/runs/1"})
        self.assertEqual(release.check_provenance(self.dist, COMMIT), [])

        # It must match: another commit, or a file added after it, fails the manifest.
        self.assertIn("is for commit", release.check_provenance(self.dist, "f" * 40)[0])
        extra = self.dist / "portos-1.2.0-linux-arm64.zip"
        extra.write_bytes(b"late")
        release.package.record_checksum(self.dist / "SHA256SUMS", extra)
        self.assertEqual(release.check_provenance(self.dist, COMMIT), ["provenance.intoto.json does not name exactly the files in SHA256SUMS"])
        for target in self.targets:
            self.write_gates(target)
        evidence = self.manifest()
        self.assertIn("provenance.intoto.json does not name exactly the files in SHA256SUMS", evidence["problems"])
        self.assertIsNone(evidence["provenance"])

        for args, message in [
            (["--commit", "abc123", "--repository", REPOSITORY], "full git commit SHA"),
            (["--commit", COMMIT, "--repository", "http://example.com/x"], "https:// URL"),
        ]:
            code, _, err = run("provenance", str(self.dist), *args, "--ref", "refs/tags/v1.2.0")
            self.assertEqual(code, 1, args)
            self.assertIn(message, err)
        (self.dist / "provenance.intoto.json").unlink()
        self.assertEqual(release.check_provenance(self.dist, COMMIT), ["no provenance.intoto.json"])

    def test_a_skipped_failed_or_missing_gate_fails_the_release(self):
        release.collect(self.dist, self.sources[:2])
        self.write_gates("windows-x64", **{"python-tests": "skip"})
        self.write_gates("macos-arm64", package="fail")
        code, _, err = run("manifest", str(self.dist), "--gates", str(self.gates), "--commit", COMMIT, "--version", "1.2.0")
        self.assertEqual(code, 1)
        for problem in [
            "windows-x64: required gate python-tests is skip",
            "macos-arm64: required gate package is fail",
            "linux-amd64: required gate rust-tests is missing",
            "no archive for linux-amd64",
            "no SBOM for linux-amd64",
            "no provenance.intoto.json",
            "no docs snapshot (release.py docs-snapshot)",
        ]:
            self.assertIn(problem, err)
        evidence = json.loads((self.dist / "evidence.json").read_text(encoding="utf-8"))
        self.assertFalse(evidence["passed"])

    def test_a_waived_gate_is_recorded_as_waived_and_only_it_is_excused(self):
        release.collect(self.dist, self.sources)
        self.finish()
        config = json.loads(release.GATES_FILE.read_text(encoding="utf-8"))
        config["waived"] = {"_comment": "x", "macos-arm64": {"rust-tests": "runners down", "python-tests": "runners down"}}
        config_file = self.root / "gates.json"
        config_file.write_text(json.dumps(config), encoding="utf-8")
        for target in self.targets:
            self.write_gates(target)
        # Waived tests that never ran pass the release; the gate reads "waived", never "pass".
        (self.gates / "macos-arm64.json").write_text(json.dumps({"target": "macos-arm64", "gates": {"package": "pass"}}), encoding="utf-8")
        evidence = release.manifest(self.dist, self.gates, COMMIT, "1.2.0", config_file=config_file, root=self.checkout)
        self.assertTrue(evidence["passed"], evidence["problems"])
        self.assertEqual(evidence["gates"]["macos-arm64"], {"rust-tests": "waived", "python-tests": "waived", "package": "pass"})
        self.assertEqual(evidence["waivedGates"], {"macos-arm64": {"rust-tests": "runners down", "python-tests": "runners down"}})
        # A gate that is not waived still fails it.
        self.write_gates("macos-arm64", package="fail", **{"rust-tests": "fail"})
        evidence = release.manifest(self.dist, self.gates, COMMIT, "1.2.0", config_file=config_file, root=self.checkout)
        self.assertEqual(evidence["problems"], ["macos-arm64: required gate package is fail"])
        self.assertEqual(evidence["gates"]["macos-arm64"]["rust-tests"], "waived")

    def test_a_paused_target_needs_no_files_gates_or_signatures_and_says_why(self):
        windows, linux = self.sources[0], self.sources[2]
        release.collect(self.dist, [windows, linux])
        self.finish()
        for target in ("windows-x64", "linux-amd64"):
            self.write_gates(target)
        paused = {"macos-arm64": "no macOS runners"}
        evidence = release.manifest(self.dist, self.gates, COMMIT, "1.2.0", root=self.checkout, paused=paused)
        self.assertTrue(evidence["passed"], evidence["problems"])
        self.assertNotIn("macos-arm64", evidence["gates"])
        self.assertNotIn("macos-arm64", evidence["signing"])
        self.assertEqual(evidence["notShipped"]["paused"], "macos-arm64: no macOS runners")
        self.assertNotIn("macOS", evidence["notShipped"].get("signing", ""))
        # Without the pause the same files fail the release.
        evidence = release.manifest(self.dist, self.gates, COMMIT, "1.2.0", root=self.checkout)
        self.assertIn("no archive for macos-arm64", evidence["problems"])
        with self.assertRaises(release.Failed):
            release.manifest(self.dist, self.gates, COMMIT, "1.2.0", root=self.checkout, paused={"macos-x64": "x"})

    def test_gate_evidence_is_recorded_per_target_and_gate(self):
        release.collect(self.dist, self.sources)
        self.finish()
        # As release.yml writes them: the test gates (from ci.yml) and the package gate in separate files.
        ci = {"workflow": "ci.yml", "run": "https://ci/run/1", "job": "https://ci/job/2", "conclusion": "success"}
        for target in self.targets:
            tests = {"target": target, "gates": {"rust-tests": "pass", "python-tests": "pass"}, "evidence": {"rust-tests": ci, "python-tests": ci}}
            (self.gates / f"{target}-tests.json").write_text(json.dumps(tests), encoding="utf-8")
            (self.gates / f"{target}-package.json").write_text(json.dumps({"target": target, "gates": {"package": "pass"}}), encoding="utf-8")
        evidence = self.manifest()
        self.assertTrue(evidence["passed"], evidence["problems"])
        self.assertEqual(evidence["gateEvidence"], {t: {"rust-tests": ci, "python-tests": ci} for t in self.targets})


    def test_the_docs_snapshot_is_the_user_docs_and_reproducible(self):
        (self.checkout / "docs" / "test-plan.md").write_text("internal", encoding="utf-8")
        archive = release.docs_snapshot(self.dist, "1.2.0", self.checkout, mtime=0)
        with tarfile.open(archive) as t:
            names = t.getnames()
        self.assertIn("portos-1.2.0-docs/CHANGELOG.md", names)
        self.assertIn("portos-1.2.0-docs/docs/guides/run-as-daemon.md", names)
        self.assertIn("portos-1.2.0-docs/docs/reference/errors.md", names)
        self.assertFalse([n for n in names if n.endswith("test-plan.md") or "/development/" in n], "plans and development docs are not user docs")
        self.assertEqual(release.package.verify(self.dist), [])
        first = archive.read_bytes()
        self.assertEqual(release.docs_snapshot(self.root / "again", "1.2.0", self.checkout, mtime=0).read_bytes(), first)
        # Neither `portos update` nor a package manager installs it.
        release.collect(self.dist, self.sources)
        release.docs_snapshot(self.dist, "1.2.0", self.checkout, mtime=0)
        self.assertNotIn("docs", json.dumps(release.release_metadata(self.dist, "1.2.0", 30, now=0)["archives"]))

    def test_incomplete_release_docs_fail_the_release(self):
        release.collect(self.dist, self.sources)
        for target in self.targets:
            self.write_gates(target)
        self.finish()
        self.assertTrue(self.manifest()["passed"])

        # No upgrade notes after an earlier release; a missing inventory
        # document; a document still listed as not written that now exists.
        changelog = self.checkout / "CHANGELOG.md"
        changelog.write_text(CHANGELOG.replace("### Upgrade notes", "### Changed"), encoding="utf-8")
        (self.checkout / "docs/reference/errors.md").unlink()
        (self.checkout / "SECURITY.md").write_text("# Security\n", encoding="utf-8")
        problems = self.manifest()["problems"]
        self.assertIn("the 1.2.0 section of CHANGELOG.md has no `### Upgrade notes` part", problems)
        self.assertIn("docs/reference/errors.md is in the R1 docs inventory but missing", problems)
        self.assertIn("SECURITY.md is written; remove it from docs.notWritten in release-gates.json", problems)

        # The first release needs no upgrade notes; a version without notes fails.
        evidence = release.manifest(self.dist, self.gates, COMMIT, "1.1.0", root=self.checkout)
        self.assertEqual(evidence["docs"]["upgradeNotes"], "first release")
        evidence = release.manifest(self.dist, self.gates, COMMIT, "1.3.0", root=self.checkout)
        self.assertFalse(evidence["docs"]["releaseNotes"])
        self.assertIn("no docs snapshot (release.py docs-snapshot)", evidence["problems"])

    def with_installers(self):
        """The release as the package jobs leave it: archives, the MSI and the PKG."""
        for directory, name in ((self.sources[0], "portos-wifedive-1.2.0-windows-x64.msi"), (self.sources[1], "portos-1.2.0-macos-arm64.pkg")):
            (directory / name).write_bytes(name.encode())
            release.package.record_checksum(directory / "SHA256SUMS", directory / name)
        release.collect(self.dist, self.sources)
        for target in self.targets:
            self.write_gates(target)
        self.finish()

    def sign(self, target, status="signed", sha256=None, **props):
        """A signing job's record, as scripts/signing.py verify writes it."""
        kinds = {"windows-x64": ("zip", "msi"), "macos-arm64": ("zip", "pkg")}[target]
        default = {"signed": True} if target == "windows-x64" else {"signed": True, "notarized": True}
        artifacts = {}
        for ext in kinds:
            name = f"portos-wifedive-1.2.0-{target}.{ext}" if ext == "msi" else f"portos-1.2.0-{target}.{ext}"
            entry = dict(default, stapled=True) if ext == "pkg" else dict(default)
            entry.update(props.get(ext, {}))
            entry["sha256"] = sha256 or hashlib.sha256((self.dist / name).read_bytes()).hexdigest()
            entry["verification"] = [f"checked {name}"]
            artifacts[name] = entry
        signing = self.root / "signing"
        signing.mkdir(exist_ok=True)
        record = {"target": target, "status": status, "artifacts": artifacts}
        if status == "failed":
            record["reason"] = "the MSI is not signed"
        (signing / f"{target}.json").write_text(json.dumps(record), encoding="utf-8")

    def signed_manifest(self, sign_jobs, version="1.2.0"):
        return release.manifest(self.dist, self.gates, COMMIT, version, root=self.checkout, signing_dir=self.root / "signing", sign_jobs=sign_jobs)

    def test_an_unsigned_release_is_a_pre_release_and_says_what_is_unsigned(self):
        self.with_installers()
        # A pull request's dry run: the signing jobs are skipped.
        evidence = self.signed_manifest({"windows-x64": "skipped", "macos-arm64": "skipped"})
        self.assertTrue(evidence["passed"], evidence["problems"])
        self.assertEqual(evidence["signing"], {t: "skipped: only a pushed tag signs" for t in ("windows-x64", "macos-arm64")})
        for a in evidence["artifacts"]:
            self.assertEqual((a["signed"], a["notarized"], a["stapled"], a["verification"]), (False, False, False, None), a["name"])
        signing = evidence["notShipped"]["signing"]
        self.assertTrue(signing.startswith("artifact signing and notarization: "))
        for missing in ("Windows archive's executables", "the MSI", "macOS archive's executables", "the PKG"):
            self.assertIn(missing, signing)
        install = evidence["notShipped"]["install"]
        self.assertIn("the signed MSI (", install)
        self.assertIn("the signed, notarized PKG (", install)
        self.assertIn("release.json.sig", evidence["notShipped"]["signatures"])
        self.assertEqual(evidence["release"]["prerelease"], True)
        self.assertIn("not every Windows and macOS artifact is signed and notarized (notShipped.signing)", evidence["release"]["reasons"])

        # A tag without the signing secrets: the jobs succeed and sign nothing.
        evidence = self.signed_manifest({"windows-x64": "success", "macos-arm64": "success"})
        self.assertTrue(evidence["passed"], evidence["problems"])
        self.assertTrue(evidence["signing"]["windows-x64"].startswith("not set up"))
        self.assertTrue(evidence["release"]["prerelease"])
        # Without signing jobs (an older workflow, or locally): not run.
        self.assertEqual(self.manifest()["signing"], {"windows-x64": "not run", "macos-arm64": "not run"})

    def test_a_fully_signed_release_may_be_a_full_release(self):
        self.with_installers()
        self.sign("windows-x64")
        self.sign("macos-arm64")
        evidence = self.signed_manifest({"windows-x64": "success", "macos-arm64": "success"})
        self.assertTrue(evidence["passed"], evidence["problems"])
        self.assertEqual(evidence["signing"], {"windows-x64": "signed", "macos-arm64": "signed"})
        found = {a["name"]: a for a in evidence["artifacts"]}
        self.assertTrue(found["portos-wifedive-1.2.0-windows-x64.msi"]["signed"])
        self.assertFalse(found["portos-wifedive-1.2.0-windows-x64.msi"]["notarized"])
        pkg = found["portos-1.2.0-macos-arm64.pkg"]
        self.assertEqual((pkg["signed"], pkg["notarized"], pkg["stapled"]), (True, True, True))
        self.assertEqual(pkg["verification"], ["checked portos-1.2.0-macos-arm64.pkg"])
        # Linux, the SBOMs and the docs are not signed by these jobs.
        self.assertFalse(found["portos-1.2.0-linux-amd64.zip"]["signed"])
        self.assertFalse(found["portos-1.2.0-windows-x64.cdx.json"]["signed"])
        # Nothing to list: the signing entry is dropped and the installers' signing with it.
        self.assertNotIn("signing", evidence["notShipped"])
        config = json.loads(release.GATES_FILE.read_text(encoding="utf-8"))
        self.assertEqual(evidence["notShipped"]["install"], config["notShipped"]["install"])
        self.assertEqual(evidence["release"], {"prerelease": False, "reasons": []})
        # A pre-release version stays a pre-release however it is signed.
        artifacts = [dict(a) for a in evidence["artifacts"]]
        records = release.signing_records(self.root / "signing")
        _, _, kind, _ = release.apply_signing(artifacts, config, "1.3.0-rc.1", records, {})
        self.assertEqual(kind, {"prerelease": True, "reasons": ["1.3.0-rc.1 is a pre-release version"]})

    def test_a_partly_signed_release_lists_only_what_is_missing(self):
        self.with_installers()
        self.sign("windows-x64")
        # The PKG is signed and notarized, but its ticket is not stapled.
        self.sign("macos-arm64", pkg={"stapled": False})
        evidence = self.signed_manifest({"windows-x64": "success", "macos-arm64": "success"})
        signing = evidence["notShipped"]["signing"]
        self.assertEqual(signing, "artifact signing and notarization: the PKG is not signed with Developer ID, notarized and stapled")
        self.assertNotIn("MSI", evidence["notShipped"]["install"])
        self.assertIn("PKG", evidence["notShipped"]["install"])
        self.assertTrue(evidence["release"]["prerelease"])

        # Only Windows signed: everything macOS is listed.
        (self.root / "signing" / "macos-arm64.json").unlink()
        evidence = self.signed_manifest({"windows-x64": "success", "macos-arm64": "success"})
        self.assertTrue(evidence["passed"], evidence["problems"])
        self.assertNotIn("Windows", evidence["notShipped"]["signing"])
        self.assertIn("macOS archive", evidence["notShipped"]["signing"])
        self.assertTrue(evidence["release"]["prerelease"])

    def test_signing_that_was_set_up_but_failed_fails_the_release(self):
        self.with_installers()
        self.sign("windows-x64", status="failed", msi={"signed": False})
        evidence = self.signed_manifest({"windows-x64": "failure", "macos-arm64": "cancelled"})
        self.assertFalse(evidence["passed"])
        self.assertIn("windows-x64: signing failed: the MSI is not signed", evidence["problems"])
        self.assertIn("macos-arm64: signing failed: the signing job ended cancelled", evidence["problems"])

        # A record for other bytes (the unsigned files were collected) counts for nothing.
        self.sign("windows-x64", sha256="0" * 64)
        evidence = self.signed_manifest({"windows-x64": "success", "macos-arm64": "skipped"})
        self.assertIn("portos-1.2.0-windows-x64.zip: the signing record is for other bytes", evidence["problems"])
        self.assertFalse(any(a["signed"] for a in evidence["artifacts"]))

        # An installer that was not built is missing, not signed.
        (self.root / "signing" / "windows-x64.json").unlink()
        release.collect(self.root / "no-msi", [target_dir(self.root / "again", t) for t in self.targets])
        evidence = release.manifest(self.root / "no-msi", self.gates, COMMIT, "1.2.0", root=self.checkout)
        self.assertIn("no msi for windows-x64 was built", evidence["notShipped"]["signing"])

    def test_the_manifest_command_prints_and_summarises_the_signing(self):
        self.with_installers()
        self.sign("windows-x64")
        summary = self.root / "summary.md"
        args = ("manifest", str(self.dist), "--gates", str(self.gates), "--commit", COMMIT, "--version", "1.2.0", "--root", str(self.checkout))
        jobs = json.dumps({"windows-x64": "success", "macos-arm64": "skipped"})
        code, out, err = run(*args, "--signing", str(self.root / "signing"), "--sign-jobs", jobs, "--summary", str(summary))
        self.assertEqual(code, 0, err)
        lines = summary.read_text(encoding="utf-8").splitlines()
        self.assertIn("- signing windows-x64: signed", lines)
        self.assertIn("- signing macos-arm64: skipped: only a pushed tag signs", lines)
        self.assertIn("- portos-wifedive-1.2.0-windows-x64.msi: signed", lines)
        self.assertIn("- portos-1.2.0-macos-arm64.pkg: unsigned", lines)
        self.assertTrue(lines[-1].startswith("- draft as a pre-release: not every"))
        self.assertIn("release: signing windows-x64: signed", out)

    def test_the_docs_inventory_matches_the_docs_plan(self):
        plan = (REPO / "docs" / "docs-plan.md").read_text(encoding="utf-8")
        inventory = json.loads(release.GATES_FILE.read_text(encoding="utf-8"))["docs"]
        for doc in inventory["required"]:
            self.assertIn(Path(doc).name, plan, f"{doc} is not in the docs plan's layout")
        for doc, reason in inventory["notWritten"].items():
            self.assertIn(doc, inventory["required"])
            self.assertFalse((REPO / doc).exists(), f"{doc} exists; remove it from notWritten")
            self.assertTrue(reason.strip())


class FakeActions:
    """The GitHub Actions REST API as ci_tests reads it, on a fake clock:
    each poll's sleep advances the clock, and `script` changes the state
    at a given time."""

    RUNS = "repos/o/r/actions/workflows/ci.yml/runs?"

    def __init__(self):
        self.now = 0.0
        self.runs = []
        self.jobs = {}
        self.calls = []
        self.script = {}
        self.fail = False

    def clock(self):
        return self.now

    def sleep(self, seconds):
        self.now += seconds
        for at in sorted(self.script):
            if at <= self.now:
                self.script.pop(at)(self)

    def api(self, path):
        self.calls.append(path)
        if self.fail:
            raise release.Failed(f"gh api {path}: HTTP 502")
        if path.startswith(self.RUNS):
            return {"workflow_runs": self.runs}
        run_id = int(path.split("/runs/")[1].split("/")[0])
        return {"jobs": self.jobs.get(run_id, [])}

    def add_run(self, run_id, created="2026-12-11T08:00:00Z"):
        self.runs.append({"id": run_id, "created_at": created, "html_url": f"https://ci/runs/{run_id}"})
        self.jobs[run_id] = [
            {"name": name, "status": "queued", "conclusion": None, "html_url": f"https://ci/runs/{run_id}/job/{i}", "run_attempt": 1}
            for i, name in enumerate(release.CI_TEST_JOBS.values())
        ]

    def finish(self, run_id, conclusion="success", only=None):
        for job in self.jobs[run_id]:
            if only is None or job["name"] == only:
                job.update(status="completed", conclusion=conclusion)

    def gates(self, event="pull_request", **kwargs):
        targets = list(release.CI_TEST_JOBS)
        return release.ci_tests(
            self.api, "o/r", COMMIT, event, targets, clock=self.clock, sleep=self.sleep, log=lambda _: None, **kwargs
        )


class CiTests(unittest.TestCase):
    """The rust-tests and python-tests gates come from ci.yml's test jobs
    for the commit (release.py ci-tests)."""

    def test_every_release_target_has_a_ci_test_job(self):
        targets = json.loads(release.GATES_FILE.read_text(encoding="utf-8"))["targets"]
        self.assertEqual(sorted(release.CI_TEST_JOBS), sorted(targets))
        ci = (REPO / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
        for name in release.CI_TEST_JOBS.values():
            os_name = name.removeprefix("test (").removesuffix(")")
            self.assertIn(os_name, ci)

    def test_waits_for_the_jobs_and_passes_on_success_with_their_urls(self):
        fake = FakeActions()
        fake.add_run(7)
        fake.script[60] = lambda f: f.finish(7)
        results = fake.gates()
        self.assertEqual({r["outcome"] for r in results.values()}, {"success"})
        evidence = results["windows-x64"]["evidence"]
        self.assertEqual(evidence["run"], "https://ci/runs/7")
        self.assertEqual(evidence["job"], "https://ci/runs/7/job/1")
        self.assertEqual((evidence["commit"], evidence["event"], evidence["conclusion"]), (COMMIT, "pull_request", "success"))
        self.assertIn(f"head_sha={COMMIT}&event=pull_request", fake.calls[0])
        self.assertGreaterEqual(fake.now, 60)

    def test_a_tag_uses_mains_push_run_and_the_newest_run(self):
        fake = FakeActions()
        fake.add_run(1, created="2026-12-11T08:00:00Z")
        fake.add_run(2, created="2026-12-11T09:00:00Z")
        fake.finish(1, "failure")
        fake.finish(2)
        results = fake.gates(event="push")
        self.assertIn("event=push&per_page=20&branch=main", fake.calls[0])
        self.assertEqual(results["linux-amd64"]["evidence"]["run"], "https://ci/runs/2")
        self.assertEqual(results["linux-amd64"]["outcome"], "success")

    def test_a_failed_or_cancelled_job_fails_only_its_target(self):
        fake = FakeActions()
        fake.add_run(7)
        fake.finish(7)
        fake.finish(7, "failure", only="test (windows-latest)")
        fake.finish(7, "cancelled", only="test (macos-latest)")
        results = fake.gates()
        self.assertEqual({t: r["outcome"] for t, r in results.items()}, {"linux-amd64": "success", "windows-x64": "failure", "macos-arm64": "failure"})
        self.assertEqual(results["macos-arm64"]["evidence"]["conclusion"], "cancelled")

    def test_no_run_for_the_commit_fails_every_target(self):
        fake = FakeActions()
        results = fake.gates(appear_s=180, interval_s=20)
        self.assertEqual({r["outcome"] for r in results.values()}, {"failure"})
        self.assertIn(f"no ci.yml pull_request run for {COMMIT}", results["linux-amd64"]["evidence"]["error"])
        self.assertLess(fake.now, 240)
        # A deadline shorter than the wait for the run ends the wait.
        fake = FakeActions()
        self.assertEqual({r["outcome"] for r in fake.gates(deadline_s=30).values()}, {"failure"})
        self.assertLess(fake.now, 60)

    def test_jobs_unfinished_at_the_deadline_fail(self):
        fake = FakeActions()
        fake.add_run(7)
        fake.finish(7, only="test (ubuntu-24.04)")
        results = fake.gates(deadline_s=120, interval_s=20)
        self.assertEqual(results["linux-amd64"]["outcome"], "success")
        self.assertEqual(results["windows-x64"]["outcome"], "failure")
        self.assertIn("did not finish within 2 minutes", results["windows-x64"]["evidence"]["error"])
        self.assertLess(fake.now, 160)

    def test_api_errors_are_retried_then_fail(self):
        fake = FakeActions()
        fake.add_run(7)
        fake.finish(7)
        fake.fail = True
        fake.script[40] = lambda f: setattr(f, "fail", False)
        self.assertEqual({r["outcome"] for r in fake.gates().values()}, {"success"})

        fake = FakeActions()
        fake.fail = True
        results = fake.gates(appear_s=60)
        self.assertIn("HTTP 502", results["windows-x64"]["evidence"]["error"])


if __name__ == "__main__":
    unittest.main()
