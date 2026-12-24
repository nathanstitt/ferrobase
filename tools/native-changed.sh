#!/bin/sh
# Prints true when a change touches the native code (H3 of docs/plans/2026-12-23-native-modules.md), else false. The
# job `native` of .github/workflows/ci.yml runs its native builds on a pull request only when this prints true.
#
# Usage:
#   tools/native-changed.sh <base> <head>   the paths of `git diff --name-only --no-renames <base>...<head>`
#   tools/native-changed.sh < paths         one changed path on each line
#
# The paths that count: native/ (its specs, its sources and the generator scripts), tools/native-module-templates/ (the
# templates of the generator), client/src/files*, e2e-native/fixture/package.json and pnpm-lock.yaml, and the job
# itself (.github/workflows/ci.yml, this script and its test). The diff starts at the merge base, so a change of the
# base after the branch point does not count. --no-renames gives the old path of a move too.
# Exit 0 with true or false; 2 on bad usage; another code, with no output, when git fails.
set -eu

changed() {
    found=false
    while IFS= read -r path; do
        case "$path" in
            native/* | tools/native-module-templates/* | client/src/files* | \
                e2e-native/fixture/package.json | e2e-native/fixture/pnpm-lock.yaml | \
                .github/workflows/ci.yml | tools/native-changed.sh | tools/native-changed-test.sh)
                found=true
                ;;
        esac
    done
    echo "$found"
}

case $# in
    0) changed ;;
    2)
        # The diff goes to a variable first: a git failure then stops the script before it prints.
        paths=$(git diff --name-only --no-renames "$1...$2" --)
        printf '%s\n' "$paths" | changed
        ;;
    *)
        echo "usage: tools/native-changed.sh [<base> <head>] (no arguments: the paths on stdin)" >&2
        exit 2
        ;;
esac
