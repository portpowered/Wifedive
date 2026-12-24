"""Builds the standalone `portos` CLI archive for this platform from a cargo
build (release plan §6), and records its checksum in SHA256SUMS.

    PORTOS_BUILD_ID=1 sh scripts/build_wifedive.sh release --workspace
    python scripts/package.py --profile release

Writes ``dist/portos-<version>-<platform>.zip`` on Windows and ``.tar.gz``
elsewhere, and adds or replaces its line in ``dist/SHA256SUMS``. The
archive is unsigned: signing, notarization, SBOM and provenance belong to
the release workflow (release plan §5); its signing jobs sign the
executables and run this again on them (scripts/signing.py). Archives are reproducible: entries
are sorted and timestamped with ``SOURCE_DATE_EPOCH`` (default 1980-01-01).
``PORTOS_BUILD_ID`` (any value) makes the build take the build stamp afresh
(``portos --version``; crates/portos-tray/build/stamp.rs), as the release workflow does.

Layout (one top-level directory, named like the archive):

    wifedive[.exe]                   standalone application CLI
    portos-mac-backend               macOS computer control helper
    WIFEDIVE.md                      Wifedive quickstart
    portos[.exe]                     the CLI, daemon, app-server and MCP server
    portos-tray[.exe]                Windows and macOS: the tray launcher, which
                                     runs the `portos` beside it
    plugins/computer-use/            the bundled plugin, ready for
        plugin.toml                  `portos plugin install --from`
        config.schema.json
        bin/portos-computer-use-worker[.exe]
    plugins/rtc-receiver/            Windows and macOS: the RTC receiver
        plugin.toml                  plugin, laid out the same way
        config.schema.json
        bin/portos-rtc-receiver-worker[.exe]
    plugins/wifedive/                Windows only: the Wifedive plugin (a
        plugin.toml                  realtime computer-use call; it captures
        config.schema.json           the display with Windows Graphics Capture)
        bin/portos-skydive-worker.exe
    plugins/agent/                   Windows and macOS: the agent plugin, with
        plugin.toml                  the avatar window and Codex beside its
        config.schema.json           worker, where the worker looks for them
        bin/portos-agent-worker[.exe]
        bin/portos-avatar[.exe]
        bin/codex[.exe]              the pinned Codex release (codex.release),
        bin/codex-code-mode-host[.exe]  which the droid runs before any other
        licenses/                    the notices of the reading dictionaries
                                     compiled into the worker, from
                                     third_party/portos-ruby-data
        licenses/codex/LICENSE       and Codex's licence and notice
        licenses/codex/NOTICE
    agents/                          Windows and macOS: the agents' characters
        NOTICE.md                    for the tray's Choose agent... (their
        <id>/model.vrm               licences in NOTICE.md): VRM models, or
        <id>/character.json          character packs (the manifest and the
        <id>/<its assets>            files it lists), from assets/agents;
                                     the models and art are in Git LFS
    README.md, LICENSE*              from the repository root

The models must be the real files (``git lfs pull``), each matching the
size and SHA-256 in ``assets/agents/agents.json``, and each pack's files the
size and SHA-256 its ``character.json`` names; ``--agents DIR`` takes them,
and that catalog, from another directory (the tests' fixtures).

Codex is fetched at packaging time (scripts/codex_release.py): the assets
codex.release pins for this platform are downloaded into ``--codex-cache``
(default ``<target-dir>/codex``), or taken from there when an earlier run
left them, and every one is checked against its SHA-256 in the pin before
it is unpacked; packaging fails on any difference. ``--codex-pin`` reads
another pin, for the tests' fixtures only (scripts/lint_codex_pin.py keeps
it out of the workflows).

    python scripts/package.py --verify dist

checks every file named in ``dist/SHA256SUMS`` and that every archive in
``dist`` is listed (exit 1 on any problem).

Exit codes: 0 written (or verified), 1 a build output is missing, the
pinned Codex could not be fetched or does not match its pin (or
verification failed), 2 usage.
"""

import argparse
import gzip
import hashlib
import io
import json
import os
import platform
import subprocess
import sys
import tarfile
import time
import zipfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import codex_release  # noqa: E402

REPO = Path(__file__).resolve().parent.parent
EXE = ".exe" if os.name == "nt" else ""
PLATFORMS = ("windows-x64", "macos-arm64", "macos-x64", "linux-amd64", "linux-arm64")
WIFEDIVE_GUIDE = REPO / "docs/guides/wifedive-quickstart.md"
AGENTS = REPO / "assets" / "agents"
# Notices that must accompany a plugin's binaries: the agent's worker compiles
# in the subtitles' reading dictionaries (crates/portos-ruby), whose licences
# (IPADIC, Unicode, MIT) ask for their text with every copy.
PLUGIN_NOTICES = {"agent": REPO / "third_party" / "portos-ruby-data"}
LFS_POINTER = b"version https://git-lfs.github.com/spec/"


def built_version(portos: Path) -> str:
    """The version a built `portos` reports. `-V` prints just `portos 0.8.2`;
    `--version` adds the build stamp (commit and build time), so it does not
    end with the version."""
    return subprocess.run([str(portos), "-V"], capture_output=True, text=True, check=True).stdout.split()[-1]


def host_platform() -> str:
    system = {"win32": "windows", "darwin": "macos"}.get(sys.platform, sys.platform)
    machine = platform.machine().lower()
    arch = {"amd64": "x64", "x86_64": "x64", "arm64": "arm64", "aarch64": "arm64"}.get(machine, machine)
    if system == "linux" and arch == "x64":
        arch = "amd64"
    return f"{system}-{arch}"


def bundled_plugins(platform_name: str):
    """(plugin ID, crate, binaries) for each native plugin a release for
    `platform_name` bundles. The binaries go in the plugin's `bin/`; the
    first is the worker its manifest runs.

    The RTC receiver ships on Windows and macOS, which decode H.264 with
    the system's own decoder. Linux leaves it out for now: there it
    decodes with an OpenH264 built from source, which Cisco's H.264 patent
    licence does not cover, and has no audio.

    The agent plugin ships on Windows and macOS too, with its avatar
    window (`portos-avatar`, a native webview) and the pinned Codex
    (`codex_release.release_files`) beside the worker. On Linux the avatar
    is a stub and the wake word has no microphone backend, so the plugin
    could not do anything there yet.

    The Wifedive plugin ships on Windows only: it captures the display with
    Windows Graphics Capture."""
    plugins = [("computer-use", "portos-computer-use", ("portos-computer-use-worker",))]
    if platform_name.startswith(("windows-", "macos-")):
        plugins.append(("rtc-receiver", "portos-rtc-receiver", ("portos-rtc-receiver-worker",)))
        plugins.append(("agent", "portos-agent", ("portos-agent-worker", "portos-avatar")))
    if platform_name.startswith("windows-"):
        plugins.append(("wifedive", "portos-skydive", ("portos-skydive-worker",)))
    return plugins


def default_codex_cache(build: Path) -> Path:
    """Where the pinned Codex is fetched to: `codex` beside the profile's
    build directory (`target/codex`)."""
    return build.parent / "codex"


def plugin_files(platform_name: str, build: Path, exe: str, codex_cache: Path = None, codex_pin: Path = None):
    """(path, source file, executable) for every file of the plugins a
    release for `platform_name` bundles, each under `plugins/<ID>/`. The
    archive and the installers all lay the plugins out this way. The
    agent's Codex files are in `codex_cache` (default
    `default_codex_cache`) once `provision_codex` has fetched them."""
    files = []
    for plugin_id, crate, binaries in bundled_plugins(platform_name):
        plugin = REPO / "crates" / crate / "plugin"
        files += [
            (f"plugins/{plugin_id}/plugin.toml", plugin / "plugin.toml", False),
            (f"plugins/{plugin_id}/config.schema.json", plugin / "config.schema.json", False),
        ]
        files += [(f"plugins/{plugin_id}/bin/{name}{exe}", build / f"{name}{exe}", True) for name in binaries]
        if plugin_id == "computer-use" and platform_name.startswith("macos-"):
            # The plugin can be installed outside the archive. Like wifedive,
            # its native backend resolves the helper beside its own executable.
            files.append(("plugins/computer-use/bin/portos-mac-backend", build / "portos-mac-backend", True))
        notices = PLUGIN_NOTICES.get(plugin_id)
        if notices:
            files += [(f"plugins/{plugin_id}/licenses/{p.name}", p, False) for p in sorted(notices.iterdir()) if p.is_file()]
        if plugin_id == "agent":
            cache = codex_cache or default_codex_cache(build)
            codex = codex_release.release_files(platform_name, cache, codex_pin or codex_release.PIN)
            files += [(f"plugins/{plugin_id}/{path}", source, executable) for path, source, executable in codex]
    return files


def provision_codex(platform_name: str, build: Path, codex_cache: Path = None, codex_pin: Path = None) -> list:
    """Fetches and verifies the pinned Codex a release for `platform_name`
    ships with the agent plugin (none without it). Returns the problems:
    an invalid pin, a failed download or a digest that differs."""
    if not any(plugin_id == "agent" for plugin_id, _, _ in bundled_plugins(platform_name)):
        return []
    try:
        codex_release.provision(platform_name, codex_cache or default_codex_cache(build), codex_pin or codex_release.PIN)
    except (codex_release.CodexError, OSError, tarfile.TarError) as e:
        return [f"the pinned Codex: {e}"]
    return []


def agent_models(agents: Path = AGENTS, catalog: Path = None):
    """(id, model) for each agent in `catalog` (`agents`/agents.json) with a
    model; the droid's own face has none."""
    catalog = json.loads((catalog or agents / "agents.json").read_text(encoding="utf-8"))
    return [(a["id"], a["model"]) for a in catalog["agents"] if a.get("model")]


def pack_assets(agents: Path, agent: str, model) -> list:
    """The files a character pack's manifest (`character.json`) lists, as
    {path, bytes, sha256}; none for a VRM model, or a manifest that cannot
    be read (agent_problems says so)."""
    if model.get("format", "vrm") != "character":
        return []
    try:
        manifest = json.loads((agents / agent / model["file"]).read_text(encoding="utf-8"))
        return list(manifest["assets"])
    except (OSError, ValueError, KeyError, TypeError):
        return []


def agent_files(platform_name: str, agents: Path = AGENTS):
    """(path, source file, executable) for the agents' characters and their
    notices, under `agents/`, beside the tray, which a release for
    `platform_name` has on Windows and macOS only: each VRM as
    `<id>/model.vrm`, each character pack as `<id>/character.json` and the
    files it lists. The archive and the MSI lay them out this way; the tray
    finds them there."""
    if not platform_name.startswith(("windows-", "macos-")):
        return []
    files = [("agents/NOTICE.md", agents / "NOTICE.md", False)]
    for agent, model in agent_models(agents):
        if model.get("format", "vrm") == "character":
            files.append((f"agents/{agent}/character.json", agents / agent / model["file"], False))
            files += [(f"agents/{agent}/{a['path']}", agents / agent / a["path"], False) for a in pack_assets(agents, agent, model)]
        else:
            files.append((f"agents/{agent}/model.vrm", agents / agent / model["file"], False))
    return files


def file_problem(path: Path, size: int, sha256: str, what: str):
    """Why `path` is not the file named: missing, a Git LFS pointer, or
    another size or SHA-256; None when it is."""
    if not path.is_file():
        return f"{path} is missing"
    data = path.read_bytes()
    if data.startswith(LFS_POINTER):
        return f"{path} is a Git LFS pointer; run `git lfs pull` first"
    if len(data) != size or hashlib.sha256(data).hexdigest() != sha256:
        return f"{path} is not the {what} (size or SHA-256 differ)"
    return None


def agent_problems(agents: Path = AGENTS, catalog: Path = None) -> list:
    """Why the characters in `agents` cannot ship: a model or pack file
    missing, a Git LFS pointer rather than the file, or not the size and
    SHA-256 agents.json (or the pack's character.json) names. `catalog` is
    another agents.json (an installation has none)."""
    problems = []
    for agent, model in agent_models(agents, catalog):
        path = agents / agent / model["file"]
        problem = file_problem(path, model["bytes"], model["sha256"], "model agents.json names")
        if problem:
            problems.append(problem)
            continue
        if model.get("format", "vrm") == "character":
            assets = pack_assets(agents, agent, model)
            if not assets:
                problems.append(f"{path} lists no files")
            for a in assets:
                problem = file_problem(agents / agent / a["path"], a["bytes"], a["sha256"], f"file {path.name} names")
                if problem:
                    problems.append(problem)
    return problems


def contents(build: Path, agents: Path = AGENTS, codex_cache: Path = None, codex_pin: Path = None):
    """(archive path, source file, executable) for every file, sorted."""
    files = [
        (f"portos{EXE}", build / f"portos{EXE}", True),
        (f"wifedive{EXE}", build / f"wifedive{EXE}", True),
        ("WIFEDIVE.md", WIFEDIVE_GUIDE, False),
        ("README.md", REPO / "README.md", False),
    ]
    if host_platform().startswith("macos-"):
        files.append(("portos-mac-backend", build / "portos-mac-backend", True))
    files += plugin_files(host_platform(), build, EXE, codex_cache, codex_pin)
    if host_platform().startswith(("windows-", "macos-")):
        # The tray launcher: starts the daemon and opens the droid.
        files.append((f"portos-tray{EXE}", build / f"portos-tray{EXE}", True))
    files += agent_files(host_platform(), agents)
    files += [(p.name, p, False) for p in sorted(REPO.glob("LICENSE*")) if p.is_file()]
    if EXE:
        # Runs the daemon from the Windows logon task without a console.
        files.append(("portosw.exe", build / "portosw.exe", True))
    return sorted(files)


def write_zip(path: Path, root: str, files, mtime: float) -> None:
    stamp = time.gmtime(max(mtime, 315532800))[:6]  # Zip cannot store dates before 1980.
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        for name, source, executable in files:
            info = zipfile.ZipInfo(f"{root}/{name}", stamp)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = (0o100755 if executable else 0o100644) << 16
            z.writestr(info, source.read_bytes())


def write_tar(path: Path, root: str, files, mtime: float) -> None:
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.PAX_FORMAT) as t:
        for name, source, executable in files:
            data = source.read_bytes()
            info = tarfile.TarInfo(f"{root}/{name}")
            info.size = len(data)
            info.mode = 0o755 if executable else 0o644
            info.mtime = int(mtime)
            info.uname = info.gname = ""
            t.addfile(info, io.BytesIO(data))
    # A fixed gzip header (no name, fixed time) keeps the archive reproducible.
    with open(path, "wb") as out, gzip.GzipFile(filename="", mode="wb", fileobj=out, mtime=int(mtime)) as gz:
        gz.write(raw.getvalue())


def record_checksum(sums: Path, archive: Path) -> str:
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    lines = sums.read_text(encoding="utf-8").splitlines() if sums.exists() else []
    lines = [line for line in lines if not line.endswith(f"  {archive.name}")]
    lines.append(f"{digest}  {archive.name}")
    sums.write_bytes(("\n".join(sorted(lines, key=lambda l: l.split("  ", 1)[-1])) + "\n").encode("utf-8"))
    return digest


ARCHIVE_SUFFIXES = (".zip", ".tar.gz", ".deb", ".pkg", ".msi", ".cdx.json")


def verify(out: Path) -> list:
    """Problems with the release directory `out` against its SHA256SUMS
    (test plan R01, the checksum half): every listed file exists and
    matches, every archive is listed, and no name is listed twice."""
    sums = out / "SHA256SUMS"
    if not sums.is_file():
        return [f"{sums} is missing"]
    problems, listed = [], set()
    for number, line in enumerate(sums.read_text(encoding="utf-8").splitlines(), 1):
        digest, sep, name = line.partition("  ")
        if not sep or len(digest) != 64 or any(c not in "0123456789abcdef" for c in digest) or not name or "/" in name or "\\" in name:
            problems.append(f"SHA256SUMS line {number} is malformed: {line!r}")
            continue
        if name in listed:
            problems.append(f"{name} is listed twice")
        listed.add(name)
        path = out / name
        if not path.is_file():
            problems.append(f"{name} is listed but missing")
        elif hashlib.sha256(path.read_bytes()).hexdigest() != digest:
            problems.append(f"{name} does not match its checksum")
    for path in sorted(out.iterdir()):
        if path.name.endswith(ARCHIVE_SUFFIXES) and path.name not in listed:
            problems.append(f"{path.name} is not listed in SHA256SUMS")
    return problems


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="Build the standalone portos CLI archive.")
    parser.add_argument("--profile", default="release", help="cargo profile to package (default release)")
    parser.add_argument("--target-dir", type=Path, default=Path(os.environ.get("CARGO_TARGET_DIR", REPO / "target")))
    parser.add_argument("--out", type=Path, default=REPO / "dist", help="output directory (default dist)")
    parser.add_argument("--platform", default=None, help=f"archive platform name (default this host; one of {', '.join(PLATFORMS)})")
    parser.add_argument("--verify", type=Path, metavar="DIR", help="only check DIR's archives against its SHA256SUMS; exit 1 on any problem")
    parser.add_argument("--agents", type=Path, default=AGENTS, help="the agents' catalog and models (default assets/agents)")
    parser.add_argument("--codex-cache", type=Path, help="where the pinned Codex is fetched to (default <target-dir>/codex)")
    parser.add_argument("--codex-pin", type=Path, help="another pin than codex.release (the tests' fixtures only)")
    args = parser.parse_args(argv)

    if args.verify is not None:
        problems = verify(args.verify)
        for problem in problems:
            print(f"package: {problem}", file=sys.stderr)
        if not problems:
            print(f"package: every file in {args.verify / 'SHA256SUMS'} matches")
        return 1 if problems else 0

    name = args.platform or host_platform()
    if name not in PLATFORMS:
        print(f"package: unknown platform {name!r}; pass --platform with one of {', '.join(PLATFORMS)}", file=sys.stderr)
        return 2
    # --platform only names the archive: the binaries are this host's build.
    if name.split("-")[0] != host_platform().split("-")[0]:
        print(f"package: cannot package {name} on {host_platform()}; build and package on that system", file=sys.stderr)
        return 2
    build = args.target_dir / args.profile
    # Like the binaries, this host's: --platform only names the archive.
    problems = provision_codex(host_platform(), build, args.codex_cache, args.codex_pin)
    for problem in problems:
        print(f"package: {problem}", file=sys.stderr)
    if problems:
        return 1
    files = contents(build, args.agents, args.codex_cache, args.codex_pin)
    missing = [str(source) for _, source, _ in files if not source.is_file()]
    if missing:
        print(f"package: missing {', '.join(missing)}. Run `sh scripts/build_wifedive.sh {args.profile} --workspace` first", file=sys.stderr)
        return 1
    if agent_files(name, args.agents):
        problems = agent_problems(args.agents)
        for problem in problems:
            print(f"package: {problem}", file=sys.stderr)
        if problems:
            return 1
    version = built_version(build / f"portos{EXE}")
    root = f"portos-{version}-{name}"
    mtime = float(os.environ.get("SOURCE_DATE_EPOCH", 315532800))
    args.out.mkdir(parents=True, exist_ok=True)
    if name.startswith("windows"):
        archive = args.out / f"{root}.zip"
        write_zip(archive, root, files, mtime)
    else:
        archive = args.out / f"{root}.tar.gz"
        write_tar(archive, root, files, mtime)
    digest = record_checksum(args.out / "SHA256SUMS", archive)
    print(archive)
    print(f"package: sha256 {digest}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
