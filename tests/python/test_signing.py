"""Release signing (`scripts/signing.py`, release plan §6): what the signing
jobs sign, how they sign it on macOS, and the record of what `verify`
found, which `release.py manifest` turns into the evidence.

The OS tools (Get-AuthenticodeSignature, codesign, spctl, pkgutil,
stapler) are faked: the records here rest on their canned answers. On
Windows, one test checks Get-AuthenticodeSignature for real, on a signed
and an unsigned file.
"""

import contextlib
import hashlib
import io
import json
import os
import plistlib
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts"))
import package  # noqa: E402
import package_msi  # noqa: E402
import package_pkg  # noqa: E402
import release  # noqa: E402
import signing  # noqa: E402

VERSION = "1.2.0"
WINDOWS_EXES = sorted(
    [
        "portos.exe",
        "portosw.exe",
        "wifedive.exe",
        "portos-tray.exe",
        "portos-computer-use-worker.exe",
        "portos-rtc-receiver-worker.exe",
        "portos-skydive-worker.exe",
        "portos-agent-worker.exe",
        "portos-avatar.exe",
    ]
)
MACOS_BINARIES = sorted(
    ["portos", "wifedive", "portos-mac-backend", "portos-tray", "portos-computer-use-worker", "portos-rtc-receiver-worker", "portos-agent-worker", "portos-avatar"]
)


def run_cli(*args):
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = signing.main(list(args))
    return code, out.getvalue(), err.getvalue()


def done(returncode=0, stdout="", stderr=""):
    return subprocess.CompletedProcess([], returncode, stdout, stderr)


def windows_dist(root: Path) -> Path:
    """A windows-x64 release directory: the archive and the MSI."""
    dist = root / "dist"
    dist.mkdir(parents=True)
    with zipfile.ZipFile(dist / f"portos-{VERSION}-windows-x64.zip", "w") as z:
        top = f"portos-{VERSION}-windows-x64"
        for name in WINDOWS_EXES:
            folder = "plugins/x/bin/" if "worker" in name or "avatar" in name else ""
            z.writestr(f"{top}/{folder}{name}", b"MZ" + name.encode())
        z.writestr(f"{top}/README.md", b"readme")
    (dist / f"portos-wifedive-{VERSION}-windows-x64.msi").write_bytes(b"msi")
    for name in (f"portos-{VERSION}-windows-x64.zip", f"portos-wifedive-{VERSION}-windows-x64.msi"):
        package.record_checksum(dist / "SHA256SUMS", dist / name)
    return dist


def macos_dist(root: Path) -> Path:
    """A macos-arm64 release directory: the archive and the PKG."""
    dist = root / "dist"
    dist.mkdir(parents=True)
    files = [(name, root / name, True) for name in MACOS_BINARIES] + [("README.md", root / "README.md", False)]
    for name, path, _ in files:
        path.write_bytes(b"\xcf\xfa\xed\xfe" + name.encode())
    package.write_tar(dist / f"portos-{VERSION}-macos-arm64.tar.gz", f"portos-{VERSION}-macos-arm64", files, 0)
    (dist / f"portos-{VERSION}-macos-arm64.pkg").write_bytes(b"xar!")
    for name in (f"portos-{VERSION}-macos-arm64.tar.gz", f"portos-{VERSION}-macos-arm64.pkg"):
        package.record_checksum(dist / "SHA256SUMS", dist / name)
    return dist


class FakeWindows:
    """Get-AuthenticodeSignature, as `signing.authenticode` runs it."""

    def __init__(self, unsigned=()):
        self.unsigned = set(unsigned)
        self.seen = []

    def __call__(self, command, env=None, **_):
        name = Path(env["PORTOS_SIGNED_FILE"]).name
        self.seen.append(name)
        assert "Get-AuthenticodeSignature" in command[-1], command
        if name in self.unsigned:
            return done(stdout=json.dumps({"status": "NotSigned", "type": "None", "message": "not signed", "signer": None, "timestamped": False}))
        return done(stdout=json.dumps({"status": "Valid", "type": "Authenticode", "message": "ok", "signer": "CN=Port OS", "timestamped": True}))


SIGNED_DISPLAY = """Executable=/tmp/x
Identifier=portos
Format=Mach-O thin (arm64)
CodeDirectory v=20500 size=1234 flags=0x10000(runtime) hashes=30+7 location=embedded
Signature size=9000
Authority=Developer ID Application: Port OS (TEAM123456)
Authority=Developer ID Certification Authority
Authority=Apple Root CA
Timestamp=11 Dec 2026 at 12:00:00
TeamIdentifier=TEAM123456
"""

PKG_SIGNATURE = """Package "portos.pkg":
   Status: signed by a developer certificate issued by Apple for distribution
   Notarization: trusted by the Apple notary service
   Signed with a trusted timestamp on: 2026-12-11 12:00:00 +0000
   Certificate Chain:
    1. Developer ID Installer: Port OS (TEAM123456)
"""


class FakeMac:
    """codesign, spctl, pkgutil and stapler, as `signing.verify` runs them on
    macOS; each answer can be turned bad."""

    def __init__(self, no_runtime=(), rejected=(), unstapled=False, pkg_unsigned=False, pkg_missing=()):
        self.no_runtime, self.rejected = set(no_runtime), set(rejected)
        self.unstapled, self.pkg_unsigned = unstapled, pkg_unsigned
        self.pkg_missing = set(pkg_missing)
        self.calls = []

    def __call__(self, command, **_):
        self.calls.append(command)
        tool, path = command[0], Path(command[-1])
        if tool == "codesign" and "--verify" in command:
            return done()
        if tool == "codesign" and "--display" in command:
            text = SIGNED_DISPLAY
            if path.name in self.no_runtime:
                text = text.replace("flags=0x10000(runtime)", "flags=0x0(none)")
            return done(stderr=text)
        if tool == "spctl":
            if path.name in self.rejected:
                return done(3, stderr=f"{path}: rejected\nsource=Unnotarized Developer ID\n")
            return done(stderr=f"{path}: accepted\nsource=Notarized Developer ID\norigin=Developer ID Application: Port OS (TEAM123456)\n")
        if command[:2] == ["pkgutil", "--check-signature"]:
            if self.pkg_unsigned:
                return done(1, stdout=f'Package "{path.name}":\n   Status: no signature\n')
            return done(stdout=PKG_SIGNATURE)
        if command[:2] == ["pkgutil", "--expand-full"]:
            # The payload as package_pkg.py lays it out.
            for installed, _, mode in package_pkg.contents(Path("build")):
                if mode == 0o755 and "/bin/" in f"/{installed}" and Path(installed).name not in self.pkg_missing:
                    target = path / "Payload" / installed
                    target.parent.mkdir(parents=True, exist_ok=True)
                    target.write_bytes(b"\xcf\xfa\xed\xfe")
            return done()
        if command[:3] == ["xcrun", "stapler", "validate"]:
            return done(65 if self.unstapled else 0)
        raise AssertionError(f"unexpected command {command}")


def write_notary(root: Path, archive="Accepted", pkg="Accepted") -> Path:
    notary = root / "notary"
    notary.mkdir()
    for kind, status in (("archive", archive), ("pkg", pkg)):
        (notary / f"{kind}.json").write_text(json.dumps({"id": f"{kind}-id", "status": status, "message": "done"}), encoding="utf-8")
    return notary


class WhatIsSigned(unittest.TestCase):
    def test_the_binaries_are_every_executable_the_archive_and_installers_ship(self):
        self.assertEqual(signing.binaries("windows-x64"), WINDOWS_EXES)
        self.assertEqual(signing.binaries("macos-arm64"), MACOS_BINARIES)
        self.assertEqual(signing.binaries("linux-amd64"), ["portos", "portos-computer-use-worker", "wifedive"])
        # The MSI's executables (its staged .exe files).
        msi = sorted(Path(path).name for path, _ in package_msi.contents(Path("build")) if path.endswith(".exe"))
        # The Codex beside the agent worker comes signed by OpenAI.
        codex = signing.signed_by_publisher("windows-x64")
        self.assertEqual(codex, ["codex-code-mode-host.exe", "codex.exe"])
        self.assertEqual(signing.signed_by_publisher("linux-amd64"), [])
        self.assertEqual(msi, sorted(WINDOWS_EXES + codex))
        # The PKG ships the same executables as the archive.
        pkg = {Path(path).name for path, _, mode in package_pkg.contents(Path("build")) if mode == 0o755 and not path.endswith(".sh")}
        self.assertEqual(pkg, set(MACOS_BINARIES) | set(signing.signed_by_publisher("macos-arm64")))
        # This host's archive: every executable in it.
        host = package.host_platform()
        if host in package.PLATFORMS:
            archive = sorted(Path(name).name for name, _, executable in package.contents(Path("build")) if executable)
            duplicates = ["portos-mac-backend"] if host.startswith("macos-") else []
            self.assertEqual(archive, sorted(signing.binaries(host) + signing.signed_by_publisher(host) + duplicates))

    def test_stage_copies_them_and_refuses_a_missing_one(self):
        with tempfile.TemporaryDirectory() as tmp:
            build = Path(tmp) / "build"
            build.mkdir()
            for name in WINDOWS_EXES + ["portos-fake-codex.exe"]:
                (build / name).write_bytes(name.encode())
            code, out, err = run_cli("stage", "windows-x64", str(build), str(Path(tmp) / "out"), "--extra", "portos-fake-codex.exe")
            self.assertEqual(code, 0, err)
            self.assertEqual(sorted(p.name for p in (Path(tmp) / "out").iterdir()), sorted(WINDOWS_EXES + ["portos-fake-codex.exe"]))
            code, out, _ = run_cli("binaries", "windows-x64", "--dir", str(build))
            self.assertEqual(out.splitlines(), [str((build / name).resolve()) for name in WINDOWS_EXES])
            (build / "portos-avatar.exe").unlink()
            code, _, err = run_cli("stage", "windows-x64", str(build), str(Path(tmp) / "again"))
            self.assertEqual(code, 1)
            self.assertIn("portos-avatar.exe", err)

    def test_entitlements_are_only_what_the_hardened_runtime_needs(self):
        found = {p.stem: plistlib.loads(p.read_bytes()) for p in signing.ENTITLEMENTS.glob("*.plist")}
        # The microphone for the wake word and voice calls; the camera only for the avatar's page.
        self.assertEqual(
            found,
            {
                "portos-agent-worker": {"com.apple.security.device.audio-input": True},
                "portos-avatar": {"com.apple.security.device.audio-input": True, "com.apple.security.device.camera": True},
            },
        )
        self.assertTrue(set(found) <= set(MACOS_BINARIES))


class Codesign(unittest.TestCase):
    def test_every_executable_gets_the_hardened_runtime_a_timestamp_and_its_entitlements(self):
        with tempfile.TemporaryDirectory() as tmp:
            for name in MACOS_BINARIES:
                (Path(tmp) / name).write_bytes(b"bin")
            calls = []
            signed = signing.codesign("macos-arm64", Path(tmp), "Developer ID Application: X (T)", "/k.keychain-db", lambda c, **_: calls.append(c) or done())
            self.assertEqual(signed, MACOS_BINARIES)
            for command in calls:
                self.assertEqual(command[:6], ["codesign", "--force", "--options", "runtime", "--timestamp", "--sign"])
                self.assertIn("--keychain", command)
                name = Path(command[-1]).name
                entitled = "--entitlements" in command
                self.assertEqual(entitled, name in ("portos-agent-worker", "portos-avatar"), name)
            with self.assertRaises(signing.Failed):
                signing.codesign("macos-arm64", Path(tmp), "", "", lambda c, **_: done())
            with self.assertRaisesRegex(signing.Failed, "codesign portos: no identity"):
                signing.codesign("macos-arm64", Path(tmp), "X", "", lambda c, **_: done(1, stderr="no identity"))


class Verify(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def test_windows_every_executable_and_the_msi_are_authenticode_signed(self):
        dist = windows_dist(self.root)
        fake = FakeWindows()
        record = signing.verify(dist, "windows-x64", run=fake)
        self.assertEqual(record["status"], "signed", record.get("reason"))
        self.assertEqual(sorted(fake.seen), sorted(WINDOWS_EXES + [f"portos-wifedive-{VERSION}-windows-x64.msi"]))
        archive = record["artifacts"][f"portos-{VERSION}-windows-x64.zip"]
        self.assertTrue(archive["signed"])
        self.assertEqual(archive["sha256"], hashlib.sha256((dist / f"portos-{VERSION}-windows-x64.zip").read_bytes()).hexdigest())
        self.assertIn("Get-AuthenticodeSignature portos.exe: Valid, Authenticode, timestamped, signer CN=Port OS", archive["verification"])
        self.assertTrue(record["artifacts"][f"portos-wifedive-{VERSION}-windows-x64.msi"]["signed"])

    def test_windows_an_unsigned_executable_fails_the_record(self):
        dist = windows_dist(self.root)
        record = signing.verify(dist, "windows-x64", run=FakeWindows(unsigned=["portosw.exe"]))
        self.assertEqual(record["status"], "failed")
        self.assertFalse(record["artifacts"][f"portos-{VERSION}-windows-x64.zip"]["signed"])
        self.assertTrue(record["artifacts"][f"portos-wifedive-{VERSION}-windows-x64.msi"]["signed"])
        self.assertIn(f"portos-{VERSION}-windows-x64.zip is not signed", record["reason"])

    def test_windows_an_archive_without_an_executable_fails(self):
        dist = windows_dist(self.root)
        with zipfile.ZipFile(dist / f"portos-{VERSION}-windows-x64.zip", "w") as z:
            z.writestr("portos/portos.exe", b"MZ")
        package.record_checksum(dist / "SHA256SUMS", dist / f"portos-{VERSION}-windows-x64.zip")
        record = signing.verify(dist, "windows-x64", run=FakeWindows())
        self.assertEqual(record["status"], "failed")
        self.assertIn("lacks portos-agent-worker.exe", record["reason"])

    def test_macos_signed_notarized_and_stapled(self):
        dist = macos_dist(self.root)
        fake = FakeMac()
        record = signing.verify(dist, "macos-arm64", write_notary(self.root), run=fake)
        self.assertEqual(record["status"], "signed", record.get("reason"))
        archive = record["artifacts"][f"portos-{VERSION}-macos-arm64.tar.gz"]
        self.assertEqual((archive["signed"], archive["notarized"]), (True, True))
        self.assertIn("notarytool submission archive-id: Accepted", archive["verification"])
        self.assertIn(
            "codesign portos-avatar: valid, Developer ID Application: Port OS (TEAM123456), hardened runtime, timestamped", archive["verification"]
        )
        self.assertIn("spctl --assess --type install portos: accepted; source=Notarized Developer ID", archive["verification"])
        pkg = record["artifacts"][f"portos-{VERSION}-macos-arm64.pkg"]
        self.assertEqual((pkg["signed"], pkg["notarized"], pkg["stapled"]), (True, True, True))
        self.assertIn("stapler validate: the ticket is stapled", pkg["verification"])
        self.assertTrue(any(check.startswith(f"codesign portos-{VERSION}-macos-arm64.pkg/portos-agent-worker: valid") for check in pkg["verification"]))
        # Every executable in the archive and in the package was checked.
        displayed = sorted(Path(c[-1]).name for c in fake.calls if c[:2] == ["codesign", "--display"])
        self.assertEqual(displayed, sorted(MACOS_BINARIES * 2))

    def test_macos_what_is_missing_fails_and_says_so(self):
        cases = [
            (FakeMac(no_runtime=["portos-avatar"]), {}, f"portos-{VERSION}-macos-arm64.tar.gz is not signed"),
            (FakeMac(rejected=["portos"]), {}, f"portos-{VERSION}-macos-arm64.tar.gz is not notarized"),
            (FakeMac(), {"archive": "Invalid"}, f"portos-{VERSION}-macos-arm64.tar.gz is not notarized"),
            (FakeMac(unstapled=True), {}, f"portos-{VERSION}-macos-arm64.pkg is not stapled"),
            (FakeMac(pkg_unsigned=True), {}, f"portos-{VERSION}-macos-arm64.pkg is not signed, notarized"),
            (FakeMac(pkg_missing=["portos-tray"]), {}, f"portos-{VERSION}-macos-arm64.pkg lacks portos-tray"),
        ]
        for i, (fake, notary, reason) in enumerate(cases):
            with self.subTest(reason=reason):
                root = self.root / str(i)
                dist = macos_dist(root)
                record = signing.verify(dist, "macos-arm64", write_notary(root, **notary), run=fake)
                self.assertEqual(record["status"], "failed")
                self.assertIn(reason, record["reason"])
        # Without notarytool's results nothing counts as notarized.
        dist = macos_dist(self.root / "no-notary")
        record = signing.verify(dist, "macos-arm64", None, run=FakeMac())
        self.assertIn("notarytool: no submission for the archive", record["artifacts"][f"portos-{VERSION}-macos-arm64.tar.gz"]["verification"])
        self.assertFalse(record["artifacts"][f"portos-{VERSION}-macos-arm64.pkg"]["notarized"])

    def test_a_missing_artifact_and_an_unknown_target_fail(self):
        dist = windows_dist(self.root)
        (dist / f"portos-wifedive-{VERSION}-windows-x64.msi").unlink()
        (dist / "SHA256SUMS").write_text(
            "".join(line + "\n" for line in (dist / "SHA256SUMS").read_text(encoding="utf-8").splitlines() if not line.endswith(".msi")),
            encoding="utf-8",
        )
        record = signing.verify(dist, "windows-x64", run=FakeWindows())
        self.assertIn("no msi for windows-x64", record["reason"])
        with self.assertRaises(signing.Failed):
            signing.verify(dist, "linux-amd64", run=FakeWindows())

    def test_the_cli_writes_the_record_and_fails_unless_signed(self):
        dist = windows_dist(self.root)
        record_file = self.root / "signed" / "record.json"
        code, out, err = run_cli("verify", str(dist), "--target", "windows-x64", "--record", str(record_file))
        # The real Get-AuthenticodeSignature (or none, off Windows) on stand-in bytes: never signed.
        self.assertEqual(code, 1)
        record = json.loads(record_file.read_text(encoding="utf-8"))
        self.assertEqual(record["status"], "failed")
        self.assertIn("unsigned", out)
        # A later failure keeps verify's own reason; without a record it writes one.
        code, _, _ = run_cli("failed", "--target", "windows-x64", "--record", str(record_file), "--reason", "a step failed")
        self.assertEqual((code, json.loads(record_file.read_text(encoding="utf-8"))["reason"]), (0, record["reason"]))
        other = self.root / "other.json"
        run_cli("failed", "--target", "windows-x64", "--record", str(other), "--reason", "a step failed")
        self.assertEqual(json.loads(other.read_text(encoding="utf-8")), {"target": "windows-x64", "status": "failed", "reason": "a step failed", "artifacts": {}})

    def test_rehash_and_artifact(self):
        dist = windows_dist(self.root)
        msi = dist / f"portos-wifedive-{VERSION}-windows-x64.msi"
        msi.write_bytes(b"signed msi")
        self.assertIn(f"{msi.name} does not match its checksum", package.verify(dist))
        self.assertEqual(run_cli("rehash", str(dist), msi.name)[0], 0)
        self.assertEqual(package.verify(dist), [])
        code, out, _ = run_cli("artifact", str(dist), "--target", "windows-x64", "--kind", "msi")
        self.assertEqual((code, out.strip()), (0, str(msi.resolve())))
        self.assertEqual(run_cli("artifact", str(dist), "--target", "windows-x64", "--kind", "pkg")[0], 1)


class RecordIntoEvidence(unittest.TestCase):
    """The record `verify` writes is what `release.py manifest` reads."""

    def test_a_verified_record_marks_the_artifacts_signed_in_the_evidence(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dist = windows_dist(root / "w")
            record = signing.verify(dist, "windows-x64", run=FakeWindows())
            signing.write_record(root / "signing" / "windows-x64.json", record)
            artifacts = []
            for line in (dist / "SHA256SUMS").read_text(encoding="utf-8").splitlines():
                digest, name = line.split("  ", 1)
                kind, target = release.classify(name, ["windows-x64", "macos-arm64", "linux-amd64"])
                artifacts.append({"name": name, "kind": kind, "sha256": digest, "target": target})
            config = json.loads(release.GATES_FILE.read_text(encoding="utf-8"))
            records = release.signing_records(root / "signing")
            status, not_shipped, kind, problems = release.apply_signing(artifacts, config, VERSION, records, {"windows-x64": "success"})
            self.assertEqual(problems, [])
            self.assertEqual(status["windows-x64"], "signed")
            self.assertTrue(all(a["signed"] for a in artifacts))
            self.assertNotIn("Windows", not_shipped["signing"])
            self.assertNotIn("MSI", not_shipped["install"])
            self.assertTrue(kind["prerelease"], "the macOS files are not signed")


@unittest.skipUnless(os.name == "nt" and shutil.which("pwsh"), "Get-AuthenticodeSignature: Windows with PowerShell 7")
class RealAuthenticode(unittest.TestCase):
    def test_a_signed_and_an_unsigned_file(self):
        signed, check = signing.authenticode(Path(shutil.which("pwsh")))
        self.assertTrue(signed, check)
        self.assertIn("Valid, Authenticode, timestamped", check)
        with tempfile.TemporaryDirectory() as tmp:
            unsigned = Path(tmp) / "unsigned.exe"
            unsigned.write_bytes(b"MZ")
            signed, check = signing.authenticode(unsigned)
            self.assertFalse(signed, check)


if __name__ == "__main__":
    unittest.main()
