# The binary record (sourced by build-binaries.sh and run.sh; bash): what a release binary of the fixture was built
# from, as far as a new bundle cannot change it. build-binaries.sh writes it beside the binary
# (bin/<binary>.record); run.sh computes it from its own build-native output and stops as stale when the two differ.
#
#   fingerprint <runtime version>                 both platforms: the native side
#   asset <path in the output> <sha256>           Android only, sorted: each file of drawable-*/ and raw/, which are
#                                                 resources of the APK (iOS takes its assets from the run's output)
#
# A debug binary (no embedded bundle; its assets come from the dev server) has one line:
#   fingerprint <runtime version> debug
#
# binary_record <ios|android> <fingerprint> <build-native output directory> [release|debug]
binary_record() {
    local platform="$1" fingerprint="$2" out="$3" config="${4:-release}"
    if [ "$config" = debug ]; then
        echo "fingerprint $fingerprint debug"
        return 0
    fi
    echo "fingerprint $fingerprint"
    [ "$platform" = android ] || return 0
    (
        cd "$out" || exit 1
        for file in drawable-*/* raw/*; do
            [ -f "$file" ] || continue
            echo "asset $file $(shasum -a 256 "$file" | cut -d' ' -f1)"
        done | LC_ALL=C sort
    )
}
