#!/bin/sh
# The host proof of the launcher patch of One (design 5c, section 10), on macOS with Xcode.
#
# 1. The patched OneUpdatesLauncher.swift of e2e-native/fixture has the marker line.
# 2. `swiftc -parse` accepts the whole file.
# 3. The block between the two pure markers, compiled with tools/ota-patch-check/main.swift, gives the
#    values of crates/ferrobase-build/tests/fixture-ota/ota-vectors.json.
# 4. The patched OneUpdatesLauncher.kt has the marker line and the two pure markers. The host has no
#    Kotlin compiler for that file: its first proof is the Android device run.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
one="$root/e2e-native/fixture/node_modules/one"
swift_file="$one/ios/Nitro/OneUpdatesLauncher.swift"
kotlin_file="$one/android/src/main/java/com/margelo/nitro/one/OneUpdatesLauncher.kt"
vectors="$root/crates/ferrobase-build/tests/fixture-ota/ota-vectors.json"
marker='// ferrobase-ota-patch 1'
begin='// ferrobase-ota-pure-begin'
end='// ferrobase-ota-pure-end'

fail() {
    echo "error: $*" >&2
    exit 1
}

has_line() {
    # A whole line, with the indent of the file before it.
    grep -Eq "^[[:space:]]*$2[[:space:]]*\$" "$1"
}

count_lines() {
    grep -Ec "^[[:space:]]*$2[[:space:]]*\$" "$1" || true
}

if [ ! -f "$swift_file" ]; then
    fail "$swift_file is absent: run pnpm install --frozen-lockfile in e2e-native/fixture"
fi
has_line "$swift_file" "$marker" || fail "$swift_file has no line \"$marker\""
[ "$(count_lines "$swift_file" "$begin")" = 1 ] || fail "$swift_file must have one line \"$begin\""
[ "$(count_lines "$swift_file" "$end")" = 1 ] || fail "$swift_file must have one line \"$end\""

xcrun swiftc -parse "$swift_file" || fail "swiftc -parse refused $swift_file"
echo "swift: parse ok"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
{
    printf 'import Foundation\nimport CryptoKit\n\n'
    awk -v begin="$begin" -v end="$end" '
        { line = $0; sub(/^[[:space:]]+/, "", line); sub(/[[:space:]]+$/, "", line) }
        line == end { inside = 0 }
        inside { print }
        line == begin { inside = 1 }
    ' "$swift_file"
} > "$work/pure.swift"
grep -q 'enum FerrobaseOta' "$work/pure.swift" || fail "the pure block of $swift_file has no enum FerrobaseOta"
xcrun swiftc -O -o "$work/ota-patch-check" "$work/pure.swift" "$root/tools/ota-patch-check/main.swift" \
    || fail "the pure block of $swift_file does not compile with tools/ota-patch-check/main.swift"
"$work/ota-patch-check" "$vectors"

if [ ! -f "$kotlin_file" ]; then
    fail "$kotlin_file is absent: run pnpm install --frozen-lockfile in e2e-native/fixture"
fi
has_line "$kotlin_file" "$marker" || fail "$kotlin_file has no line \"$marker\""
[ "$(count_lines "$kotlin_file" "$begin")" = 1 ] || fail "$kotlin_file must have one line \"$begin\""
[ "$(count_lines "$kotlin_file" "$end")" = 1 ] || fail "$kotlin_file must have one line \"$end\""
echo "kotlin: markers ok"
echo "kotlin: no host compiler; the first proof is the Android device run"
