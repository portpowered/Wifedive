"""Package-manager manifests (`scripts/package_managers.py`, release plan
§6, test plan I17): they name exactly the checksummed archives of the
release directory, and refuse to guess the publisher. Installing through
Homebrew or winget is an install test on a clean machine, not this."""

import contextlib
import hashlib
import io
import re
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts"))
import package_managers  # noqa: E402

try:
    import yaml
except ImportError:  # CI's plain Python has no PyYAML
    yaml = None

BASE = "https://github.com/portpowered/portos-wifedive/releases/download/v1.2.0"
PLATFORMS = {"windows-x64": "zip", "macos-arm64": "tar.gz", "linux-amd64": "tar.gz", "linux-arm64": "tar.gz"}


def run(*args):
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = package_managers.main(list(args))
    return code, out.getvalue(), err.getvalue()


class ManifestTests(unittest.TestCase):
    def setUp(self):
        self.dist = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.dist, True)
        lines = []
        self.sha = {}
        for platform_name, ext in PLATFORMS.items():
            name = f"portos-1.2.0-{platform_name}.{ext}"
            (self.dist / name).write_bytes(platform_name.encode())
            self.sha[platform_name] = hashlib.sha256(platform_name.encode()).hexdigest()
            lines.append(f"{self.sha[platform_name]}  {name}")
        # A .deb in the same directory is not an archive for these.
        (self.dist / "portos_1.2.0_amd64.deb").write_bytes(b"deb")
        lines.append(f"{hashlib.sha256(b'deb').hexdigest()}  portos_1.2.0_amd64.deb")
        (self.dist / "SHA256SUMS").write_text("\n".join(sorted(lines, key=lambda l: l.split("  ")[1])) + "\n", encoding="utf-8")

    def test_the_formula_names_each_archive_under_its_platform_block(self):
        code, out, err = run("homebrew", str(self.dist), "--base-url", BASE + "/", "--version", "1.2.0")
        self.assertEqual(code, 0, err)
        formula = Path(out.strip()).read_text(encoding="utf-8")
        self.assertTrue(formula.startswith("# Generated"))
        self.assertIn('version "1.2.0"', formula)
        self.assertIn('license any_of: ["MIT", "Apache-2.0"]', formula)
        blocks = re.findall(r"  (on_\w+) do\n((?:    .*\n)+?)  end\n", formula)
        self.assertEqual([b[0] for b in blocks], ["on_macos", "on_linux"])
        macos, linux = blocks[0][1], blocks[1][1]
        self.assertIn(f'url "{BASE}/portos-1.2.0-macos-arm64.tar.gz"', macos)
        self.assertIn(f'sha256 "{self.sha["macos-arm64"]}"', macos)
        self.assertNotIn("on_intel", macos, "no macos-x64 archive, so no Intel block")
        self.assertRegex(linux, rf'on_intel do\n\s+url "{re.escape(BASE)}/portos-1.2.0-linux-amd64.tar.gz"\n\s+sha256 "{self.sha["linux-amd64"]}"')
        self.assertRegex(linux, rf'on_arm do\n\s+url "{re.escape(BASE)}/portos-1.2.0-linux-arm64.tar.gz"')
        self.assertNotIn(".deb", formula)
        self.assertNotIn("windows", formula)
        self.assertIn('bin.install "portos"', formula)
        self.assertIn('bin.install "wifedive"', formula)
        self.assertIn('bin.install "portos-mac-backend" if OS.mac?', formula)
        self.assertIn('(lib/"portos/managed").write "homebrew\\n"', formula, "`portos update` leaves the install to brew")
        self.assertIn("brew upgrade portos", formula, "the caveats steer away from `portos update`")
        # Balanced blocks: every `do` and `def` has its `end`.
        opens = len(re.findall(r"\bdo\n|^\s*(class|def) ", formula, re.M))
        self.assertEqual(opens, len(re.findall(r"^\s*end$", formula, re.M)))

    def test_winget_manifests_name_the_windows_archive_and_portable_commands(self):
        manifests = self.dist.parent / (self.dist.name + "-manifests")
        self.addCleanup(shutil.rmtree, manifests, True)
        code, out, err = run(
            "winget",
            str(self.dist),
            "--base-url",
            BASE,
            "--version",
            "1.2.0",
            "--identifier",
            "Example.PortOS",
            "--publisher",
            "Example Inc.",
            "--output",
            str(manifests),
        )
        self.assertEqual(code, 0, err)
        self.assertEqual({Path(p).parent for p in out.split()}, {manifests / "winget"})
        self.assertFalse((self.dist / "winget").exists(), "--output keeps the release directory as it was")
        files = {Path(p).name: Path(p).read_text(encoding="utf-8") for p in out.split()}
        self.assertEqual(set(files), {"Example.PortOS.yaml", "Example.PortOS.installer.yaml", "Example.PortOS.locale.en-US.yaml"})
        installer = files["Example.PortOS.installer.yaml"]
        self.assertIn(f'InstallerSha256: "{self.sha["windows-x64"].upper()}"', installer)
        self.assertIn(f'InstallerUrl: "{BASE}/portos-1.2.0-windows-x64.zip"', installer)
        if yaml is None:
            self.skipTest("PyYAML is not installed; the manifests were checked as text")
        parsed = {name: yaml.safe_load(text) for name, text in files.items()}
        for manifest in parsed.values():
            self.assertEqual((manifest["PackageIdentifier"], manifest["PackageVersion"]), ("Example.PortOS", "1.2.0"))
            self.assertEqual(manifest["ManifestVersion"], "1.6.0")
        inst = parsed["Example.PortOS.installer.yaml"]
        self.assertEqual((inst["InstallerType"], inst["NestedInstallerType"]), ("zip", "portable"))
        self.assertEqual(
            [(f["RelativeFilePath"], f["PortableCommandAlias"]) for f in inst["NestedInstallerFiles"]],
            [("portos-1.2.0-windows-x64\\portos.exe", "portos"), ("portos-1.2.0-windows-x64\\portosw.exe", "portosw"),
             ("portos-1.2.0-windows-x64\\wifedive.exe", "wifedive")],
        )
        self.assertEqual(inst["Installers"][0]["Architecture"], "x64")
        locale = parsed["Example.PortOS.locale.en-US.yaml"]
        self.assertEqual((locale["Publisher"], locale["License"], locale["PackageLocale"]), ("Example Inc.", "MIT OR Apache-2.0", "en-US"))
        self.assertEqual(parsed["Example.PortOS.yaml"]["DefaultLocale"], "en-US")

    def test_bad_inputs_are_refused(self):
        cases = [
            (["homebrew", str(self.dist), "--base-url", "http://example.com", "--version", "1.2.0"], "https://"),
            (["homebrew", str(self.dist), "--base-url", BASE, "--version", "9.9.9"], "no macOS archive"),
            (["winget", str(self.dist), "--base-url", BASE, "--version", "1.2.0", "--identifier", "PortOS", "--publisher", "X"], "Publisher.Package"),
            (["winget", str(self.dist), "--base-url", BASE, "--version", "1.2.0", "--identifier", "A.B", "--publisher", " "], "--publisher"),
        ]
        for args, message in cases:
            code, _, err = run(*args)
            self.assertEqual(code, 1, args)
            self.assertIn(message, err, args)
        # A tampered archive fails before anything is written.
        (self.dist / "portos-1.2.0-macos-arm64.tar.gz").write_bytes(b"changed")
        code, _, err = run("homebrew", str(self.dist), "--base-url", BASE, "--version", "1.2.0")
        self.assertEqual(code, 1)
        self.assertIn("does not match its checksum", err)
        self.assertFalse((self.dist / "homebrew").exists())
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            package_managers.main(["winget", str(self.dist), "--base-url", BASE])


if __name__ == "__main__":
    unittest.main()
