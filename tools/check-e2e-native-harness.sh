#!/bin/bash
# The checks of the e2e-native harness that need no device, no simulator, no emulator and no build: each test of
# e2e-native/lib (`*-test.sh`, `*-test.py`), the `--self-test` of each tool of e2e-native/lib that has one, and
# `shellcheck -x` of each shell file of e2e-native. A new test file runs here with no change to this script.
#
# The device runners run on macOS only (run.sh, run-dev.sh, trust-check.sh), so some tests need macOS. They run here
# on macOS only:
#   lib/ios-network-config-test.sh  plutil
#   lib/lock-test.sh, lib/wait-test.sh  lib/wait-pid.py and lib/stream-read.py wait on kqueue
# Not run here:
#   lib/maestro-test.sh          sandbox-exec, and its last check runs the installed Maestro
#   lib/ctrlc-test.py            a helper of lib/lock-test.sh, which runs it
#
# Needs bash, python3, node (lib/second-client-test.sh) and shellcheck. Exit 0 when all pass, 1 when one fails;
# each check runs also after a failure, so one run names each failure.
set -uo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
lib="$root/e2e-native/lib"
failed=""

run() { # run <name> <command>...
    echo "== $1"
    if "${@:2}"; then
        echo "-- ok: $1"
    else
        echo "-- FAIL: $1"
        failed="$failed $1"
    fi
}

# The runners run with macOS's /bin/bash (3.2), so on macOS the tests do too: a bash 4+ construct in a sourced file then
# fails here. Elsewhere the bash of PATH.
if [ "$(uname -s)" = Darwin ]; then test_bash=/bin/bash; else test_bash=bash; fi

for test in "$lib"/*-test.sh; do
    name=$(basename "$test")
    case "$name" in
        maestro-test.sh) continue ;;
        ios-network-config-test.sh | lock-test.sh | wait-test.sh) [ "$(uname -s)" = Darwin ] || continue ;;
    esac
    run "$name" "$test_bash" "$test"
done
for test in "$lib"/*-test.py; do
    name=$(basename "$test")
    [ "$name" != ctrlc-test.py ] || continue
    run "$name" python3 -I "$test"
done
for tool in "$lib"/*.py; do
    case "$tool" in *-test.py) continue ;; esac
    grep -q -- "--self-test" "$tool" || continue
    run "$(basename "$tool") --self-test" python3 -I "$tool" --self-test
done

# find, not git: a copy of the tree with no .git (as on a build machine) is checked too. The fixture, the binaries and
# the run output are no harness files.
shell_files=()
while IFS= read -r file; do
    shell_files+=("${file#./}")
done < <(cd "$root/e2e-native" && find . -name '*.sh' -not -path './fixture/*' -not -path './out/*' -not -path './bin/*' \
    -not -path '*/node_modules/*' | sort)
# The `source=lib/...` directives of the files are relative to the directory e2e-native.
shellcheck_e2e_native() {
    [ "${#shell_files[@]}" -gt 0 ] || { echo "no shell file found in e2e-native" >&2; return 1; }
    (cd "$root/e2e-native" && shellcheck -x "${shell_files[@]}") && (cd "$root" && shellcheck -x tools/check-e2e-native-harness.sh)
}
run "shellcheck -x (${#shell_files[@]} files of e2e-native, and this script)" shellcheck_e2e_native

if [ -n "$failed" ]; then
    echo "error: e2e-native harness checks failed:$failed" >&2
    exit 1
fi
echo "e2e-native harness checks: all ok"
