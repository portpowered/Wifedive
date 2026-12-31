"""Builds the `portos` macOS installer package from a macOS cargo build
(architecture plan §11, release plan §6). Stages the payload and the
install scripts with the standard library, then runs Apple's `pkgbuild`,
which only exists on macOS.

    sh scripts/build_wifedive.sh release --workspace
    python scripts/package_pkg.py --profile release

Writes ``dist/portos-<version>-macos-<arch>.pkg`` and adds its line to
``dist/SHA256SUMS``. Like the archives it is unsigned: the release
workflow's signing job builds it again from Developer ID-signed
executables, signs it with `productsign`, notarizes and staples it
(scripts/signing.py).
``--stage-only`` stops after staging, on any host, and prints the
staging directory.

Installs:

    /usr/local/bin/portos
    /usr/local/bin/portos-tray
    /usr/local/bin/wifedive
    /usr/local/bin/portos-mac-backend
    /usr/local/lib/portos/plugins/<ID>/           the bundled plugins (computer-use,
                                                  rtc-receiver, and agent with its
                                                  avatar and the pinned Codex, fetched
                                                  and verified as scripts/package.py
                                                  does), for `portos plugin install --from`
    /usr/local/lib/portos/managed                 `portos update` defers to the installer
    /usr/local/lib/portos/uninstall.sh            the package has no uninstaller of its own
    /usr/local/share/doc/portos/README.md
    /Library/LaunchDaemons/com.portoperatingsystem.portos.daemon.plist
                                                  the daemon as user _portos on
                                                  /Library/Application Support/PortOS

The scripts in ``packaging/macos/scripts`` create the _portos user and
home and start the daemon; ``uninstall.sh`` keeps the home unless
``--purge``.

Exit codes: 0 written, 1 a build output is missing, the pinned Codex
could not be fetched or verified, or pkgbuild failed,
2 usage (including no pkgbuild on this host).
"""

import argparse
import os
import shutil
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import package  # noqa: E402

REPO = package.REPO
MACOS = REPO / "packaging" / "macos"
IDENTIFIER = "com.portoperatingsystem.portos"
LABEL = "com.portoperatingsystem.portos.daemon"
PLATFORMS = ("macos-arm64", "macos-x64")
SCRIPTS = ("preinstall", "postinstall")


def contents(build: Path, platform_name: str = PLATFORMS[0], codex_cache: Path = None, codex_pin: Path = None):
    """(installed path, source file or bytes, mode) for every file, sorted.
    The plugins are the ones `package.bundled_plugins` names for macOS
    (the same on both architectures), with the agent's Codex for
    `platform_name`'s architecture from `codex_cache`
    (`package.provision_codex`)."""
    lib = "usr/local/lib/portos"
    plugins = package.plugin_files(platform_name, build, "", codex_cache, codex_pin)
    files = [
        ("usr/local/bin/portos", build / "portos", 0o755),
        ("usr/local/bin/portos-tray", build / "portos-tray", 0o755),
        ("usr/local/bin/wifedive", build / "wifedive", 0o755),
        ("usr/local/share/doc/portos/WIFEDIVE.md", package.WIFEDIVE_GUIDE, 0o644),
        ("usr/local/bin/portos-mac-backend", build / "portos-mac-backend", 0o755),
        *((f"{lib}/{path}", source, 0o755 if executable else 0o644) for path, source, executable in plugins),
        (f"{lib}/managed", b"pkg\n", 0o644),
        (f"{lib}/uninstall.sh", MACOS / "uninstall.sh", 0o755),
        ("usr/local/share/doc/portos/README.md", REPO / "README.md", 0o644),
        (f"Library/LaunchDaemons/{LABEL}.plist", MACOS / f"{LABEL}.plist", 0o644),
    ]
    return sorted(files, key=lambda f: f[0])


def _is_text(path: Path) -> bool:
    """Text from the checkout gets LF endings, whatever git did; built
    binaries are copied as they are."""
    return path.suffix in (".sh", ".plist", ".toml", ".json", ".md")


def stage(build: Path, work: Path, platform_name: str = PLATFORMS[0], codex_cache: Path = None, codex_pin: Path = None) -> tuple:
    """Writes work/root (the payload) and work/scripts. Returns (root,
    scripts, [(path, mode)]) — the modes are also set on disk where the
    file system keeps them."""
    if work.exists():
        shutil.rmtree(work)
    root, scripts = work / "root", work / "scripts"
    modes = []
    for path, source, mode in contents(build, platform_name, codex_cache, codex_pin):
        data = source if isinstance(source, bytes) else source.read_bytes()
        if not isinstance(source, bytes) and _is_text(source):
            data = data.replace(b"\r\n", b"\n")
        target = root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
        os.chmod(target, mode)
        modes.append((path, mode))
    scripts.mkdir(parents=True)
    for name in SCRIPTS:
        target = scripts / name
        target.write_bytes((MACOS / "scripts" / name).read_bytes().replace(b"\r\n", b"\n"))
        os.chmod(target, 0o755)
        modes.append((f"scripts/{name}", 0o755))
    return root, scripts, modes


def pkgbuild_command(root: Path, scripts: Path, version: str, out: Path) -> list:
    return [
        "pkgbuild",
        "--root",
        str(root),
        "--scripts",
        str(scripts),
        "--identifier",
        IDENTIFIER,
        "--version",
        version,
        "--install-location",
        "/",
        "--ownership",
        "recommended",
        str(out),
    ]


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="Build the portos macOS installer package.")
    parser.add_argument("--profile", default="release", help="cargo profile to package (default release)")
    parser.add_argument("--target-dir", type=Path, default=Path(os.environ.get("CARGO_TARGET_DIR", REPO / "target")))
    parser.add_argument("--out", type=Path, default=REPO / "dist", help="output directory (default dist)")
    parser.add_argument("--platform", default=None, help=f"one of {', '.join(PLATFORMS)} (default this host)")
    parser.add_argument("--version", help="the version to record (default: ask the built portos)")
    parser.add_argument("--stage-only", action="store_true", help="stage the payload and scripts, then stop")
    parser.add_argument("--codex-cache", type=Path, help="where the pinned Codex is fetched to (default <target-dir>/codex)")
    parser.add_argument("--codex-pin", type=Path, help="another pin than codex.release (the tests' fixtures only)")
    args = parser.parse_args(argv)

    name = args.platform or package.host_platform()
    if name not in PLATFORMS:
        print(f"package_pkg: macOS packages are built for {', '.join(PLATFORMS)}, not {name}", file=sys.stderr)
        return 2
    if not args.stage_only and shutil.which("pkgbuild") is None:
        print("package_pkg: pkgbuild is not installed (it ships with macOS); use --stage-only elsewhere", file=sys.stderr)
        return 2
    build = args.target_dir / args.profile
    problems = package.provision_codex(name, build, args.codex_cache, args.codex_pin)
    for problem in problems:
        print(f"package_pkg: {problem}", file=sys.stderr)
    if problems:
        return 1
    files = contents(build, name, args.codex_cache, args.codex_pin)
    missing = [str(source) for _, source, _ in files if not isinstance(source, bytes) and not source.is_file()]
    if missing:
        print(f"package_pkg: missing {', '.join(missing)}; run `sh scripts/build_wifedive.sh release --workspace` on macOS first", file=sys.stderr)
        return 1
    root, scripts, _ = stage(build, args.target_dir / "pkg" / name, name, args.codex_cache, args.codex_pin)
    if args.stage_only:
        print(root.parent)
        return 0
    version = args.version or package.built_version(build / "portos")
    args.out.mkdir(parents=True, exist_ok=True)
    pkg = args.out / f"portos-{version}-{name}.pkg"
    result = subprocess.run(pkgbuild_command(root, scripts, version, pkg), capture_output=True, text=True)
    if result.returncode != 0:
        print(f"package_pkg: pkgbuild failed: {result.stderr.strip()}", file=sys.stderr)
        return 1
    digest = package.record_checksum(args.out / "SHA256SUMS", pkg)
    print(pkg)
    print(f"package_pkg: sha256 {digest}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
