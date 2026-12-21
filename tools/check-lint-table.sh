#!/bin/sh
# Two crates have a copy of `[workspace.lints]` (Cargo cannot inherit the table and change one lint): `unsafe_code` is
# `deny` there, `forbid` in the workspace, for one owner-approved function each (crates/ferrobase-js: `js_bytes_to_vec`;
# crates/ferrobase-convert: `close_inherited`). This check fails when the other lints of a copy and of the workspace
# table differ. It ignores comments, blank lines and `unsafe_code`.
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

for crate in ferrobase-js ferrobase-convert; do
    tables "$root/crates/$crate/Cargo.toml" > "$scratch/$crate.txt"
    if ! diff -u "$scratch/workspace.txt" "$scratch/$crate.txt"; then
        echo "error: the lints of crates/$crate/Cargo.toml differ from [workspace.lints] in Cargo.toml (only unsafe_code may differ)" >&2
        exit 1
    fi
    echo "the lint table of $crate equals the workspace table"
done
