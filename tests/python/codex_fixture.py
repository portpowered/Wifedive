"""A stand-in for the pinned Codex release, for the packaging tests.

`fake_release` writes small archives for every platform's pinned assets,
a LICENSE and a NOTICE, and a pin (like codex.release) that names their
SHA-256, into a cache that already holds them: packaging with
``--codex-pin`` and ``--codex-cache`` then verifies and unpacks them and
downloads nothing. Not a test module itself (parallel.py runs test*.py).
"""

import gzip
import hashlib
import io
import sys
import tarfile
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts"))
import codex_release  # noqa: E402

TAG = "rust-v0.0.1"
COMMIT = "0" * 40


def stand_in(program: str, platform_name: str) -> bytes:
    """What the unpacked `program` for the platform holds."""
    return f"{codex_release.member_name(program, platform_name)} stand-in\n".encode()


def archive(member: str, data: bytes) -> bytes:
    """A .tar.gz holding one executable file, as Codex's release assets do.
    The same bytes every time: gzip's header time is fixed, not now."""
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w") as t:
        info = tarfile.TarInfo(member)
        info.size, info.mode = len(data), 0o755
        t.addfile(info, io.BytesIO(data))
    return gzip.compress(raw.getvalue(), mtime=0)


def assets() -> dict:
    """{url: bytes} for everything the fake pin names, as GitHub serves it."""
    served = {f"{codex_release.RAW}/{COMMIT}/{name}": f"{name} stand-in\n".encode() for name in codex_release.NOTICES}
    for platform_name in codex_release.TARGETS:
        for program in codex_release.PROGRAMS:
            name = codex_release.asset_name(program, platform_name)
            data = archive(codex_release.member_name(program, platform_name), stand_in(program, platform_name))
            served[f"{codex_release.REPOSITORY}/releases/download/{TAG}/{name}"] = data
    return served


def pin_text(served: dict) -> str:
    sha = {url.rsplit("/", 1)[1]: hashlib.sha256(data).hexdigest() for url, data in served.items()}
    lines = [f'repo = "{codex_release.REPOSITORY}"', f'tag = "{TAG}"', f'commit = "{COMMIT}"', "", "[notices]"]
    lines += [f'"{name}" = "{sha[name]}"' for name in codex_release.NOTICES]
    for platform_name in codex_release.TARGETS:
        lines += ["", f"[assets.{platform_name}]"]
        lines += [f'"{n}" = "{sha[n]}"' for n in (codex_release.asset_name(p, platform_name) for p in codex_release.PROGRAMS)]
    return "\n".join(lines) + "\n"


def fake_release(into: Path, cached: bool = True):
    """(pin, cache): a fake pin in `into`, and a cache that holds its assets
    (empty when not `cached`)."""
    into.mkdir(parents=True, exist_ok=True)
    served = assets()
    pin = into / "codex.release"
    pin.write_bytes(pin_text(served).encode("utf-8"))
    cache = into / "cache"
    (cache / TAG).mkdir(parents=True)
    if cached:
        for url, data in served.items():
            (cache / TAG / url.rsplit("/", 1)[1]).write_bytes(data)
    return pin, cache


def codex_args(pin: Path, cache: Path) -> list:
    """The packaging scripts' options for the fake release."""
    return ["--codex-pin", str(pin), "--codex-cache", str(cache)]
