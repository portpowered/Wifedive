#!/usr/bin/env python3
"""Run Skydive's robot on a cloud VM from this desktop: hand it the tokens, start the container,
check it, join it, take it down (docs/guides/skydive-cloud-vm.md).

    python scripts/skydive-vm.py --vm azureuser@<host> --key ~/.ssh/<key> secrets --turn-credentials turn.json
    python scripts/skydive-vm.py --vm ... up --image skydive-roborock:<tag>
    python scripts/skydive-vm.py --vm ... check
    python scripts/skydive-vm.py --vm ... join --relay <host>:3478 --turn-credentials turn.json -- --robot sim --seconds 60
    python scripts/skydive-vm.py --vm ... down

`--vm` and `--key` may come from SKYDIVE_VM and SKYDIVE_VM_KEY instead. The VM is the one the
guide sets up: Docker, the robot's settings in /etc/skydive/robot.toml, and the secret folders under
/run/skydive (tmpfs: gone at reboot, so `secrets` runs again after one).

- `secrets` writes the Port OS token (`portos cloud token --export`), the two-field ChatGPT
  sign-in (scripts/skydive-signin.py) and, when given, the TURN relay's credentials file, each
  read-only for the container's user (10001). Tokens go over SSH's standard input: never in an
  argument, the environment or a log line, and nothing here prints them.
- `up` starts the idle container `join` attaches to (`--entrypoint sleep ... infinity`), with the
  guide's limits: read-only root, no capabilities, 2 CPUs, 1 GB.
- `check` runs `skydive-roborock check` in that container: no move, no sound.
- `join` runs this desktop's `skydive-roborock join` against it; the arguments after `--` are the
  far run's (before its `answer`). `--config /config/robot.toml` is added first.
- `down` removes the container (the sessions stay in the `skydive-data` volume).

Exit codes: the command's own (ssh, docker, skydive-roborock); 2 for a usage or input error.
Standard library only.
"""

import argparse
import os
import shlex
import subprocess
import sys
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


def fail(message):
    print(f"skydive-vm: {message}", file=sys.stderr)
    sys.exit(2)


class Vm:
    """One VM reached over OpenSSH with key authentication; SSH never prompts (BatchMode)."""

    def __init__(self, target, key):
        self.target = target
        self.key = key

    def ssh_argv(self):
        argv = ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=15"]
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
    return vm.run(["docker", "run", "-d", "--name", CONTAINER, *RUN_FLAGS, "--entrypoint", "sleep", args.image, "infinity"])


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
    return p


def main(argv=None):
    args = parser().parse_args(argv)
    if not args.vm:
        fail("name the VM: --vm user@host or SKYDIVE_VM")
    return args.run(Vm(args.vm, args.key), args)


if __name__ == "__main__":
    sys.exit(main())
