"""Opt-in native input smoke. Create and observe only a throwaway AppKit window."""
from contextlib import contextmanager
import json
import pathlib
import plistlib
import select
import subprocess
import sys
import tempfile
import time

APP_ID = "com.portos.WifediveSmoke"
SOURCE = r"""
import Cocoa
let app = NSApplication.shared
app.setActivationPolicy(.regular)
let window = NSWindow(contentRect: NSRect(x: 200, y: 240, width: 400, height: 220),
                      styleMask: [.titled, .closable], backing: .buffered, defer: false)
window.title = "Port OS smoke"
let field = NSTextField(frame: NSRect(x: 20, y: 145, width: 350, height: 30))
class Target: NSObject {
    @objc func clicked() {
        print("click", field.stringValue)
        fflush(stdout)
    }
}
let target = Target()
let button = NSButton(title: "Verify", target: target, action: #selector(Target.clicked))
button.frame = NSRect(x: 35, y: 40, width: 310, height: 64)
window.contentView?.addSubview(field)
window.contentView?.addSubview(button)
var announced = false
let activation = NotificationCenter.default.addObserver(
    forName: NSApplication.didBecomeActiveNotification, object: app, queue: .main
) { _ in
    if !announced {
        announced = true
        print("active")
        fflush(stdout)
    }
}
window.makeKeyAndOrderFront(nil)
window.makeFirstResponder(field)
app.activate(ignoringOtherApps: true)
app.run()
"""


def smoke(client, fixture):
    def rpc(method, *, expect_error=None, **body):
        print(json.dumps(dict(id=1, method=method, params=body)), file=client.stdin, flush=True)
        reply = json.loads(client.stdout.readline())
        if expect_error:
            assert reply["error"]["data"]["reason"] == expect_error, reply
            return
        if "error" in reply:
            raise RuntimeError((method, reply["error"]))
        return reply["result"]

    status = rpc("status")
    assert status["input-control-permission"] == status["screen-capture-permission"] == "granted", status
    sid = exercise(rpc, fixture)
    rpc("end-session", sessionId=sid)
    print("macOS app restrictions, window capture, typing and click passed")


def exercise(rpc, fixture):
    sid = rpc("start-session")["sessionId"]
    # Resolve names and browsers, then enforce the session before dispatch.
    # No application is opened and the URL never leaves the machine.
    for args in [dict(app="TextEdit"), dict(app="com.apple.TextEdit"), dict(url="https://example.invalid/")]:
        rpc("open", sessionId=sid, expect_error="TARGET_NOT_ALLOWED", **args)
    rpc("open", sessionId=sid, app="PortOSmissingApp-20261231", expect_error="UNKNOWN_APPLICATION")
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        windows = rpc("list-windows", sessionId=sid)["windows"]
        if windows:
            break
    else:
        raise RuntimeError("fixture window not found")
    window = windows[0]["windowId"]
    # Reproduce the avatar retaining focus. The other disposable app is
    # outside the grant. Observing our target must not authorize input yet.
    with temporary_window(APP_ID + ".Chat"):
        listed = rpc("list-windows", sessionId=sid)["windows"]
        assert listed and all(w["appId"] == APP_ID for w in listed)
        back = rpc("observe", sessionId=sid, windowId=window)["observation"]
        rejected = rpc("perform-actions", sessionId=sid, observationId=back["observationId"],
                       actions=[{"type": "TYPE_TEXT", "text": "blocked"}])
        assert rejected["outcome"] == "STOPPED" and rejected["completedActions"] == 0, rejected
        assert rejected["stopReason"] == "STALE_OBSERVATION", rejected
        rpc("focus-window", sessionId=sid, windowId=window)
        verify_input(rpc, fixture, sid, window)
    return sid


def verify_input(rpc, fixture, sid, window):
    observed = rpc("observe", sessionId=sid, windowId=window)["observation"]
    assert observed["image"]["byteLength"] > 500
    # Check takeover after both keyboard and pointer input. WAIT keeps the
    # guard polling past the Mac backend's 150 ms idle cache each time.
    done = rpc("perform-actions", sessionId=sid, observationId=observed["observationId"], actions=[
        {"type": "TYPE_TEXT", "text": "verified"},
        {"type": "WAIT", "durationMs": 200},
        {"type": "CLICK", "position": {"x": 190, "y": observed["pixelHeight"] - 72}},
        {"type": "WAIT", "durationMs": 200},
    ])
    assert done["outcome"] == "COMPLETED" and done["completedActions"] == 4, done
    if not select.select([fixture.stdout], [], [], 5)[0]:
        raise RuntimeError("the test button did not receive the click")
    assert fixture.stdout.readline().strip() == "click verified"


@contextmanager
def temporary_window(app_id=APP_ID):
    with tempfile.TemporaryDirectory() as temp:
        contents = pathlib.Path(temp, "Fixture.app", "Contents")
        exe = contents / "MacOS" / "Fixture"
        exe.parent.mkdir(parents=True)
        (contents / "Info.plist").write_bytes(plistlib.dumps(dict(
            CFBundleExecutable="Fixture", CFBundleIdentifier=app_id, CFBundlePackageType="APPL")))
        src = pathlib.Path(temp, "main.swift")
        src.write_text(SOURCE)
        subprocess.run(["swiftc", str(src), "-o", str(exe)], check=True)
        subprocess.run(["codesign", "--force", "--sign", "-", str(contents.parent)], check=True)
        with subprocess.Popen([str(exe)], stdout=subprocess.PIPE, text=True) as fixture:
            try:
                if not select.select([fixture.stdout], [], [], 10)[0] or fixture.stdout.readline().strip() != "active":
                    raise RuntimeError("the temporary app did not activate")
                yield fixture
            finally:
                fixture.terminate()


def main():
    with temporary_window() as fixture:
        with subprocess.Popen([sys.argv[1] if len(sys.argv) > 1 else "wifedive", "computer-use", "--app-id", APP_ID],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as client:
            try:
                smoke(client, fixture)
            finally:
                client.stdin.close()


if __name__ == "__main__":
    main()
