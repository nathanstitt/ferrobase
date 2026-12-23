#!/bin/sh
# Compiles the pure rules of each module (ios/<Module>/<Name>Rules.swift) with their tests and runs them. Each rules
# file has its own test program, because each program has its own @main. It needs only swiftc (the Xcode command line
# tools), not an Xcode project. It runs all programs; the exit code is 1 when one of them fails.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/ferrobase-rules-test.XXXXXX")
chmod 700 "$work"
trap 'rm -rf "$work"' EXIT

status=0

# run <name> <rules file> <tests file>
run() {
    swiftc -O -parse-as-library "$2" "$3" -o "$work/$1"
    echo "$1:"
    "$work/$1" || status=1
}

run download "$here/../FerrobaseDownload/DownloadRules.swift" "$here/DownloadRulesTests.swift"
run save "$here/../FerrobaseSave/SaveRules.swift" "$here/SaveRulesTests.swift"
exit "$status"
