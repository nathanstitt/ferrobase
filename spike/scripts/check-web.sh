#!/bin/sh
# Builds the fixture for web with spike-build (no Node), serves it with spike-build, runs the Playwright check.
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
cargo build --release -p spike-build 2>&1 | tail -1
rm -rf /tmp/spike-web
scripts/no-node.sh "$ROOT/target/release/spike-build" web --app "$ROOT/fixture" --out /tmp/spike-web "$@"
target/release/spike-build serve --dir /tmp/spike-web --port 4174 2>/dev/null &
PID=$!
trap 'kill $PID 2>/dev/null' EXIT
sleep 1
cd fixture && BASE_URL=http://localhost:4174 pnpm exec playwright test -c e2e
