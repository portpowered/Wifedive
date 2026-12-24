"""scripts/skydive_bundle.py: the archive for one target and the checksum file beside it."""

import contextlib
import hashlib
import io
import sys
import tempfile
import unittest
import unittest.mock
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts"))
import skydive_bundle  # noqa: E402


class SkydiveBundle(unittest.TestCase):
    def test_the_checksum_file_is_one_that_sha256sum_can_check(self):
        for target, exe in (("x86_64-pc-windows-msvc", ".exe"), ("x86_64-unknown-linux-gnu", "")):
            with self.subTest(target), tempfile.TemporaryDirectory() as tmp:
                build, out = Path(tmp, "build"), Path(tmp, "out")
                build.mkdir()
                for name in skydive_bundle.BINARIES:
                    (build / (name + exe)).write_bytes(b"binary")
                argv = ["skydive_bundle.py", "--target", target, "--version", "1.2.3", "--build", str(build), "--out", str(out)]
                with unittest.mock.patch.object(sys, "argv", argv), contextlib.redirect_stdout(io.StringIO()):
                    self.assertEqual(skydive_bundle.main(), 0)
                name = skydive_bundle.archive_name("1.2.3", target)
                digest = hashlib.sha256((out / name).read_bytes()).hexdigest()
                # The exact bytes: a CRLF, which text mode writes on Windows, makes `sha256sum -c` fail.
                self.assertEqual((out / (name + ".sha256")).read_bytes(), f"{digest}  {name}\n".encode())


if __name__ == "__main__":
    unittest.main()
