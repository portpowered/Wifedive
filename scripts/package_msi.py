r"""Builds the `portos` Windows installer (MSI) from a Windows cargo build
(architecture plan §11, release plan §6). Stages the files that
``packaging/windows/portos.wxs`` names with the standard library, then
runs the WiX toolset (v4 or later, `wix` on PATH; the release workflow
installs 5.x), which is not bundled. The MSI installs per user, under
%LOCALAPPDATA%\Programs\PortOS, with no administrator rights: see the
comment at the top of the .wxs for what it installs and changes.

    PORTOS_BUILD_ID=1 sh scripts/build_wifedive.sh release --workspace
    python scripts/package_msi.py --profile release --manufacturer NAME

Writes ``dist/portos-wifedive-<version>-windows-x64.msi`` and adds its line to
``dist/SHA256SUMS``. Like the archive, it installs the pinned Codex
beside the agent's worker, fetched and verified at packaging time
(``--codex-cache``, ``--codex-pin``: see scripts/package.py). Like the
archives it is unsigned: the release
workflow's signing job builds it again from Authenticode-signed
executables and signs it (scripts/signing.py). ``--stage-only`` stops after staging,
on any host, and prints the staging directory. The manufacturer (the
publisher shown in Apps & features) is passed in, never assumed.

Exit codes: 0 written, 1 a build output is missing, the pinned Codex
could not be fetched or verified, or WiX failed, 2 usage
(including no `wix` on PATH).
"""

import argparse
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import package  # noqa: E402

REPO = package.REPO
WXS = REPO / "packaging" / "windows" / "portos.wxs"
ICON = REPO / "assets" / "brand" / "portos.ico"
PLATFORM = "windows-x64"


def msi_version(version: str) -> str:
    """The MSI ProductVersion: major.minor.patch, within MSI's limits. A
    pre-release shares its release's (the MSI allows same-version
    upgrades)."""
    m = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)(-[0-9A-Za-z.]+)?", version)
    if not m:
        raise ValueError(f"{version!r} is not a release version like 1.2.3 or 1.2.3-rc.1")
    major, minor, patch = (int(g) for g in m.groups()[:3])
    if major > 255 or minor > 255 or patch > 65535:
        raise ValueError(f"{version!r} is outside the MSI version range (255.255.65535)")
    return f"{major}.{minor}.{patch}"


def contents(build: Path, agents: Path = package.AGENTS, codex_cache: Path = None, codex_pin: Path = None):
    """(staged path, source file or bytes) for every file, sorted. The
    agent's Codex comes from `codex_cache` (`package.provision_codex`)."""
    files = [
        ("portos.exe", build / "portos.exe"),
        ("wifedive.exe", build / "wifedive.exe"),
        ("WIFEDIVE.md", package.WIFEDIVE_GUIDE),
        ("portosw.exe", build / "portosw.exe"),
        ("portos-tray.exe", build / "portos-tray.exe"),
        ("portos.managed", b"msi\n"),
        ("README.md", REPO / "README.md"),
    ]
    files += [(path, source) for path, source, _ in package.plugin_files(PLATFORM, build, ".exe", codex_cache, codex_pin)]
    # The agents' models for the tray's Choose agent..., and their notices.
    files += [(path, source) for path, source, _ in package.agent_files(PLATFORM, agents)]
    return sorted(files, key=lambda f: f[0])


def stage(build: Path, work: Path, agents: Path = package.AGENTS, codex_cache: Path = None, codex_pin: Path = None) -> Path:
    if work.exists():
        shutil.rmtree(work)
    for path, source in contents(build, agents, codex_cache, codex_pin):
        target = work / path
        target.parent.mkdir(parents=True, exist_ok=True)
        if isinstance(source, bytes):
            target.write_bytes(source)
        else:
            shutil.copyfile(source, target)
    return work


# The cabinet's compression. mszip, not LZX `high`: with the agent's Codex
# (about 450 MB) `high` took the release runner 2 min 40 s per MSI, mszip a
# fraction of that, for a somewhat larger MSI. `none` is for throwaway test
# builds.
COMPRESSION = ("none", "low", "medium", "high", "mszip")
DEFAULT_COMPRESSION = "mszip"


def wix_command(stage_dir: Path, version: str, manufacturer: str, out: Path, compression: str = DEFAULT_COMPRESSION) -> list:
    if not manufacturer.strip() or any(ord(c) < 32 for c in manufacturer):
        raise ValueError("--manufacturer must be a non-empty single line")
    if compression not in COMPRESSION:
        raise ValueError(f"--compression must be one of {', '.join(COMPRESSION)}")
    return [
        "wix",
        "build",
        "-arch",
        "x64",
        "-d",
        f"Stage={stage_dir}",
        "-d",
        f"Icon={ICON}",
        "-d",
        f"Version={msi_version(version)}",
        "-d",
        f"Manufacturer={manufacturer}",
        "-d",
        f"Compression={compression}",
        # No .wixpdb (debug data) beside the MSI in dist.
        "-pdbtype",
        "none",
        "-o",
        str(out),
        str(WXS),
    ]


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="Build the portos Windows installer.")
    parser.add_argument("--profile", default="release", help="cargo profile to package (default release)")
    parser.add_argument("--target-dir", type=Path, default=Path(os.environ.get("CARGO_TARGET_DIR", REPO / "target")))
    parser.add_argument("--out", type=Path, default=REPO / "dist", help="output directory (default dist)")
    parser.add_argument("--version", help="the version to record (default: ask the built portos)")
    parser.add_argument(
        "--manufacturer", default=os.environ.get("PORTOS_MSI_MANUFACTURER"), help="the publisher (default $PORTOS_MSI_MANUFACTURER)"
    )
    parser.add_argument("--stage-only", action="store_true", help="stage the files, then stop")
    parser.add_argument(
        "--compression", choices=COMPRESSION, default=DEFAULT_COMPRESSION, help=f"the cabinet's compression (default {DEFAULT_COMPRESSION})"
    )
    parser.add_argument("--agents", type=Path, default=package.AGENTS, help="the agents' catalog and models (default assets/agents)")
    parser.add_argument("--codex-cache", type=Path, help="where the pinned Codex is fetched to (default <target-dir>/codex)")
    parser.add_argument("--codex-pin", type=Path, help="another pin than codex.release (the tests' fixtures only)")
    args = parser.parse_args(argv)

    if not args.stage_only:
        if not args.manufacturer:
            print("package_msi: pass --manufacturer NAME (or set PORTOS_MSI_MANUFACTURER)", file=sys.stderr)
            return 2
        if shutil.which("wix") is None:
            print("package_msi: the WiX toolset (`wix`, v4 or later) is not on PATH; use --stage-only without it", file=sys.stderr)
            return 2
    build = args.target_dir / args.profile
    problems = package.provision_codex(PLATFORM, build, args.codex_cache, args.codex_pin)
    for problem in problems:
        print(f"package_msi: {problem}", file=sys.stderr)
    if problems:
        return 1
    missing = [
        str(source) for _, source in contents(build, args.agents, args.codex_cache, args.codex_pin) if not isinstance(source, bytes) and not source.is_file()
    ]
    if missing:
        print(f"package_msi: missing {', '.join(missing)}; run `sh scripts/build_wifedive.sh release --workspace` on Windows first", file=sys.stderr)
        return 1
    problems = package.agent_problems(args.agents)
    for problem in problems:
        print(f"package_msi: {problem}", file=sys.stderr)
    if problems:
        return 1
    staged = stage(build, args.target_dir / "msi" / PLATFORM, args.agents, args.codex_cache, args.codex_pin)
    if args.stage_only:
        print(staged)
        return 0
    version = args.version or package.built_version(build / "portos.exe")
    args.out.mkdir(parents=True, exist_ok=True)
    msi = args.out / f"portos-wifedive-{version}-{PLATFORM}.msi"
    try:
        command = wix_command(staged, version, args.manufacturer, msi, args.compression)
    except ValueError as e:
        print(f"package_msi: {e}", file=sys.stderr)
        return 2
    result = subprocess.run(command, capture_output=True, text=True)
    if result.returncode != 0:
        print(f"package_msi: wix build failed: {(result.stdout + result.stderr).strip()}", file=sys.stderr)
        return 1
    digest = package.record_checksum(args.out / "SHA256SUMS", msi)
    print(msi)
    print(f"package_msi: sha256 {digest}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
