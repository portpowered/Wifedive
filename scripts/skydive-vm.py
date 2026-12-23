#!/usr/bin/env python3
"""Run Skydive's robot on a cloud VM from this desktop: hand it the tokens, start the container,
check it, join it, take it down (docs/guides/skydive-cloud-vm.md).

    python scripts/skydive-vm.py --vm azureuser@<host> --key ~/.ssh/<key> secrets --turn-credentials turn.json
    python scripts/skydive-vm.py --vm ... up --image skydive-roborock:<tag>
    python scripts/skydive-vm.py --vm ... check
    python scripts/skydive-vm.py --vm ... join --relay <host>:3478 --turn-credentials turn.json -- --robot sim --seconds 60
    python scripts/skydive-vm.py --vm ... down
    python scripts/skydive-vm.py --vm ... trial all --relay <host>:3478 --turn-credentials turn.json --portos portos

`--vm` and `--key` may come from SKYDIVE_VM and SKYDIVE_VM_KEY instead. The VM is the one the
guide sets up: Docker, the robot's settings in /etc/skydive/robot.toml, and the secret folders under
/run/skydive (tmpfs: gone at reboot, so `secrets` runs again after one).

- `secrets` writes the Port OS token (`portos cloud token --export`), the two-field ChatGPT
  sign-in (scripts/skydive-signin.py) and, when given, the TURN relay's credentials file, each
  read-only for the container's user (10001). Tokens go over SSH's standard input: never in an
  argument, the environment or a log line, and nothing here prints them.
- `up` starts the idle container `join` attaches to (`skydive-roborock idle`, which passes
  `docker stop` on to the runs in it), with the guide's limits: read-only root, no capabilities,
  2 CPUs, 1 GB.
- `check` runs `skydive-roborock check` in that container: no move, no sound.
- `join` runs this desktop's `skydive-roborock join` against it; the arguments after `--` are the
  far run's (before its `answer`). `--config /config/robot.toml` is added first.
- `down` removes the container (the sessions stay in the `skydive-data` volume).
- `trial` runs named, repeatable trials (docs/development/skydive-azure-tests.md and
  skydive-resource-tests.md) and prints `ok` or `FAIL` per check, redacted: no address, ID or token.
  `all` is the quick set; `az3-expiry` waits for the injected token's end, and `resources`, `local`
  and `vm-plain` are the measured runs. Anything that drives uses `--robot sim`; the real robot is
  opened only `--stationary`. Exits 1 when a trial failed.

Exit codes: the command's own (ssh, docker, skydive-roborock); 2 for a usage or input error.
Standard library only.
"""

import argparse
import json
import os
import re
import shlex
import shutil
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
UID = "10001"
CONTAINER = "skydive-roborock"
CONFIG = "/config/robot.toml"
# The guide's limits and mounts: the container sees only its own secrets, read-only.
RUN_FLAGS = [
    "--read-only", "--cap-drop", "ALL", "--security-opt", "no-new-privileges", "--cpus", "2", "--memory", "1g",
    "-v", "/run/skydive/portos:/run/secrets/portos:ro",
    "-v", "/run/skydive/codex:/run/secrets/codex:ro", "-e", "CODEX_HOME=/run/secrets/codex",
    "-v", "/run/skydive/turn:/run/secrets/turn:ro",
    "-v", "/etc/skydive/robot.toml:/config/robot.toml:ro",
    "-v", "skydive-data:/data",
]
# The idle container `join` attaches to: `idle` passes `docker stop` on to the runs in it, which
# then halt the robot and save the session; 30 s gives them time before Docker kills them.
IDLE_FLAGS = ["--stop-timeout", "30"]


def fail(message):
    print(f"skydive-vm: {message}", file=sys.stderr)
    sys.exit(2)


class Vm:
    """One VM reached over OpenSSH with key authentication; SSH never prompts (BatchMode)."""

    def __init__(self, target, key):
        self.target = target
        self.key = key

    def ssh_argv(self):
        # Keep-alives: a quiet connection (a long camera-only trial) outlives a cloud's idle timeout.
        argv = ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=15", "-o", "ServerAliveInterval=15"]
        if self.key:
            argv += ["-i", str(Path(self.key).expanduser())]
        return argv

    def run(self, command, stdin=None):
        """Runs `command` (a list, quoted for the remote shell) on the VM; returns its exit code."""
        remote = " ".join(shlex.quote(part) for part in command)
        return subprocess.run([*self.ssh_argv(), self.target, remote], input=stdin, check=False).returncode

    def put_secret(self, folder, name, data):
        """Writes `data` to /run/skydive/<folder>/<name>, mode 0400, owner 10001, over stdin."""
        directory = f"/run/skydive/{folder}"
        code = self.run(["sudo", "install", "-d", "-o", UID, "-g", UID, "-m", "0700", directory])
        if code == 0:
            code = self.run(["sudo", "install", "-o", UID, "-g", UID, "-m", "0400", "/dev/stdin", f"{directory}/{name}"], stdin=data)
        if code != 0:
            fail(f"could not write {directory}/{name} on the VM (exit {code})")
        print(f"{directory}/{name}: written ({len(data)} bytes)")


def output_of(argv, what):
    """The standard output of a local command, or a usage failure naming `what`."""
    try:
        done = subprocess.run(argv, capture_output=True, check=False)
    except OSError as e:
        fail(f"{what}: could not run {argv[0]}: {e}")
    if done.returncode != 0 or not done.stdout.strip():
        fail(f"{what}: {argv[0]} exited {done.returncode}: {done.stderr.decode(errors='replace').strip()}")
    return done.stdout


def secrets(vm, args):
    vm.put_secret("portos", "token", output_of([args.portos, "cloud", "token", "--export"], "the Port OS token"))
    vm.put_secret("codex", "auth.json", output_of([sys.executable, str(SCRIPTS / "skydive-signin.py")], "the ChatGPT sign-in"))
    if args.turn_credentials:
        vm.put_secret("turn", "turn.json", Path(args.turn_credentials).read_bytes())
    return 0


def up(vm, args):
    vm.run(["docker", "rm", "-f", CONTAINER])
    return vm.run(["docker", "run", "-d", "--name", CONTAINER, *RUN_FLAGS, *IDLE_FLAGS, args.image, "idle"])


def check(vm, _args):
    return vm.run(["docker", "exec", CONTAINER, "skydive-roborock", "--config", CONFIG, "--log", "text", "check"])


def join(vm, args):
    far = args.far[1:] if args.far[:1] == ["--"] else args.far
    ssh = " ".join(shlex.quote(part) for part in vm.ssh_argv())
    # `join` takes one SSH program: a wrapper that carries the key, written next to nothing secret.
    wrapper = write_ssh_wrapper(ssh)
    argv = [args.robot_cli, "--turn", args.relay, "--turn-credentials", args.turn_credentials, "join", vm.target,
            "--ssh", str(wrapper), "--container", CONTAINER, "--mic", args.mic, *(["--no-view"] if args.no_view else []),
            "--", "--config", CONFIG, *far]
    return subprocess.run(argv, check=False).returncode


def write_ssh_wrapper(ssh):
    """A one-line SSH program carrying this script's SSH options (the key's path, no secret)."""
    folder = Path(os.environ.get("TEMP") or os.environ.get("TMPDIR") or "/tmp") / "skydive-vm"
    folder.mkdir(parents=True, exist_ok=True)
    if os.name == "nt":
        path = folder / "ssh.cmd"
        path.write_text(f"@{ssh} %*\r\n", encoding="utf-8")
    else:
        path = folder / "ssh.sh"
        path.write_text(f'#!/bin/sh\nexec {ssh} "$@"\n', encoding="utf-8")
        path.chmod(0o700)
    return path


def down(vm, _args):
    return vm.run(["docker", "rm", "-f", CONTAINER])


# --- trial: the named, repeatable runs of docs/development/skydive-azure-tests.md and
# skydive-resource-tests.md, printed redacted. Anything that drives runs `--robot sim`; the real
# robot is only ever opened `--stationary` (the camera; it never moves or plays a sound).

TRIALS_DIR = "/data/trials"
LOOP = f"{TRIALS_DIR}/loop.txt"
LOOP_SCRIPT = "# trial loop: the simulator moves and turns for about 10 minutes\n" + (
    "click forward\nwait 1500\nclick left\nwait 1500\nline F0.3 R45\nwait 1000\n" * 150)
# A camera-only run's script: two hours of waiting (without one, `--no-agent` plays a short demo and ends).
WAIT = f"{TRIALS_DIR}/wait.txt"
WAIT_SCRIPT = "# trial wait: nothing to do for two hours\n" + "wait 60000\n" * 120
VOLUME = "/var/lib/docker/volumes/skydive-data/_data"
SIM_RUN = ["--robot", "sim", "--no-agent", "--script", LOOP]
# A stopped run's line in /data/sessions/<name>/runs.jsonl.
TIME_LEFT = ("import base64,json,time;p=open('/run/skydive/portos/token').read().split('.')[1];"
             "print(json.loads(base64.urlsafe_b64decode(p+'='*(-len(p)%4)))['exp']-int(time.time()))")


def redact(text, vm):
    """Drops what must not reach a log or a doc: addresses, the VM's name, IDs, tokens, paths here."""
    host = vm.target.split("@")[-1]
    for secret in {vm.target, host, str(Path.home())}:
        text = text.replace(secret, "<vm>" if secret != str(Path.home()) else "~")
    text = re.sub(r"\b\d{1,3}(?:\.\d{1,3}){3}(?::\d+)?\b", "<ip>", text)
    text = re.sub(r"eyJ[\w-]+\.[\w-]+\.[\w-]+", "<token>", text)
    text = re.sub(r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b", "<id>", text)
    return re.sub(r"\bme/ep/[\w-]+", "me/ep/<id>", text)


class Trial:
    """One trial's checks: each `expect` prints ok or FAIL, and the trial passes when all are ok."""

    def __init__(self, vm, args, name):
        self.vm, self.args, self.name, self.failed = vm, args, name, 0
        print(f"== {name}")

    def note(self, text):
        for line in redact(str(text), self.vm).splitlines():
            print(f"   {line}")

    def expect(self, ok, what):
        print(f"   {'ok  ' if ok else 'FAIL'} {what}")
        self.failed += 0 if ok else 1

    def ssh(self, command, timeout=120):
        """Runs a remote shell command; (exit code, its output, stderr included)."""
        done = subprocess.run([*self.vm.ssh_argv(), self.vm.target, command], capture_output=True, timeout=timeout, check=False)
        return done.returncode, (done.stdout + done.stderr).decode(errors="replace")

    def last_run(self, session):
        """The last line of a session's runs.jsonl, parsed (None when there is none)."""
        _, out = self.ssh(f"sudo tail -1 {VOLUME}/sessions/{session}/runs.jsonl")
        try:
            return json.loads(out.strip().splitlines()[-1])
        except (ValueError, IndexError):
            return None

    def join(self, far, join_flags=(), during=None, break_after=None):
        """`join` from this desktop with `far` as the far run's flags; `during(trial)` runs in a thread
        once the call is connected. Returns (exit code, output lines, seconds, process figures)."""
        args = self.args
        wrapper = write_ssh_wrapper(" ".join(shlex.quote(part) for part in self.vm.ssh_argv()))
        argv = [args.robot_cli, "--log", "json", "--turn", args.relay, "--turn-credentials", args.turn_credentials, "join",
                self.vm.target, "--ssh", str(wrapper), "--container", CONTAINER, "--mic", "off", "--no-view", *join_flags,
                "--", "--config", CONFIG, *far]
        flags = subprocess.CREATE_NEW_PROCESS_GROUP if os.name == "nt" else 0
        started = time.monotonic()
        proc = subprocess.Popen(argv, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, creationflags=flags)
        lines, helper = [], None
        for raw in proc.stdout:
            line = raw.decode(errors="replace").rstrip()
            lines.append(line)
            if helper is None and "connected through the relay" in line:
                if during:
                    helper = threading.Thread(target=during, args=(self,), daemon=True)
                    helper.start()
                if break_after is not None:
                    helper = threading.Timer(break_after, os.kill, (proc.pid, getattr(signal, "CTRL_BREAK_EVENT", signal.SIGINT)))
                    helper.start()
        code = proc.wait()
        seconds = time.monotonic() - started
        if helper is not None:
            helper.join()
        return code, lines, seconds, process_figures(proc)


def process_figures(proc):
    """Peak memory and CPU seconds of an ended child (Windows only; None elsewhere)."""
    if os.name != "nt":
        return None
    import ctypes
    from ctypes import wintypes

    class Counters(ctypes.Structure):
        _fields_ = [("cb", wintypes.DWORD), ("PageFaultCount", wintypes.DWORD)] + [
            (n, ctypes.c_size_t) for n in ("PeakWorkingSetSize", "WorkingSetSize", "QuotaPeakPagedPoolUsage", "QuotaPagedPoolUsage",
                                           "QuotaPeakNonPagedPoolUsage", "QuotaNonPagedPoolUsage", "PagefileUsage", "PeakPagefileUsage")]

    handle = wintypes.HANDLE(int(proc._handle))
    counters = Counters(cb=ctypes.sizeof(Counters))
    ctypes.windll.psapi.GetProcessMemoryInfo(handle, ctypes.byref(counters), counters.cb)
    times = [wintypes.FILETIME() for _ in range(4)]
    ctypes.windll.kernel32.GetProcessTimes(handle, *(ctypes.byref(t) for t in times))
    cpu = sum((t.dwHighDateTime << 32 | t.dwLowDateTime) for t in times[2:]) / 1e7
    return {"peak_mb": counters.PeakWorkingSetSize / 2**20, "cpu_s": cpu}


def json_of(lines, event=None, remote=False):
    """The JSON lines among `lines` (with `event`, only those); `remote`: the far run's, which `join`
    shows as `remote` events."""
    out = []
    for line in lines:
        try:
            value = json.loads(line)
            if remote:
                value = json.loads(value["msg"]) if value.get("event") == "remote" else None
        except (ValueError, KeyError, TypeError):
            continue
        if isinstance(value, dict) and (event is None or value.get("event") == event):
            out.append(value)
    return out


def join_reason(lines):
    errors = [v["error"] for v in json_of(lines) if isinstance(v.get("error"), dict)]
    return errors[-1].get("reason") if errors else None


def pictures(lines):
    """The pictures `join` received (its own summary line)."""
    return next((v["pictures"] for v in reversed(json_of(lines, "summary")) if "pictures" in v), 0)


def trial_join_stop(t, far_seconds=None, join_seconds=None, break_after=None):
    session = f"trial-{t.name}"
    far = [*SIM_RUN, "--session", session, *(["--seconds", str(far_seconds)] if far_seconds else [])]
    code, lines, seconds, _ = t.join(far, ["--seconds", str(join_seconds)] if join_seconds else [], break_after=break_after)
    run = t.last_run(session) or {}
    t.note(f"join exit {code} after {seconds:.1f} s, {pictures(lines)} pictures; far run {run.get('seconds')} s, "
           f"{run.get('moves')} moves, end_reason {run.get('end_reason')}")
    t.expect(code == 0, "join exits 0 (call ended)")
    t.expect(run.get("end_reason") == "user_stop", "the far run saved its session as a clean stop (user_stop)")
    t.expect(pictures(lines) > 0, "pictures arrived through the relay")


def trial_az2_join_stop(t):
    trial_join_stop(t, join_seconds=15)


def trial_az2_join_break(t):
    if os.name != "nt":
        fail("az2-join-break sends Ctrl-Break: run it on Windows (Ctrl-C on a terminal is the same stop)")
    trial_join_stop(t, break_after=15)


def trial_az2_far_seconds(t):
    trial_join_stop(t, far_seconds=20)


def trial_az2_relay_lost(t):
    def stop_relay(trial):
        time.sleep(5)
        trial.note("stopping the relay (coturn) mid-call")
        trial.ssh("sudo systemctl stop coturn")

    session = f"trial-{t.name}"
    try:
        code, lines, seconds, _ = t.join([*SIM_RUN, "--session", session], during=stop_relay)
    finally:
        t.ssh("sudo systemctl start coturn")
    _, active = t.ssh("systemctl is-active coturn")
    run = t.last_run(session) or {}
    t.note(f"join exit {code} after {seconds:.1f} s, reason {join_reason(lines)}; far run end_reason {run.get('end_reason')}")
    t.expect(code == 1 and join_reason(lines) == "RELAY_LOST", "join exits 1 with RELAY_LOST")
    t.expect(run.get("end_reason") == "relay_lost", "the far run halted and saved its session (relay_lost)")
    t.expect(active.strip() == "active", "the relay is running again")


def trial_az2_container_stop(t):
    def stop_container(trial):
        time.sleep(5)
        trial.note("docker stop on the container mid-call")
        trial.ssh(f"docker stop {CONTAINER}", timeout=90)

    _, image = t.ssh(f"docker inspect --format '{{{{.Config.Image}}}}' {CONTAINER}")
    session = f"trial-{t.name}"
    code, lines, seconds, _ = t.join([*SIM_RUN, "--session", session], during=stop_container)
    _, state = t.ssh(f"docker inspect --format '{{{{.State.ExitCode}}}}' {CONTAINER}")
    run = t.last_run(session) or {}
    t.note(f"join exit {code} after {seconds:.1f} s, reason {join_reason(lines)}; container exit {state.strip()}; "
           f"far run end_reason {run.get('end_reason')}")
    t.expect(state.strip() == "0", "the container's idle ends with 0 on docker stop")
    t.expect(run.get("end_reason") == "user_stop", "the far run halted and saved its session before the container went")
    t.expect(code == 0, "join exits 0 (the far run ended the call)")
    t.ssh(f"docker start {CONTAINER}")
    t.note(f"container started again ({image.strip()})")


def trial_az1_smoke(t):
    code, out = t.ssh(f"docker exec {CONTAINER} skydive-roborock --config {CONFIG} --log text check")
    t.note(out.strip())
    t.expect(code == 0, "check passes in the container (no move, no sound)")
    code, out = t.ssh(f"docker exec {CONTAINER} skydive-roborock --config {CONFIG} {' '.join(SIM_RUN)} --session trial-az1 --seconds 10")
    t.note("\n".join(v["msg"] for v in json_of(out.splitlines(), "summary")))
    t.expect(code == 0 and re.search(r"moves: ([1-9]\d*) \(\1 carried out\)", out) is not None,
             "a 10 s simulated run in the container carries out every move and exits 0")


def trial_az3_volume(t):
    _, ro = t.ssh(f"docker inspect --format '{{{{.HostConfig.ReadonlyRootfs}}}} {{{{range .Mounts}}}}{{{{.Destination}}}}={{{{.RW}}}} {{{{end}}}}' {CONTAINER}")
    t.note(ro.strip())
    fields = ro.split()
    mounts = dict(f.split("=", 1) for f in fields[1:] if "=" in f)
    t.expect(fields[:1] == ["true"], "the root filesystem is read-only")
    t.expect(all(mounts.get(m) == "false" for m in ("/run/secrets/portos", "/run/secrets/codex", "/run/secrets/turn", "/config/robot.toml")),
             "the secret and config mounts are read-only")
    t.expect(mounts.get("/data") == "true", "only /data is writable")
    _, owners = t.ssh(f"sudo find {VOLUME} -not -uid {UID} | wc -l; sudo sh -c 'stat -c \"%u %a\" /run/skydive/*/*'")
    lines = owners.split("\n")
    t.note(f"files in the data volume not owned by {UID}: {lines[0]}; secret files (uid mode): {' '.join(sorted(set(lines[1:]) - {''}))}")
    t.expect(lines[0].strip() == "0", f"everything in the data volume belongs to {UID}")
    t.expect(set(lines[1:]) - {""} == {f"{UID} 400"}, f"every secret file is {UID}, mode 0400")


def token_left(t):
    code, out = t.ssh(f"sudo python3 -c \"{TIME_LEFT}\"")
    return int(out.strip()) if code == 0 and out.strip().lstrip("-").isdigit() else None


def stationary(t, session, extra=""):
    """A camera-only run on the real robot in the container: it never moves or plays a sound."""
    return f"docker exec {CONTAINER} skydive-roborock --config {CONFIG} --log json --stationary --no-agent --session {session} {extra}"


def trial_az3_rotate(t):
    if not t.args.portos:
        fail("az3-rotate re-runs `secrets`: give --portos")
    before = token_left(t)
    t.note(f"the injected token has {before} s left")
    secrets(t.vm, t.args)
    after = token_left(t)
    t.note(f"after re-running secrets: {after} s left (Port OS hands out a fresh one only under 10 min)")
    code, out = t.ssh(stationary(t, "trial-az3", "--seconds 20"), timeout=180)
    tokens = [v["msg"] for v in json_of(out.splitlines(), "token")]
    t.note("\n".join(tokens))
    t.note(f"exit {code}, reason {join_reason(out.splitlines())}")
    t.expect(code == 0, "a camera-only run on the replaced token file runs and exits 0")
    t.expect(any("lets this run go on" in m for m in tokens), "it says how long the token lets it run")


def trial_az3_expiry(t):
    left = token_left(t)
    if left is None:
        fail("no injected Port OS token to read")
    t.note(f"the injected token has {left} s left: the run should stop by itself in about {left - 90} s")
    started = time.monotonic()
    code, out = t.ssh(stationary(t, "trial-az3", f"--script {WAIT}"), timeout=left + 300)
    seconds = time.monotonic() - started
    lines = out.splitlines()
    t.note("\n".join(v["msg"] for v in json_of(lines, "token")))
    run = t.last_run("trial-az3") or {}
    t.note(f"exit {code} after {seconds:.0f} s, reason {join_reason(lines)}, end_reason {run.get('end_reason')}")
    t.expect(code == 11 and join_reason(lines) == "TOKEN_EXPIRED", "the run ends not signed in (11) with TOKEN_EXPIRED")
    t.expect(run.get("end_reason") == "token_expired", "it saved its session with end_reason token_expired")
    t.expect(abs(seconds - (left - 90)) < 30, "it stopped about 90 s before the token expired")


def trial_az3_restart(t):
    _, image = t.ssh(f"docker inspect --format '{{{{.Config.Image}}}}' {CONTAINER}")
    image = image.strip()
    name = "skydive-trial-restart"
    t.ssh(f"docker rm -f {name}")
    run = (f"docker run -d --name {name} --restart on-failure:3 " + " ".join(shlex.quote(f) for f in RUN_FLAGS) +
           f" {image} --config {CONFIG} --log json {' '.join(SIM_RUN)} --session trial-az3-restart --seconds 600")
    code, _ = t.ssh(run)
    t.expect(code == 0, "an unattended container starts with --restart on-failure:3")
    sessions = f"docker logs {name} 2>&1 | grep '\"event\":\"session\"'"
    started = wait_until(t, sessions, lambda out: len(out.splitlines()) >= 1)
    t.expect(started, "the run is going")
    # SIGKILL from the host, as a crash would end it (`docker kill` counts as a manual stop, which
    # a restart policy leaves alone): the policy starts it again.
    t.ssh(f"sudo kill -KILL $(docker inspect --format '{{{{.State.Pid}}}}' {name})")
    restarts = wait_until(t, f"docker inspect --format '{{{{.RestartCount}}}} {{{{.State.Running}}}}' {name}",
                          lambda out: out.split() == ["1", "true"])
    t.note(f"after the kill: restart count, running = {restarts.strip() if restarts else '?'}")
    t.expect(bool(restarts), "the policy restarted the killed container once")
    continued = wait_until(t, sessions, lambda out: len(out.splitlines()) >= 2 and "continuing" in out.splitlines()[-1])
    t.expect(bool(continued), "the restarted run continues the named session")
    t.ssh(f"docker stop -t 30 {name}", timeout=90)
    _, state = t.ssh(f"docker inspect --format '{{{{.State.ExitCode}}}} {{{{.RestartCount}}}}' {name}")
    run = t.last_run("trial-az3-restart") or {}
    t.note(f"after docker stop: exit code, restart count = {state.strip()}; end_reason {run.get('end_reason')}")
    t.expect(state.split() == ["0", "1"], "docker stop ends the run cleanly (0) and the policy leaves it stopped")
    t.expect(run.get("end_reason") == "user_stop", "the stopped run saved its session")
    t.ssh(f"docker rm -f {name}")


def wait_until(t, command, done, within=60):
    """Runs `command` on the VM each second until `done(output)`; its last output, or None."""
    deadline = time.monotonic() + within
    while time.monotonic() < deadline:
        _, out = t.ssh(command)
        if done(out):
            return out
        time.sleep(1)
    return None


def cgroup(t):
    _, cid = t.ssh(f"docker inspect --format '{{{{.Id}}}}' {CONTAINER}")
    return f"/sys/fs/cgroup/system.slice/docker-{cid.strip()}.scope"


def fresh_container(t):
    """Starts the idle container again, so its memory peak is the next run's; returns its cgroup.
    Refuses while the VM compiles, which would skew the figures."""
    _, busy = t.ssh("pgrep -c rustc || true")
    if busy.strip() not in ("", "0"):
        fail(f"the VM is compiling ({busy.strip()} rustc): its figures would be wrong; try again later")
    _, image = t.ssh(f"docker inspect --format '{{{{.Config.Image}}}}' {CONTAINER}")
    t.ssh(f"docker rm -f {CONTAINER}")
    t.ssh(" ".join(["docker", "run", "-d", "--name", CONTAINER, *(shlex.quote(f) for f in RUN_FLAGS), *IDLE_FLAGS, image.strip(), "idle"]))
    return cgroup(t)


def trial_vm_plain(t):
    """R6's VM half: the local trial's run, in the container, with no `join` (no video to encode)."""
    seconds = t.args.seconds
    group = fresh_container(t)
    _, cpu0 = t.ssh(f"grep usage_usec {group}/cpu.stat")
    code, out = t.ssh(f"docker exec {CONTAINER} skydive-roborock --config {CONFIG} --log json {' '.join(SIM_RUN)} --seconds {seconds}",
                      timeout=seconds + 120)
    _, cpu1 = t.ssh(f"grep usage_usec {group}/cpu.stat")
    _, peak = t.ssh(f"cat {group}/memory.peak")
    cpu = (int(cpu1.split()[1]) - int(cpu0.split()[1])) / 1e6
    summary = (json_of(out.splitlines(), "summary") or [{}])[-1]
    panels = summary.get("panels") or 0
    t.note(f"{seconds} s run in the container: exit {code}, {summary.get('moves')} moves, {panels or '?'} panels drawn")
    t.note(f"R1 container: memory.peak {int(peak) / 2**20:.0f} MiB; R2: {cpu:.1f} CPU s ({cpu / seconds * 100:.0f}% of one core)" +
           (f" = {cpu / panels * 1000:.1f} ms per panel" if panels else ""))
    t.expect(code == 0, "the run exited 0")


def trial_resources(t):
    seconds = t.args.seconds
    group = fresh_container(t)
    _, cpu0 = t.ssh(f"grep usage_usec {group}/cpu.stat")
    samples = []

    def sample(trial):
        # From the connection on, for the run's length (`join` waits for this before it returns).
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            _, out = trial.ssh(f"docker stats --no-stream --format '{{{{.MemUsage}}}}' {CONTAINER}")
            match = re.match(r"([\d.]+)(KiB|MiB|GiB)", out.strip())
            if match:
                samples.append(float(match.group(1)) * {"KiB": 1 / 1024, "MiB": 1, "GiB": 1024}[match.group(2)])

    code, lines, wall, desk = t.join([*SIM_RUN, "--session", "trial-resources", "--seconds", str(seconds)], during=sample)
    _, cpu1 = t.ssh(f"grep usage_usec {group}/cpu.stat")
    _, peak = t.ssh(f"cat {group}/memory.peak")
    container_cpu = (int(cpu1.split()[1]) - int(cpu0.split()[1])) / 1e6
    shown = pictures(lines)
    far = (json_of(lines, "summary", remote=True) or [{}])[-1]
    # Images built before the far summary counted its panels: the pictures delivered stand in.
    panels = far.get("panels") or shown
    t.note(f"{seconds} s run: join exit {code}; the far run carried out {far.get('moves')} moves and drew "
           f"{far.get('panels', '?')} panels ({far.get('camera_frames', '?')} camera frames); this desktop received {shown}")
    t.note(f"R1 container: memory.peak {int(peak) / 2**20:.0f} MiB, docker stats max {max(samples, default=0):.0f} MiB "
           f"({len(samples)} samples); desktop join: peak working set {desk['peak_mb']:.0f} MiB" if desk else "")
    if shown and panels:
        t.note(f"R2 container: {container_cpu:.1f} CPU s = {container_cpu / panels * 1000:.1f} ms per panel "
               f"({container_cpu / wall * 100:.0f}% of one core)")
        if desk:
            t.note(f"R2 desktop join: {desk['cpu_s']:.1f} CPU s = {desk['cpu_s'] / shown * 1000:.1f} ms per picture shown")
    t.expect(code == 0 and shown > 0, "the measured call ran and ended cleanly")


def trial_local(t):
    """R6's other half: the same simulated script run natively on this desktop."""
    seconds = t.args.seconds
    script = Path(os.environ.get("TEMP") or "/tmp") / "skydive-vm" / "loop.txt"
    script.parent.mkdir(parents=True, exist_ok=True)
    script.write_text(LOOP_SCRIPT, encoding="utf-8")
    started = time.monotonic()
    proc = subprocess.Popen([t.args.robot_cli, "--log", "json", "--robot", "sim", "--no-agent", "--script", str(script),
                             "--seconds", str(seconds)], stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    lines = [raw.decode(errors="replace").rstrip() for raw in proc.stdout]
    code = proc.wait()
    wall = time.monotonic() - started
    figures = process_figures(proc)
    summary = (json_of(lines, "summary") or [{}])[-1]
    panels = summary.get("panels") or 0
    t.note(f"{seconds} s local run: exit {code}, {summary.get('moves')} moves, {panels} panels drawn")
    if figures and panels:
        t.note(f"R1 local: peak working set {figures['peak_mb']:.0f} MiB; R2 local: {figures['cpu_s']:.1f} CPU s = "
               f"{figures['cpu_s'] / panels * 1000:.1f} ms per panel ({figures['cpu_s'] / wall * 100:.0f}% of one core)")
    t.expect(code == 0 and panels > 0, "the local run drew panels and exited 0")


TRIALS = {
    "az1-smoke": trial_az1_smoke,
    "az2-join-stop": trial_az2_join_stop,
    "az2-join-break": trial_az2_join_break,
    "az2-far-seconds": trial_az2_far_seconds,
    "az2-relay-lost": trial_az2_relay_lost,
    "az2-container-stop": trial_az2_container_stop,
    "az3-volume": trial_az3_volume,
    "az3-rotate": trial_az3_rotate,
    "az3-restart": trial_az3_restart,
    "az3-expiry": trial_az3_expiry,
    "resources": trial_resources,
    "local": trial_local,
    "vm-plain": trial_vm_plain,
}
# `all`: everything but the long expiry wait and the paired runs.
QUICK = ["az1-smoke", "az3-volume", "az2-far-seconds", "az2-join-stop", "az2-join-break", "az2-relay-lost", "az2-container-stop",
         "az3-rotate", "az3-restart"]


def trial(vm, args):
    names = QUICK if args.names == ["all"] else args.names
    unknown = [n for n in names if n not in TRIALS]
    if unknown:
        fail(f"no trial named {', '.join(unknown)}: pick from {', '.join(TRIALS)} or all")
    needs_join = {"az2-join-stop", "az2-join-break", "az2-far-seconds", "az2-relay-lost", "az2-container-stop", "resources"}
    if needs_join & set(names) and not (args.relay and args.turn_credentials):
        fail("the join trials need --relay and --turn-credentials")
    Path(args.robot_cli).exists() or shutil.which(args.robot_cli) or fail(f"no robot CLI at {args.robot_cli}")
    vm.run(["sudo", "install", "-d", "-o", UID, "-g", UID, f"{VOLUME}{TRIALS_DIR[len('/data'):]}"])
    for path, script in ((LOOP, LOOP_SCRIPT), (WAIT, WAIT_SCRIPT)):
        vm.run(["sudo", "install", "-o", UID, "-g", UID, "-m", "0444", "/dev/stdin", f"{VOLUME}{path[len('/data'):]}"], stdin=script.encode())
    failed = []
    for name in names:
        t = Trial(vm, args, name)
        try:
            TRIALS[name](t)
        except subprocess.TimeoutExpired as e:
            t.expect(False, f"timed out: {redact(str(e), vm)}")
        if t.failed:
            failed.append(name)
    print(f"== {len(names) - len(failed)} of {len(names)} trials passed" + (f"; failed: {', '.join(failed)}" if failed else ""))
    return 1 if failed else 0


def parser():
    p = argparse.ArgumentParser(prog="skydive-vm", description=__doc__.split("\n\n")[0])
    p.add_argument("--vm", default=os.environ.get("SKYDIVE_VM"), help="user@host (or SKYDIVE_VM)")
    p.add_argument("--key", default=os.environ.get("SKYDIVE_VM_KEY"), help="SSH private key (or SKYDIVE_VM_KEY)")
    sub = p.add_subparsers(dest="command", required=True)
    s = sub.add_parser("secrets", help="hand the VM the Port OS token, the ChatGPT sign-in and the relay's credentials")
    s.add_argument("--portos", default="portos", help="the portos program (one with `cloud token`)")
    s.add_argument("--turn-credentials", help="the relay's {username, password} file")
    s.set_defaults(run=secrets)
    u = sub.add_parser("up", help="start the idle container join attaches to")
    u.add_argument("--image", required=True, help="skydive-roborock:<tag> on the VM")
    u.set_defaults(run=up)
    sub.add_parser("check", help="run `check` in the container (no move, no sound)").set_defaults(run=check)
    j = sub.add_parser("join", help="talk to a run in the container and watch its panel")
    j.add_argument("--relay", required=True, help="the TURN relay as this desktop reaches it (host:port)")
    j.add_argument("--turn-credentials", required=True, help="the relay's {username, password} file")
    j.add_argument("--robot-cli", default="skydive-roborock", help="this desktop's skydive-roborock")
    j.add_argument("--mic", default="off", choices=["on", "hold", "off"], help="this computer's microphone (default off)")
    j.add_argument("--no-view", action="store_true", help="no window")
    j.add_argument("far", nargs=argparse.REMAINDER, help="-- then the far run's flags")
    j.set_defaults(run=join)
    sub.add_parser("down", help="remove the container").set_defaults(run=down)
    t = sub.add_parser("trial", help="run named trials against the VM and print redacted results")
    t.add_argument("names", nargs="+", help=f"all, or any of: {', '.join(TRIALS)}")
    t.add_argument("--relay", help="the TURN relay as this desktop reaches it (host:port)")
    t.add_argument("--turn-credentials", help="the relay's {username, password} file")
    t.add_argument("--robot-cli", default="skydive-roborock", help="this desktop's skydive-roborock")
    t.add_argument("--portos", help="the portos program, for az3-rotate's re-run of `secrets`")
    t.add_argument("--seconds", type=int, default=60, help="how long the resources and local runs last (default 60)")
    t.set_defaults(run=trial)
    return p


def main(argv=None):
    args = parser().parse_args(argv)
    if not args.vm:
        fail("name the VM: --vm user@host or SKYDIVE_VM")
    return args.run(Vm(args.vm, args.key), args)


if __name__ == "__main__":
    sys.exit(main())
