#!/usr/bin/env python3
"""Opt-in hardware checks. Opens a real camera and plays its start/end cues.

--motion authorizes a short pan and estimated return. --agent sends the camera
panel and microphone to Skydive. Only use an endpoint you may operate.
All sessions, clips and snapshots are kept in one isolated temporary directory.
Never retry commands, even if a run times out.
"""
import argparse
import json
import re
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def require(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def events(path):
    if not path.exists():
        return []
    # A writer may have only flushed part of the final line.
    lines = path.read_bytes().split(b"\n")[:-1]
    return [row for row in map(json.loads, lines) if "ring_event" in row]


def run(args, store, name, *options, agent=False, interrupt=False):
    session = store / name
    timeline = session / "memories" / "timings.jsonl"
    before = len(events(timeline))
    command = [args.binary, "run", "--application", "ring", "--endpoint-id", args.endpoint_id,
               "--store", str(store), "--session-id", name, "--timings", *options]
    if not agent:
        command.append("--no-agent")
    with tempfile.TemporaryFile() as log, subprocess.Popen(
            command, stdout=log, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL) as process:
        try:
            if interrupt:
                deadline = time.monotonic() + 45
                while process.poll() is None and time.monotonic() < deadline:
                    if any(row["state"] == "drained" for row in events(timeline)[before:]):
                        process.send_signal(signal.SIGINT)
                        break
                    try:
                        process.wait(timeout=min(.1, max(0, deadline - time.monotonic())))
                    except subprocess.TimeoutExpired:
                        pass
                else:
                    raise RuntimeError("startup did not drain before interrupt deadline")
            status = process.wait(timeout=100)
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=25)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
        log.seek(0)
        output = log.read().decode(errors="replace")
    require(status == 0, f"{name} stopped with exit code {status}. Check the live view before any further motion.")
    rows = events(timeline)[before:]
    expected = [(cue, state) for cue in ("initiate", "terminate") for state in ("requested", "queued", "drained")]
    require([(r["ring_event"], r["state"]) for r in rows] == expected, f"{name} unexpected announcements")
    packets = [rows[i+2]["rtc_audio_out"] - rows[i]["rtc_audio_out"] for i in (0, 3)]
    # Six silent 20 ms frames after each cue drain the encoder and receiver.
    require(packets == [32, 25], f"{name} default cues wrote {packets} RTC packets")
    require(re.search(r"[1-9]\d* device frames, [1-9]\d* incoming audio samples", output), f"{name} missing video or microphone")
    if agent:
        require(re.search(r"[1-9]\d* audio packets sent", output), f"{name} no microphone audio sent to Skydive")
        require("was dropped" not in output, f"{name} history refused")
    return output


def board(store):
    return json.loads((store / "notes" / "memories" / "board.json").read_text())


def check_agent(args, store):
    run(args, store, "notes", "--seconds", "36", "--thinking", "high", "--instructions",
        "Wait for live video. Save image once, insert it in Notes, drag it to the right half and type PAN VERIFIED "
        "on the left. Leave Notes open. Do not move the camera or operate other controls.", agent=True)
    initial = board(store)
    require(len(initial["pictures"]) == len(initial["pins"]) == 1, "expected one saved and pinned photo")
    require(initial["pins"][0][1][0] > 360, "pin was not dragged right")
    require(initial["text"].strip().upper() == "PAN VERIFIED", "initial caption missing")
    photo = store / "notes" / "memories" / initial["pictures"][0]
    original = photo.read_bytes()
    run(args, store, "notes", "--seconds", "22", "--thinking", "high", "--instructions",
        "Open Notes immediately. If the photo is on the right append the first word of the existing text followed by OK. "
        "Otherwise append MISSING. Do not change anything else or move the camera.", agent=True)
    final = board(store)
    require(initial["pins"] == final["pins"] and initial["pictures"] == final["pictures"] and photo.read_bytes() == original,
            "image or placement changed on restart")
    require("".join(final["text"].upper().split()) == "PANVERIFIEDPANOK", "agent did not confirm the prior note")
    print("PASS  model microphone, saved image, drag, immediate tab change and restart")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--endpoint-id", required=True)
    parser.add_argument("--binary", default="wifedive")
    parser.add_argument("--motion", action="store_true", help="allow one timed pan and its automatic return")
    parser.add_argument("--agent", action="store_true", help="send live audio and video to Skydive for two runs")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="wifedive-ring-live-") as temp:
        store = Path(temp)
        run(args, store, "idle")
        print("PASS  headless startup, live camera and default cues", flush=True)
        run(args, store, "idle", "--seconds", "60", interrupt=True)
        print("PASS  resumed session and SIGINT farewell", flush=True)
        if args.motion:
            output = run(args, store, "pan", "--snapshot", "--record", "--return-home",
                         "--define-macro", "peek=R0.2|pop|80|50", "--macro", "peek")
            require("Ring home reached" in output and "Ring step RIGHT" in output and "Ring step LEFT" in output,
                    "expected a timed pan and its estimated return")
            media = store / "pan" / "memories"
            record = json.loads((media / "board.json").read_text())
            clip = media / record["clips"][0]
            require((media / record["pictures"][0]).is_file() and (clip / "audio.s16le").stat().st_size > 0,
                    "missing snapshot or recording")
            require("end_ms" in (clip / "timeline.jsonl").read_text(), "recording did not finalize")
            print("PASS  timed pan with audio, Home receipts, snapshot and finalized recording", flush=True)
        if args.agent:
            check_agent(args, store)


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, OSError, subprocess.TimeoutExpired) as error:
        print(f"FAIL  {error}", file=sys.stderr)
        sys.exit(1)
