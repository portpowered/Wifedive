"""The Codex release Port OS Desktop ships: read the pin, fetch and verify it.

``codex.release`` (repository root) pins one openai/codex release: its tag,
its tag's commit, the SHA-256 of its LICENSE and NOTICE at that commit, and
the SHA-256 GitHub publishes for each platform's assets. This module is its
only reader. The packaging scripts (``package.py``, ``package_msi.py``,
``package_pkg.py``) call `provision` to fetch the assets into a cache, check
every byte against the pin and unpack the executables, then ship
`release_files` in the agent plugin, beside its worker, where the droid
finds them before any Codex on ``PATH``.

    python scripts/codex_release.py fetch [--platform P] [--cache DIR]
    python scripts/codex_release.py check

``fetch`` provisions this host's platform (or ``--platform``) into
``target/codex`` (or ``--cache``) and prints the files. ``check`` compares
the pin with what GitHub publishes for its tag (the commit and every
digest) and downloads no asset. ``scripts/codex_bump.py`` proposes a newer
release; ``scripts/lint_codex_pin.py`` checks that nothing else picks one.

Standard library only (Python 3.9+, like the other scripts). Exit codes: 0
done, 1 the pin is invalid, a download failed or a digest differs, 2 usage.
"""

import argparse
import hashlib
import json
import os
import platform as host
import re
import shutil
import sys
import tarfile
import time
import urllib.error
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
PIN = REPO / "codex.release"
REPOSITORY = "https://github.com/openai/codex"
API = "https://api.github.com/repos/openai/codex"
RAW = "https://raw.githubusercontent.com/openai/codex"
STABLE = re.compile(r"rust-v(\d+)\.(\d+)\.(\d+)")
SHA256 = re.compile(r"[0-9a-f]{64}")
COMMIT = re.compile(r"[0-9a-f]{40}")
# Port OS platform name: the Rust target triple of Codex's release assets.
# Linux takes the static musl builds, which run on any distribution.
TARGETS = {
    "windows-x64": "x86_64-pc-windows-msvc",
    "macos-arm64": "aarch64-apple-darwin",
    "macos-x64": "x86_64-apple-darwin",
    "linux-amd64": "x86_64-unknown-linux-musl",
    "linux-arm64": "aarch64-unknown-linux-musl",
}
# The Codex CLI (the droid runs `codex app-server`) and the code-mode host
# it runs from its own folder.
PROGRAMS = ("codex", "codex-code-mode-host")
NOTICES = ("LICENSE", "NOTICE")
DOWNLOAD_DELAYS = (2, 4, 8)
USER_AGENT = "portos-desktop-codex-release"


class CodexError(Exception):
    """The pin is invalid, a download failed or a digest differs."""


def exe(platform_name: str) -> str:
    return ".exe" if platform_name.startswith("windows-") else ""


def member_name(program: str, platform_name: str) -> str:
    """The one file in the release archive of `program` for the platform."""
    return f"{program}-{TARGETS[platform_name]}{exe(platform_name)}"


def asset_name(program: str, platform_name: str) -> str:
    return member_name(program, platform_name) + ".tar.gz"


def version(tag: str):
    """(major, minor, patch) of a stable rust-v tag, else None."""
    match = STABLE.fullmatch(tag or "")
    return tuple(int(part) for part in match.groups()) if match else None


LINE = re.compile(r'^(?:"([^"]+)"|([A-Za-z0-9_-]+))\s*=\s*"([^"\\]*)"$')
SECTION = re.compile(r"^\[([A-Za-z0-9_.-]+)\]$")


def parse(text: str) -> dict:
    """codex.release's TOML subset: `key = "value"` lines (bare or quoted
    keys) under optional [dotted.section] headers, and # comments."""
    data = {}
    table = data
    for number, raw in enumerate(text.splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        section = SECTION.match(line)
        if section:
            table = data
            for part in section.group(1).split("."):
                table = table.setdefault(part, {})
                if not isinstance(table, dict):
                    raise CodexError(f"line {number}: [{section.group(1)}] names a value")
            continue
        pair = LINE.match(line)
        if not pair:
            raise CodexError(f'line {number}: expected key = "value" or [section]')
        key = pair.group(1) or pair.group(2)
        if key in table:
            raise CodexError(f"line {number}: {key} is set twice")
        table[key] = pair.group(3)
    return data


def pinned(pin: Path = PIN) -> dict:
    """The pinned release: tag, version, commit, notices {name: sha256} and
    assets {platform: {archive: sha256}}. Raises CodexError when invalid."""
    try:
        data = parse(Path(pin).read_text(encoding="utf-8"))
    except OSError as e:
        raise CodexError(f"cannot read {pin}: {e}") from None
    tag, commit = data.get("tag"), data.get("commit")
    notices, assets = data.get("notices"), data.get("assets")
    problems = []
    if data.get("repo") != REPOSITORY:
        problems.append(f"repo must be {REPOSITORY}")
    if not isinstance(tag, str) or version(tag) is None:
        problems.append("tag must be a stable rust-vX.Y.Z tag")
    if not isinstance(commit, str) or not COMMIT.fullmatch(commit):
        problems.append("commit must be a 40-digit commit")
    if not isinstance(notices, dict) or sorted(notices) != sorted(NOTICES):
        problems.append(f"[notices] must give {' and '.join(NOTICES)}")
    elif not all(isinstance(v, str) and SHA256.fullmatch(v) for v in notices.values()):
        problems.append("[notices] values must be SHA-256 digests")
    if not isinstance(assets, dict) or sorted(assets) != sorted(TARGETS):
        problems.append(f"[assets.<platform>] must be given for exactly {', '.join(TARGETS)}")
    else:
        for name, table in sorted(assets.items()):
            expected = sorted(asset_name(p, name) for p in PROGRAMS)
            if not isinstance(table, dict) or sorted(table) != expected:
                problems.append(f"[assets.{name}] must give {', '.join(expected)}")
            elif not all(isinstance(v, str) and SHA256.fullmatch(v) for v in table.values()):
                problems.append(f"[assets.{name}] values must be SHA-256 digests")
    if problems:
        raise CodexError(f"invalid {Path(pin).name}: " + "; ".join(problems))
    return {
        "tag": tag,
        "version": ".".join(map(str, version(tag))),
        "commit": commit,
        "notices": dict(notices),
        "assets": {name: dict(table) for name, table in assets.items()},
    }


def digest(path: Path) -> str:
    sha = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            sha.update(chunk)
    return sha.hexdigest()


def fetch(url: str, path: Path) -> None:
    """Downloads `url` to `path`, retrying rate limits, server errors and
    network failures a few times. Release assets are public: no token."""
    for delay in (*DOWNLOAD_DELAYS, None):
        try:
            request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
            with urllib.request.urlopen(request, timeout=120) as source, open(path, "wb") as target:
                shutil.copyfileobj(source, target, 1 << 20)
            return
        except urllib.error.HTTPError as e:
            if delay is None or not (e.code in (403, 429) or 500 <= e.code <= 599):
                raise CodexError(f"download of {url} failed (HTTP {e.code})") from None
        except (urllib.error.URLError, OSError):
            if delay is None:
                raise CodexError(f"download of {url} failed (network error)") from None
        time.sleep(delay)


def release_files(platform_name: str, cache: Path, pin: Path = PIN) -> list:
    """(path in the agent plugin, file in the cache, executable) for what a
    release for `platform_name` ships: the executables in bin/, beside the
    worker, and Codex's LICENSE and NOTICE in licenses/codex/. Lists them
    without fetching: `provision` puts them there."""
    if platform_name not in TARGETS:
        raise CodexError(f"no Codex is pinned for {platform_name}")
    base = Path(cache) / pinned(pin)["tag"]
    suffix = exe(platform_name)
    files = [(f"bin/{p}{suffix}", base / TARGETS[platform_name] / f"{p}{suffix}", True) for p in PROGRAMS]
    files += [(f"licenses/codex/{name}", base / name, False) for name in NOTICES]
    return files


def _verified(path: Path, url: str, expected: str, download) -> None:
    """Makes `path` the file at `url` whose SHA-256 is `expected`: a cached
    copy that matches is kept, anything else is fetched again."""
    if path.is_file() and digest(path) == expected:
        return
    partial = path.with_name(path.name + ".part")
    download(url, partial)
    actual = digest(partial)
    if actual != expected:
        partial.unlink()
        raise CodexError(f"{path.name}: SHA-256 {actual} differs from the {expected} in codex.release")
    os.replace(partial, path)


def _unpack(archive: Path, member: str, target: Path) -> None:
    """Writes the one file of `archive`, which must be named `member`, to
    `target`, executable."""
    with tarfile.open(archive, "r:gz") as t:
        members = t.getmembers()
        if len(members) != 1 or members[0].name != member or not members[0].isfile():
            raise CodexError(f"{archive.name} must hold only {member}, not {[m.name for m in members]}")
        source = t.extractfile(members[0])
        target.parent.mkdir(parents=True, exist_ok=True)
        partial = target.with_name(target.name + ".part")
        with open(partial, "wb") as out:
            shutil.copyfileobj(source, out, 1 << 20)
    os.chmod(partial, 0o755)
    os.replace(partial, target)


def provision(platform_name: str, cache: Path, pin: Path = PIN, download=fetch) -> list:
    """Fetches the pinned assets for `platform_name` into `cache/<tag>/`
    (or keeps the cached ones), checks each against its SHA-256 in the pin,
    unpacks the executables from the verified archives every time, and
    returns `release_files`."""
    release = pinned(pin)
    if platform_name not in TARGETS:
        raise CodexError(f"no Codex is pinned for {platform_name}")
    base = Path(cache) / release["tag"]
    base.mkdir(parents=True, exist_ok=True)
    for name, expected in sorted(release["notices"].items()):
        _verified(base / name, f"{RAW}/{release['commit']}/{name}", expected, download)
    for program in PROGRAMS:
        archive = base / asset_name(program, platform_name)
        url = f"{REPOSITORY}/releases/download/{release['tag']}/{archive.name}"
        _verified(archive, url, release["assets"][platform_name][archive.name], download)
        _unpack(archive, member_name(program, platform_name), base / TARGETS[platform_name] / f"{program}{exe(platform_name)}")
    return release_files(platform_name, cache, pin)


def api(path: str, accept: str = "application/vnd.github+json") -> bytes:
    """A GitHub REST API response. The release metadata is public; a token
    (GH_TOKEN or GITHUB_TOKEN) only raises the rate limit."""
    headers = {"Accept": accept, "User-Agent": USER_AGENT, "X-GitHub-Api-Version": "2022-11-28"}
    token = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN")
    if token:
        headers["Authorization"] = "Bearer " + token
    try:
        with urllib.request.urlopen(urllib.request.Request(API + path, headers=headers), timeout=60) as response:
            return response.read()
    except urllib.error.HTTPError as e:
        raise CodexError(f"GitHub API {path} failed (HTTP {e.code})") from None
    except (urllib.error.URLError, OSError):
        raise CodexError(f"GitHub API {path} failed (network error)") from None


def stable(record: dict) -> bool:
    return not record.get("draft") and not record.get("prerelease") and version(record.get("tag_name", "")) is not None


def published(tag: str, download=fetch, scratch: Path = None) -> dict:
    """What GitHub publishes for the stable release `tag`, in the pin's
    shape: its commit, the digest of each pinned asset name and of LICENSE
    and NOTICE at the commit (which are fetched into `scratch` to hash)."""
    record = json.loads(api(f"/releases/tags/{tag}"))
    if not stable(record) or record.get("tag_name") != tag:
        raise CodexError(f"{tag} is not a published stable release")
    commit = api(f"/commits/{tag}", "application/vnd.github.sha").decode().strip()
    if not COMMIT.fullmatch(commit):
        raise CodexError(f"{tag} did not resolve to a commit")
    digests = {}
    for asset in record.get("assets", []):
        algorithm, _, value = (asset.get("digest") or "").partition(":")
        if algorithm == "sha256" and SHA256.fullmatch(value):
            digests[asset["name"]] = value
    assets = {}
    for name in TARGETS:
        assets[name] = {}
        for program in PROGRAMS:
            archive = asset_name(program, name)
            if archive not in digests:
                raise CodexError(f"{tag} publishes no SHA-256 for {archive}")
            assets[name][archive] = digests[archive]
    notices = {}
    scratch = Path(scratch or REPO / "target" / "codex" / "notices")
    scratch.mkdir(parents=True, exist_ok=True)
    for notice in NOTICES:
        path = scratch / f"{commit}-{notice}"
        download(f"{RAW}/{commit}/{notice}", path)
        notices[notice] = digest(path)
    return {"tag": tag, "version": ".".join(map(str, version(tag))), "commit": commit, "notices": notices, "assets": assets}


def differences(pin: dict, release: dict) -> list:
    """Where the pin and the published release disagree."""
    found = [f"{key}: pinned {pin[key]}, published {release[key]}" for key in ("tag", "commit") if pin[key] != release[key]]
    for name, value in sorted(pin["notices"].items()):
        if release["notices"].get(name) != value:
            found.append(f"{name}: pinned {value}, published {release['notices'].get(name)}")
    for platform_name, table in sorted(pin["assets"].items()):
        for archive, value in sorted(table.items()):
            if release["assets"].get(platform_name, {}).get(archive) != value:
                found.append(f"{archive}: pinned {value}, published {release['assets'].get(platform_name, {}).get(archive)}")
    return found


def host_platform() -> str:
    system = {"win32": "windows", "darwin": "macos"}.get(sys.platform, sys.platform)
    machine = host.machine().lower()
    arch = {"amd64": "x64", "x86_64": "x64", "arm64": "arm64", "aarch64": "arm64"}.get(machine, machine)
    return f"{system}-{'amd64' if system == 'linux' and arch == 'x64' else arch}"


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="Fetch and verify the pinned Codex release.")
    sub = parser.add_subparsers(dest="command", required=True)
    fetch_cmd = sub.add_parser("fetch", help="provision a platform's pinned Codex into the cache")
    fetch_cmd.add_argument("--platform", default=None, help=f"one of {', '.join(TARGETS)} (default this host)")
    fetch_cmd.add_argument("--cache", type=Path, default=Path(os.environ.get("CARGO_TARGET_DIR", REPO / "target")) / "codex")
    sub.add_parser("check", help="compare the pin with what GitHub publishes for its tag")
    args = parser.parse_args(argv)
    try:
        if args.command == "fetch":
            name = args.platform or host_platform()
            if name not in TARGETS:
                print(f"codex_release: unknown platform {name!r}; one of {', '.join(TARGETS)}", file=sys.stderr)
                return 2
            for path, source, _ in provision(name, args.cache):
                print(f"{path}\t{source}")
            return 0
        pin = pinned()
        found = differences(pin, published(pin["tag"]))
        for line in found:
            print(f"codex_release: {line}", file=sys.stderr)
        if not found:
            print(f"codex_release: {pin['tag']} ({pin['commit']}) matches what GitHub publishes")
        return 1 if found else 0
    except CodexError as e:
        print(f"codex_release: {e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
