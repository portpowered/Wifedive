#!/usr/bin/env python3
"""Compare the arms of the click race's timing test (`wifedive run --race --hold-test`).

    python scripts/race_hold_analysis.py ROWS.json CALL_DIR...

Each CALL_DIR holds one call's `report.json` (from `--report`) and `state.json` (from its saved
session). For every hit it finds the server's command, counts the server steps (reasoning items) up
to the next command, and prints each arm's share of one-step hits. Ranges are 95 %, from resampling
whole calls. Each arm is compared with the first, the one with the shortest hold,
which is no hold only if 0 was among them. ROWS.json gets one row a hit. It reads local files only.
"""

import json
import random
import statistics
import sys
from pathlib import Path

RESAMPLES = 2000
# A command further than this from the pointer's landing is not the hit's own.
MATCH_MS = 150


def median(values):
    values = [v for v in values if v is not None]
    return round(statistics.median(values), 1) if values else None


def one_step_share(rows):
    return 100 * sum(r["steps"] == 1 for r in rows) / len(rows) if rows else float("nan")


def nearest(x, points):
    return min(points, key=lambda p: abs(x - p))


def clock_offset(hits, commands):
    """This computer's clock minus the server's: the shift that lines the hits up best."""

    def misfit(offset):
        gaps = (abs(h["pointer_at"] - offset - nearest(h["pointer_at"] - offset, commands)) for h in hits)
        return statistics.mean(min(g, 200) for g in gaps)

    offset = min((hits[len(hits) // 2]["pointer_at"] - c for c in commands), key=misfit)
    return offset + statistics.median(h["pointer_at"] - offset - nearest(h["pointer_at"] - offset, commands) for h in hits)


def call_rows(folder):
    """The call's hits as rows, and how many had no command of their own or no next command."""
    hits = json.loads((folder / "report.json").read_text())["held"]["hits"]
    items = json.loads((folder / "state.json").read_text())["items"]

    def stamps(kind):
        return sorted(i["created"] * 1000 for i in items if i["kind"] == kind)

    stamped, results, reasoning = stamps("command"), stamps("command_result"), stamps("reasoning")
    # Commands of one batch share a stamp.
    commands = [c for i, c in enumerate(stamped) if i == 0 or c - stamped[i - 1] > 1]
    if not hits or not commands:
        return [], len(hits)
    offset = clock_offset(hits, commands)
    rows, unmatched = [], 0
    for h in hits:
        at = h["pointer_at"] - offset
        start = nearest(at, commands)
        end = next((c for c in commands if c > start), None)
        if end is None or abs(at - start) > MATCH_MS:
            unmatched += 1
            continue
        steps = [r - start for r in reasoning if start + 0.1 < r <= end + 0.01]
        answers = [r - start for r in results if start <= r <= end]
        rows.append(
            {
                "call": str(folder.resolve()),
                "arm": f"{h['held']} {h['hold_ms']:.0f} ms",
                "hold_ms": h["hold_ms"],
                "steps": len(steps),
                "cycle": end - start,
                "first_step": steps[0] if steps else None,
                "sent_after_hit": h["sent_at"] - h["hit_at"] if h["sent_at"] else None,
                "last_result": answers[-1] if answers else None,
            }
        )
    return rows, unmatched


def main(argv):
    if len(argv) < 2:
        sys.exit(__doc__)
    rows, unmatched = [], 0
    for folder in map(Path, argv[1:]):
        more, missed = call_rows(folder)
        rows += more
        unmatched += missed
    Path(argv[0]).write_text(json.dumps(rows))
    calls = sorted({r["call"] for r in rows})
    arms = sorted({r["arm"] for r in rows}, key=lambda a: next((r["hold_ms"], a) for r in rows if r["arm"] == a))
    cells = {(a, c): [r for r in rows if r["arm"] == a and r["call"] == c] for a in arms for c in calls}
    rng = random.Random(1)
    draws = [rng.choices(calls, k=len(calls)) for _ in range(RESAMPLES)]

    def pooled(arm, of=calls):
        return [r for c in of for r in cells[arm, c]]

    def spread(measure):
        values = sorted(measure(d) for d in draws)
        return f"{values[RESAMPLES // 40]:.1f} to {values[-1 - RESAMPLES // 40]:.1f}"

    print(f"{len(rows)} hits in {len(calls)} calls, {unmatched} unmatched")
    for arm in arms:
        mine = pooled(arm)
        ends = {k: median(r["cycle"] for r in mine if r["steps"] == k) for k in (1, 2)}
        print(
            f"{arm}: n {len(mine)}, one-step {one_step_share(mine):.1f} % ({spread(lambda d, a=arm: one_step_share(pooled(a, d)))}),"
            f" between commands {median(r['cycle'] for r in mine)} ms (one step {ends[1]}, two {ends[2]}),"
            f" picture sent {median(r['sent_after_hit'] for r in mine)} ms after the hit"
        )
    for arm in arms[1:]:
        change = one_step_share(pooled(arm)) - one_step_share(pooled(arms[0]))
        across = spread(lambda d, a=arm: one_step_share(pooled(a, d)) - one_step_share(pooled(arms[0], d)))
        print(f"{arm} against {arms[0]}: {change:+.1f} points of one-step hits ({across})")


if __name__ == "__main__":
    main(sys.argv[1:])
