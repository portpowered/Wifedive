"""Export a stopped Wifedive clip to a local MP4. Requires ffmpeg on PATH."""

import argparse
import json
from pathlib import Path
import shutil
import subprocess
import tempfile


def export(clip: Path, output: Path) -> None:
    encoder = shutil.which("ffmpeg")
    if not encoder:
        raise ValueError("install ffmpeg to export clips")
    if output.suffix.lower() != ".mp4":
        raise ValueError("use an .mp4 output path")
    clip = clip.resolve(strict=True)
    frames = []
    audio_start = None
    end = None
    with (clip / "timeline.jsonl").open() as timeline:
        for line in timeline:
            row = json.loads(line)
            if "image" in row:
                name = f"{len(frames):08}.png"
                if row["image"] != name or (clip / name).is_symlink():
                    raise ValueError("invalid frame sequence")
                frames.append((int(row["ms"]), name))
            if "samples" in row and audio_start is None:
                audio_start = int(row["ms"])
            if "end_ms" in row:
                end = int(row["end_ms"])
    if end is None or not frames:
        raise ValueError("stop recording a clip with at least one picture before exporting")
    # ffconcat resolves relative paths beside the manifest. Use only generated
    # frame names, and repeat the final frame to honor its duration.
    with tempfile.NamedTemporaryFile(mode="w", dir=clip, suffix=".ffconcat") as manifest:
        manifest.write("ffconcat version 1.0\n")
        for i, (ms, name) in enumerate(frames):
            next_ms = frames[i + 1][0] if i + 1 < len(frames) else end
            duration = max(1, next_ms - (ms if i else 0))
            manifest.write(f"file {name}\nduration {duration / 1000:.3f}\n")
        manifest.write(f"file {frames[-1][1]}\n")
        manifest.flush()
        args = [encoder, "-nostdin", "-n", "-loglevel", "error", "-safe", "1",
                "-f", "concat", "-i", manifest.name]
        if audio_start is not None:
            audio = clip / "audio.s16le"
            if audio.is_symlink():
                raise ValueError("invalid audio file")
            if not 0 <= audio_start <= end:
                raise ValueError("audio start outside recording")
            args += ["-f", "s16le", "-ar", "48000", "-ac", "1", "-i", str(audio),
                     "-af", f"adelay={audio_start}", "-c:a", "aac"]
        args += ["-c:v", "libx264", "-pix_fmt", "yuv420p", "-fps_mode", "vfr",
                 "-movflags", "+faststart", str(output.absolute())]
        subprocess.run(args, check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("clip", type=Path, help="clip directory printed by wifedive sessions show")
    parser.add_argument("output", type=Path)
    options = parser.parse_args()
    try:
        export(options.clip, options.output)
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        parser.error(str(error))
