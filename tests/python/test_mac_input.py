"""Exercise the actual helper guard with a fake clock and no access to the desktop."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
HELPER = REPO / "crates/portos-computer-use/MacBackend.swift"
HARNESS = """
import Foundation

@main struct TestInputLease {
    static func main() {
        lease.check()
        // Return from a hypothetical hit-test. No real event is created.
        switch CommandLine.arguments[1] {
        case "lost-parent": lease.check(parent: 1)
        case "expired": lease.check(now: lease.deadline)
        case "current": lease.check(parent: lease.parent, now: lease.deadline - .milliseconds(1))
        default: exit(1)
        }
        finish(["wouldPost": true])
    }
}
"""


@unittest.skipUnless(sys.platform == "darwin", "The native macOS input helper uses AppKit.")
class MacInputLease(unittest.TestCase):
    def test_an_accessibility_result_cannot_outlive_its_worker_or_deadline(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp, "Check.swift")
            binary = Path(tmp, "check")
            source.write_text(HARNESS, encoding="utf-8")
            subprocess.run(
                ["swiftc", "-parse-as-library", "-DPORTOS_TEST_INPUT_LEASE", HELPER, source, "-o", binary],
                check=True, timeout=90,
            )
            for case in ("current", "lost-parent", "expired"):
                with self.subTest(case=case):
                    output = subprocess.check_output([binary, case], timeout=10)
                    self.assertEqual(json.loads(output), {"wouldPost": True} if case == "current" else {"error": "failed"})


if __name__ == "__main__":
    unittest.main()
