#!/usr/bin/env bash
# The test of tools/dav-conformance/litmus-check.sh on the litmus outputs in tools/dav-conformance/fixtures/.
#
# Usage: tools/dav-conformance/litmus-check-test.sh
#
# Each case gives one fixture to the check and compares its exit code with the expected one (0: pass, 1: fail). The
# script exits with 0 only when each case gives the expected exit code.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
check="$here/litmus-check.sh"
fixtures="$here/fixtures"
errors=0

# expect <expected exit code> <fixture name> <case>
expect() {
    local want=$1 fixture=$2 name=$3 got=0
    "$check" "$fixtures/$fixture" >/dev/null 2>&1 || got=$?
    if [ "$got" -eq "$want" ]; then
        echo "ok: $name"
    else
        echo "FAILED: $name: $fixture gave exit $got, expected $want" >&2
        errors=$((errors + 1))
    fi
}

expect 0 delete-fragment-only.out "only the warning basic/delete_fragment passes"
expect 1 delete-fragment-and-second-warning.out "the warning basic/delete_fragment and a second warning fail"
expect 1 delete-fragment-twice.out "two warnings of basic/delete_fragment fail"
expect 1 other-warning-only.out "one other warning fails"
expect 1 group-failure.out "a group with a failure fails"
expect 0 no-warning.out "no warning and no failure passes"

if [ "$errors" -ne 0 ]; then
    echo "litmus-check-test: $errors case(s) failed" >&2
    exit 1
fi
echo "litmus-check-test: all cases passed"
