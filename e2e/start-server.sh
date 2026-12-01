#!/bin/sh
# Starts the release binary on the example app with no program on PATH, on port 4200.
# PATH names one empty directory: the server needs no external program, so a JS runtime
# anywhere on the machine stays out of reach.
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
EMPTY="$(mktemp -d)"
if [ -n "$(ls -A "$EMPTY")" ]; then
    echo "error: the PATH directory is not empty" >&2
    exit 1
fi
DATA="$(mktemp -d)"
exec env -i HOME="$HOME" PATH="$EMPTY" "$ROOT/target/release/ferrobase" serve --app "$ROOT/example" --data "$DATA" --port 4200 --insecure-dev-auth --dev-user alice --dev-user bob --dev-user carol:admin
