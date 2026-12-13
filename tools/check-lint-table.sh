#!/bin/sh
# crates/ferrobase-js/Cargo.toml has a copy of `[workspace.lints]` (Cargo cannot inherit the table and change one lint:
# `unsafe_code` is `deny` there, `forbid` in the workspace, for the one function `js_bytes_to_vec`). This check fails
# when the other lints of the copy and of the workspace table differ. It ignores comments, blank lines and
# `unsafe_code`.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)

# The lints of a manifest, one line for each, with the header `[workspace.lints.x]` written as `[lints.x]`. The order of
# the lines does not matter, so the lines are sorted.
tables() {
    awk '
        /^\[/ {
            header = $0
            sub(/^\[workspace\./, "[", header)
            keep = (header ~ /^\[lints\./)
            next
        }
        keep && !/^[[:space:]]*(#|$)/ && !/^unsafe_code[[:space:]]*=/ { print header " " $0 }
    ' "$1" | sort
}

scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
tables "$root/Cargo.toml" > "$scratch/workspace.txt"
tables "$root/crates/ferrobase-js/Cargo.toml" > "$scratch/js.txt"

if ! diff -u "$scratch/workspace.txt" "$scratch/js.txt"; then
    echo "error: the lints of crates/ferrobase-js/Cargo.toml differ from [workspace.lints] in Cargo.toml (only unsafe_code may differ)" >&2
    exit 1
fi
echo "the lint table of ferrobase-js equals the workspace table"
