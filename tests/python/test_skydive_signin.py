"""scripts/skydive-signin.py: the two-field sign-in for the cloud VM (Skydive part 2, F2).

Runs the script as a subprocess with a temporary CODEX_HOME (never the real one):

    python -m unittest tests/python/test_skydive_signin.py
"""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "scripts" / "skydive-signin.py"
REFRESH = "REFRESH-SECRET-VALUE"


def run(home, extra_env=None):
    env = {k: v for k, v in os.environ.items() if k not in ("CODEX_HOME", "HOME", "USERPROFILE")}
    env.update({"CODEX_HOME": str(home)} if home is not None else {})
    env.update(extra_env or {})
    return subprocess.run([sys.executable, "-B", "-I", str(SCRIPT)], env=env, capture_output=True, text=True, timeout=30)


class SkydiveSignin(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.home = Path(self._tmp.name)

    def write(self, doc, home=None):
        (home or self.home).joinpath("auth.json").write_text(doc if isinstance(doc, str) else json.dumps(doc), encoding="utf-8")

    def refused(self, r):
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertEqual(r.stdout, "")
        self.assertNotIn(REFRESH, r.stderr)
        self.assertNotIn("AT-VALUE", r.stderr)
        self.assertTrue(r.stderr.strip())

    def test_nested_tokens_give_exactly_two_fields_and_no_refresh_token(self):
        self.write({"OPENAI_API_KEY": "sk-x", "tokens": {"access_token": "AT-VALUE", "account_id": "acct-1", "refresh_token": REFRESH, "id_token": "id"}, "last_refresh": "x"})
        r = run(self.home)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stderr, "")
        self.assertEqual(r.stdout.count("\n"), 1)
        self.assertEqual(json.loads(r.stdout), {"access_token": "AT-VALUE", "account_id": "acct-1"})
        for secret in (REFRESH, "sk-x", "id_token"):
            self.assertNotIn(secret, r.stdout)

    def test_top_level_fields_work_and_the_top_level_wins(self):
        self.write({"access_token": "AT-VALUE", "account_id": "acct-1", "refresh_token": REFRESH})
        self.assertEqual(json.loads(run(self.home).stdout), {"access_token": "AT-VALUE", "account_id": "acct-1"})
        self.write({"access_token": "TOP", "tokens": {"access_token": "NESTED", "account_id": "acct-1"}})
        self.assertEqual(json.loads(run(self.home).stdout), {"access_token": "TOP", "account_id": "acct-1"})

    def test_missing_fields_are_refused_with_exit_2(self):
        self.write({"tokens": {"access_token": "AT-VALUE", "refresh_token": REFRESH}})
        self.refused(run(self.home))
        self.write({"tokens": {"account_id": "acct-1", "refresh_token": REFRESH}})
        self.refused(run(self.home))
        self.write({"tokens": {"access_token": "  ", "account_id": 5, "refresh_token": REFRESH}})
        self.refused(run(self.home))
        self.write([REFRESH])
        self.refused(run(self.home))

    def test_a_missing_or_broken_file_is_refused_with_exit_2(self):
        self.refused(run(self.home))
        self.write("{not json " + REFRESH)
        r = run(self.home)
        self.refused(r)
        self.assertNotIn("not json", r.stderr)

    def test_without_codex_home_it_reads_dot_codex_in_the_home_directory(self):
        (self.home / ".codex").mkdir()
        self.write({"access_token": "AT-VALUE", "account_id": "acct-1"}, self.home / ".codex")
        r = run(None, {"HOME": str(self.home), "USERPROFILE": str(self.home)})
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(json.loads(r.stdout)["account_id"], "acct-1")


if __name__ == "__main__":
    unittest.main()
