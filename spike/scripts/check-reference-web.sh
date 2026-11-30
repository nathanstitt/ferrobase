#!/bin/sh
# Builds the fixture for web with One's own toolchain, serves it, and runs the Playwright check.
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT/fixture"
pnpm exec one build > /tmp/spike-one-web-build.log 2>&1
rm -rf "$ROOT/reference/web" && cp -R dist "$ROOT/reference/web"
pnpm exec one serve --port 4173 > /tmp/spike-one-serve.log 2>&1 &
PID=$!
trap 'kill $PID 2>/dev/null' EXIT
for i in 1 2 3 4 5 6 7 8 9 10; do curl -s -o /dev/null http://localhost:4173/ && break; sleep 1; done
BASE_URL=http://localhost:4173 pnpm exec playwright test -c e2e
