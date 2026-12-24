"""The release workflow's signing steps that need no key (release plan §6).
The signing jobs in .github/workflows/release.yml sign, in the protected
`release-signing` environment and only for a pushed tag: Windows with Azure
Trusted Signing, macOS with the Developer ID certificates and notarytool.
These commands say what to sign, pack it again, and check what was signed;
none of them sees a key or a password.

    python scripts/signing.py binaries PLATFORM [--dir DIR]
        The executables a release for PLATFORM ships (the archive's and the
        installer's), one per line; with --dir, as absolute paths in DIR,
        failing when one is missing.

    python scripts/signing.py stage PLATFORM BUILD OUT [--extra NAME ...]
        Copies those executables, and each --extra file, from the cargo
        build directory BUILD to OUT: the signing job's input.

    python scripts/signing.py artifact DIR --target T --kind KIND
        The absolute path of the target's KIND (archive, msi, pkg) in DIR,
        from DIR/SHA256SUMS.

    python scripts/signing.py codesign PLATFORM DIR
        macOS: signs each executable in DIR with the Developer ID
        Application identity $SIGNING_IDENTITY in the keychain
        $SIGNING_KEYCHAIN: hardened runtime, secure timestamp, and the
        entitlements in packaging/macos/entitlements/<name>.plist for the
        executables that have one.

    python scripts/signing.py rehash DIR NAME ...
        Records NAME's checksum again in DIR/SHA256SUMS, after signing or
        stapling changed its bytes.

    python scripts/signing.py verify DIR --target T --record FILE [--notary DIR]
        Checks every artifact `signing.artifacts` in release-gates.json
        names for the target, as the OS sees it: on Windows the Authenticode
        signature of each executable in the archive and of the MSI
        (Get-AuthenticodeSignature: valid, embedded, timestamped); on macOS
        each executable's Developer ID signature, hardened runtime and
        timestamp (codesign), its notarization (the notarytool submission
        in --notary and spctl), and the PKG's signature, notarization and
        stapled ticket (pkgutil --check-signature, spctl, stapler
        validate). Writes FILE, the record `release.py manifest --signing`
        reads, and exits 1 unless everything needed is there.

    python scripts/signing.py failed --target T --record FILE --reason TEXT
        Records a signing job that failed before `verify` wrote its own
        record (an existing failed record is kept).

Exit codes: 0 done, 1 a check failed, 2 usage.
"""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import package  # noqa: E402
import release  # noqa: E402

REPO = package.REPO
ENTITLEMENTS = REPO / "packaging" / "macos" / "entitlements"


class Failed(Exception):
    """A check failed; the message says why."""


def binaries(platform_name: str) -> list:
    """The file names of the executables a release for `platform_name`
    ships, in the archive or the installer: the ones to sign."""
    exe = ".exe" if platform_name.startswith("windows-") else ""
    names = ["portos", "wifedive"]
    if platform_name.startswith("macos-"):
        names.append("portos-mac-backend")
    if platform_name.startswith(("windows-", "macos-")):
        names.append("portos-tray")
    if exe:
        names.append("portosw")
    for _, _, plugin_binaries in package.bundled_plugins(platform_name):
        names += plugin_binaries
    return sorted(f"{name}{exe}" for name in names)


def signed_by_publisher(platform_name: str) -> list:
    """The file names of the other executables a release ships: the Codex
    beside the agent worker, OpenAI's release binaries, which OpenAI has
    already signed. Nothing here signs them again; `verify` checks their
    signatures with every other executable in the archive."""
    if not any(plugin == "agent" for plugin, _, _ in package.bundled_plugins(platform_name)):
        return []
    exe = ".exe" if platform_name.startswith("windows-") else ""
    return sorted(f"{program}{exe}" for program in package.codex_release.PROGRAMS)


def located(platform_name: str, directory: Path) -> list:
    paths = [directory.resolve() / name for name in binaries(platform_name)]
    missing = [str(p) for p in paths if not p.is_file()]
    if missing:
        raise Failed(f"missing {', '.join(missing)}")
    return paths


def stage(platform_name: str, build: Path, out: Path, extra=()) -> list:
    out.mkdir(parents=True, exist_ok=True)
    copied = []
    for source in located(platform_name, build) + [build / name for name in extra]:
        if not source.is_file():
            raise Failed(f"missing {source}")
        shutil.copy2(source, out / source.name)
        copied.append(out / source.name)
    return copied


def target_artifacts(directory: Path, target: str) -> dict:
    """{kind: name} of the target's files in DIR/SHA256SUMS."""
    targets = json.loads(release.GATES_FILE.read_text(encoding="utf-8"))["targets"]
    found = {}
    sums = directory / "SHA256SUMS"
    for line in sums.read_text(encoding="utf-8").splitlines() if sums.is_file() else []:
        if line.strip():
            name = line.split("  ", 1)[1]
            kind, owner = release.classify(name, targets)
            if owner == target:
                found[kind] = name
    return found


def _run(run, command, **kwargs) -> subprocess.CompletedProcess:
    """Runs an OS tool for a check; a tool that is not there fails the check."""
    try:
        return run(command, capture_output=True, text=True, **kwargs)
    except OSError as e:
        return subprocess.CompletedProcess(command, 127, "", f"{command[0]}: {e}")


def entitlements(name: str):
    path = ENTITLEMENTS / f"{name}.plist"
    return path if path.is_file() else None


def codesign_command(path: Path, identity: str, keychain: str) -> list:
    command = ["codesign", "--force", "--options", "runtime", "--timestamp", "--sign", identity]
    if keychain:
        command += ["--keychain", keychain]
    plist = entitlements(path.name)
    if plist:
        command += ["--entitlements", str(plist)]
    return command + [str(path)]


def codesign(platform_name: str, directory: Path, identity: str, keychain: str, run=subprocess.run) -> list:
    if not identity:
        raise Failed("no signing identity: set SIGNING_IDENTITY")
    signed = []
    for path in located(platform_name, directory):
        done = run(codesign_command(path, identity, keychain), capture_output=True, text=True)
        if done.returncode != 0:
            raise Failed(f"codesign {path.name}: {(done.stderr or done.stdout).strip()}")
        signed.append(path.name)
    return signed


def rehash(directory: Path, names) -> None:
    for name in names:
        path = directory / name
        if not path.is_file():
            raise Failed(f"{path} is missing")
        package.record_checksum(directory / "SHA256SUMS", path)


# Windows: the Authenticode signature as Windows sees it. One file at a time;
# the path comes in through the environment, never through the command line.
AUTHENTICODE = (
    "$ErrorActionPreference = 'Stop'; "
    "$s = Get-AuthenticodeSignature -LiteralPath $env:PORTOS_SIGNED_FILE; "
    "[pscustomobject]@{ status = [string]$s.Status; type = [string]$s.SignatureType; message = $s.StatusMessage; "
    "signer = $s.SignerCertificate.Subject; timestamped = $null -ne $s.TimeStamperCertificate } | ConvertTo-Json -Compress"
)


def authenticode(path: Path, run=subprocess.run) -> tuple:
    """(signed, how it was checked) for one file."""
    env = dict(os.environ, PORTOS_SIGNED_FILE=str(path))
    shell = shutil.which("pwsh") or "powershell"
    done = _run(run, [shell, "-NoProfile", "-NonInteractive", "-Command", AUTHENTICODE], env=env)
    if done.returncode != 0:
        return False, f"Get-AuthenticodeSignature {path.name}: failed: {(done.stderr or done.stdout).strip()}"
    try:
        s = json.loads(done.stdout)
    except ValueError:
        return False, f"Get-AuthenticodeSignature {path.name}: unreadable output {done.stdout.strip()!r}"
    ok = s.get("status") == "Valid" and s.get("type") == "Authenticode" and bool(s.get("timestamped"))
    detail = f"{s.get('status')}, {s.get('type')}, {'timestamped' if s.get('timestamped') else 'no timestamp'}"
    if s.get("signer"):
        detail += f", signer {s['signer']}"
    return ok, f"Get-AuthenticodeSignature {path.name}: {detail}"


def _codesigned(path: Path, label: str, run) -> tuple:
    """(signed, checks) for one Mach-O: a valid Developer ID Application
    signature with the hardened runtime and a secure timestamp."""
    verify = _run(run, ["codesign", "--verify", "--strict", "--verbose=2", str(path)])
    shown = _run(run, ["codesign", "--display", "--verbose=2", str(path)])
    text = (shown.stdout or "") + (shown.stderr or "")
    authority = re.search(r"^Authority=(Developer ID Application: .*)$", text, re.M)
    runtime = re.search(r"^CodeDirectory .*flags=0x[0-9a-f]+\([^)]*\bruntime\b", text, re.M)
    timestamp = re.search(r"^Timestamp=", text, re.M)
    ok = verify.returncode == 0 and bool(authority and runtime and timestamp)
    why = (verify.stderr or verify.stdout or "").strip().splitlines()
    detail = ", ".join(
        [
            "valid" if verify.returncode == 0 else f"invalid ({why[-1] if why else f'exit {verify.returncode}'})",
            authority.group(1) if authority else "not Developer ID Application",
            "hardened runtime" if runtime else "no hardened runtime",
            "timestamped" if timestamp else "no secure timestamp",
        ]
    )
    return ok, f"codesign {label}: {detail}"


def _spctl(path: Path, label: str, run) -> tuple:
    """(notarized, check): Gatekeeper accepts it as notarized Developer ID."""
    done = _run(run, ["spctl", "--assess", "--type", "install", "--verbose=2", str(path)])
    text = (done.stdout or "") + (done.stderr or "")
    ok = done.returncode == 0 and "source=Notarized Developer ID" in text
    lines = [line.split(": ", 1)[-1] if i == 0 else line for i, line in enumerate(text.strip().splitlines()) if not line.startswith("origin=")]
    return ok, f"spctl --assess --type install {label}: {'; '.join(lines) or f'exit {done.returncode}'}"


def _notary(notary: Path, kind: str) -> tuple:
    """(accepted, check) from notarytool's JSON output for the submission."""
    path = notary / f"{kind}.json" if notary else None
    if not path or not path.is_file():
        return False, f"notarytool: no submission for the {kind}"
    try:
        result = json.loads(path.read_text(encoding="utf-8"))
    except ValueError:
        return False, f"notarytool: unreadable result for the {kind}"
    return result.get("status") == "Accepted", f"notarytool submission {result.get('id')}: {result.get('status')}"


def _extract_executables(archive: Path, into: Path) -> dict:
    """{name: path} of the executables in a release archive."""
    found = {}
    if archive.name.endswith(".zip"):
        with zipfile.ZipFile(archive) as z:
            for info in z.infolist():
                if info.filename.endswith(".exe"):
                    target = into / Path(info.filename).name
                    target.write_bytes(z.read(info))
                    found[target.name] = target
    else:
        with tarfile.open(archive) as t:
            for member in t.getmembers():
                if member.isfile() and member.mode & 0o111:
                    target = into / Path(member.name).name
                    content = t.extractfile(member).read()
                    if target.name in found and target.read_bytes() != content:
                        raise Failed(f"{archive.name} has conflicting copies of {target.name}")
                    target.write_bytes(content)
                    found[target.name] = target
    return found


def check_archive(archive: Path, platform_name: str, notary: Path, run) -> dict:
    with tempfile.TemporaryDirectory() as tmp:
        found = _extract_executables(archive, Path(tmp))
        checks, problems = [], []
        missing = sorted(set(binaries(platform_name)) - set(found))
        if missing:
            problems.append(f"{archive.name} lacks {', '.join(missing)}")
        signed = notarized = not missing
        for name, path in sorted(found.items()):
            if platform_name.startswith("windows-"):
                ok, check = authenticode(path, run)
            else:
                ok, check = _codesigned(path, name, run)
                accepted, gatekeeper = _spctl(path, name, run)
                notarized = notarized and accepted
                checks.append(gatekeeper)
            signed = signed and ok
            checks.append(check)
        if platform_name.startswith("macos-"):
            accepted, check = _notary(notary, "archive")
            notarized = notarized and accepted
            checks.append(check)
        record = {"signed": signed, "verification": checks}
        if platform_name.startswith("macos-"):
            record["notarized"] = notarized
        return record, problems


def check_msi(msi: Path, run) -> dict:
    ok, check = authenticode(msi, run)
    return {"signed": ok, "verification": [check]}, []


def check_pkg(pkg: Path, platform_name: str, notary: Path, run) -> dict:
    checks = []
    shown = _run(run, ["pkgutil", "--check-signature", str(pkg)])
    text = shown.stdout or ""
    status = re.search(r"^\s*Status: (.*)$", text, re.M)
    signed = shown.returncode == 0 and "Developer ID Installer: " in text and bool(status and "issued by Apple for distribution" in status.group(1))
    trusted = bool(re.search(r"^\s*Notarization: trusted by the Apple notary service", text, re.M))
    checks.append(f"pkgutil --check-signature: {status.group(1) if status else 'not signed'}; notarization {'trusted' if trusted else 'not found'}")
    accepted, gatekeeper = _spctl(pkg, pkg.name, run)
    checks.append(gatekeeper)
    submitted, notarytool = _notary(notary, "pkg")
    checks.append(notarytool)
    staple = _run(run, ["xcrun", "stapler", "validate", str(pkg)])
    stapled = staple.returncode == 0
    checks.append(f"stapler validate: {'the ticket is stapled' if stapled else 'no stapled ticket'}")
    # The executables inside, as the installer lays them down.
    problems = []
    with tempfile.TemporaryDirectory() as tmp:
        expanded = Path(tmp) / "pkg"
        done = _run(run, ["pkgutil", "--expand-full", str(pkg), str(expanded)])
        if done.returncode != 0:
            problems.append(f"pkgutil --expand-full {pkg.name}: {(done.stderr or '').strip()}")
            signed = False
        else:
            inside = {}
            for path in expanded.rglob("*"):
                if path.is_file() and path.parent.name == "bin":
                    if path.name in inside and inside[path.name].read_bytes() != path.read_bytes():
                        problems.append(f"{pkg.name} has conflicting copies of {path.name}")
                        signed = False
                    inside[path.name] = path
            # The tray is the archive's only; the package installs the CLI and the plugins.
            wanted = [name for name in binaries(platform_name) if name != "portos-tray"]
            for name in wanted:
                if name not in inside:
                    problems.append(f"{pkg.name} lacks {name}")
                    signed = False
                    continue
                ok, check = _codesigned(inside[name], f"{pkg.name}/{name}", run)
                signed = signed and ok
                checks.append(check)
    return {"signed": signed, "notarized": trusted and accepted and submitted, "stapled": stapled, "verification": checks}, problems


def verify(directory: Path, target: str, notary: Path = None, run=subprocess.run) -> dict:
    """The signing record for the target's artifacts in DIR."""
    config = json.loads(release.GATES_FILE.read_text(encoding="utf-8"))
    needed = config["signing"]["artifacts"].get(target)
    if needed is None:
        raise Failed(f"release-gates.json signs nothing for {target}")
    found = target_artifacts(directory, target)
    artifacts, problems = {}, []
    for kind, need in needed.items():
        name = found.get(kind)
        if not name:
            problems.append(f"no {kind} for {target} in {directory / 'SHA256SUMS'}")
            continue
        path = directory / name
        if kind == "archive":
            entry, more = check_archive(path, target, notary, run)
        elif kind == "msi":
            entry, more = check_msi(path, run)
        elif kind == "pkg":
            entry, more = check_pkg(path, target, notary, run)
        else:
            raise Failed(f"release-gates.json: cannot check a {kind}")
        entry["sha256"] = hashlib.sha256(path.read_bytes()).hexdigest()
        artifacts[name] = entry
        problems += more
        lacking = [prop for prop in need["needs"] if not entry.get(prop)]
        if lacking:
            problems.append(f"{name} is not {', '.join(lacking)}")
    record = {"target": target, "status": "failed" if problems else "signed", "artifacts": artifacts}
    if problems:
        record["reason"] = "; ".join(problems)
    return record


def write_record(path: Path, record: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes((json.dumps(record, indent=2) + "\n").encode("utf-8"))


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0], formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser("binaries", help="the executables a release ships, to sign")
    p.add_argument("platform", choices=package.PLATFORMS)
    p.add_argument("--dir", type=Path)
    p = sub.add_parser("stage", help="copy the executables to sign out of a cargo build")
    p.add_argument("platform", choices=package.PLATFORMS)
    p.add_argument("build", type=Path)
    p.add_argument("out", type=Path)
    p.add_argument("--extra", action="append", default=[], help="another file to copy, not signed (such as a test fixture)")
    p = sub.add_parser("artifact", help="the path of a target's archive or installer")
    p.add_argument("dir", type=Path)
    p.add_argument("--target", required=True)
    p.add_argument("--kind", required=True)
    p = sub.add_parser("codesign", help="macOS: sign the executables with $SIGNING_IDENTITY")
    p.add_argument("platform", choices=[name for name in package.PLATFORMS if name.startswith("macos-")])
    p.add_argument("dir", type=Path)
    p = sub.add_parser("rehash", help="record a signed file's checksum again")
    p.add_argument("dir", type=Path)
    p.add_argument("names", nargs="+")
    p = sub.add_parser("verify", help="check the target's signed artifacts and write the signing record")
    p.add_argument("dir", type=Path)
    p.add_argument("--target", required=True)
    p.add_argument("--record", type=Path, required=True)
    p.add_argument("--notary", type=Path, help="notarytool's JSON results, <kind>.json (macOS)")
    p = sub.add_parser("failed", help="record a signing job that failed")
    p.add_argument("--target", required=True)
    p.add_argument("--record", type=Path, required=True)
    p.add_argument("--reason", required=True)
    args = parser.parse_args(argv)
    try:
        if args.command == "binaries":
            for path in located(args.platform, args.dir) if args.dir else binaries(args.platform):
                print(path)
        elif args.command == "stage":
            copied = stage(args.platform, args.build, args.out, args.extra)
            print(f"signing: staged {len(copied)} files in {args.out}")
        elif args.command == "artifact":
            name = target_artifacts(args.dir, args.target).get(args.kind)
            if not name:
                raise Failed(f"no {args.kind} for {args.target} in {args.dir / 'SHA256SUMS'}")
            print((args.dir / name).resolve())
        elif args.command == "codesign":
            signed = codesign(args.platform, args.dir, os.environ.get("SIGNING_IDENTITY", ""), os.environ.get("SIGNING_KEYCHAIN", ""))
            print(f"signing: signed {', '.join(signed)}")
        elif args.command == "rehash":
            rehash(args.dir, args.names)
        elif args.command == "verify":
            record = verify(args.dir, args.target, args.notary)
            write_record(args.record, record)
            for name, entry in record["artifacts"].items():
                done = [prop for prop in release.SIGNATURE_PROPERTIES if entry.get(prop)]
                print(f"signing: {name}: {', '.join(done) or 'unsigned'}")
                for check in entry["verification"]:
                    print(f"signing:   {check}")
            if record["status"] != "signed":
                raise Failed(record["reason"])
        elif args.command == "failed":
            if args.record.is_file() and json.loads(args.record.read_text(encoding="utf-8")).get("status") == "failed":
                return 0
            write_record(args.record, {"target": args.target, "status": "failed", "reason": args.reason, "artifacts": {}})
    except Failed as e:
        print(f"signing: {e}", file=sys.stderr)
        return 1
    except (OSError, ValueError, KeyError) as e:
        print(f"signing: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
