"""The standalone CLI archive (`scripts/package.py`, release plan §6).

The archive must be reproducible, and its checksum must be recorded. A
reader must be able to install from it: extract it, `portos init`,
install the bundled plugin and control it with the extracted binary. That
is the archive half of the docs-driven install test (test plan §8a),
without signing.

Needs a cargo build (`cargo build --workspace`); skipped without one.
"""

import contextlib
import hashlib
import io
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
import unittest.mock
import zipfile
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts"))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import codex_fixture  # noqa: E402
import package  # noqa: E402
import release  # noqa: E402

TARGET = Path(os.environ.get("CARGO_TARGET_DIR", REPO / "target"))
PROFILE = "debug"
WORKERS = [name for _, _, binaries in package.bundled_plugins(package.host_platform()) for name in binaries]
PORTOS = TARGET / PROFILE / f"portos{package.EXE}"
BUILT = all((TARGET / PROFILE / f"{name}{package.EXE}").is_file() for name in ["portos", *WORKERS])


def fake_agents(into: Path) -> Path:
    """assets/agents with small stand-ins for the models and character packs
    (CI checks out without Git LFS), and a catalog that names them."""
    catalog = json.loads((package.AGENTS / "agents.json").read_text(encoding="utf-8"))
    into.mkdir(parents=True)
    for agent in catalog["agents"]:
        if agent.get("model"):
            (into / agent["id"]).mkdir()
            if agent["model"].get("format") == "character":
                assets = []
                for name in ("character.js", "portrait.png", "poster.png"):
                    part = f"{name} stand-in for {agent['id']}".encode()
                    (into / agent["id"] / name).write_bytes(part)
                    assets.append({"path": name, "bytes": len(part), "sha256": hashlib.sha256(part).hexdigest()})
                data = json.dumps({"format": 1, "assets": assets}).encode()
            else:
                data = f"glTF stand-in for {agent['id']}".encode()
            (into / agent["id"] / agent["model"]["file"]).write_bytes(data)
            agent["model"].update(bytes=len(data), sha256=hashlib.sha256(data).hexdigest())
    (into / "agents.json").write_text(json.dumps(catalog), encoding="utf-8")
    shutil.copy(package.AGENTS / "NOTICE.md", into / "NOTICE.md")
    return into


def run_package(*args):
    out, err = io.StringIO(), io.StringIO()
    with unittest.mock.patch("urllib.request.urlopen", side_effect=AssertionError("packaging tests must use cached Codex fixtures")):
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = package.main(list(args))
    return code, out.getvalue(), err.getvalue()


@unittest.skipUnless(PORTOS.is_file(), "run `cargo build --workspace` first")
class VersionTests(unittest.TestCase):
    def test_the_packaging_scripts_read_the_cargo_version(self):
        # package.py, package_msi.py, package_deb.py and package_pkg.py all
        # name the archive or installer after built_version; `--version`
        # ends with the build stamp, so they must not parse that.
        cargo = release.workspace_version(REPO / "Cargo.toml")
        self.assertEqual(package.built_version(PORTOS), cargo)
        long = subprocess.run([str(PORTOS), "--version"], capture_output=True, text=True, check=True, timeout=60).stdout
        self.assertTrue(long.startswith(f"portos {cargo} ("), long)
        self.assertIn("built", long)


# The reading dictionaries' notices (third_party/portos-ruby-data).
RUBY_NOTICES = ["IPADIC-COPYING", "NOTICE.md", "PHRASE-PINYIN-DATA-LICENSE", "SOURCES", "UNICODE-LICENSE"]


@unittest.skipUnless(BUILT, "run `cargo build --workspace` first")
class PackageTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.agents = fake_agents(self.tmp / "agents")
        # A stand-in for the pinned Codex, already in its cache: nothing is downloaded.
        self.codex = codex_fixture.codex_args(*codex_fixture.fake_release(self.tmp / "codex"))

    def pack(self, out, *args):
        return run_package("--profile", PROFILE, "--target-dir", str(TARGET), "--out", str(out), "--agents", str(self.agents), *self.codex, *args)

    def build(self, out):
        code, stdout, err = self.pack(out)
        self.assertEqual(code, 0, err)
        archive = Path(stdout.strip())
        self.assertTrue(archive.is_file(), stdout)
        return archive

    def extract(self, archive, into):
        if archive.suffix == ".zip":
            with zipfile.ZipFile(archive) as z:
                z.extractall(into)
        else:
            with tarfile.open(archive) as t:
                if hasattr(tarfile, "data_filter"):
                    t.extractall(into, filter="data")
                else:
                    t.extractall(into)
        roots = list(into.iterdir())
        self.assertEqual(len(roots), 1, roots)
        return roots[0]

    def test_layout_checksum_and_reproducibility(self):
        first = self.build(self.tmp / "a")
        second = self.build(self.tmp / "b")
        self.assertEqual(first.read_bytes(), second.read_bytes(), "the archive is not reproducible")
        self.assertRegex(first.name, r"^portos-\d+\.\d+\.\d+.*-[a-z]+-[a-z0-9]+\.(zip|tar\.gz)$")
        digest = hashlib.sha256(first.read_bytes()).hexdigest()
        self.assertEqual((self.tmp / "a" / "SHA256SUMS").read_text(encoding="utf-8"), f"{digest}  {first.name}\n")
        self.assertEqual(run_package("--verify", str(self.tmp / "a"))[0], 0)

        root = self.extract(first, self.tmp / "x")
        self.assertIn(first.name, (root.name + ".zip", root.name + ".tar.gz"))
        names = sorted(str(p.relative_to(root)).replace(os.sep, "/") for p in root.rglob("*") if p.is_file())
        exe = package.EXE
        expected = [f"portos{exe}", f"wifedive{exe}", "WIFEDIVE.md", "README.md", "plugins/computer-use/config.schema.json", "plugins/computer-use/plugin.toml"]
        if package.host_platform().startswith("macos-"):
            expected += ["portos-mac-backend", "plugins/computer-use/bin/portos-mac-backend"]
            self.assertEqual((root / "portos-mac-backend").read_bytes(), (root / "plugins/computer-use/bin/portos-mac-backend").read_bytes())
        expected.append(f"plugins/computer-use/bin/portos-computer-use-worker{exe}")
        if not package.host_platform().startswith("linux-"):
            # The RTC receiver ships on Windows and macOS.
            expected += ["plugins/rtc-receiver/config.schema.json", "plugins/rtc-receiver/plugin.toml"]
            expected.append(f"plugins/rtc-receiver/bin/portos-rtc-receiver-worker{exe}")
            # The Wifedive plugin ships on Windows only.
            if package.host_platform().startswith("windows-"):
                expected += ["plugins/wifedive/config.schema.json", "plugins/wifedive/plugin.toml"]
                expected.append(f"plugins/wifedive/bin/portos-skydive-worker{exe}")
            # So does the agent, with its avatar window beside its worker.
            expected += ["plugins/agent/config.schema.json", "plugins/agent/plugin.toml"]
            expected += [f"plugins/agent/bin/portos-agent-worker{exe}", f"plugins/agent/bin/portos-avatar{exe}"]
            # With the notices of the reading dictionaries the worker compiles in.
            expected += [f"plugins/agent/licenses/{name}" for name in RUBY_NOTICES]
            # And the pinned Codex beside the worker, with its licence and notice.
            expected += [f"plugins/agent/bin/codex{exe}", f"plugins/agent/bin/codex-code-mode-host{exe}"]
            expected += ["plugins/agent/licenses/codex/LICENSE", "plugins/agent/licenses/codex/NOTICE"]
            # And the tray launcher, beside `portos`, with the agents' models.
            expected.append(f"portos-tray{exe}")
            expected += ["agents/NOTICE.md", "agents/shibu/model.vrm", "agents/shino/model.vrm", "agents/vita/model.vrm"]
            # Claudia's character pack: its manifest and the files it lists.
            expected += ["agents/claudia/character.json", "agents/claudia/character.js", "agents/claudia/portrait.png", "agents/claudia/poster.png"]
        expected += [p.name for p in REPO.glob("LICENSE*") if p.is_file()]
        if exe:
            expected.append("portosw.exe")
        self.assertEqual(names, sorted(expected))
        for agent in ("vita", "shibu", "shino"):
            model = root / "agents" / agent / "model.vrm"
            if model.exists():
                self.assertEqual(model.read_bytes(), (self.agents / agent / "model.vrm").read_bytes())
        codex = root / "plugins" / "agent" / "bin" / f"codex{exe}"
        if codex.exists():
            # Unpacked from the verified archive for this platform.
            self.assertEqual(codex.read_bytes(), codex_fixture.stand_in("codex", package.host_platform()))
        if os.name != "nt":
            self.assertTrue(os.access(root / "portos", os.X_OK))
            for name in WORKERS + (["codex", "codex-code-mode-host"] if codex.exists() else []):
                self.assertTrue(any(os.access(p, os.X_OK) for p in root.glob(f"plugins/*/bin/{name}")), name)

    @unittest.skipIf(package.host_platform().startswith("linux-"), "Linux archives have no agents")
    def test_the_models_must_be_the_real_files(self):
        model = self.agents / "vita" / "model.vrm"
        model.write_bytes(b"version https://git-lfs.github.com/spec/v1\noid sha256:0\nsize 1\n")
        code, _, err = self.pack(self.tmp / "d")
        self.assertEqual((code, "git lfs pull" in err), (1, True), err)
        model.write_bytes(b"glTF something else")
        code, _, err = self.pack(self.tmp / "d")
        self.assertEqual((code, "SHA-256" in err), (1, True), err)

    @unittest.skipIf(package.host_platform().startswith("linux-"), "Linux archives have no agent plugin, so no Codex")
    def test_an_invalid_codex_pin_fails(self):
        pin = Path(self.codex[1])
        text = pin.read_text(encoding="utf-8")
        pin.write_text(text.replace("[assets.linux-arm64]", "[assets.linux-other]"), encoding="utf-8")
        code, _, err = self.pack(self.tmp / "d")
        self.assertEqual((code, "invalid codex.release" in err), (1, True), err)
        self.assertFalse((self.tmp / "d").exists(), "nothing is written")

    def test_a_character_packs_files_must_be_the_real_files(self):
        portrait = self.agents / "claudia" / "portrait.png"
        self.assertEqual(package.agent_problems(self.agents), [])
        portrait.write_bytes(b"version https://git-lfs.github.com/spec/v1\noid sha256:0\nsize 1\n")
        problems = package.agent_problems(self.agents)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("git lfs pull", problems[0])
        portrait.write_bytes(b"portrait.png stand-in for claudiA")
        self.assertIn("SHA-256", " ".join(package.agent_problems(self.agents)))
        portrait.unlink()
        self.assertIn("missing", " ".join(package.agent_problems(self.agents)))

    def test_rebuilding_replaces_the_checksum_line(self):
        out = self.tmp / "dist"
        (out).mkdir()
        (out / "SHA256SUMS").write_text("0" * 64 + "  other.zip\n", encoding="utf-8")
        archive = self.build(out)
        self.build(out)
        lines = (out / "SHA256SUMS").read_text(encoding="utf-8").splitlines()
        self.assertEqual(sorted(line.split("  ")[1] for line in lines), sorted([archive.name, "other.zip"]))

    def test_install_and_control_from_the_archive(self):
        root = self.extract(self.build(self.tmp / "dist"), self.tmp / "x")
        home = self.tmp / "home"
        env = dict(os.environ, PORTOS_HOME=str(home), PORTOS_LOG="warn")

        def portos(*args):
            done = subprocess.run([str(root / f"portos{package.EXE}"), *args], env=env, capture_output=True, text=True, timeout=120)
            self.assertEqual(done.returncode, 0, f"portos {' '.join(args)}\n{done.stdout}{done.stderr}")
            return done.stdout

        self.assertRegex(portos("--version"), r"^portos \d+\.\d+\.\d+")
        self.assertFalse((root / f"skydive{package.EXE}").exists())
        self.assertEqual((root / "WIFEDIVE.md").read_bytes(), package.WIFEDIVE_GUIDE.read_bytes())
        cli = str(root / f"wifedive{package.EXE}")
        self.assertRegex(subprocess.check_output([cli, "--version"], text=True, timeout=30), r"^wifedive \d+\.")
        subprocess.run([cli, "run", "--application", "ring", "--simulate", "--no-agent",
                        "--session-id", "packaged", "--store", str(self.tmp / "store"), "--macro", "nod"],
                       check=True, capture_output=True, timeout=30)
        portos("init")
        portos("plugin", "install", "--from", str(root / "plugins" / "computer-use"))
        if not package.host_platform().startswith("linux-"):
            # What `portos agent setup` installs: the manifest must name
            # the worker where the archive put it.
            portos("plugin", "install", "--from", str(root / "plugins" / "agent"))
            self.assertIn("agent", portos("plugin", "list"))
        (home / "config" / "instances.d" / "computer.toml").write_text(
            'schema_version = 1\n[instance]\nid = "computer"\nplugin = "computer-use"\nversion = "0.1.0"\n'
            '[config]\nbackend = "fake"\nallowed_apps = ["fixture-app"]\n',
            encoding="utf-8",
        )
        self.assertIn("Configuration is valid (1 instance)", portos("config", "validate"))
        self.assertIn("computer", portos("devices", "list"))
        portos("devices", "control", "computer", "computer-use", "start-session")


class VerifyTests(unittest.TestCase):
    """`--verify` (test plan R01, the checksum half), on hand-made files."""

    def setUp(self):
        self.dir = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.dir, True)
        for name in ("portos-0.1.0-linux-amd64.tar.gz", "portos-0.1.0-windows-x64.zip"):
            (self.dir / name).write_bytes(name.encode())
            package.record_checksum(self.dir / "SHA256SUMS", self.dir / name)

    def verify(self):
        return run_package("--verify", str(self.dir))

    def test_a_matching_release_verifies(self):
        code, out, err = self.verify()
        self.assertEqual(code, 0, err)
        self.assertIn("matches", out)

    def test_a_changed_archive_fails(self):
        (self.dir / "portos-0.1.0-windows-x64.zip").write_bytes(b"tampered")
        code, _, err = self.verify()
        self.assertEqual(code, 1)
        self.assertIn("portos-0.1.0-windows-x64.zip does not match its checksum", err)

    def test_missing_unlisted_and_duplicate_files_fail(self):
        (self.dir / "portos-0.1.0-linux-amd64.tar.gz").unlink()
        (self.dir / "portos-0.1.0-macos-arm64.tar.gz").write_bytes(b"x")
        sums = self.dir / "SHA256SUMS"
        lines = sums.read_text(encoding="utf-8").splitlines()
        sums.write_text("\n".join(lines + [lines[-1], "not a checksum line"]) + "\n", encoding="utf-8")
        code, _, err = self.verify()
        self.assertEqual(code, 1)
        self.assertIn("portos-0.1.0-linux-amd64.tar.gz is listed but missing", err)
        self.assertIn("portos-0.1.0-macos-arm64.tar.gz is not listed in SHA256SUMS", err)
        self.assertIn("portos-0.1.0-windows-x64.zip is listed twice", err)
        self.assertIn("line 4 is malformed", err)

    def test_no_checksum_file_fails(self):
        (self.dir / "SHA256SUMS").unlink()
        code, _, err = self.verify()
        self.assertEqual(code, 1)
        self.assertIn("SHA256SUMS is missing", err)


class UsageTests(unittest.TestCase):
    def test_unknown_platform_is_a_usage_error(self):
        code, _, err = run_package("--platform", "plan9-mips")
        self.assertEqual(code, 2)
        self.assertIn("unknown platform", err)

    def test_another_systems_platform_is_refused(self):
        other = "linux-amd64" if package.host_platform().startswith("windows") else "windows-x64"
        code, _, err = run_package("--platform", other)
        self.assertEqual(code, 2)
        self.assertIn("build and package on that system", err)

    def test_missing_build_names_the_command(self):
        with tempfile.TemporaryDirectory() as empty:
            codex = codex_fixture.codex_args(*codex_fixture.fake_release(Path(empty) / "codex"))
            code, _, err = run_package("--target-dir", empty, "--profile", "release", "--out", empty, *codex)
        self.assertEqual(code, 1)
        self.assertIn("sh scripts/build_wifedive.sh release --workspace", err)


if __name__ == "__main__":
    unittest.main()
