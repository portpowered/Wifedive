#!/bin/sh
# Build the same CLI for local installs, CI and the signed release payload.
set -eu
cd "$(dirname "$0")/.."
profile=${1:-release}
case "${2:-}" in
    --workspace) set -- --workspace ;;
    "") set -- -p skydive-cli -p portos-computer-use ;;
    *) echo "usage: $0 [debug|release] [--workspace]" >&2; exit 2 ;;
esac
case "$profile" in
    release) set -- "$@" --release ;;
    debug) ;;
    *) echo "expected debug or release" >&2; exit 2 ;;
esac
cargo build "$@" --locked --features skydive-cli/viewer,skydive-cli/mac-computer
if [ "$(uname -s)" = Darwin ]; then
    swiftc -O -parse-as-library crates/portos-computer-use/MacBackend.swift \
        -o "${CARGO_TARGET_DIR:-target}/$profile/portos-mac-backend"
fi
