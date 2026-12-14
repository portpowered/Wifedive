"""The pinned Codex release (codex.release, scripts/codex_release.py,
codex_bump.py and lint_codex_pin.py).

The pin must be valid and cover every platform the release builds;
provisioning must download only what the cache lacks, check every byte
against the pin and unpack only the expected file; the bump must rewrite
every pinned value and nothing else; the lint must catch a release named
anywhere but the pin. No network: downloads come from codex_fixture.
"""

import hashlib
import io
import shutil
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts"))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import codex_bump  # noqa: E402
import codex_fixture  # noqa: E402
import codex_release  # noqa: E402
import lint_codex_pin  # noqa: E402
import package  # noqa: E402


class Served:
    """A download function that serves codex_fixture's assets and counts."""

    def __init__(self, served):
        self.served, self.fetched = dict(served), []

    def __call__(self, url, path):
        self.fetched.append(url.rsplit("/", 1)[1])
        if url not in self.served:
            raise codex_release.CodexError(f"download of {url} failed (HTTP 404)")
        Path(path).write_bytes(self.served[url])


class PinTests(unittest.TestCase):
    def test_the_repositorys_pin_is_valid_and_covers_every_platform(self):
        pin = codex_release.pinned()
        self.assertRegex(pin["tag"], r"^rust-v\d+\.\d+\.\d+$")
        self.assertEqual(pin["tag"], "rust-v" + pin["version"])
        self.assertEqual(sorted(pin["assets"]), sorted(package.PLATFORMS))
        for name, table in pin["assets"].items():
            self.assertEqual(sorted(table), sorted(codex_release.asset_name(p, name) for p in codex_release.PROGRAMS))
        self.assertEqual(codex_release.asset_name("codex", "windows-x64"), "codex-x86_64-pc-windows-msvc.exe.tar.gz")
        self.assertEqual(codex_release.member_name("codex-code-mode-host", "macos-arm64"), "codex-code-mode-host-aarch64-apple-darwin")

    def test_the_parser_reads_only_its_subset(self):
        self.assertEqual(
            codex_release.parse('# c\na = "1"\n[s.t]\n"k.x" = "2"\n'),
            {"a": "1", "s": {"t": {"k.x": "2"}}},
        )
        for bad in ('a = 1\n', 'a = "1"\na = "2"\n', "[s\n", 'a = "x\\"y"\n'):
            with self.assertRaises(codex_release.CodexError, msg=bad):
                codex_release.parse(bad)

    def test_an_invalid_pin_says_what_is_wrong(self):
        with tempfile.TemporaryDirectory() as tmp:
            text = codex_release.PIN.read_text(encoding="utf-8")
            pin = Path(tmp) / "codex.release"
            for old, new, said in (
                ('tag = "rust-v', 'tag = "v', "tag must be"),
                ('commit = "', 'commit = "x', "commit must be"),
                ("[assets.macos-x64]", "[assets.macos-other]", "[assets.<platform>]"),
                ('"NOTICE" = "', '"NOTICE" = "0', "[notices] values"),
            ):
                pin.write_text(text.replace(old, new, 1), encoding="utf-8")
                with self.assertRaises(codex_release.CodexError) as e:
                    codex_release.pinned(pin)
                self.assertIn(said, str(e.exception))


class ProvisionTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.pin, self.cache = codex_fixture.fake_release(self.tmp / "codex", cached=False)
        self.served = codex_fixture.assets()

    def test_it_downloads_what_the_cache_lacks_and_verifies_everything(self):
        download = Served(self.served)
        files = codex_release.provision("windows-x64", self.cache, self.pin, download)
        self.assertEqual(sorted(download.fetched), sorted(["LICENSE", "NOTICE", *(codex_release.asset_name(p, "windows-x64") for p in codex_release.PROGRAMS)]))
        self.assertEqual(
            [path for path, _, _ in files],
            ["bin/codex.exe", "bin/codex-code-mode-host.exe", "licenses/codex/LICENSE", "licenses/codex/NOTICE"],
        )
        self.assertEqual([executable for _, _, executable in files], [True, True, False, False])
        self.assertEqual(files[0][1].read_bytes(), codex_fixture.stand_in("codex", "windows-x64"))
        self.assertEqual(files, codex_release.release_files("windows-x64", self.cache, self.pin))
        # Again: all cached, nothing downloaded, the executables unpacked anew.
        files[0][1].write_bytes(b"changed after unpacking")
        again = Served(self.served)
        codex_release.provision("windows-x64", self.cache, self.pin, again)
        self.assertEqual(again.fetched, [])
        self.assertEqual(files[0][1].read_bytes(), codex_fixture.stand_in("codex", "windows-x64"))
        # A cached archive that no longer matches is fetched again.
        archive = self.cache / codex_fixture.TAG / codex_release.asset_name("codex", "windows-x64")
        archive.write_bytes(b"corrupt")
        codex_release.provision("windows-x64", self.cache, self.pin, again)
        self.assertEqual(again.fetched, [archive.name])

    def test_a_download_that_differs_from_the_pin_fails_and_leaves_nothing(self):
        name = codex_release.asset_name("codex", "macos-arm64")
        url = next(u for u in self.served if u.endswith("/" + name))
        self.served[url] = codex_fixture.archive(codex_release.member_name("codex", "macos-arm64"), b"another build")
        with self.assertRaises(codex_release.CodexError) as e:
            codex_release.provision("macos-arm64", self.cache, self.pin, Served(self.served))
        self.assertIn("differs from the", str(e.exception))
        self.assertEqual(sorted(p.name for p in (self.cache / codex_fixture.TAG).glob(name + "*")), [])
        self.assertFalse((self.cache / codex_fixture.TAG / "aarch64-apple-darwin" / "codex").exists())

    def test_an_archive_must_hold_only_its_executable(self):
        member = codex_release.member_name("codex", "linux-amd64")
        raw = io.BytesIO()
        with tarfile.open(fileobj=raw, mode="w:gz") as t:
            for name in (member, "../escape"):
                info = tarfile.TarInfo(name)
                info.size = 1
                t.addfile(info, io.BytesIO(b"x"))
        # A pin that names this archive, so only its contents are wrong.
        url = next(u for u in self.served if u.endswith("/" + codex_release.asset_name("codex", "linux-amd64")))
        self.served[url] = raw.getvalue()
        self.pin.write_bytes(codex_fixture.pin_text(self.served).encode("utf-8"))
        with self.assertRaises(codex_release.CodexError) as e:
            codex_release.provision("linux-amd64", self.cache, self.pin, Served(self.served))
        self.assertIn(f"must hold only {member}", str(e.exception))
        self.assertFalse((self.cache / "escape").exists())

    def test_an_unknown_platform_is_refused(self):
        with self.assertRaises(codex_release.CodexError):
            codex_release.release_files("plan9-mips", self.cache, self.pin)


class BumpTests(unittest.TestCase):
    def test_newer_is_strictly_newer(self):
        self.assertTrue(codex_bump.newer("rust-v0.175.0", "rust-v0.175.1"))
        self.assertTrue(codex_bump.newer("rust-v0.9.0", "rust-v0.10.0"))
        self.assertFalse(codex_bump.newer("rust-v0.175.0", "rust-v0.175.0"))
        self.assertFalse(codex_bump.newer("rust-v0.175.0", "rust-v0.174.9"))
        with self.assertRaises(codex_release.CodexError):
            codex_bump.newer("rust-v0.175.0", "rust-v0.176.0-alpha.1")

    def test_render_rewrites_every_pinned_value_and_keeps_the_rest(self):
        text = codex_release.PIN.read_text(encoding="utf-8")
        current = codex_release.pinned()
        digest = lambda s: hashlib.sha256(s.encode()).hexdigest()  # noqa: E731
        release = {
            "tag": "rust-v99.0.0",
            "commit": "a" * 40,
            "notices": {name: digest(name) for name in codex_release.NOTICES},
            "assets": {p: {a: digest(a) for a in table} for p, table in current["assets"].items()},
        }
        rendered = codex_bump.render(text, release)
        with tempfile.TemporaryDirectory() as tmp:
            pin = Path(tmp) / "codex.release"
            pin.write_text(rendered, encoding="utf-8")
            read = codex_release.pinned(pin)
        self.assertEqual({k: read[k] for k in ("tag", "commit", "notices", "assets")}, release)
        comments = lambda t: [line for line in t.splitlines() if line.startswith("#") or not line.strip()]  # noqa: E731
        self.assertEqual(comments(rendered), comments(text))
        release["assets"]["windows-x64"]["codex-unknown.tar.gz"] = "0" * 64
        with self.assertRaises(codex_release.CodexError):
            codex_bump.render(text, release)


class LintTests(unittest.TestCase):
    def test_the_repository_is_clean(self):
        self.assertEqual(lint_codex_pin.check(REPO, lint_codex_pin.tracked(REPO)), [])

    def test_a_release_named_outside_the_pin_is_caught(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            files = {
                ".github/workflows/release.yml": "run: python scripts/package.py --codex-pin x\n",
                "scripts/fetch.sh": "curl https://github.com/openai/codex/releases/download/rust-v0.1.0/codex\n",
                "packaging/x.txt": "see releases/latest\n",
                "scripts/test_x.py": "rust-v0.1.0 is fine in a test\n",
                "docs/guide.md": "rust-v0.1.0 is fine in the docs\n",
            }
            for path, text in files.items():
                (root / path).parent.mkdir(parents=True, exist_ok=True)
                (root / path).write_text(text, encoding="utf-8")
            problems = lint_codex_pin.scan_problems(root, list(files))
        self.assertEqual(
            [p.split(": ", 1)[0] for p in problems],
            [".github/workflows/release.yml:1", "packaging/x.txt:1", "scripts/fetch.sh:1"],
        )


if __name__ == "__main__":
    unittest.main()
