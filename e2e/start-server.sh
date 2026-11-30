#!/bin/sh
# Starts the release binary on the example app with no JS runtime on PATH, on port 4200.
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
for tool in node bun deno npm npx pnpm; do
    if env -i PATH="/usr/bin:/bin" /bin/sh -c "command -v $tool" >/dev/null 2>&1; then
        echo "error: $tool is on the clean PATH" >&2
        exit 1
    fi
done
DATA="$(mktemp -d)"
exec env -i HOME="$HOME" PATH="/usr/bin:/bin" "$ROOT/target/release/ferrobase" serve --app "$ROOT/example" --data "$DATA" --port 4200 --insecure-dev-auth
