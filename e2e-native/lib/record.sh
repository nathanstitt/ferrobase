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
        # jq, not Python (review of Task 16, item 6): `unique` sorts by code point, and `-a` writes each character after
        # U+007F as a \u escape (UTF-16), as the old tool did (review 17, item 8).
        set=$(jq -a -c --arg file "$out/native.json" '
            def texts: type == "array" and all(.[]; type == "string");
            if has("iosLinkSet") | not then error($file + " has no iosLinkSet (not an iOS build)")
            elif (.iosLinkSet.groups | texts) and (.iosLinkSet.frameworks | texts) | not
            then error($file + ": iosLinkSet must have the lists groups and frameworks of texts")
            else {groups: (.iosLinkSet.groups | unique), frameworks: (.iosLinkSet.frameworks | unique)} end' "$out/native.json") || return 1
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
