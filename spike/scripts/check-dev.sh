#!/bin/sh
# Starts `spike-build dev` (no Node) on the fixture and runs the Playwright dev-mode test.
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
cargo build --release -p spike-build 2>&1 | tail -1
rm -rf /tmp/spike-dev
scripts/no-node.sh "$ROOT/target/release/spike-build" dev --app "$ROOT/fixture" --port 4175 > /tmp/spike-dev.log 2>&1 &
PID=$!
trap 'kill $PID 2>/dev/null' EXIT
for i in 1 2 3 4 5 6 7 8 9 10; do curl -s -o /dev/null http://localhost:4175/__version && break; sleep 1; done
cd fixture && DEV_URL=http://localhost:4175 pnpm exec playwright test -c e2e/playwright.dev.config.ts
