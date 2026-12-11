# shellcheck shell=bash
# The binary record (sourced by build-binaries.sh and run.sh; bash): what a release binary of the fixture was built
# from, as far as a new bundle cannot change it. build-binaries.sh writes it beside the binary
# (bin/<binary>.record); run.sh computes it from its own build-native output and stops as stale when the two differ.
#
#   fingerprint <runtime version>                 both platforms: the native side
#   ios-link-set <JSON>                           iOS only: the bundle's link set (native.json iosLinkSet, compact,
#                                                 each list sorted), which `ferrobase ota embed` in build-binaries.sh
#                                                 checks against what the Release pod compiled
#   asset <path in the output> <sha256>           Android only, sorted: each file of drawable-*/ and raw/, which are
#                                                 resources of the APK (iOS takes its assets from the run's output)
#
# binary_record <ios|android> <fingerprint> <build-native output directory>
binary_record() {
    local platform="$1" fingerprint="$2" out="$3" set
    echo "fingerprint $fingerprint"
    if [ "$platform" = ios ]; then
        set=$(python3 -I -c '
import json, sys
with open(sys.argv[1], encoding="utf-8") as f:
    native = json.load(f)
if "iosLinkSet" not in native:
    sys.exit(sys.argv[1] + " has no iosLinkSet (not an iOS build)")
links = native["iosLinkSet"]
print(json.dumps({"groups": sorted(set(links["groups"])), "frameworks": sorted(set(links["frameworks"]))}, separators=(",", ":")))
' "$out/native.json") || return 1
        echo "ios-link-set $set"
        return 0
    fi
    (
        cd "$out" || exit 1
        for file in drawable-*/* raw/*; do
            [ -f "$file" ] || continue
            echo "asset $file $(shasum -a 256 "$file" | cut -d' ' -f1)"
        done | LC_ALL=C sort
    )
}
