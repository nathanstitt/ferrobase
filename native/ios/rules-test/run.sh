#!/bin/sh
# Compiles the pure rules of each module (ios/<Module>/<Name>Rules.swift) with their tests (<Name>RulesTests.swift in
# this directory) and runs them. A glob finds the rules files, so a new module needs no edit here. A rules file with
# no tests file fails. Each rules file has its own test program, because each program has its own @main. It needs
# only swiftc (the Xcode command line tools), not an Xcode project. It runs all programs; the exit code is 1 when one
# of them fails.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/ferrobase-rules-test.XXXXXX")
chmod 700 "$work"
trap 'rm -rf "$work"' EXIT

status=0
found=false

for rules in "$here"/../*/*Rules.swift; do
    # With no match, the glob stays as it is.
    [ -e "$rules" ] || continue
    found=true
    base=$(basename "$rules" .swift)
    name=$(printf '%s' "${base%Rules}" | tr '[:upper:]' '[:lower:]')
    tests="$here/${base}Tests.swift"
    if [ ! -f "$tests" ]; then
        echo "$name: no tests file $tests" >&2
        status=1
        continue
    fi
    swiftc -O -parse-as-library "$rules" "$tests" -o "$work/$name"
    echo "$name:"
    "$work/$name" || status=1
done

if [ "$found" = false ]; then
    echo "no rules file below $here/.." >&2
    exit 1
fi
exit "$status"
