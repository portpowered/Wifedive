"""Propose a newer Codex release as the pin in codex.release.

    python scripts/codex_bump.py check [<repository root>]
    python scripts/codex_bump.py write [<repository root>] [--tag rust-vX.Y.Z]

``check`` prints ``current=``, ``candidate=`` (the newest stable rust-v
release of openai/codex) and ``newer=true|false``. ``write`` rewrites
codex.release for the candidate (or ``--tag``, which must be newer than the
pin): its tag, its tag's commit, the SHA-256 GitHub publishes for every
pinned asset and the SHA-256 of LICENSE and NOTICE at the commit. Comments
and layout are kept. Nothing ships the new release until a person tests the
droid with it and merges the pull request (the release workflow's dry run
on that pull request fetches, verifies and packages it).

Standard library only. Exit codes: 0 done, 1 failed, 2 usage.
"""

import argparse
import json
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import codex_release  # noqa: E402


def newest_stable() -> str:
    """The newest stable rust-v tag of openai/codex."""
    # Releases are listed newest first, and pre-releases outnumber stable ones.
    found = []
    for page in range(1, 6):
        records = json.loads(codex_release.api(f"/releases?per_page=30&page={page}"))
        found += [r["tag_name"] for r in records if codex_release.stable(r)]
        if found or not records:
            break
    if not found:
        raise codex_release.CodexError("no stable rust-v release found")
    return max(found, key=codex_release.version)


def newer(current: str, candidate: str) -> bool:
    """True when candidate is a stable tag strictly after current; never a downgrade."""
    a, b = codex_release.version(current), codex_release.version(candidate)
    if a is None or b is None:
        raise codex_release.CodexError("not a stable rust-v release tag")
    return b > a


def render(text: str, release: dict) -> str:
    """codex.release's text with `release`'s tag, commit and digests."""
    values = [("tag", release["tag"]), ("commit", release["commit"])]
    values += sorted(release["notices"].items())
    values += sorted((archive, sha) for table in release["assets"].values() for archive, sha in table.items())
    for key, value in values:
        quoted = re.escape(key) if key in ("tag", "commit") else re.escape(f'"{key}"')
        text, count = re.subn(rf'(?m)^({quoted} = )"[^"\n]*"$', lambda m: f'{m.group(1)}"{value}"', text)
        if count != 1:
            raise codex_release.CodexError(f"expected one {key} line in codex.release, found {count}")
    return text


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="Propose a newer Codex release as the pin.")
    parser.add_argument("command", choices=("check", "write"))
    parser.add_argument("root", nargs="?", type=Path, default=codex_release.REPO)
    parser.add_argument("--tag", help="write this release instead of the newest stable one")
    args = parser.parse_args(argv)
    pin = args.root.resolve() / "codex.release"
    try:
        current = codex_release.pinned(pin)["tag"]
        candidate = args.tag or newest_stable()
        if args.command == "check":
            print(f"current={current}\ncandidate={candidate}\nnewer={str(newer(current, candidate)).lower()}")
            return 0
        if not newer(current, candidate):
            raise codex_release.CodexError(f"{candidate} is not newer than the pinned {current}")
        release = codex_release.published(candidate)
        text = render(pin.read_text(encoding="utf-8"), release)
        pin.write_bytes(text.encode("utf-8"))
        # The written pin must read back as a valid pin of the candidate.
        if codex_release.pinned(pin)["tag"] != candidate:
            raise codex_release.CodexError(f"the rewritten pin does not name {candidate}")
        print(f"tag={candidate}")
        return 0
    except codex_release.CodexError as e:
        print(f"codex_bump: {e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
