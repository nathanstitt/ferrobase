#!/bin/bash
# record-test.sh — the checks of the binary record (lib/record.sh). No device: scratch directories.
#
# Usage: bash e2e-native/lib/record-test.sh
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
WORK=$(mktemp -d "${TMPDIR:-/tmp}/ferrobase-record-test.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
PASSED=0
FAILED=0

check() { # check <name> <0 when good>
    if [ "$2" = 0 ]; then
        PASSED=$((PASSED + 1))
        echo "  ok   $1"
    else
        FAILED=$((FAILED + 1))
        echo "  FAIL $1"
    fi
}

# shellcheck source=SCRIPTDIR/record.sh
source "$HERE/record.sh" || { echo "  FAIL lib/record.sh does not load"; exit 1; }

OVERLAY="$WORK/debug"
mkdir -p "$OVERLAY"
echo "<manifest/>" > "$OVERLAY/AndroidManifest.xml"
echo "<network-security-config/>" > "$OVERLAY/network_security_config.xml"
MANIFEST_SHA=$(shasum -a 256 "$OVERLAY/AndroidManifest.xml" | cut -d' ' -f1)
CONFIG_SHA=$(shasum -a 256 "$OVERLAY/network_security_config.xml" | cut -d' ' -f1)

BEFORE=$(binary_record android abc "$OVERLAY" debug)
WANT="fingerprint abc debug
debug-overlay AndroidManifest.xml $MANIFEST_SHA
debug-overlay network_security_config.xml $CONFIG_SHA"
check "the Android debug record has the hash of each file of the debug overlay" "$([ "$BEFORE" = "$WANT" ] && echo 0 || echo 1)"

echo "<network-security-config><base-config/></network-security-config>" > "$OVERLAY/network_security_config.xml"
AFTER=$(binary_record android abc "$OVERLAY" debug)
check "a change of the debug overlay changes the Android debug record" "$([ "$BEFORE" != "$AFTER" ] && echo 0 || echo 1)"

rm "$OVERLAY/AndroidManifest.xml"
check "a debug overlay with a missing file is an error" \
    "$(binary_record android abc "$OVERLAY" debug > /dev/null 2>&1 && echo 1 || echo 0)"
rm -rf "$OVERLAY"
check "a missing debug overlay directory is an error" \
    "$(binary_record android abc "$OVERLAY" debug > /dev/null 2>&1 && echo 1 || echo 0)"

check "the iOS debug record is the fingerprint line only" \
    "$([ "$(binary_record ios abc "$WORK/none" debug)" = "fingerprint abc debug" ] && echo 0 || echo 1)"

OUT="$WORK/out"
mkdir -p "$OUT/drawable-mdpi" "$OUT/raw"
echo "png" > "$OUT/drawable-mdpi/a.png"
ASSET_SHA=$(shasum -a 256 "$OUT/drawable-mdpi/a.png" | cut -d' ' -f1)
check "the Android release record is the fingerprint and the assets" \
    "$([ "$(binary_record android abc "$OUT")" = "fingerprint abc
asset drawable-mdpi/a.png $ASSET_SHA" ] && echo 0 || echo 1)"

if [ "$FAILED" != 0 ]; then
    echo "record-test: $PASSED checks ok, $FAILED failed"
    exit 1
fi
echo "record-test: $PASSED checks ok"
