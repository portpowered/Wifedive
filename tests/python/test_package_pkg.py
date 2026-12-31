"""The macOS package (`scripts/package_pkg.py`, release plan §6).

Stages from a fake build directory, so it runs on any host: the payload
layout and modes, the LaunchDaemon plist, and that the plist, the install
scripts and the uninstaller agree on the label, home and user. `sh -n`
and shellcheck read the scripts where installed; `pkgbuild` builds the
package on macOS. Installing it (I14, test plan §8 macOS checks) needs a
clean macOS VM and is not automated yet.
"""

import contextlib
import io
import os
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
import unittest.mock
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts"))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import codex_fixture  # noqa: E402
import package_pkg  # noqa: E402

MACOS = REPO / "packaging" / "macos"
SHELL_SCRIPTS = [MACOS / "scripts" / "preinstall", MACOS / "scripts" / "postinstall", MACOS / "uninstall.sh"]


def shell_value(script: Path, name: str) -> str:
    m = re.search(rf'^{name}="?([^"\n]+)"?$', script.read_text(encoding="utf-8"), re.M)
    assert m, f"{name} not set in {script.name}"
    return m.group(1)


def run(*args):
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = package_pkg.main(list(args))
    return code, out.getvalue(), err.getvalue()


class PkgTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.build = self.tmp / "target" / "release"
        self.build.mkdir(parents=True)
        for name in ("portos-mac-backend", "wifedive", "portos-tray"):
            (self.build / name).write_bytes(name.encode())
        (self.build / "portos").write_bytes(b"\xcf\xfa\xed\xfe portos\r\n")
        for worker in ("portos-computer-use-worker", "portos-rtc-receiver-worker", "portos-agent-worker", "portos-avatar"):
            (self.build / worker).write_bytes(b"\xcf\xfa\xed\xfe " + worker.encode())
        # A stand-in for the pinned Codex, already in its cache: nothing is downloaded.
        self.pin, self.cache = codex_fixture.fake_release(self.tmp / "codex")
        self.codex = codex_fixture.codex_args(self.pin, self.cache)

    def stage(self, platform_name="macos-arm64"):
        self.assertEqual(package_pkg.package.provision_codex(platform_name, self.build, self.cache, self.pin), [])
        return package_pkg.stage(self.build, self.tmp / "work", platform_name, self.cache, self.pin)

    def test_the_payload_and_scripts_are_staged_with_their_modes(self):
        root, scripts, modes = self.stage()
        files = sorted(p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_file())
        self.assertEqual(
            files,
            [
                "Library/LaunchDaemons/com.portoperatingsystem.portos.daemon.plist",
                "usr/local/bin/portos",
                "usr/local/bin/portos-mac-backend",
                "usr/local/bin/portos-tray",
                "usr/local/bin/wifedive",
                "usr/local/lib/portos/managed",
                "usr/local/lib/portos/plugins/agent/bin/codex",
                "usr/local/lib/portos/plugins/agent/bin/codex-code-mode-host",
                "usr/local/lib/portos/plugins/agent/bin/portos-agent-worker",
                "usr/local/lib/portos/plugins/agent/bin/portos-avatar",
                "usr/local/lib/portos/plugins/agent/config.schema.json",
                "usr/local/lib/portos/plugins/agent/licenses/IPADIC-COPYING",
                "usr/local/lib/portos/plugins/agent/licenses/NOTICE.md",
                "usr/local/lib/portos/plugins/agent/licenses/PHRASE-PINYIN-DATA-LICENSE",
                "usr/local/lib/portos/plugins/agent/licenses/SOURCES",
                "usr/local/lib/portos/plugins/agent/licenses/UNICODE-LICENSE",
                "usr/local/lib/portos/plugins/agent/licenses/codex/LICENSE",
                "usr/local/lib/portos/plugins/agent/licenses/codex/NOTICE",
                "usr/local/lib/portos/plugins/agent/plugin.toml",
                "usr/local/lib/portos/plugins/computer-use/bin/portos-computer-use-worker",
                "usr/local/lib/portos/plugins/computer-use/bin/portos-mac-backend",
                "usr/local/lib/portos/plugins/computer-use/config.schema.json",
                "usr/local/lib/portos/plugins/computer-use/plugin.toml",
                "usr/local/lib/portos/plugins/rtc-receiver/bin/portos-rtc-receiver-worker",
                "usr/local/lib/portos/plugins/rtc-receiver/config.schema.json",
                "usr/local/lib/portos/plugins/rtc-receiver/plugin.toml",
                "usr/local/lib/portos/uninstall.sh",
                "usr/local/share/doc/portos/README.md",
                "usr/local/share/doc/portos/WIFEDIVE.md",
            ],
        )
        self.assertEqual(sorted(p.name for p in scripts.iterdir()), ["postinstall", "preinstall"])
        modes = dict(modes)
        executable = {p for p, m in modes.items() if m == 0o755}
        self.assertEqual(
            executable,
            {
                "usr/local/bin/portos",
                "usr/local/bin/portos-mac-backend",
                "usr/local/bin/portos-tray",
                "usr/local/bin/wifedive",
                "usr/local/lib/portos/plugins/agent/bin/codex",
                "usr/local/lib/portos/plugins/agent/bin/codex-code-mode-host",
                "usr/local/lib/portos/plugins/agent/bin/portos-agent-worker",
                "usr/local/lib/portos/plugins/agent/bin/portos-avatar",
                "usr/local/lib/portos/plugins/computer-use/bin/portos-computer-use-worker",
                "usr/local/lib/portos/plugins/computer-use/bin/portos-mac-backend",
                "usr/local/lib/portos/plugins/rtc-receiver/bin/portos-rtc-receiver-worker",
                "usr/local/lib/portos/uninstall.sh",
                "scripts/preinstall",
                "scripts/postinstall",
            },
        )
        if os.name == "posix":
            for path, mode in modes.items():
                on_disk = (scripts.parent / path) if path.startswith("scripts/") else (root / path)
                self.assertEqual(on_disk.stat().st_mode & 0o777, mode, path)
        # Binaries are copied byte for byte; text from the checkout is LF.
        self.assertEqual((root / "usr/local/bin/portos").read_bytes(), b"\xcf\xfa\xed\xfe portos\r\n")
        for text in [scripts / "postinstall", scripts / "preinstall", root / "usr/local/lib/portos/uninstall.sh"]:
            self.assertNotIn(b"\r\n", text.read_bytes(), text)
        self.assertEqual((root / "usr/local/lib/portos/managed").read_text(), "pkg\n")
        # Each architecture's package has that architecture's Codex.
        codex = root / "usr/local/lib/portos/plugins/agent/bin/codex"
        self.assertEqual(codex.read_bytes(), codex_fixture.stand_in("codex", "macos-arm64"))
        # Staging again starts clean.
        (root / "stale").write_text("x")
        root, _, _ = self.stage("macos-x64")
        self.assertFalse((root / "stale").exists())
        self.assertEqual(codex.read_bytes(), codex_fixture.stand_in("codex", "macos-x64"))

    def test_the_daemon_plist_scripts_and_uninstaller_agree(self):
        plist = plistlib.loads((MACOS / f"{package_pkg.LABEL}.plist").read_bytes())
        self.assertEqual(plist["Label"], package_pkg.LABEL)
        program, *args = plist["ProgramArguments"]
        self.assertEqual(program, "/usr/local/bin/portos")
        self.assertIn(program.lstrip("/"), [p for p, _, _ in package_pkg.contents(self.build)])
        self.assertEqual(args[:2], ["daemon", "--home"])
        home = args[2]
        self.assertEqual(home, "/Library/Application Support/PortOS", "the architecture plan §5 system home")
        self.assertEqual((plist["UserName"], plist["GroupName"]), ("_portos", "_portos"))
        self.assertEqual(plist["WorkingDirectory"], home)
        self.assertEqual(plist["Umask"], 0o027)
        self.assertTrue(plist["RunAtLoad"])
        self.assertEqual(plist["KeepAlive"], {"SuccessfulExit": False}, "restarts on failure, like the systemd unit")
        log_dir = os.path.dirname(plist["StandardErrorPath"])
        for script in SHELL_SCRIPTS:
            self.assertEqual(shell_value(script, "LABEL"), package_pkg.LABEL, script.name)
        for script in (MACOS / "scripts" / "postinstall", MACOS / "uninstall.sh"):
            self.assertEqual(shell_value(script, "HOME_DIR"), home, script.name)
            self.assertEqual(shell_value(script, "NAME"), plist["UserName"], script.name)
            self.assertEqual(shell_value(script, "LOG_DIR"), log_dir, script.name)
        self.assertEqual(shell_value(MACOS / "uninstall.sh", "IDENTIFIER"), package_pkg.IDENTIFIER)
        self.assertNotEqual(package_pkg.LABEL, "com.portoperatingsystem.portos", "the per-user LaunchAgent's label")
        # The uninstaller removes everything the payload installs.
        uninstall = (MACOS / "uninstall.sh").read_text(encoding="utf-8")
        for path, _, _ in package_pkg.contents(self.build):
            removed = re.findall(r"rm -r?f ([^\n]+)", uninstall)
            words = " ".join(removed).replace("$LABEL", package_pkg.LABEL).replace('"', "")
            self.assertTrue(any(("/" + path).startswith(w) for w in words.split()), f"uninstall.sh leaves /{path}")

    def test_the_scripts_are_posix_shell(self):
        for script in SHELL_SCRIPTS:
            text = script.read_text(encoding="utf-8")
            self.assertTrue(text.startswith("#!/bin/sh\n"), script.name)
            self.assertIn("\nset -e\n", text, script.name)
        sh = shutil.which("sh")
        if sh is None:
            self.skipTest("no sh on this host")
        for script in SHELL_SCRIPTS:
            result = subprocess.run([sh, "-n", str(script)], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, f"{script.name}: {result.stderr}")
        shellcheck = shutil.which("shellcheck")
        if shellcheck:
            result = subprocess.run([shellcheck, "--shell=sh", *map(str, SHELL_SCRIPTS)], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout)

    def test_pkgbuild_is_asked_for_a_component_package_rooted_at_slash(self):
        cmd = package_pkg.pkgbuild_command(Path("r"), Path("s"), "1.2.3-rc.1", Path("o.pkg"))
        self.assertEqual(cmd[0], "pkgbuild")
        options = dict(zip(cmd[1:-1:2], cmd[2:-1:2]))
        self.assertEqual(
            options,
            {
                "--root": "r",
                "--scripts": "s",
                "--identifier": "com.portoperatingsystem.portos",
                "--version": "1.2.3-rc.1",
                "--install-location": "/",
                "--ownership": "recommended",
            },
        )
        self.assertEqual(cmd[-1], "o.pkg")

    def test_main_refuses_other_hosts_and_missing_builds(self):
        target = str(self.tmp / "target")
        code, _, err = run("--platform", "linux-amd64", "--target-dir", target)
        self.assertEqual((code, "not linux-amd64" in err), (2, True))
        with unittest.mock.patch("shutil.which", return_value=None):
            code, _, err = run("--platform", "macos-arm64", "--target-dir", target)
        self.assertEqual((code, "pkgbuild is not installed" in err), (2, True))
        code, out, err = run("--platform", "macos-arm64", "--target-dir", target, "--stage-only", *self.codex)
        self.assertEqual(code, 0, err)
        self.assertEqual(Path(out.strip()), self.tmp / "target" / "pkg" / "macos-arm64")
        self.assertTrue((Path(out.strip()) / "root/usr/local/bin/portos").is_file())
        (self.build / "portos").unlink()
        code, _, err = run("--platform", "macos-arm64", "--target-dir", target, "--stage-only", *self.codex)
        self.assertEqual((code, "missing" in err), (1, True))

    @unittest.skipUnless(shutil.which("pkgbuild") and shutil.which("pkgutil"), "pkgbuild is macOS-only")
    def test_pkgbuild_builds_it(self):
        out = self.tmp / "dist"
        code, stdout, err = run(
            "--platform", package_pkg.PLATFORMS[0], "--target-dir", str(self.tmp / "target"), "--out", str(out), "--version", "1.2.3", *self.codex
        )
        self.assertEqual(code, 0, err)
        pkg = Path(stdout.strip())
        self.assertEqual(pkg.name, f"portos-1.2.3-{package_pkg.PLATFORMS[0]}.pkg")
        files = subprocess.run(["pkgutil", "--payload-files", str(pkg)], capture_output=True, text=True, check=True).stdout
        self.assertIn("./usr/local/bin/portos", files)
        self.assertIn(f"./Library/LaunchDaemons/{package_pkg.LABEL}.plist", files)
        self.assertIn(pkg.name, (out / "SHA256SUMS").read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
