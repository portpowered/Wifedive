"""One Skydive bundle for one OS and CPU (release plan section 3a).
Standard library only, Python 3.9+.

    python scripts/skydive_bundle.py --target x86_64-unknown-linux-gnu --version 0.8.3 [--build target/release] [--out skydive-dist]

Packs `wifedive` (the generic CLI) and `skydive-roborock` (the robot CLI) for the Rust target
triple into `skydive-<version>-<target>.tar.gz` (`.zip` for Windows), with the two licences, and
writes `<archive>.sha256` beside it. The target is in the name so no bundle is mistaken for
another CPU's. Build the two binaries first:

    sh scripts/build_wifedive.sh release
    cargo build --release --locked -p skydive-roborock

Exit codes: 0 written, 1 a binary is missing, 2 usage.
"""

import argparse
import hashlib
import sys
import tarfile
import zipfile
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
TARGETS = (
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
)
BINARIES = ("wifedive", "skydive-roborock")
LICENSES = ("LICENSE-APACHE", "LICENSE-MIT")


def archive_name(version: str, target: str) -> str:
    return f"skydive-{version}-{target}." + ("zip" if "windows" in target else "tar.gz")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--target", required=True, choices=TARGETS)
    ap.add_argument("--version", required=True)
    ap.add_argument("--build", default=str(REPO / "target" / "release"), help="the folder holding the built binaries")
    ap.add_argument("--out", default="skydive-dist")
    args = ap.parse_args()

    exe = ".exe" if "windows" in args.target else ""
    build = Path(args.build)
    files = [(build / f"{name}{exe}", f"{name}{exe}", 0o755) for name in BINARIES]
    if args.target.endswith("-apple-darwin"):
        files.append((build / "portos-mac-backend", "portos-mac-backend", 0o755))
    files.append((REPO / "docs/guides/wifedive-quickstart.md", "WIFEDIVE.md", 0o644))
    files += [(REPO / name, name, 0o644) for name in LICENSES]
    missing = [str(src) for src, _, _ in files if not src.is_file()]
    if missing:
        print("skydive_bundle: missing: " + ", ".join(missing), file=sys.stderr)
        return 1

    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    archive = out / archive_name(args.version, args.target)
    root = archive.name.removesuffix(".tar.gz").removesuffix(".zip")
    if archive.suffix == ".zip":
        with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as z:
            for src, name, _ in files:
                z.write(src, f"{root}/{name}")
    else:
        with tarfile.open(archive, "w:gz") as t:
            for src, name, mode in files:
                info = t.gettarinfo(str(src), f"{root}/{name}")
                info.mode, info.uid, info.gid, info.uname, info.gname = mode, 0, 0, "", ""
                with open(src, "rb") as f:
                    t.addfile(info, f)
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    # As bytes: text mode ends the line with CRLF on Windows, and `sha256sum -c` then looks for "<name>\r".
    (out / (archive.name + ".sha256")).write_bytes(f"{digest}  {archive.name}\n".encode())
    print(f"{archive} {digest}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
