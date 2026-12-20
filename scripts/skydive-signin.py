#!/usr/bin/env python3
"""Print the ChatGPT sign-in Skydive needs on a VM: {"access_token", "account_id"} as JSON, nothing else.

Reads Codex's auth.json ($CODEX_HOME/auth.json, else ~/.codex/auth.json), the same file Skydive
reads (under "tokens" or top-level, "tokens" first), and writes only the two fields to stdout. The refresh token and
every other field are dropped, so a VM that receives this output cannot renew or spend the sign-in:
the desktop's Codex stays its only holder. Pipe it into the VM's secret, for example:

    python scripts/skydive-signin.py | ssh vm 'cat > /run/skydive/auth.json'

Exit 0 on success; exit 2 with a message on stderr (never a token) when the file is missing,
unreadable, not JSON, or lacks a field. Standard library only.
"""

import json
import os
import sys
from pathlib import Path

FIELDS = ("access_token", "account_id")


def auth_path(env):
    home = env.get("CODEX_HOME")
    return (Path(home) if home else Path.home() / ".codex") / "auth.json"


def pick(doc, key):
    """The value under "tokens", else at the top level, as a non-empty string; otherwise None."""
    if not isinstance(doc, dict):
        return None
    for scope in (doc.get("tokens"), doc):
        value = scope.get(key) if isinstance(scope, dict) else None
        if isinstance(value, str) and value.strip():
            return value.strip()
    return None


def signin(path):
    """The two-field sign-in from the file at `path`; raises ValueError (message safe to print)."""
    try:
        doc = json.loads(Path(path).read_text(encoding="utf-8"))
    except OSError as e:
        raise ValueError(f"cannot read {path}: {e.strerror or type(e).__name__}") from None
    except ValueError:
        raise ValueError(f"{path} is not valid JSON") from None
    values = {key: pick(doc, key) for key in FIELDS}
    missing = [key for key, value in values.items() if value is None]
    if missing:
        raise ValueError(f"{path} has no {' or '.join(missing)}; sign in with Codex first")
    return values


def main(env=None, out=None, err=None):
    env = os.environ if env is None else env
    out = sys.stdout if out is None else out
    err = sys.stderr if err is None else err
    try:
        values = signin(auth_path(env))
    except ValueError as e:
        print(f"skydive-signin: {e}", file=err)
        return 2
    out.write(json.dumps(values, separators=(",", ":")) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
