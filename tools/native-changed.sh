#!/bin/sh
# Prints true when a change touches the native code (H3 of docs/plans/2026-12-23-native-modules.md), else false. The
# workflow .github/workflows/native.yml runs its native builds on a pull request only when this prints true.
#
# Usage:
#   tools/native-changed.sh <base> <head>   the paths of `git diff --name-only --no-renames <base>...<head>`
#   tools/native-changed.sh < paths         one changed path on each line
#
# The paths that count: native/ (its specs, its sources and the generator scripts), tools/native-module-templates/ (the
# templates of the generator), client/src/files*, the files of the fixture that change its native build (package.json,
# pnpm-lock.yaml, pnpm-workspace.yaml, patches/, react-native.config.cjs, vite.config.ts, ios/, e2e-network/),
# e2e-native/build-binaries.sh and the lib files that change the binary that it builds (android-network-config.py,
# ios-network-config.sh, ios-prebuilt.sh; not its lock and record helpers), and the job itself
# (.github/workflows/native.yml, this script and its test). The diff starts at the merge base, so a change of the base
# after the branch point does not count. --no-renames gives the old path of a move too. core.quotePath=false: git
# writes a path that is not ASCII as it is, not in quotes with escapes. A path with a newline is not supported.
# Exit 0 with true or false; 2 on bad usage; another code, with no output, when git fails.
set -eu

changed() {
    found=false
    while IFS= read -r path; do
        case "$path" in
            native/* | tools/native-module-templates/* | client/src/files* | \
                e2e-native/fixture/package.json | e2e-native/fixture/pnpm-lock.yaml | \
                e2e-native/fixture/pnpm-workspace.yaml | e2e-native/fixture/patches/* | \
                e2e-native/fixture/react-native.config.cjs | e2e-native/fixture/vite.config.ts | \
                e2e-native/fixture/ios/* | e2e-native/fixture/e2e-network/* | e2e-native/build-binaries.sh | \
                e2e-native/lib/android-network-config.py | e2e-native/lib/ios-network-config.sh | \
                e2e-native/lib/ios-prebuilt.sh | \
                .github/workflows/native.yml | tools/native-changed.sh | tools/native-changed-test.sh)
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
        paths=$(git -c core.quotePath=false diff --name-only --no-renames "$1...$2" --)
        printf '%s\n' "$paths" | changed
        ;;
    *)
        echo "usage: tools/native-changed.sh [<base> <head>] (no arguments: the paths on stdin)" >&2
        exit 2
        ;;
esac
