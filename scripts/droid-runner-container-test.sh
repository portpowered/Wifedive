#!/usr/bin/env bash
# Runs the droid-runner image against mocks with no network at all (ci.yml's droid-container job, and by hand):
#
#   scripts/droid-runner-container-test.sh <runner image> <mock image> [max-size-mb]
#
# The two containers share one network namespace that holds nothing but its loopback address, so the
# runner can reach the mocks and nothing else. One more run has a link-local address there too, all the
# address some hosts give a container: the camera, the model's call and the connection to the relay are
# given it as theirs. That network leads nowhere.
#
# Fails when the image is over the size target, when a whole run (drive, speak, watch, stop, go home,
# save) does not go as it should, when a run told to stop does not save, keep its log and
# leave in ten seconds, or when a key shows up in a log.
set -euo pipefail

runner=${1:?usage: droid-runner-container-test.sh <runner image> <mock image> [max-size-mb]}
mock=${2:?usage: droid-runner-container-test.sh <runner image> <mock image> [max-size-mb]}
max_mb=${3:-200}

name=droid-test-$$
tmp=$(mktemp -d)
cleanup() {
  docker rm -f "$name-runner" "$name-mock" >/dev/null 2>&1 || true
  docker volume rm "$name" >/dev/null 2>&1 || true
  docker network rm "$name" >/dev/null 2>&1 || true
  rm -rf "$tmp"
}
trap cleanup EXIT

fail() {
  echo "FAIL: $*" >&2
  echo "--- mock" >&2
  docker logs "$name-mock" 2>&1 | grep -v '^[A-Z_]*=' >&2 || true
  echo "--- runner" >&2
  docker logs "$name-runner" 2>&1 | tail -n 100 >&2 || true
  exit 1
}

# The size `docker images` shows in its SIZE column (decimal units).
size=$(docker images --format '{{.Size}}' "$runner" | head -n 1)
mb=$(awk -v s="$size" 'BEGIN { n = s + 0; u = s; sub(/^[0-9.]+/, "", u)
  if (u == "kB") n /= 1000; else if (u == "GB") n *= 1000; else if (u == "B") n /= 1000000
  printf "%d", n + 0.999 }')
echo "image size on disk: ${size} (limit ${max_mb} MB)"
if [ -z "$size" ] || [ "$mb" -gt "$max_mb" ]; then fail "$runner is $size, over ${max_mb} MB (or its size is unknown)"; fi

box=(--read-only --cap-drop ALL --security-opt no-new-privileges)
docker run --rm --network none "${box[@]}" "$runner" --version

# logged <runner|mock> <pattern>: whether that container's log has it. By way of a file: with pipefail,
# a `grep -q` that stops reading at its first match makes the whole pipe fail.
logged() {
  docker logs "$name-$1" > "$tmp/log" 2>&1 || fail "the log of the $1 cannot be read"
  grep -q -- "$2" "$tmp/log"
}

# until_logged <runner|mock> <pattern> <tenths of a second>
until_logged() {
  for _ in $(seq "$3"); do
    if logged "$1" "$2"; then return 0; fi
    sleep 0.1
  done
  return 1
}

# start [address]: a new agent's folder, the mocks, and the runner with the environment they print. With
# an address, one of the test's own network, the relay is on it and the runner's media is offered from it.
start() {
  local net=(--network none) loopback=--loopback
  if [ $# -gt 0 ]; then
    net=(--network "$name" --ip "$1")
    loopback=--loopback=$1
  fi
  docker rm -f "$name-runner" "$name-mock" >/dev/null 2>&1 || true
  docker volume rm "$name" >/dev/null 2>&1 || true
  docker volume create "$name" >/dev/null
  docker run -d --name "$name-mock" "${net[@]}" "${box[@]}" -v "$name:/agents" "$mock" /agents "$@" >/dev/null
  until_logged mock '^ready$' 100 || fail "the mocks did not get ready"
  grep '^[A-Z_]*=' "$tmp/log" > "$tmp/env" || fail "the mocks printed no environment"
  # One CPU and 1 GiB, as little as a deployment would give it.
  docker run -d --name "$name-runner" --network "container:$name-mock" "${box[@]}" --cpus 1 --memory 1g --tmpfs /tmp \
    --env-file "$tmp/env" -v "$name:/agents" "$runner" serve "$loopback" >/dev/null
}

no_keys() {
  if logged runner 'FAKE'; then fail "a key is in the runner's log"; fi
}

# whole_run [address]
whole_run() {
  start "$@"
  [ "$(timeout 180 docker wait "$name-mock")" = 0 ] || fail "the run did not go as it should"
  [ "$(timeout 30 docker wait "$name-runner")" = 0 ] || fail "the runner did not exit with 0"
  logged runner 'USER_STOPPED' || fail "the runner did not say why it ended"
  no_keys
}

echo "a whole run"
whole_run

echo "a whole run from a link-local address"
docker network create --internal --subnet 169.254.8.0/24 "$name" >/dev/null
whole_run 169.254.8.2

echo "a run told to stop"
start
until_logged runner 'the camera is on' 300 || fail "the runner did not open the camera"
docker stop -t 10 "$name-runner" >/dev/null
[ "$(docker inspect --format '{{.State.ExitCode}}' "$name-runner")" = 0 ] || fail "the runner did not leave by itself in 10 s"
logged runner 'RENEW' || fail "the runner did not say it was told to stop"
docker cp -q "$name-mock:/agents/history/SKYDIVE/00000001-000001/state.json" "$tmp/state.json" || fail "nothing was saved"
for what in logs traces; do
  docker cp -q "$name-mock:/agents/$what" "$tmp/$what" || fail "the runner kept no $what"
done
grep -rq '"exit".*RENEW' "$tmp/logs" || fail "the last line of the log is not in the agent's folder"
if grep -rq FAKE "$tmp/logs" "$tmp/traces"; then fail "a key is in the agent's folder"; fi
no_keys

echo "container test ok"
