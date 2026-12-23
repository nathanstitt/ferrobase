#!/usr/bin/env bash
# Checks the downloaded "$FILE" against "$FILE.sha256" (written by `shasum -a 256` in the upload job) and, for a zstd
# file, tests the whole stream. Prints both digests on a mismatch.
set -euo pipefail

if [ ! -f "$FILE" ] || [ ! -f "$FILE.sha256" ]; then
    echo "error: $FILE or $FILE.sha256 is missing after the download" >&2
    ls -l >&2
    exit 1
fi
expected=$(awk '{print $1; exit}' "$FILE.sha256")
actual=$(shasum -a 256 "$FILE" | awk '{print $1}')
if [ "$expected" != "$actual" ]; then
    echo "error: $FILE: SHA-256 $actual, the upload job wrote $expected ($(wc -c < "$FILE") bytes downloaded)" >&2
    exit 1
fi
case "$FILE" in
    *.zst) zstd -t -q "$FILE" ;;
esac
echo "$FILE: SHA-256 $actual, as uploaded"
