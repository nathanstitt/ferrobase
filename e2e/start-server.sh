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
# The users alice, bob and carol (an admin). A user id is a ULID: each is the test id of the name (`testId` in
# test-id.ts), the same ids as example/lib/users.ts.
USERS="--dev-user 0616C696365000000000000000 --dev-user 0626F620000000000000000000 --dev-user 06361726F6C000000000000000:admin"
# FERROBASE_E2E_PREBUILT=1: build into a directory first and serve it with --prebuilt (playwright.prebuilt.config.ts).
if [ "${FERROBASE_E2E_PREBUILT:-}" = "1" ]; then
    WEB="$(mktemp -d)/web"
    env -i HOME="$HOME" PATH="$EMPTY" "$ROOT/target/release/ferrobase" build --app "$ROOT/example" --out "$WEB" >/dev/null
    set -- --prebuilt "$WEB"
fi
# Not `exec`: when the server stops, its exit status goes to stderr, which Playwright prints. A server that the kernel
# kills at its start (a damaged binary) writes nothing itself, and "exited early" alone does not tell why.
status=0
env -i HOME="$HOME" PATH="$EMPTY" "$ROOT/target/release/ferrobase" serve --app "$ROOT/example" --data "$DATA" --port "$PORT" --public-url "http://127.0.0.1:$PORT" --insecure-dev-auth $USERS "$@" || status=$?
echo "error: the server exited with status $status ($ROOT/target/release/ferrobase)" >&2
exit "$status"
