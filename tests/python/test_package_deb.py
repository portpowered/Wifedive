"""The Debian package (`scripts/package_deb.py`, release plan §6).

Builds from a fake build directory, so it runs on any host: the package
layout, control data and maintainer scripts are checked by reading the
.deb back. Where `dpkg-deb` is installed (Linux CI) it reads the package
too.
"""

import contextlib
import hashlib
import io
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
import unittest.mock
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts"))
import package_deb  # noqa: E402

MAINTAINER = "Release Engineering <release@example.invalid>"


def read_ar(data: bytes):
    """[(name, bytes)] from an ar archive, checking its framing."""
    assert data.startswith(b"!<arch>\n"), "not an ar archive"
    members, at = [], 8
    while at < len(data):
        header = data[at : at + 60]
        assert header[58:60] == b"`\n", f"bad header at {at}"
        name, size = header[:16].decode().strip(), int(header[48:58])
        members.append((name, data[at + 60 : at + 60 + size]))
        at += 60 + size + (size % 2)
    return members


def read_tar_gz(data: bytes):
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as t:
        return {m.name: (m, t.extractfile(m).read() if m.isfile() else None) for m in t.getmembers()}


class DebTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.build = self.tmp / "target" / "release"
        self.build.mkdir(parents=True)
        (self.build / "wifedive").write_bytes(b"cli")
        (self.build / "portos").write_bytes(b"\x7fELF portos")
        (self.build / "portos-computer-use-worker").write_bytes(b"\x7fELF worker")

    def make(self, out="dist", version="1.2.3-rc.1", mtime=315532800):
        return package_deb.build_deb(self.build, self.tmp / out, version, "amd64", mtime, MAINTAINER)

    def test_the_package_is_an_ar_of_version_control_and_data(self):
        deb = self.make()
        self.assertEqual(deb.name, "portos_1.2.3~rc.1_amd64.deb")
        members = read_ar(deb.read_bytes())
        self.assertEqual([n for n, _ in members], ["debian-binary", "control.tar.gz", "data.tar.gz"], "dpkg needs this order")
        self.assertEqual(members[0][1], b"2.0\n")

    def test_control_names_the_package_and_its_maintainer_scripts(self):
        members = dict(read_ar(self.make().read_bytes()))
        control = read_tar_gz(members["control.tar.gz"])
        fields = dict(line.split(": ", 1) for line in control["./control"][1].decode().splitlines() if not line.startswith(" "))
        self.assertEqual(fields["Package"], "portos")
        self.assertEqual(fields["Version"], "1.2.3~rc.1")
        self.assertEqual(fields["Architecture"], "amd64")
        self.assertEqual(fields["Maintainer"], MAINTAINER)
        self.assertIn("adduser", fields["Depends"])
        for script in package_deb.SCRIPTS:
            info, body = control[f"./{script}"]
            self.assertEqual(info.mode, 0o755, f"{script} must be executable")
            self.assertTrue(body.startswith(b"#!/bin/sh\n"), script)
            self.assertNotIn(b"\r", body, f"{script} must have Unix line endings")
        # Architecture plan §6: configuration in /etc/portos and the cache in
        # /var/cache/portos, named by the home's layout.toml.
        postinst = control["./postinst"][1].decode()
        self.assertIn('config_dir = "%s"\\ncache_dir = "%s"\\n', postinst)
        self.assertIn('[ ! -e "$HOME_DIR/config" ]', postinst, "an existing single-directory home keeps its layout")
        self.assertIn("rm -rf /var/lib/portos /etc/portos /var/cache/portos", control["./postrm"][1].decode())

        data = read_tar_gz(members["data.tar.gz"])
        sums = dict(reversed(line.split("  ", 1)) for line in control["./md5sums"][1].decode().splitlines())
        files = {name[2:]: body for name, (info, body) in data.items() if info.isfile()}
        self.assertEqual(set(sums), set(files), "md5sums lists every file")
        for path, body in files.items():
            self.assertEqual(sums[path], hashlib.md5(body).hexdigest(), path)  # noqa: S324

    def test_data_installs_the_binary_plugin_and_service(self):
        data = read_tar_gz(dict(read_ar(self.make().read_bytes()))["data.tar.gz"])
        self.assertEqual(data["./usr/bin/portos"][0].mode, 0o755)
        self.assertEqual(data["./usr/bin/portos"][1], b"\x7fELF portos")
        self.assertEqual(data["./usr/bin/wifedive"][1], b"cli")
        self.assertEqual(data["./usr/bin/wifedive"][0].mode, 0o755)
        self.assertIn("./usr/share/doc/portos/WIFEDIVE.md", data)
        self.assertNotIn("./usr/bin/skydive", data)
        worker = data["./usr/lib/portos/plugins/computer-use/bin/portos-computer-use-worker"]
        self.assertEqual(worker[0].mode, 0o755)
        self.assertIn("./usr/lib/portos/plugins/computer-use/plugin.toml", data)
        self.assertEqual(data["./usr/lib/portos/managed"][1], b"deb\n", "`portos update` leaves the install to APT")
        unit = data["./usr/lib/systemd/system/portos.service"][1].decode()
        self.assertIn("User=portos", unit)
        self.assertIn("ExecStart=/usr/bin/portos daemon --home /var/lib/portos", unit)
        self.assertIn("ReadWritePaths=-/etc/portos", unit, "ProtectSystem=full makes /etc read-only")
        self.assertIn("CacheDirectory=portos", unit)
        for name, (info, _) in data.items():
            self.assertEqual((info.uid, info.gid, info.uname), (0, 0, "root"), name)
            self.assertFalse(name.startswith("./var/"), "the home is made by postinst, not shipped")
        for parent in ("./usr", "./usr/lib/portos/plugins/computer-use/bin"):
            self.assertTrue(data[parent][0].isdir(), f"{parent} is listed")

    def test_the_package_is_reproducible(self):
        first = self.make("a").read_bytes()
        self.assertEqual(first, self.make("b").read_bytes())
        self.assertNotEqual(first, self.make("c", mtime=315532801).read_bytes(), "the timestamp comes from SOURCE_DATE_EPOCH")

    def test_versions_and_maintainers_are_checked(self):
        self.assertEqual(package_deb.deb_version("0.1.0"), "0.1.0")
        self.assertEqual(package_deb.deb_version("0.1.0-beta.2"), "0.1.0~beta.2")
        for bad in ("v0.1.0", "0.1", "0.1.0 rc"):
            with self.assertRaises(ValueError, msg=bad):
                package_deb.deb_version(bad)
        for bad in ("", "Port OS", "Port OS <nobody>", "<a@b>", "A <a@b>\nPackage: evil"):
            with self.assertRaises(ValueError, msg=bad):
                package_deb.control("0.1.0", "amd64", 1, bad)

    def test_main_needs_a_maintainer_and_a_linux_platform(self):
        def run(*args):
            err = io.StringIO()
            env = {k: v for k, v in os.environ.items() if k != "PORTOS_DEB_MAINTAINER"}
            with contextlib.redirect_stderr(err), unittest.mock.patch.dict(os.environ, env, clear=True):
                return package_deb.main(list(args)), err.getvalue()

        common = ["--target-dir", str(self.tmp / "target"), "--out", str(self.tmp / "out"), "--version", "0.1.0"]
        code, err = run("--platform", "linux-amd64", *common)
        self.assertEqual(code, 2)
        self.assertIn("--maintainer", err)
        code, err = run("--platform", "windows-x64", "--maintainer", MAINTAINER, *common)
        self.assertEqual(code, 2)
        self.assertIn("linux-amd64", err)

        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code, err = run("--platform", "linux-arm64", "--maintainer", MAINTAINER, *common)
        self.assertEqual(code, 0, err)
        deb = Path(out.getvalue().strip())
        self.assertEqual(deb.name, "portos_0.1.0_arm64.deb")
        sums = (self.tmp / "out" / "SHA256SUMS").read_text(encoding="utf-8")
        self.assertIn(f"{hashlib.sha256(deb.read_bytes()).hexdigest()}  {deb.name}", sums)

    @unittest.skipUnless(shutil.which("dpkg-deb"), "dpkg-deb is not installed")
    def test_dpkg_deb_reads_the_package(self):
        deb = self.make()
        info = subprocess.run(["dpkg-deb", "--info", str(deb)], capture_output=True, text=True, check=True).stdout
        self.assertIn("Package: portos", info)
        listing = subprocess.run(["dpkg-deb", "--contents", str(deb)], capture_output=True, text=True, check=True).stdout
        self.assertIn("./usr/bin/portos", listing)


if __name__ == "__main__":
    unittest.main()
