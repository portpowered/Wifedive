#!/usr/bin/env python3
"""Exercise the installed Ring CLI, in an isolated store. Never connects to a real device.

By default only the local cases run. --agent adds 20 calls to Skydive using synthetic
video. Requires ffmpeg and ffprobe for export checks. No credentials in logs.
"""
import argparse
import json
import re
import subprocess
import sys
import tempfile
import wave
from array import array
from pathlib import Path


def board(root):
    return json.loads((root / "memories/board.json").read_text())


def rows(path):
    return [json.loads(line) for line in path.read_text().splitlines()]


def steps(log):
    return re.findall(r"Ring step (\w+)", log)


def check(condition, message):
    if not condition:
        raise AssertionError(message)


class Suite:
    def __init__(self, binary, store):
        self.binary = binary
        self.store = store
        self.results = {}

    def case(self, title, test):
        check(title not in self.results, title)
        try:
            test()
            result = "PASS"
        except (AssertionError, OSError, ValueError, IndexError, KeyError, subprocess.SubprocessError) as error:
            result = f"FAIL {error}"
        self.results[title] = result
        print(f"{len(self.results):03d} {title}  {result}", flush=True)

    def invoke(self, *args, code=0):
        proc = subprocess.run([self.binary, *args, "--store", self.store], capture_output=True,
                              text=True, timeout=60, stdin=subprocess.DEVNULL)
        log = proc.stdout + proc.stderr
        check(proc.returncode == code, f"exit {proc.returncode} expected {code} {log[-240:]}")
        return log

    def run(self, name, *args, code=0):
        return self.invoke("run", "--application", "ring-camera", "--simulate", "--no-agent",
                           "--session-id", name, *args, code=code)

    def agent(self):
        def verify(key, prompt, test, effort):
            name = "model-" + key
            log = self.invoke("run", "--application", "ring-camera", "--simulate", "--session-id", name,
                              "--instructions", prompt + " Do nothing else. Only operate this simulation.",
                              "--seconds", "14", "--timings", "--thinking", effort)
            root = self.store / name
            b = board(root)
            check(re.search(r"[1-9]\d* agent actions", log), "no agent input")
            check("was dropped" not in log, "history refused")
            check(any(r.get("reasoning_effort") == effort for r in rows(root / "memories/timings.jsonl")), "effort")
            if key == "record":
                transitions = [r["recording"] for r in rows(root / "memories/timings.jsonl") if "recording" in r]
                check(transitions == [True, False], "missing explicit start/stop")
            check(test(b, log), f"unexpected board or steps: {str(b)[:185]} {steps(log)}")
        # Assess observable outcomes, never the model's own claim of success.
        prompts = [
            ("left", "Click the camera Left control exactly once.", lambda b, l: steps(l) == ["LEFT"]),
            ("right-home", "Click Right once. Wait for motion to settle, then click home once.",
             lambda b, l: steps(l) == ["RIGHT", "LEFT"]),
            ("nod", "Click the nod button exactly once.", lambda b, l: steps(l) == ["UP", "DOWN"]),
            ("shake", "Click shake once and let it complete.", lambda b, l: steps(l) == ["LEFT","RIGHT","RIGHT","LEFT"]),
            ("pop", "Click pop exactly once.", lambda b, l: l.count("Ring cue pop") == 1),
            ("chirp", "Click chirp exactly once.", lambda b, l: l.count("Ring cue chirp") == 1),
            ("author", "On Ring type glance=left,pause,right then press Enter to save. Stay on Ring.",
             lambda b, l: b["macros"].get("glance") == "left,pause,right" and not steps(l)),
            ("execute", "On Ring type up,down and press Enter once.", lambda b, l: steps(l) == ["UP","DOWN"]),
            ("photo", "Save one image of the camera using Save image.", lambda b, l: len(b["pictures"]) == 1),
            ("record", "Click Record. Wait two seconds, click Stop rec.", lambda b, l: len(b["clips"]) == 1),
            ("pin", "Save one image. Go to Notes and click Insert image once.", lambda b, l: len(b["pins"]) == 1),
            ("move-pin", "Save one image, insert it in Notes, then drag that image to the right half of the board.",
             lambda b, l: len(b["pins"]) == 1 and b["pins"][0][1][0] > 360),
            ("caption", "Save one photo and write the word SAMPLE in Notes.",
             lambda b, l: len(b["pictures"]) == 1 and b["text"].strip().upper() == "SAMPLE"),
            ("counter", "Open Clicker and click +1 three times.", lambda b, l: b["count"] == 3),
            ("subtract", "Go to Clicker and click minus one twice.", lambda b, l: b["count"] == -2),
            ("return-tab", "Open Notes, write OK. Return to Ring and click Up once.",
             lambda b, l: b["text"].strip().upper() == "OK" and steps(l) == ["UP"]),
            ("count-scene", "Count the colored squares inside the video. Click +1 in Clicker once per square.",
             lambda b, l: b["count"] == 3),
            ("upper-color", "Write just the color of the uppermost square in the camera image on Notes.",
             lambda b, l: b["text"].lower().strip() == "green"),
            ("lower-color", "Write only the color of the lowest square in the camera image on Notes.",
             lambda b, l: b["text"].lower().strip() == "blue"),
            ("tracking", "Watch the video for two seconds. Write only the color of the moving square in Notes.",
             lambda b, l: b["text"].lower().strip() == "red"),
        ]
        for i, (key, prompt, test) in enumerate(prompts):
            effort = ["low", "high", "medium", "xhigh"][i % 4]
            self.case(f"Skydive {effort} / {key}", lambda: verify(key, prompt, test, effort))

    def local(self):
        def motion(name, sequence, home=False):
            args = ["--macro", name]
            if home:
                args.append("--return-home")
            log = self.run("turn", *args)
            actual = "".join(x[0] for x in steps(log))
            check(actual == sequence, f"steps {actual} expected {sequence}")
            if home:
                check("Ring home reached" in log and "tilt=0 left=0" in log, "did not restore")
        for name, expected in [
            ("up","U"), ("down","D"), ("left","L"), ("right","R"),
            ("nod","UD"), ("shake","LRRL"), ("tilt","UR"), ("scan","LRRL"),
            ("look-up","U"), ("look-down","D"), ("left,up,right,down","LURD"),
            ("up,up,down,down","UUDD"),
        ]:
            self.case("Gesture / " + name, lambda: motion(name, expected))
        for name, expected in [
            ("up","UD"), ("down","DU"), ("left","LR"), ("right","RL"), ("tilt","URDL"),
            ("left,left,down","LLDURR"), ("right,right,up","RRUDLL"),
            ("left,right,up","LRUD"), ("down,home,right","DURL"),
            ("left,left,left,left,left,left","LLLLLLRRRRR"),
        ]:
            self.case("Restore / " + name, lambda: motion(name, expected, True))

        def sounds(macro, names, turns):
            log = self.run("sound", "--macro", macro)
            check(re.findall(r"Ring cue (\w+)", log) == names.split(), "cue order")
            check("".join(x[0] for x in steps(log)) == turns, "movement order")
            for name in names.split():
                with wave.open(str(self.store / "sound/memories" / (name + ".wav"))) as wav:
                    check((wav.getframerate(), wav.getsampwidth(), wav.getnchannels()) == (48000, 2, 1), "format")
                    pcm = array("h", wav.readframes(wav.getnframes()))
                    check(12000 < len(pcm) < 30000 and 2000 < max(map(abs, pcm)) < 15000, "duration/peak")
                    check(abs(pcm[0]) < 50 and abs(pcm[-1]) < 50, "abrupt cut")
        for name, cues, turns in [
            ("pop","pop",""), ("chirp","chirp",""), ("hello","chirp","UD"), ("ok","pop","UD"),
            ("pop,chirp","pop chirp",""), ("chirp,pause,pop","chirp pop",""),
            ("left,pop,home","pop","LR"), ("nod,chirp","chirp","UD"),
        ]:
            self.case("Audio / " + name, lambda: sounds(name, cues, turns))

        def custom(key, body, expected):
            name = "book-" + key
            log = self.run(name, "--define-macro", key+"="+body)
            check(not steps(log) and "Ring cue" not in log, "ran while saving")
            log = self.run(name, "--macro", key)
            check("".join(x[0] for x in steps(log)) == expected, "restored macro")
            check(board(self.store / name)["macros"][key] == body, "lost definition")
        for name, body, expected in [
            ("peek","left,pause,right","LR"), ("salute","up,pop,down","UD"),
            ("corner","right,down,home","RDUL"), ("agree","nod,nod","UDUD"),
            ("no","shake,chirp","LRRL"), ("custom-1","LEFT,RIGHT","LR"),
        ]:
            self.case("Save and replay / " + name, lambda: custom(name, body, expected))

        def edit():
            self.run("edit","--define-macro","a=left","--define-macro","b=down")
            log = self.run("edit","--define-macro","a=right","--macro","a")
            check(steps(log) == ["RIGHT"] and board(self.store / "edit")["macros"]["b"] == "down","edit")
        self.case("Edit one macro without replacing another", edit)

        def follow(color, seconds, first):
            log = self.run("track-"+color, "--follow", color, "--seconds", seconds, "--return-home", "--record")
            turns = steps(log)
            check(turns and turns[0] == first, f"target acquisition {turns}")
            check("tilt=0 left=0" in log and "Ring home reached" in log, "tracking restore")
            if color == "red":
                check("LEFT" in turns[1:-1] and "RIGHT" in turns[1:-1], "target reversal")
        for color, seconds, first in [("red","6","RIGHT"), ("green","2","UP"), ("blue","2","DOWN")]:
            self.case("Track and restore / " + color, lambda: follow(color, seconds, first))

        def media(name, args, test):
            log = self.run(name, *args)
            root = self.store / name
            m = root / "memories"
            b = board(root)
            check("device frames" in log and "0 agent actions" in log, "device")
            test(m, b, log)

        def picture(m, b, log):
            check(len(b["pictures"]) == 1, "snapshot count")
            raw = (m / b["pictures"][0]).read_bytes()
            check(raw[:8] == b"\x89PNG\r\n\x1a\n" and raw[16:24] == bytes.fromhex("000003c000000280"), "PNG")
        self.case("Capture an initial 960x640 PNG", lambda: media("single", ["--snapshot"], picture))

        def clip(m, b, log):
            check(len(b["clips"]) == 1, "clip count")
            path = m / b["clips"][0]
            events = rows(path / "timeline.jsonl")
            check("end_ms" in events[-1] and events[0]["image"] == "00000000.png", "clip stop")
            times = [e["ms"] for e in events[:-1]]
            check(times == sorted(times) and events[-1]["end_ms"] >= times[-1], "clock")
            check((path / "audio.s16le").stat().st_size == 0, "unexpected audio from Mac")
            return path
        self.case("Finalize single frame recording", lambda: media("still", ["--record"], clip))

        def moving(m, b, log):
            path = clip(m, b, log)
            check(len({p.read_bytes() for p in path.glob("*.png")}) >= 3, "frozen recording")
        self.case("Record changing scene during scan", lambda: media("motion", ["--record","--macro","scan"], moving))

        def together(m, b, log):
            picture(m, b, log)
            path = clip(m, b, log)
            check((m / b["pictures"][0]).read_bytes() == (path / "00000000.png").read_bytes(), "inconsistent first frame")
        self.case("Simultaneous recording and snapshot", lambda: media("both", ["--snapshot","--record"], together))

        def measure(m, b, log):
            events = rows(m / "timings.jsonl")
            check("run_start" in events[0] and any(e.get("client_render_us",0)>0 for e in events), "render timing")
            check(all("elapsed_ms" in e for e in events), "missing clock")
        self.case("Collect local render timings", lambda: media("metrics", ["--timings"], measure))
        self.case("No timing file by default", lambda: media("minimal", [], lambda m,b,l: check(not (m / "timings.jsonl").exists(), "opt in")))

        def repeat(flag, field):
            name = "repeat-" + field
            self.run(name, flag)
            m = self.store / name / "memories"
            old = board(m.parent)[field]
            self.run(name, flag)
            new = board(m.parent)[field]
            check(len(new) == 2 and old == new[:1] and new[0] != new[1] and all((m / p).exists() for p in new), "overwrite")
        self.case("Append photos on resume", lambda: repeat("--snapshot", "pictures"))
        self.case("Keep both clips across restarts", lambda: repeat("--record", "clips"))

        def export(name):
            root = self.store / name
            src = root / "memories" / board(root)["clips"][0]
            output = root / "clip.mp4"
            subprocess.run([sys.executable, Path(__file__).with_name("export_wifedive_clip.py"), src, output], check=True, timeout=30)
            data = subprocess.check_output(["ffprobe","-v","error","-show_streams","-of","json",output], timeout=10)
            streams = json.loads(data)["streams"]
            check(len(streams) == 1 and streams[0]["codec_name"] == "h264", "silent MP4")
        self.case("Export a one-frame clip", lambda: export("still"))
        self.case("Export a variable-rate motion clip", lambda: export("motion"))

        def resume(tab):
            name = "share-" + tab
            self.run(name, "--snapshot", "--define-macro", "peek=left,right")
            root = self.store / name
            before = board(root)
            self.invoke("run", "--application", tab, "--session-id", name, "--no-agent")
            check(before == board(root) and len(rows(root / "runs.jsonl")) == 2, "shared memories")
        for tab in ["notes","clicker","piano"]:
            self.case("Open saved camera session in " + tab, lambda: resume(tab))

        self.case("List camera sessions", lambda: check("single" in self.invoke("sessions"), "list"))
        self.case("Show clip path from run history", lambda: check("clip-" in self.invoke("sessions","show","motion"), "show"))
        self.case("Reject session name collision", lambda: self.run("single", "--new", code=2))
        self.case("Fresh conversation preserves photo", lambda: media("single", ["--fresh"], picture))
        self.case("Ring alias", lambda: self.invoke("run","--application","ring","--session","alias","--simulate","--no-agent"))

        def remove():
            self.run("remove","--snapshot")
            self.invoke("sessions","rm","remove","--yes")
            check(not (self.store / "remove").exists() and (self.store / "single").is_dir(), "remove isolation")
        self.case("Remove only an isolated test session", remove)
        self.case("Create explicitly named session", lambda: self.run("explicit","--new"))

        for title, extra in [
            ("Empty step",["--macro","up,,down"]), ("Unknown command",["--macro","spin"]),
            ("Missing assignment",["--define-macro","peek"]), ("Reserved preset",["--define-macro","shake=up"]),
            ("Reserved stop",["--define-macro","stop=right"]), ("Traversal",["--define-macro","../x=down"]),
            ("Blank name",["--define-macro","=down"]), ("Oversize name",["--define-macro","x"*21+"=left"]),
            ("Nested user macro",["--define-macro","a=up","--define-macro","b=a"]),
            ("Recursive definition",["--define-macro","a=a"]), ("Empty body",["--define-macro","a="]),
            ("Expansion limit",["--macro","shake,shake,shake,shake,pop"]),
            ("Invalid tracking color",["--follow","pink","--seconds","1"]),
            ("Unbounded tracking",["--follow","red"]), ("Tracking plus scripted motion",["--follow","red","--macro","up"]),
            ("Unexpected physical endpoint",["--endpoint-id","fixture"]), ("No agent effort",["--thinking","low"]),
            ("Unsupported effort",["--reasoning-effort","extreme"]),
        ]:
            self.case("Reject / " + title, lambda: self.run("invalid", *extra, code=2))
        self.case("Reject / absent session", lambda: self.invoke("run","--application","ring","--simulate","--no-agent",code=2))
        self.case("Reject / Ring motion on another tab", lambda: self.invoke("run","--application","notes","--session-id","reject","--no-agent","--macro","nod",code=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="wifedive")
    parser.add_argument("--agent", action="store_true", help="also run 20 live Skydive calls on simulated camera frames")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="ring-cli-") as workspace:
        suite = Suite(args.binary, Path(workspace))
        suite.local()
        if args.agent:
            suite.agent()
        failed = [key for key,value in suite.results.items() if value != "PASS"]
        print(f"{len(suite.results) - len(failed)}/{len(suite.results)} passed")
        sys.exit(bool(failed))
