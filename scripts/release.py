"""Release steps that need no signing keys (release plan §5–§6, test plan
§9 R01 and R08). The release workflow (.github/workflows/release.yml)
runs them; each also runs locally.

    python scripts/release.py check-tag v0.1.0
        The tag names the workspace version, and CHANGELOG.md has a section
        for it with a "Security and privacy" part (release plan §7).

    python scripts/release.py notes 0.1.0 [--out FILE]
        Prints that CHANGELOG.md section: the release notes.

    python scripts/release.py collect OUT DIR...
        Copies the archives from each per-target DIR into OUT and merges
        their SHA256SUMS lines; every line is checked first.

    python scripts/release.py provenance OUT --commit SHA --repository URL --ref REF [--run URL]
        Writes OUT/provenance.intoto.json, the build provenance: an in-toto
        Statement with a SLSA v1 predicate whose subjects are every file in
        OUT/SHA256SUMS, built from the commit by the release workflow. It is
        unsigned; release engineering signs it with the other artifacts.

    python scripts/release.py docs-snapshot OUT [--version V]
        Writes OUT/portos-<version>-docs.tar.gz, the versioned snapshot of
        the user docs (README, CHANGELOG, docs/guides, docs/how-it-works,
        docs/reference) for the website's archive, and records it in
        OUT/SHA256SUMS (test plan DOC08).

    python scripts/release.py manifest OUT --gates DIR --commit SHA [--version V]
            [--signing DIR] [--sign-jobs JSON] [--summary FILE]
        Writes OUT/evidence.json: the commit, every archive with its
        SHA-256, the gate results per target from DIR/*.json, the release
        docs, and what is not shipped yet (scripts/release-gates.json).
        Fails when an archive, an SBOM, the provenance (or a file it does
        not match) or a required gate result is missing, skipped or failed,
        or when the release docs are incomplete (DOC08): the version's
        release notes, its upgrade notes (after the first release), the
        docs snapshot, or a document of the docs inventory that is neither
        present nor listed as not written yet.
        With --signing, each artifact is marked signed, notarized and
        stapled from the signing jobs' records (scripts/signing.py verify;
        a record counts only for the bytes it names), and how that was
        checked. `signing` in release-gates.json says what each target's
        artifacts need: notShipped.signing names what is still missing (and
        is left out when nothing is), and `release.prerelease` is true
        unless nothing is missing and the version is not a pre-release
        version. --sign-jobs gives each signing job's result; a signing job
        that failed, or a record that says so, fails the manifest.

    python scripts/release.py ci-tests --repository OWNER/NAME --sha SHA --event EVENT [--output FILE]
        The rust-tests and python-tests gates from ci.yml's test jobs for
        the commit, instead of running the tests again: EVENT is
        pull_request (the run for a pull request's head commit) or push
        (main's run). Waits up to --deadline-minutes for the jobs to finish,
        polling the GitHub API through `gh api`. A target passes only when
        its ci.yml test job concluded success; no run, a failed, cancelled
        or unfinished job, or an API error fails it. Writes each target's
        <target>-gates and <target>-evidence (the run and job URLs) to
        FILE, as GitHub step outputs, and fails when any target failed.

    python scripts/release.py metadata DIR [--version V] [--expires-days N]
        Writes DIR/release.json from DIR/SHA256SUMS: the update metadata
        `portos update --from` verifies (release plan §3, test plan I19).
        Debian packages are left out; APT updates those.
        Release engineering signs its exact bytes with the release key into
        release.json.sig, in the protected signing environment; this script
        never sees a key.

A gate result file is {"target": "windows-x64", "gates": {"rust-tests":
"pass", ...}}, written by each target's job, with an optional "evidence"
object of gate name to what the result rests on (for the test gates, the
ci.yml run and job); the manifest records it under gateEvidence. Results
are "pass", "fail" or "skip"; only "pass" passes.

Exit codes: 0 done, 1 a check failed, 2 usage.
"""

import argparse
import hashlib
import json
import os
import re
import time
import shutil
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(Path(__file__).resolve().parent))
import package  # noqa: E402

GATES_FILE = Path(__file__).resolve().parent / "release-gates.json"


class Failed(Exception):
    """A check failed; the message says why."""


def workspace_version(cargo_toml: Path) -> str:
    text = cargo_toml.read_text(encoding="utf-8")
    table = re.search(r"^\[workspace\.package\]\s*$(.*?)(?=^\[|\Z)", text, re.M | re.S)
    found = re.search(r'^version\s*=\s*"([^"]+)"', table.group(1) if table else "", re.M)
    if not found:
        raise Failed(f"{cargo_toml}: no [workspace.package] version")
    return found.group(1)


def changelog_section(changelog: Path, version: str) -> str:
    """The body of `## [version]` in a Keep a Changelog file."""
    text = changelog.read_text(encoding="utf-8")
    heading = re.search(rf"^## \[{re.escape(version)}\][^\n]*\n", text, re.M)
    if not heading:
        raise Failed(f"{changelog.name} has no section for {version}; add `## [{version}] - <date>`")
    rest = text[heading.end():]
    end = re.search(r"^## \[", rest, re.M)
    body = (rest[: end.start()] if end else rest).strip()
    # Link reference definitions at the end of the file are not notes.
    body = re.sub(r"(\n\[[^\]]+\]: \S+)+\s*$", "", body).strip()
    if not body:
        raise Failed(f"the {version} section of {changelog.name} is empty")
    return body


def check_tag(tag: str, root: Path = REPO) -> str:
    if not re.fullmatch(r"v\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?", tag):
        raise Failed(f"{tag!r} is not a release tag like v1.2.3 or v1.2.3-beta.1")
    version = tag[1:]
    expected = workspace_version(root / "Cargo.toml")
    if version != expected:
        raise Failed(f"tag {tag} does not match the workspace version {expected}")
    body = changelog_section(root / "CHANGELOG.md", version)
    # Release plan §7: every change to permissions, data retention, network
    # behaviour or cloud sharing is called out.
    if not re.search(r"^### Security and privacy\s*$", body, re.M):
        raise Failed(f"the {version} section of CHANGELOG.md has no `### Security and privacy` part")
    return version


INSTALLER_KINDS = {".pkg": "pkg", ".msi": "msi"}
SBOM_SUFFIX = ".cdx.json"  # scripts/sbom.py, one per target
DOCS_SUFFIX = "-docs.tar.gz"  # docs-snapshot, one per release
# The user docs, as the website publishes them for each release.
SNAPSHOT = ("README.md", "CHANGELOG.md", "docs/guides", "docs/how-it-works", "docs/reference")


def docs_snapshot(out: Path, version: str, root: Path = REPO, mtime: float = None) -> Path:
    """Writes OUT/portos-<version>-docs.tar.gz and records it in SHA256SUMS."""
    files = []
    for entry in SNAPSHOT:
        path = root / entry
        if path.is_file():
            files.append((entry, path, False))
        elif path.is_dir():
            files.extend((p.relative_to(root).as_posix(), p, False) for p in path.rglob("*") if p.is_file())
    if not any(name.startswith("docs/") for name, _, _ in files):
        raise Failed(f"no user docs under {root / 'docs'}")
    out.mkdir(parents=True, exist_ok=True)
    archive = out / f"portos-{version}{DOCS_SUFFIX}"
    mtime = float(os.environ.get("SOURCE_DATE_EPOCH", 315532800)) if mtime is None else mtime
    package.write_tar(archive, f"portos-{version}-docs", sorted(files), mtime)
    package.record_checksum(out / "SHA256SUMS", archive)
    return archive


def _earlier_releases(changelog: Path, version: str) -> list:
    """The released versions CHANGELOG.md lists below `version`."""
    versions = re.findall(r"^## \[([^\]]+)\]", changelog.read_text(encoding="utf-8"), re.M)
    return versions[versions.index(version) + 1 :] if version in versions else []


def check_docs(version: str, inventory: dict, snapshot: str, root: Path = REPO):
    """({releaseNotes, upgradeNotes, snapshot, inventory}, problems) for DOC08."""
    problems, notes, upgrade = [], False, None
    try:
        body = changelog_section(root / "CHANGELOG.md", version)
        notes = True
        if not _earlier_releases(root / "CHANGELOG.md", version):
            upgrade = "first release"
        elif re.search(r"^### Upgrade notes\s*$", body, re.M):
            upgrade = "present"
        else:
            problems.append(f"the {version} section of CHANGELOG.md has no `### Upgrade notes` part")
    except Failed as e:
        problems.append(f"no release notes: {e}")
    if not snapshot:
        problems.append("no docs snapshot (release.py docs-snapshot)")
    not_written = inventory.get("notWritten", {})
    present = []
    for doc in inventory.get("required", []):
        path = root / doc
        exists = path.is_file() or (path.is_dir() and any(path.iterdir()))
        if exists and doc in not_written:
            problems.append(f"{doc} is written; remove it from docs.notWritten in release-gates.json")
        elif exists:
            present.append(doc)
        elif doc not in not_written:
            problems.append(f"{doc} is in the {inventory.get('train', 'release')} docs inventory but missing")
    for doc in not_written:
        if doc not in inventory.get("required", []):
            problems.append(f"docs.notWritten names {doc}, which the docs inventory does not require")
    record = {
        "releaseNotes": notes,
        "upgradeNotes": upgrade,
        "snapshot": snapshot,
        "train": inventory.get("train"),
        "present": present,
        "notWritten": not_written,
    }
    return record, problems


def collect(out: Path, sources) -> list:
    """Copies archives and merges SHA256SUMS; returns the archive names."""
    out.mkdir(parents=True, exist_ok=True)
    lines = {}
    for source in sources:
        problems = package.verify(source)
        if problems:
            raise Failed(f"{source}: " + "; ".join(problems))
        for line in (source / "SHA256SUMS").read_text(encoding="utf-8").splitlines():
            if not line.strip():
                continue
            digest, name = line.split("  ", 1)
            if lines.get(name, digest) != digest:
                raise Failed(f"{name} has two different checksums")
            lines[name] = digest
            shutil.copyfile(source / name, out / name)
    if not lines:
        raise Failed("no archives to collect")
    sums = "".join(f"{lines[name]}  {name}\n" for name in sorted(lines))
    (out / "SHA256SUMS").write_bytes(sums.encode("utf-8"))
    return sorted(lines)


PROVENANCE = "provenance.intoto.json"
WORKFLOW = ".github/workflows/release.yml"
GITHUB_HOSTED = "https://github.com/actions/runner/github-hosted"


def _sums(out: Path) -> dict:
    """{name: sha256} from OUT/SHA256SUMS."""
    lines = (out / "SHA256SUMS").read_text(encoding="utf-8").splitlines()
    return {name: digest for digest, name in (line.split("  ", 1) for line in lines if line.strip())}


def provenance(out: Path, commit: str, repository: str, ref: str, run: str = None, builder: str = GITHUB_HOSTED) -> dict:
    """The SLSA v1 provenance statement for every file in OUT/SHA256SUMS."""
    problems = package.verify(out)
    if problems:
        raise Failed("; ".join(problems))
    if not re.fullmatch(r"[0-9a-f]{40}", commit):
        raise Failed(f"--commit must be a full git commit SHA, not {commit!r}")
    if not re.fullmatch(r"https://[^\s\"'@]+", repository):
        raise Failed(f"--repository must be an https:// URL, not {repository!r}")
    repository = repository.rstrip("/")
    statement = {
        "_type": "https://in-toto.io/Statement/v1",
        "subject": [{"name": name, "digest": {"sha256": digest}} for name, digest in sorted(_sums(out).items())],
        "predicateType": "https://slsa.dev/provenance/v1",
        "predicate": {
            "buildDefinition": {
                "buildType": "https://portoperatingsystem.com/portos-desktop/release-workflow/v1",
                "externalParameters": {"workflow": {"repository": repository, "path": WORKFLOW, "ref": ref}},
                "resolvedDependencies": [{"uri": f"git+{repository}@{ref}", "digest": {"gitCommit": commit}}],
            },
            "runDetails": {"builder": {"id": builder}, "metadata": {"invocationId": run} if run else {}},
        },
    }
    (out / PROVENANCE).write_bytes((json.dumps(statement, indent=2) + "\n").encode("utf-8"))
    return statement


def check_provenance(out: Path, commit: str) -> list:
    """Problems with OUT/provenance.intoto.json against SHA256SUMS and the commit."""
    path = out / PROVENANCE
    if not path.is_file():
        return [f"no {PROVENANCE}"]
    try:
        statement = json.loads(path.read_text(encoding="utf-8"))
        subjects = {s["name"]: s["digest"]["sha256"] for s in statement["subject"]}
        built_from = [d["digest"]["gitCommit"] for d in statement["predicate"]["buildDefinition"]["resolvedDependencies"]]
    except (ValueError, KeyError, TypeError) as e:
        return [f"{PROVENANCE} is not a provenance statement: {e}"]
    problems = []
    if subjects != _sums(out):
        problems.append(f"{PROVENANCE} does not name exactly the files in SHA256SUMS")
    if built_from != [commit]:
        problems.append(f"{PROVENANCE} is for commit {', '.join(built_from) or 'none'}, not {commit}")
    return problems


def classify(name: str, targets) -> tuple:
    """(kind, target) of a release file named in SHA256SUMS."""
    deb = re.fullmatch(r"portos_[^_]+_([a-z0-9]+)\.deb", name)
    if deb:
        return "deb", f"linux-{deb.group(1)}"
    if name.endswith(SBOM_SUFFIX):
        return "sbom", next((t for t in targets if name.endswith(f"-{t}{SBOM_SUFFIX}")), None)
    if name.endswith(DOCS_SUFFIX):
        return "docs", None
    # Installers name their target like archives do; only archives count as the target's archive.
    return INSTALLER_KINDS.get(Path(name).suffix, "archive"), next((t for t in targets if f"-{t}." in name), None)


# What a signing record can say about an artifact (scripts/signing.py verify).
SIGNATURE_PROPERTIES = ("signed", "notarized", "stapled")
# A signing job's result that means it did not finish (release.yml `needs.<job>.result`).
SIGN_JOB_FAILED = ("failure", "cancelled")


def signing_records(signing_dir: Path) -> dict:
    """{target: record} from the signing jobs' records in `signing_dir`."""
    records = {}
    for file in sorted(signing_dir.glob("*.json")) if signing_dir and signing_dir.is_dir() else []:
        record = json.loads(file.read_text(encoding="utf-8"))
        records[record["target"]] = record
    return records


def apply_signing(artifacts: list, config: dict, version: str, records: dict, sign_jobs: dict) -> tuple:
    """Marks each artifact signed, notarized and stapled from the signing
    records, and words what is not shipped from what is missing (release
    plan §6). Returns (signing, notShipped, release, problems): `signing`
    is each signing target's status, and `release` says whether the draft
    is a pre-release and why. A release is a full release only when every
    artifact `signing.artifacts` names has every property it needs and the
    version is not a pre-release version."""
    signing = config.get("signing", {})
    status = {}
    for target in signing.get("artifacts", {}):
        record, result = records.get(target), (sign_jobs or {}).get(target)
        if record and record.get("status") == "signed" and result not in SIGN_JOB_FAILED:
            status[target] = "signed"
        elif record:
            status[target] = f"failed: {record.get('reason') or f'the signing job ended {result}'}"
        elif result in SIGN_JOB_FAILED:
            status[target] = f"failed: the signing job ended {result}"
        elif result == "skipped":
            status[target] = "skipped: only a pushed tag signs"
        elif result:
            status[target] = "not set up: the release-signing environment has no signing secrets"
        else:
            status[target] = "not run"
    problems = [f"{target}: signing {s}" for target, s in status.items() if s.startswith("failed")]
    for artifact in artifacts:
        signed = records.get(artifact["target"], {}).get("artifacts", {}).get(artifact["name"])
        if signed and signed.get("sha256") != artifact["sha256"]:
            problems.append(f"{artifact['name']}: the signing record is for other bytes")
            signed = None
        for prop in SIGNATURE_PROPERTIES:
            artifact[prop] = bool(signed and signed.get(prop))
        artifact["verification"] = signed.get("verification") if signed else None

    missing, installers = [], []
    for target, kinds in signing.get("artifacts", {}).items():
        for kind, need in kinds.items():
            found = [a for a in artifacts if a["target"] == target and a["kind"] == kind]
            if not found:
                missing.append(f"no {kind} for {target} was built")
            elif any(not a[prop] for a in found for prop in need["needs"]):
                missing.append(need["missing"])
            else:
                continue
            if need.get("install"):
                installers.append(need["install"])
    not_shipped = dict(config["notShipped"])
    if missing:
        not_shipped["signing"] = f"{signing.get('notShipped', 'artifact signing')}: " + "; ".join(missing)
    if installers:
        not_shipped["install"] = "; ".join([not_shipped["install"], *installers])
    reasons = []
    if "-" in version:
        reasons.append(f"{version} is a pre-release version")
    if missing:
        reasons.append("not every Windows and macOS artifact is signed and notarized (notShipped.signing)")
    return status, not_shipped, {"prerelease": bool(reasons), "reasons": reasons}, problems


def pause(config: dict, paused: dict) -> dict:
    """The gate config without the paused targets ({target: reason}), with notShipped.paused."""
    if not paused:
        return config
    unknown = sorted(set(paused) - set(config["targets"]))
    if unknown:
        raise Failed(f"cannot pause {', '.join(unknown)}: not a release target")
    config = dict(config, targets=[t for t in config["targets"] if t not in paused])
    signing = config.get("signing", {})
    config["signing"] = dict(signing, artifacts={t: a for t, a in signing.get("artifacts", {}).items() if t not in paused})
    config["notShipped"] = dict(config["notShipped"], paused="; ".join(f"{t}: {why}" for t, why in sorted(paused.items())))
    return config


def waivers(config: dict) -> dict:
    """release-gates.json's `waived`: {target: {gate: reason}}."""
    return {t: g for t, g in config.get("waived", {}).items() if not t.startswith("_")}


def manifest(
    out: Path,
    gates_dir: Path,
    commit: str,
    version: str,
    config_file: Path = GATES_FILE,
    root: Path = REPO,
    signing_dir: Path = None,
    sign_jobs: dict = None,
    paused: dict = None,
) -> dict:
    """`paused` ({target: reason}) names targets this release is built without, such as when a
    platform's runners are unavailable: none of their files, gates or signatures is required, and
    notShipped.paused says which and why."""
    config = pause(json.loads(config_file.read_text(encoding="utf-8")), paused)
    out.mkdir(parents=True, exist_ok=True)
    problems = package.verify(out)
    artifacts = []
    for line in (out / "SHA256SUMS").read_text(encoding="utf-8").splitlines() if (out / "SHA256SUMS").exists() else []:
        digest, name = line.split("  ", 1)
        kind, target = classify(name, config["targets"] + list(paused or {}))
        artifacts.append({"name": name, "kind": kind, "sha256": digest, "target": target})
    signing, not_shipped, release, signing_problems = apply_signing(artifacts, config, version, signing_records(signing_dir), sign_jobs)
    problems.extend(signing_problems)
    results, gate_evidence = {}, {}
    for file in sorted(gates_dir.glob("*.json")):
        data = json.loads(file.read_text(encoding="utf-8"))
        results.setdefault(data["target"], {}).update(data["gates"])
        if data.get("evidence"):
            gate_evidence.setdefault(data["target"], {}).update(data["evidence"])
    gates, waived = {}, {}
    for target in config["targets"]:
        if not any(a["target"] == target and a["kind"] == "archive" for a in artifacts):
            problems.append(f"no archive for {target}")
        if not any(a["target"] == target and a["kind"] == "sbom" for a in artifacts):
            problems.append(f"no SBOM for {target}")
        gates[target] = {}
        for gate in config["gates"]:
            status = results.get(target, {}).get(gate, "missing")
            reason = waivers(config).get(target, {}).get(gate)
            if status != "pass" and reason:
                status = "waived"
                waived.setdefault(target, {})[gate] = reason
            gates[target][gate] = status
            if status not in ("pass", "waived"):
                problems.append(f"{target}: required gate {gate} is {status}")
    provenance_problems = check_provenance(out, commit) if (out / "SHA256SUMS").exists() else []
    problems.extend(provenance_problems)
    snapshot = next((a["name"] for a in artifacts if a["name"] == f"portos-{version}{DOCS_SUFFIX}"), None)
    docs, docs_problems = check_docs(version, config.get("docs", {}), snapshot, root)
    problems.extend(docs_problems)
    evidence = {
        "version": version,
        "commit": commit,
        "artifacts": artifacts,
        "gates": gates,
        "gateEvidence": gate_evidence,
        "waivedGates": waived,
        "gateDescriptions": config["gates"],
        "signing": signing,
        "notShipped": not_shipped,
        "release": release,
        "sbom": {t: next((a["name"] for a in artifacts if a["target"] == t and a["kind"] == "sbom"), None) for t in config["targets"]},
        "provenance": (
            None
            if provenance_problems
            else {"name": PROVENANCE, "sha256": hashlib.sha256((out / PROVENANCE).read_bytes()).hexdigest(), "signed": False}
        ),
        "docs": docs,
        "approval": None,
        "passed": not problems,
        "problems": problems,
    }
    (out / "evidence.json").write_bytes((json.dumps(evidence, indent=2) + "\n").encode("utf-8"))
    return evidence


def signing_summary(evidence: dict) -> list:
    """Each signing target's status, each of its artifacts' signatures,
    and the release type."""
    lines = [f"signing {target}: {status}" for target, status in evidence["signing"].items()]
    for a in evidence["artifacts"]:
        if a["signed"] or a["target"] in evidence["signing"] and a["kind"] in ("archive", "msi", "pkg"):
            done = [p for p in SIGNATURE_PROPERTIES if a.get(p)]
            lines.append(f"{a['name']}: {', '.join(done) if done else 'unsigned'}")
    release = evidence["release"]
    kind = "a pre-release" if release["prerelease"] else "a full release"
    lines.append(f"draft as {kind}" + (f": {'; '.join(release['reasons'])}" if release["reasons"] else ""))
    return lines


CI_WORKFLOW = "ci.yml"
# ci.yml's test job for each release target. It runs what the rust-tests and
# python-tests gates stand for: cargo build --all-targets, nextest with the
# ci profile, the doctests, the SDK tests and tests/python/parallel.py.
CI_TEST_JOBS = {"linux-amd64": "test (ubuntu-24.04)", "windows-x64": "test (windows-latest)", "macos-arm64": "test (macos-latest)"}
CI_TEST_GATES = ("rust-tests", "python-tests")


def gh_api(path: str) -> dict:
    """GET a GitHub REST API path through `gh api` (GH_TOKEN authenticates it)."""
    try:
        done = subprocess.run(["gh", "api", path], capture_output=True, text=True, timeout=60)
    except (OSError, subprocess.TimeoutExpired) as e:
        raise Failed(f"gh api {path}: {e}")
    if done.returncode != 0:
        raise Failed(f"gh api {path}: {done.stderr.strip() or f'exit {done.returncode}'}")
    return json.loads(done.stdout)


def ci_tests(
    api,
    repository: str,
    sha: str,
    event: str,
    targets: list,
    deadline_s: float = 1800,
    appear_s: float = 180,
    interval_s: float = 20,
    clock=time.monotonic,
    sleep=time.sleep,
    log=print,
) -> dict:
    """Each target's test gate outcome ("success" or "failure") and its
    evidence, from ci.yml's test job for `sha`. A pull request's run is the
    pull_request run for its head commit; a tag's is main's push run. Waits
    for the jobs (and up to `appear_s` for the run to exist), polling every
    `interval_s`, until `deadline_s`."""
    query = f"repos/{repository}/actions/workflows/{CI_WORKFLOW}/runs?head_sha={sha}&event={event}&per_page=20"
    if event == "push":
        query += "&branch=main"
    base = {"workflow": CI_WORKFLOW, "commit": sha, "event": event}
    start = clock()
    run, jobs, error = None, {}, None
    while True:
        try:
            if run is None:
                runs = api(query)["workflow_runs"]
                if runs:
                    # The newest run for the commit, as GitHub shows it.
                    run = max(runs, key=lambda r: (r["created_at"], r["id"]))
                    log(f"release: {CI_WORKFLOW} run {run['html_url']}")
            if run is not None:
                listed = api(f"repos/{repository}/actions/runs/{run['id']}/jobs?per_page=100")["jobs"]
                jobs = {j["name"]: j for j in listed}
            error = None
        except (Failed, KeyError, ValueError) as e:
            error = str(e)
            log(f"release: {error}")
        waiting = [t for t in targets if jobs.get(CI_TEST_JOBS[t], {}).get("status") != "completed"]
        if run is not None and not waiting:
            break
        elapsed = clock() - start
        if run is None and elapsed >= min(appear_s, deadline_s):
            reason = error or f"no {CI_WORKFLOW} {event} run for {sha}"
            return {t: {"outcome": "failure", "evidence": dict(base, error=reason)} for t in targets}
        if elapsed >= deadline_s:
            break
        log(f"release: waiting for {', '.join(CI_TEST_JOBS[t] for t in waiting) if run else f'the {CI_WORKFLOW} run'}")
        sleep(interval_s)
    results = {}
    for target in targets:
        job = jobs.get(CI_TEST_JOBS[target])
        evidence = dict(base, run=run["html_url"])
        if job is None or job.get("status") != "completed":
            evidence["error"] = error or f"{CI_TEST_JOBS[target]} did not finish within {deadline_s / 60:g} minutes"
            results[target] = {"outcome": "failure", "evidence": evidence}
            continue
        evidence.update(job=job["html_url"], attempt=job.get("run_attempt"), conclusion=job["conclusion"])
        results[target] = {"outcome": "success" if job["conclusion"] == "success" else "failure", "evidence": evidence}
    return results


def release_metadata(out: Path, version: str, expires_days: int, now: float = None) -> dict:
    """release.json for `portos update`: every archive by platform."""
    if expires_days < 1:
        raise Failed("--expires-days must be at least 1")
    problems = package.verify(out)
    if problems:
        raise Failed("; ".join(problems))
    archives = {}
    for line in (out / "SHA256SUMS").read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        digest, name = line.split("  ", 1)
        if name.endswith((".deb", SBOM_SUFFIX, DOCS_SUFFIX, *INSTALLER_KINDS)):
            continue  # APT and the installers update their own installs, not `portos update`; an SBOM or the docs are not installed
        found = re.fullmatch(rf"portos-{re.escape(version)}-([a-z0-9]+-[a-z0-9]+)\.(zip|tar\.gz)", name)
        if not found:
            raise Failed(f"{name} is not a portos {version} archive")
        archives[found.group(1)] = {"name": name, "sha256": digest}
    if not archives:
        raise Failed("no archives in SHA256SUMS")
    now = time.time() if now is None else now
    metadata = {"product": "portos", "version": version, "expires": int(now) + expires_days * 86400, "archives": archives}
    # The signature covers these exact bytes; never rewrite the file after signing.
    (out / "release.json").write_bytes((json.dumps(metadata, indent=2, sort_keys=True) + "\n").encode("utf-8"))
    return metadata


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0], formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser("check-tag", help="check a release tag against the version and changelog")
    p.add_argument("tag")
    p = sub.add_parser("notes", help="print a version's CHANGELOG.md section")
    p.add_argument("version")
    p.add_argument("--out", type=Path)
    p = sub.add_parser("collect", help="merge per-target archives and SHA256SUMS")
    p.add_argument("out", type=Path)
    p.add_argument("sources", type=Path, nargs="+")
    p = sub.add_parser("provenance", help="write the unsigned SLSA build provenance for SHA256SUMS")
    p.add_argument("out", type=Path)
    p.add_argument("--commit", required=True)
    p.add_argument("--repository", required=True, help="the repository's https:// URL")
    p.add_argument("--ref", required=True, help="the git ref that was built, such as refs/tags/v1.2.0")
    p.add_argument("--run", help="the URL of the workflow run")
    p = sub.add_parser("docs-snapshot", help="write the versioned snapshot of the user docs")
    p.add_argument("out", type=Path)
    p.add_argument("--version")
    p = sub.add_parser("manifest", help="write the evidence manifest; fail on a missing or failed gate")
    p.add_argument("out", type=Path)
    p.add_argument("--gates", type=Path, required=True)
    p.add_argument("--commit", required=True)
    p.add_argument("--version")
    p.add_argument("--root", type=Path, default=REPO, help="the source checkout whose docs are checked (default: this one)")
    p.add_argument("--signing", type=Path, help="the signing jobs' records (scripts/signing.py verify); none: every artifact is unsigned")
    p.add_argument("--sign-jobs", type=json.loads, default={}, help='JSON of target to its signing job\'s result, such as {"windows-x64": "skipped"}')
    p.add_argument("--summary", type=Path, help="append what was signed and the release type to this Markdown file (GITHUB_STEP_SUMMARY)")
    p.add_argument("--paused", type=json.loads, default={}, help='JSON of target to why this release is built without it, such as {"macos-arm64": "no runners"}')
    p = sub.add_parser("ci-tests", help="the test gates from ci.yml's test jobs for a commit")
    p.add_argument("--repository", required=True, help="OWNER/NAME")
    p.add_argument("--sha", required=True, help="the commit ci.yml tested (a pull request's head commit)")
    p.add_argument("--event", required=True, choices=["pull_request", "push"])
    p.add_argument("--output", type=Path, help="append <target>-gates and <target>-evidence to this file (GITHUB_OUTPUT)")
    p.add_argument("--deadline-minutes", type=float, default=30)
    p.add_argument("--paused", type=json.loads, default={}, help="JSON of target to reason: targets not waited for (as manifest --paused)")
    p = sub.add_parser("metadata", help="write release.json, the update metadata to sign")
    p.add_argument("out", type=Path)
    p.add_argument("--version")
    p.add_argument("--expires-days", type=int, default=90)
    args = parser.parse_args(argv)
    try:
        if args.command == "check-tag":
            print(f"release: {args.tag} matches version {check_tag(args.tag)} and CHANGELOG.md")
        elif args.command == "notes":
            notes = changelog_section(REPO / "CHANGELOG.md", args.version) + "\n"
            if args.out:
                args.out.write_bytes(notes.encode("utf-8"))
            else:
                sys.stdout.write(notes)
        elif args.command == "collect":
            names = collect(args.out, args.sources)
            print(f"release: collected {len(names)} archives into {args.out}")
        elif args.command == "provenance":
            statement = provenance(args.out, args.commit, args.repository, args.ref, args.run)
            print(f"release: wrote {args.out / PROVENANCE} for {len(statement['subject'])} files")
        elif args.command == "docs-snapshot":
            version = args.version or workspace_version(REPO / "Cargo.toml")
            print(f"release: wrote {docs_snapshot(args.out, version)}")
        elif args.command == "manifest":
            version = args.version or workspace_version(REPO / "Cargo.toml")
            evidence = manifest(
                args.out, args.gates, args.commit, version, root=args.root, signing_dir=args.signing, sign_jobs=args.sign_jobs, paused=args.paused
            )
            lines = signing_summary(evidence)
            for line in lines:
                print(f"release: {line}")
            if args.summary:
                with args.summary.open("a", encoding="utf-8") as f:
                    f.write("".join(f"- {line}\n" for line in lines))
            for problem in evidence["problems"]:
                print(f"release: {problem}", file=sys.stderr)
            if not evidence["passed"]:
                return 1
            print(f"release: every required gate passed; wrote {args.out / 'evidence.json'}")
        elif args.command == "ci-tests":
            config = pause(json.loads(GATES_FILE.read_text(encoding="utf-8")), args.paused)
            for target, why in args.paused.items():
                print(f"release: {target}: paused ({why}), not waiting for {CI_TEST_JOBS[target]}")
            # A target whose test gates are all waived is not waited for: it records no gate.
            skipped = [t for t in config["targets"] if all(g in waivers(config).get(t, {}) for g in CI_TEST_GATES)]
            for target in skipped:
                print(f"release: {target}: tests waived, not waiting for {CI_TEST_JOBS[target]}")
            targets = [t for t in config["targets"] if t not in skipped]
            results = ci_tests(gh_api, args.repository, args.sha, args.event, targets, deadline_s=args.deadline_minutes * 60)
            lines = []
            for target, result in results.items():
                gates = {gate: result["outcome"] for gate in CI_TEST_GATES}
                evidence = {gate: result["evidence"] for gate in CI_TEST_GATES}
                lines += [f"{target}-gates={json.dumps(gates)}", f"{target}-evidence={json.dumps(evidence)}"]
                print(f"release: {target}: {result['outcome']} {json.dumps(result['evidence'])}")
            if args.output:
                with args.output.open("a", encoding="utf-8") as f:
                    f.write("".join(line + "\n" for line in lines))
            if any(r["outcome"] != "success" for r in results.values()):
                return 1
        elif args.command == "metadata":
            version = args.version or workspace_version(REPO / "Cargo.toml")
            metadata = release_metadata(args.out, version, args.expires_days)
            print(f"release: wrote {args.out / 'release.json'} for {', '.join(sorted(metadata['archives']))}; sign it into release.json.sig")
    except Failed as e:
        print(f"release: {e}", file=sys.stderr)
        return 1
    except (OSError, ValueError, KeyError) as e:
        print(f"release: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
