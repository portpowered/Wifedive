"""Opt-in Mac smoke test using the same local MCP tools as the Grok delegate.

Run with the path to a full desktop package's portos executable. No xAI
account, user profile, network connection or permanent app grant is needed.
"""
from contextlib import contextmanager
import json
from pathlib import Path
import select
import subprocess
import sys
import tempfile
import time

from test_mac_computer import APP_ID, exercise, temporary_window


@contextmanager
def child(*args, pipes=False):
    with subprocess.Popen(
        args, stdin=subprocess.PIPE if pipes else subprocess.DEVNULL,
        stdout=subprocess.PIPE if pipes else subprocess.DEVNULL, text=True,
    ) as process:
        try:
            yield process
        finally:
            if process.stdin:
                process.stdin.close()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()


def tools(client):
    sequence = 0

    def send(message):
        print(json.dumps({"jsonrpc": "2.0", **message}), file=client.stdin, flush=True)

    def request(method, params):
        nonlocal sequence
        sequence += 1
        send(dict(id=sequence, method=method, params=params))
        deadline = time.monotonic() + 25
        while time.monotonic() < deadline:
            if not select.select([client.stdout], [], [], max(0, deadline - time.monotonic()))[0]:
                break
            reply = json.loads(client.stdout.readline())
            if reply.get("id") == sequence:
                return reply["result"]
        raise RuntimeError(f"{method} did not answer")

    reply = request("initialize", dict(protocolVersion="2025-06-18", capabilities={}, clientInfo=dict(name="fixture", version="1")))
    assert reply["serverInfo"]["name"] == "portos"
    send({"method": "notifications/initialized"})

    def control(method, *, expect_error=None, **body):
        args = dict(target="computer-use/computer", message="computer-use/" + method, body=body)
        result = request("tools/call", dict(name="control", arguments=args))
        data = result["structuredContent"]
        if expect_error:
            assert result["isError"], method
            assert expect_error in (data.get("error"), data.get("data", {}).get("reason")), (method, data.get("error"))
            return
        if result["isError"] or data.get("outcome") != "completed":
            raise RuntimeError((method, data.get("error"), data.get("outcome")))
        return data["response"]["body"]

    return control


def main(portos):
    with tempfile.TemporaryDirectory() as temp:
        cli = [str(portos), "--home", str(Path(temp, "profile"))]
        subprocess.run([*cli, "init"], stdout=subprocess.DEVNULL, check=True, timeout=15)

        def access(*args):
            return json.loads(subprocess.check_output(
                [*cli, "--no-ephemeral", "--json", "agent", "computer-access", *args], timeout=30,
            ))

        with child(*cli, "daemon") as daemon:
            try:
                deadline = time.monotonic() + 30
                while time.monotonic() < deadline and daemon.poll() is None:
                    status = subprocess.run([*cli, "--no-ephemeral", "--json", "status"], capture_output=True, timeout=10)
                    if not status.returncode and json.loads(status.stdout).get("starting") is False:
                        break
                else:
                    raise RuntimeError("temporary desktop daemon did not start")
                assert not access()["mcpEnabled"]
                grant = access("--app", APP_ID)
                assert grant["allowedApps"] == [APP_ID] and grant["ready"], "Check Mac screen and input permissions"
                with temporary_window() as fixture, child(*cli, "--no-ephemeral", "mcp", pipes=True) as client:
                    control = tools(client)
                    sid = exercise(control, fixture)
                    assert not access("--off")["mcpEnabled"]
                    control("list-windows", sessionId=sid, expect_error="DENIED")
                    control("start-session", expect_error="DENIED")
                    print("MCP fixture control and revocation passed")
            finally:
                if daemon.poll() is None:
                    subprocess.run([*cli, "stop"], stdout=subprocess.DEVNULL, timeout=15)


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(strict=True))
