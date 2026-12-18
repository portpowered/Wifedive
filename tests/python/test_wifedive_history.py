"""Record legacy bundle provenance from a verified Windows archive."""

import hashlib
import json
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
from wifedive_history import add_release  # noqa: E402


class WifediveHistoryTests(unittest.TestCase):
    def test_only_verified_archive_bytes_extend_the_catalog(self):
        with tempfile.TemporaryDirectory() as temp:
            archive = Path(temp) / "portos-windows.zip"
            catalog = Path(temp) / "wifedive-history.json"
            catalog.write_text("{}", encoding="utf-8")
            files = {
                "plugin.toml": b'[plugin]\nid = "wifedive"\nversion = "0.1.0"\n',
                "config.schema.json": b"{}",
                "bin/portos-skydive-worker.exe": b"old worker",
                "licenses/notice.txt": b"notice",
            }
            with zipfile.ZipFile(archive, "w") as zipped:
                for name, data in files.items():
                    zipped.writestr(f"portos/plugins/wifedive/{name}", data)
                zipped.writestr("portos/plugins/wifedive/plugin.sig", "signature fixture")
                zipped.writestr("portos/plugins/agent/plugin.toml", "another plugin")
            expected = hashlib.sha256(archive.read_bytes()).hexdigest()
            with self.assertRaisesRegex(ValueError, "SHA-256"):
                add_release(catalog, archive, "0" * 64, "0.1.0")
            self.assertEqual(catalog.read_text(encoding="utf-8"), "{}")
            add_release(catalog, archive, expected, "0.1.0")
            add_release(catalog, archive, expected, "0.1.0")
            statement = "portos-plugin-signature-v1\n" + "".join(
                f"{hashlib.sha256(data).hexdigest()} {name}\n" for name, data in sorted(files.items())
            )
            self.assertEqual(json.loads(catalog.read_text(encoding="utf-8")), {"0.1.0": [statement]})
