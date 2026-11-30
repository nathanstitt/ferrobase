#!/bin/sh
# Runs a command with no JS runtime on PATH.
for t in node bun deno npm npx pnpm; do
    if env -i HOME="$HOME" PATH="/usr/bin:/bin" /bin/sh -c "command -v $t" >/dev/null 2>&1; then
        echo "error: $t is on the clean PATH" >&2; exit 1
    fi
done
exec env -i HOME="$HOME" PATH="/usr/bin:/bin" "$@"
