"""Software bill of materials for a release target (release plan §6,
test plan R01). Standard library only, Python 3.9+.

    python scripts/sbom.py [--platform P] [--out dist] [--offline]

Writes ``dist/portos-<version>-<platform>.cdx.json``, a CycloneDX 1.5 JSON
SBOM, and adds its line to ``dist/SHA256SUMS``. It lists every crate the
shipped binaries (`portos`, `wifedive`, computer-use, and
on Windows and macOS the RTC receiver and the agent with its avatar) depend on for that platform, as `cargo metadata --locked --filter-platform` resolves
them: normal dependencies only (not dev- or build-dependencies), each
with its package URL, its declared license and the SHA-256 that
Cargo.lock pins for registry crates. The Python SDK and the bundled
Python plugins use the standard library only, so they add nothing.
On Windows and macOS it also lists the Codex the agent plugin ships
(``codex.release``), with the SHA-256 of each GitHub release asset it
comes from.

Local paths never appear: workspace crates are named by package URL
only. The output is reproducible: sorted, the timestamp from
``SOURCE_DATE_EPOCH`` and a serial number derived from the content.

Exit codes: 0 written, 1 cargo failed, 2 usage.
"""

import argparse
import hashlib
import json
import os
import subprocess
import sys
import time
import uuid
from pathlib import Path
from urllib.parse import quote

sys.path.insert(0, str(Path(__file__).resolve().parent))
import codex_release  # noqa: E402
import package  # noqa: E402

REPO = package.REPO
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
TRIPLES = {
    "windows-x64": "x86_64-pc-windows-msvc",
    "macos-arm64": "aarch64-apple-darwin",
    "macos-x64": "x86_64-apple-darwin",
    "linux-amd64": "x86_64-unknown-linux-gnu",
    "linux-arm64": "aarch64-unknown-linux-gnu",
}


def shipped(platform_name: str) -> tuple:
    """The packages whose binaries a release for `platform_name` ships; the
    first is the product."""
    return ("portos", "skydive-cli") + tuple(crate for _, crate, _ in package.bundled_plugins(platform_name))


def lock_checksums(lock_text: str) -> dict:
    """{(name, version): sha256} for every [[package]] in Cargo.lock that
    has a checksum (registry crates)."""
    sums, current = {}, {}
    for line in lock_text.splitlines() + ["[[package]]"]:
        line = line.strip()
        if line == "[[package]]":
            if "checksum" in current:
                sums[(current.get("name"), current.get("version"))] = current["checksum"]
            current = {}
        elif " = " in line and line.split(" = ", 1)[0] in ("name", "version", "checksum"):
            key, value = line.split(" = ", 1)
            current[key] = value.strip('"')
    return sums


def purl(pkg: dict) -> str:
    """The package URL: crates.io crates plainly, other registries and git
    with where they came from, workspace crates with no location at all."""
    base = f"pkg:cargo/{quote(pkg['name'])}@{quote(pkg['version'])}"
    source = pkg.get("source")
    if not source or source == CRATES_IO:
        return base
    kind, _, where = source.partition("+")
    if kind == "git":
        return f"{base}?vcs_url={quote('git+' + where, safe='')}"
    return f"{base}?repository_url={quote(where, safe='')}"


def codex_component(platform_name: str, pin: Path = codex_release.PIN) -> dict:
    """The Codex beside the agent worker: OpenAI's release binaries, named
    by the GitHub tag, with the pinned digest of each asset they come from."""
    release = codex_release.pinned(pin)
    ref = f"pkg:github/openai/codex@{quote(release['tag'])}"
    assets = release["assets"][platform_name]
    return {
        "type": "application",
        "bom-ref": ref,
        "name": "codex",
        "version": release["version"],
        "purl": ref,
        "licenses": [{"expression": "Apache-2.0"}],
        "externalReferences": [
            {
                "type": "distribution",
                "url": f"{codex_release.REPOSITORY}/releases/download/{release['tag']}/{name}",
                "hashes": [{"alg": "SHA-256", "content": assets[name]}],
            }
            for name in sorted(assets)
        ],
    }


def sbom(metadata: dict, checksums: dict, platform_name: str, version: str, mtime: int, codex_pin: Path = codex_release.PIN) -> dict:
    packages = {p["id"]: p for p in metadata["packages"]}
    nodes = {n["id"]: n for n in metadata["resolve"]["nodes"]}
    members = set(metadata["workspace_members"])
    names = shipped(platform_name)
    roots = [i for i in sorted(members) if packages[i]["name"] in names]
    if sorted(packages[i]["name"] for i in roots) != sorted(names):
        raise ValueError(f"the workspace does not have exactly the packages {', '.join(names)}")

    def normal_deps(node_id):
        # A dependency counts when any of its kinds is normal (kind null).
        return sorted({d["pkg"] for d in nodes[node_id]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])})

    reachable, todo = set(), list(roots)
    while todo:
        node_id = todo.pop()
        if node_id not in reachable:
            reachable.add(node_id)
            todo.extend(normal_deps(node_id))

    def component(node_id):
        pkg = packages[node_id]
        c = {
            "type": "application" if node_id in roots else "library",
            "bom-ref": purl(pkg),
            "name": pkg["name"],
            "version": pkg["version"],
            "purl": purl(pkg),
        }
        if node_id in members:
            c["scope"] = "required"
        if pkg.get("license"):
            c["licenses"] = [{"expression": pkg["license"]}]
        digest = checksums.get((pkg["name"], pkg["version"]))
        if digest and pkg.get("source"):
            c["hashes"] = [{"alg": "SHA-256", "content": digest}]
        return c

    product = next(i for i in roots if packages[i]["name"] == names[0])
    components = [component(i) for i in reachable if i != product]
    dependencies = [{"ref": purl(packages[i]), "dependsOn": sorted(purl(packages[d]) for d in normal_deps(i))} for i in reachable]
    if any(plugin == "agent" for plugin, _, _ in package.bundled_plugins(platform_name)):
        codex = codex_component(platform_name, codex_pin)
        components.append(codex)
        dependencies.append({"ref": codex["bom-ref"], "dependsOn": []})
    components.sort(key=lambda c: (c["name"], c["version"], c["purl"]))
    dependencies.sort(key=lambda d: d["ref"])
    content = json.dumps([components, dependencies], sort_keys=True).encode()
    serial = uuid.uuid5(uuid.NAMESPACE_URL, f"https://portoperatingsystem.com/sbom/{platform_name}/{hashlib.sha256(content).hexdigest()}")
    return {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "serialNumber": f"urn:uuid:{serial}",
        "version": 1,
        "metadata": {
            "timestamp": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(mtime)),
            "tools": {"components": [{"type": "application", "name": "scripts/sbom.py"}]},
            "component": {**component(product), "version": version},
            "properties": [
                {"name": "portos:platform", "value": platform_name},
                {"name": "portos:target", "value": TRIPLES[platform_name]},
            ],
        },
        "components": components,
        "dependencies": dependencies,
    }


def cargo_metadata(triple: str, offline: bool) -> dict:
    cmd = ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", triple,
           "--features", "skydive-cli/viewer,skydive-cli/mac-computer"]
    if offline:
        cmd.append("--offline")
    # cargo writes UTF-8 whatever the locale; package descriptions are not all ASCII.
    result = subprocess.run(cmd, cwd=REPO, capture_output=True, text=True, encoding="utf-8")
    if result.returncode != 0:
        raise RuntimeError(result.stderr.strip())
    return json.loads(result.stdout)


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="Write the CycloneDX SBOM for a release target.")
    parser.add_argument("--platform", default=None, help=f"one of {', '.join(TRIPLES)} (default this host)")
    parser.add_argument("--out", type=Path, default=REPO / "dist", help="output directory (default dist)")
    parser.add_argument("--version", help="the product version (default: the workspace version)")
    parser.add_argument("--offline", action="store_true", help="pass --offline to cargo")
    args = parser.parse_args(argv)

    name = args.platform or package.host_platform()
    if name not in TRIPLES:
        print(f"sbom: no target for {name}; use one of {', '.join(TRIPLES)}", file=sys.stderr)
        return 2
    import release  # noqa: E402 (only for the workspace version)

    version = args.version or release.workspace_version(REPO / "Cargo.toml")
    try:
        metadata = cargo_metadata(TRIPLES[name], args.offline)
        bom = sbom(metadata, lock_checksums((REPO / "Cargo.lock").read_text(encoding="utf-8")), name, version, int(os.environ.get("SOURCE_DATE_EPOCH", 315532800)))
    except (RuntimeError, ValueError) as e:
        print(f"sbom: {e}", file=sys.stderr)
        return 1
    args.out.mkdir(parents=True, exist_ok=True)
    path = args.out / f"portos-{version}-{name}.cdx.json"
    path.write_bytes((json.dumps(bom, indent=2, sort_keys=True) + "\n").encode("utf-8"))
    package.record_checksum(args.out / "SHA256SUMS", path)
    print(path)
    print(f"sbom: {len(bom['components'])} components", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
