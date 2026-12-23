#!/usr/bin/env bash
# Offline smoke test of the skydive-roborock image (ci.yml's docker job, and by hand):
#
#   scripts/skydive-roborock-smoke.sh <image> [max-size-mb]
#
# Fails when the image is over the size target (default 150 MB on disk, as `docker images` shows
# it), or when `--version` or a scripted simulator run, started the way a deployment starts the
# image but with no network, no secrets and no capabilities, does not exit 0 with its output.
set -euo pipefail

image=${1:?usage: skydive-roborock-smoke.sh <image> [max-size-mb]}
max_mb=${2:-150}

# The size `docker images` shows in its SIZE column ("66.3MB": the image on disk, decimal units).
size=$(docker images --format '{{.Size}}' "$image")
mb=$(awk -v s="$size" 'BEGIN { n = s + 0; u = s; sub(/^[0-9.]+/, "", u)
  if (u == "kB") n /= 1000; else if (u == "GB") n *= 1000; else if (u == "B") n /= 1000000
  printf "%d", n + 0.999 }')
echo "image size on disk: ${size} (limit ${max_mb} MB)"
if [ -z "$size" ] || [ "$mb" -gt "$max_mb" ]; then
  echo "FAIL: $image is $size, over ${max_mb} MB (or its size is unknown)" >&2
  exit 1
fi

run=(docker run --rm --network none --read-only --cap-drop ALL --security-opt no-new-privileges)

version=$("${run[@]}" "$image" --version)
echo "$version"
case "$version" in
  "skydive-roborock "[0-9]*) ;;
  *) echo "FAIL: unexpected --version output: $version" >&2; exit 1 ;;
esac

# The scripted simulator run: the built-in demo script, no model, no Port OS, nothing written
# outside /data (a tmpfs here: the container's volume is not needed to prove that).
out=$("${run[@]}" --tmpfs /data:uid=10001,gid=10001,mode=0700 "$image" --robot sim --no-agent --seconds 3 --store /data/sessions 2>&1) || {
  echo "$out"
  echo "FAIL: the simulator run exited non-zero" >&2
  exit 1
}
echo "$out"
echo "$out" | grep -q '^starting the simulated robot' || { echo "FAIL: no start line" >&2; exit 1; }
# "moves: N (N carried out)": every move was carried out, and there was at least one.
echo "$out" | grep -Eq '^moves: ([1-9][0-9]*) \(\1 carried out\)' || { echo "FAIL: not every move was carried out" >&2; exit 1; }

# An attended run idles the container with `idle` and starts the run in it with `docker exec`:
# `docker stop` must end it cleanly (exit 0), well inside its timeout.
cid=$(docker run -d --network none --read-only --cap-drop ALL --security-opt no-new-privileges "$image" idle)
# It watches for the stop once it says it is waiting (before that, a first process ignores SIGTERM).
for _ in $(seq 100); do docker logs "$cid" 2>&1 | grep -q '^idle: waiting' && break; sleep 0.1; done
docker stop -t 20 "$cid" >/dev/null
code=$(docker inspect --format '{{.State.ExitCode}}' "$cid")
docker logs "$cid" 2>&1
docker rm "$cid" >/dev/null
[ "$code" = 0 ] || { echo "FAIL: idle exited $code on docker stop" >&2; exit 1; }
echo "smoke ok"
