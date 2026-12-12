# shellcheck shell=bash
# The binary record (sourced by build-binaries.sh, run.sh and run-dev.sh): what a binary of the fixture was built
# from, as far as a new bundle cannot change it. build-binaries.sh writes it beside the binary
# (bin/<binary>.record); run.sh (release) and run-dev.sh (debug) compute it from the sources and stop as stale when
# the two differ.
#
#   fingerprint <runtime version>                 both platforms: the native side
#   asset <path in the output> <sha256>           Android only, sorted: each file of drawable-*/ and raw/, which are
#                                                 resources of the APK (iOS takes its assets from the run's output)
#
# A debug binary (no embedded bundle; its assets come from the dev server) has these lines:
#   fingerprint <runtime version> debug
#   debug-overlay <file> <sha256>                Android only: each file of the debug network overlay
#                                                 (fixture/e2e-network/debug), which is no input of the fingerprint,
#                                                 so that a changed overlay makes the debug binary stale
#
# binary_record <ios|android> <fingerprint> <directory> [release|debug]
#   <directory> is the build-native output for release, and the debug overlay directory for an Android debug binary.
DEBUG_OVERLAY_FILES="AndroidManifest.xml network_security_config.xml"
binary_record() {
    local platform="$1" fingerprint="$2" out="$3" config="${4:-release}" file sha
    if [ "$config" = debug ]; then
        echo "fingerprint $fingerprint debug"
        [ "$platform" = android ] || return 0
        for file in $DEBUG_OVERLAY_FILES; do
            [ -f "$out/$file" ] || { echo "error: the debug overlay has no $out/$file" >&2; return 1; }
            sha=$(shasum -a 256 "$out/$file" | cut -d' ' -f1) || return 1
            echo "debug-overlay $file $sha"
        done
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
