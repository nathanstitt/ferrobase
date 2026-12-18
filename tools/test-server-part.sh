#!/usr/bin/env bash
# Runs one of the two parts of the tests of the ferrobase crate: the parts `server-1` and `server-2` of the CI job
# `rust`. One part on macOS ran for more than the time limit of the job when the cache of the job was empty, and a
# cancelled job saves no cache, so each later run also started with an empty cache.
#
# A part has the test targets of the crate at every second place of their sorted list. The list comes from
# `cargo metadata`, so a new test target is in exactly one part and no list in this repository must change. Part 1
# also has the unit tests and the doc tests of the crate.
#
# Usage: tools/test-server-part.sh 1|2
set -euo pipefail

part=${1:-}
case "$part" in
    1 | 2) ;;
    *)
        echo "usage: $0 1|2" >&2
        exit 2
        ;;
esac

targets=$(cargo metadata --no-deps --format-version 1 |
    jq -r '.packages[] | select(.name == "ferrobase") | .targets[] | select(.kind == ["test"]) | .name' |
    LC_ALL=C sort)

args=()
index=0
for target in $targets; do
    if [ $((index % 2 + 1)) -eq "$part" ]; then
        args+=(--test "$target")
    fi
    index=$((index + 1))
done
if [ "${#args[@]}" -eq 0 ]; then
    echo "error: part $part of the ferrobase tests has no test target" >&2
    exit 1
fi

if [ "$part" = 1 ]; then
    cargo test -p ferrobase --lib --bins "${args[@]}"
    cargo test -p ferrobase --doc
else
    cargo test -p ferrobase "${args[@]}"
fi
