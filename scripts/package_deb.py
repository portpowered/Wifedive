"""Builds the `portos` Debian package from a Linux cargo build
(architecture plan §11, release plan §6). Standard library only: a .deb
is an ar archive of `debian-binary`, `control.tar.gz` and `data.tar.gz`.

    sh scripts/build_wifedive.sh release --workspace
    python scripts/package_deb.py --profile release --maintainer "Name <address>"

Writes ``dist/portos_<version>_<arch>.deb`` and adds its line to
``dist/SHA256SUMS``. Like the archives it is unsigned (the signed APT
repository is release engineering's) and reproducible: entries are
sorted and timestamped with ``SOURCE_DATE_EPOCH``.

Installs:

    /usr/bin/portos
    /usr/bin/wifedive
    /usr/lib/portos/plugins/computer-use/   for `portos plugin install --from`
    /usr/lib/portos/managed                 `portos update` defers to APT
    /usr/lib/systemd/system/portos.service  the daemon as user portos on
                                            /var/lib/portos
    /usr/share/doc/portos/                  README.md and copyright

The maintainer scripts in ``packaging/debian`` create the portos user and
home and start the service; removing keeps the home, purging deletes it.

Exit codes: 0 written, 1 a build output is missing, 2 usage.
"""

import argparse
import gzip
import hashlib
import io
import math
import os
import re
import sys
import tarfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import package  # noqa: E402

REPO = package.REPO
DEBIAN = REPO / "packaging" / "debian"
ARCHES = {"linux-amd64": "amd64", "linux-arm64": "arm64"}
SCRIPTS = ("postinst", "prerm", "postrm")


def deb_version(version: str) -> str:
    """Semver to a Debian version: a pre-release sorts before its release."""
    if not re.fullmatch(r"\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?", version):
        raise ValueError(f"{version!r} is not a release version like 1.2.3 or 1.2.3-rc.1")
    return version.replace("-", "~", 1)


def contents(build: Path):
    """(installed path, source file or bytes, mode) for every file, sorted."""
    plugin = REPO / "crates/portos-computer-use/plugin"
    files = [
        ("usr/bin/portos", build / "portos", 0o755),
        ("usr/bin/wifedive", build / "wifedive", 0o755),
        ("usr/share/doc/portos/WIFEDIVE.md", package.WIFEDIVE_GUIDE, 0o644),
        ("usr/lib/portos/plugins/computer-use/plugin.toml", plugin / "plugin.toml", 0o644),
        ("usr/lib/portos/plugins/computer-use/config.schema.json", plugin / "config.schema.json", 0o644),
        ("usr/lib/portos/plugins/computer-use/bin/portos-computer-use-worker", build / "portos-computer-use-worker", 0o755),
        # `portos update` leaves an APT install to APT.
        ("usr/lib/portos/managed", b"deb\n", 0o644),
        ("usr/lib/systemd/system/portos.service", DEBIAN / "portos.service", 0o644),
        ("usr/share/doc/portos/README.md", REPO / "README.md", 0o644),
    ]
    licenses = sorted(p for p in REPO.glob("LICENSE*") if p.is_file())
    if licenses:
        files.append(("usr/share/doc/portos/copyright", licenses[0], 0o644))
    return sorted(files)


def control(version: str, arch: str, installed_kib: int, maintainer: str) -> str:
    # No maintainer address is invented here: release engineering passes it.
    if not re.fullmatch(r"[^<>\n]+ <[^<>@\s]+@[^<>@\s]+>", maintainer):
        raise ValueError(f"--maintainer must be `Name <address>`, not {maintainer!r}")
    return (
        "Package: portos\n"
        f"Version: {deb_version(version)}\n"
        f"Architecture: {arch}\n"
        f"Maintainer: {maintainer}\n"
        f"Installed-Size: {installed_kib}\n"
        "Depends: adduser, util-linux\n"
        "Section: net\n"
        "Priority: optional\n"
        "Homepage: https://portoperatingsystem.com\n"
        "Description: Port OS daemon and command line\n"
        " Controls local devices and services with plugins, alone or linked to\n"
        " Port OS Cloud. Runs as a systemd service under the portos user.\n"
    )


def _tar_gz(entries, mtime: int) -> bytes:
    """A gzip'd tar of (path, bytes or None for a directory, mode), with
    every parent directory listed, owned by root."""
    names = {}
    for path, data, mode in entries:
        parts = path.split("/")
        for i in range(1, len(parts)):
            names.setdefault("/".join(parts[:i]) + "/", (None, 0o755))
        names[path] = (data, mode)
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.GNU_FORMAT) as t:
        root = tarfile.TarInfo("./")
        root.type, root.mode, root.mtime = tarfile.DIRTYPE, 0o755, mtime
        root.uname = root.gname = "root"
        t.addfile(root)
        for name in sorted(names):
            data, mode = names[name]
            info = tarfile.TarInfo("./" + name)
            info.mode, info.mtime = mode, mtime
            info.uid = info.gid = 0
            info.uname = info.gname = "root"
            if data is None:
                info.type = tarfile.DIRTYPE
                t.addfile(info)
            else:
                info.size = len(data)
                t.addfile(info, io.BytesIO(data))
    out = io.BytesIO()
    with gzip.GzipFile(filename="", mode="wb", fileobj=out, mtime=mtime) as gz:
        gz.write(raw.getvalue())
    return out.getvalue()


def _ar(members, mtime: int) -> bytes:
    out = bytearray(b"!<arch>\n")
    for name, data in members:
        header = f"{name:<16}{mtime:<12}{0:<6}{0:<6}{'100644':<8}{len(data):<10}`\n"
        out += header.encode("ascii") + data
        if len(data) % 2:
            out += b"\n"
    return bytes(out)


def build_deb(build: Path, out: Path, version: str, arch: str, mtime: int, maintainer: str) -> Path:
    files = [(path, source if isinstance(source, bytes) else source.read_bytes(), mode) for path, source, mode in contents(build)]
    md5sums = "".join(f"{hashlib.md5(data).hexdigest()}  {path}\n" for path, data, _ in files)  # noqa: S324 (dpkg's format)
    kib = math.ceil(sum(len(data) for _, data, _ in files) / 1024)
    control_entries = [("control", control(version, arch, kib, maintainer).encode(), 0o644), ("md5sums", md5sums.encode(), 0o644)]
    control_entries += [(name, (DEBIAN / name).read_bytes().replace(b"\r\n", b"\n"), 0o755) for name in SCRIPTS]
    deb = _ar(
        [("debian-binary", b"2.0\n"), ("control.tar.gz", _tar_gz(control_entries, mtime)), ("data.tar.gz", _tar_gz(files, mtime))],
        mtime,
    )
    out.mkdir(parents=True, exist_ok=True)
    path = out / f"portos_{deb_version(version)}_{arch}.deb"
    path.write_bytes(deb)
    return path


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="Build the portos Debian package.")
    parser.add_argument("--profile", default="release", help="cargo profile to package (default release)")
    parser.add_argument("--target-dir", type=Path, default=Path(os.environ.get("CARGO_TARGET_DIR", REPO / "target")))
    parser.add_argument("--out", type=Path, default=REPO / "dist", help="output directory (default dist)")
    parser.add_argument("--platform", default=None, help=f"one of {', '.join(ARCHES)} (default this host)")
    parser.add_argument("--version", help="the version to record (default: ask the built portos)")
    parser.add_argument(
        "--maintainer", default=os.environ.get("PORTOS_DEB_MAINTAINER"), help="`Name <address>` (default $PORTOS_DEB_MAINTAINER)"
    )
    args = parser.parse_args(argv)

    if not args.maintainer:
        print('package_deb: pass --maintainer "Name <address>" (or set PORTOS_DEB_MAINTAINER)', file=sys.stderr)
        return 2
    name = args.platform or package.host_platform()
    if name not in ARCHES:
        print(f"package_deb: Debian packages are built for {', '.join(ARCHES)}, not {name}", file=sys.stderr)
        return 2
    build = args.target_dir / args.profile
    missing = [str(source) for _, source, _ in contents(build) if not isinstance(source, bytes) and not source.is_file()]
    if missing:
        print(f"package_deb: missing {', '.join(missing)}; run `sh scripts/build_wifedive.sh release --workspace` on Linux first", file=sys.stderr)
        return 1
    version = args.version or package.built_version(build / "portos")
    try:
        deb = build_deb(build, args.out, version, ARCHES[name], int(os.environ.get("SOURCE_DATE_EPOCH", 315532800)), args.maintainer)
    except ValueError as e:
        print(f"package_deb: {e}", file=sys.stderr)
        return 2
    digest = package.record_checksum(args.out / "SHA256SUMS", deb)
    print(deb)
    print(f"package_deb: sha256 {digest}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
