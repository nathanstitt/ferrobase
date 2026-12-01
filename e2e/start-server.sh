#!/bin/sh
# Starts the release binary on the example app with no program on PATH, on port
# $FERROBASE_E2E_PORT (default 4200), so that two checkouts can run their browser tests at the same time.
# PATH names one empty directory: the server needs no external program, so a JS runtime
# anywhere on the machine stays out of reach.
set -e
PORT="${FERROBASE_E2E_PORT:-4200}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
EMPTY="$(mktemp -d)"
if [ -n "$(ls -A "$EMPTY")" ]; then
    echo "error: the PATH directory is not empty" >&2
    exit 1
fi
DATA="$(mktemp -d)"
# FERROBASE_E2E_PREBUILT=1: build into a directory first and serve it with --prebuilt (playwright.prebuilt.config.ts).
if [ "${FERROBASE_E2E_PREBUILT:-}" = "1" ]; then
    WEB="$(mktemp -d)/web"
    env -i HOME="$HOME" PATH="$EMPTY" "$ROOT/target/release/ferrobase" build --app "$ROOT/example" --out "$WEB" >/dev/null
    exec env -i HOME="$HOME" PATH="$EMPTY" "$ROOT/target/release/ferrobase" serve --app "$ROOT/example" --data "$DATA" --port "$PORT" --insecure-dev-auth --dev-user alice --dev-user bob --dev-user carol:admin --prebuilt "$WEB"
fi
exec env -i HOME="$HOME" PATH="$EMPTY" "$ROOT/target/release/ferrobase" serve --app "$ROOT/example" --data "$DATA" --port "$PORT" --insecure-dev-auth --dev-user alice --dev-user bob --dev-user carol:admin
