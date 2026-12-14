"""Checks that codex.release is the one place that picks the Codex release
Port OS Desktop ships.

Fails when the pin is invalid, when a platform the release builds has no
pinned assets, when a known consumer stops going through
scripts/codex_release.py, or when a workflow, packaging file or script
names a Codex release, picks the latest one or overrides the pin.

    python scripts/lint_codex_pin.py [<repository root>]

Offline: it reads the checkout only (``codex_release.py check`` compares
the pin with GitHub). Exit codes: 0 clean, 1 a problem was found.
"""

import re
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import codex_release  # noqa: E402
import package  # noqa: E402

# Each consumer must reach the pin through the one reader.
CONSUMERS = {
    "scripts/package.py": ("codex_release.provision(", "codex_release.release_files("),
    "scripts/package_msi.py": ("package.provision_codex(",),
    "scripts/package_pkg.py": ("package.provision_codex(",),
    # The doctor reports the version this Port OS ships from the pin itself.
    "crates/portos-agent/src/codex_bundle.rs": ('include_str!("../../../codex.release")',),
}
FORBIDDEN = (
    (re.compile(r"rust-v\d+\.\d+\.\d+"), "names a Codex release; only codex.release does"),
    (re.compile(r"releases/latest"), "picks the latest release; use codex.release"),
)
# A workflow must package the pinned release, never a test pin.
WORKFLOW_ONLY = ((re.compile(r"--codex-pin\b"), "overrides the pin; --codex-pin is for the tests' fixtures"),)
# The pin's own reader, writer and checks may name releases.
EXEMPT = {"codex.release", "scripts/codex_release.py", "scripts/codex_bump.py", "scripts/lint_codex_pin.py"}


def scanned(path: str) -> bool:
    """Workflows, actions, packaging files and the non-test scripts."""
    name = path.rsplit("/", 1)[-1]
    if path in EXEMPT or name.startswith("test_"):
        return False
    return path.startswith((".github/", "packaging/", "scripts/"))


def consumer_problems(root: Path) -> list:
    problems = []
    for path, needles in CONSUMERS.items():
        target = root / path
        text = target.read_text(encoding="utf-8") if target.is_file() else ""
        problems += [f'{path}: no longer contains "{needle}"' for needle in needles if needle not in text]
    return problems


def scan_problems(root: Path, files) -> list:
    problems = []
    for path in sorted(filter(scanned, files)):
        rules = FORBIDDEN + (WORKFLOW_ONLY if path.startswith(".github/") else ())
        try:
            text = (root / path).read_text(encoding="utf-8")
        except (OSError, UnicodeDecodeError):
            continue
        for number, line in enumerate(text.splitlines(), 1):
            problems += [f"{path}:{number}: {message}" for pattern, message in rules if pattern.search(line)]
    return problems


def check(root: Path, files) -> list:
    try:
        codex_release.pinned(root / "codex.release")
    except codex_release.CodexError as e:
        return [f"codex.release: {e}"]
    problems = []
    if sorted(codex_release.TARGETS) != sorted(package.PLATFORMS):
        problems.append(f"codex_release.TARGETS ({', '.join(codex_release.TARGETS)}) must be the release's platforms ({', '.join(package.PLATFORMS)})")
    return problems + consumer_problems(root) + scan_problems(root, files)


def tracked(root: Path) -> list:
    out = subprocess.run(["git", "-C", str(root), "ls-files", "-z"], check=True, stdout=subprocess.PIPE).stdout
    return [name for name in out.decode("utf-8").split("\0") if name and (root / name).is_file()]


def main(argv=None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    root = Path(argv[0] if argv else codex_release.REPO).resolve()
    problems = check(root, tracked(root))
    for problem in problems:
        print(f"lint_codex_pin: {problem}", file=sys.stderr)
    if problems:
        return 1
    print(f"lint_codex_pin: ok ({codex_release.pinned(root / 'codex.release')['tag']} in codex.release, read by every consumer)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
