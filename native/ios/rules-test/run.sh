#!/bin/sh
# Compiles the pure rules of FerrobaseDownload (ios/FerrobaseDownload/DownloadRules.swift) with their tests and runs
# them. It needs only swiftc (the Xcode command line tools), not an Xcode project. The exit code is that of the tests.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/ferrobase-rules-test.XXXXXX")
chmod 700 "$work"
trap 'rm -rf "$work"' EXIT

swiftc -O -parse-as-library \
    "$here/../FerrobaseDownload/DownloadRules.swift" \
    "$here/DownloadRulesTests.swift" \
    -o "$work/t"
"$work/t"
