"""Add a verified legacy Wifedive bundle to the release history embedded in portos."""

import argparse
import hashlib
import json
import zipfile
from pathlib import Path, PurePosixPath


CATALOG = Path(__file__).resolve().parent.parent / "packaging" / "windows" / "wifedive-history.json"
REQUIRED = {"plugin.toml", "config.schema.json", "bin/portos-skydive-worker.exe"}


def digest(stream):
    sha = hashlib.sha256()
    for block in iter(lambda: stream.read(1024 * 1024), b""):
        sha.update(block)
    return sha.hexdigest()


def add_release(catalog, archive, expected, version):
    """Read only the verified archive and record the canonical plugin file statement."""
    with archive.open("rb") as source:
        if digest(source) != expected.lower():
            raise ValueError("Windows archive does not match its release SHA-256")
        source.seek(0)
        with zipfile.ZipFile(source) as zipped:
            files = release_files(zipped)
            statement = "portos-plugin-signature-v1\n"
            for name, member in sorted(files.items()):
                with zipped.open(member) as payload:
                    statement += f"{digest(payload)} {name}\n"
    history = json.loads(catalog.read_text(encoding="utf-8"))
    releases = history.setdefault(version, [])
    if statement not in releases:
        releases.append(statement)
        catalog.write_bytes((json.dumps(history, sort_keys=True, indent=2) + "\n").encode("utf-8"))


def release_files(zipped):
    files = {}
    roots = set()
    for member in zipped.infolist():
        path = PurePosixPath(member.filename)
        if member.is_dir() or path.parts[1:3] != ("plugins", "wifedive") or len(path.parts) < 4:
            continue
        roots.add(path.parts[0])
        if path.is_absolute() or ".." in path.parts or "\\" in member.filename or (member.external_attr >> 16) & 0o170000 == 0o120000:
            raise ValueError("invalid path in the Wifedive bundle")
        name = "/".join(path.parts[3:])
        if name == "plugin.sig":
            continue
        if name in files:
            raise ValueError("duplicate file in the Wifedive bundle")
        files[name] = member
    if len(roots) != 1 or not REQUIRED <= files.keys():
        raise ValueError("Windows archive does not contain one complete Wifedive bundle")
    return files


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--sha256", required=True, help="the digest from the previous release's verified SHA256SUMS")
    parser.add_argument("--plugin-version", required=True, help="the Wifedive version in the previous release")
    args = parser.parse_args()
    try:
        add_release(CATALOG, args.archive, args.sha256, args.plugin_version)
    except (OSError, ValueError, zipfile.BadZipFile) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
