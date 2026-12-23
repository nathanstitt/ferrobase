#!/bin/bash
# ios-prebuilt-test.sh — the checks of ios_prebuilt_flavor_unknown (lib/ios-prebuilt.sh) on a stand-in Pods tree of
# `.last_build_configuration` files. No Xcode, no pod install, no build.
#
# Usage: bash e2e-native/lib/ios-prebuilt-test.sh
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
WORK=$(mktemp -d "${TMPDIR:-/tmp}/ferrobase-ios-prebuilt-test.XXXXXX")
PASSED=0
FAILED=0
trap 'rm -rf "$WORK"' EXIT

check() { # check <name> <0 when good>
    if [ "$2" = 0 ]; then
        PASSED=$((PASSED + 1))
        echo "  ok   $1"
    else
        FAILED=$((FAILED + 1))
        echo "  FAIL $1"
    fi
}

marker() { # marker <pod dir>: prints the marker text, or `missing`
    if [ -f "$1/.last_build_configuration" ]; then
        cat "$1/.last_build_configuration"
    else
        echo missing
    fi
}

# shellcheck source=lib/ios-prebuilt.sh
source "$HERE/ios-prebuilt.sh"

echo "== a Pods tree with a Release marker, a pod with no marker, and a pod that is not installed"
PODS="$WORK/Pods"
mkdir -p "$PODS/React-Core-prebuilt" "$PODS/hermes-engine"
printf 'Release' > "$PODS/React-Core-prebuilt/.last_build_configuration"
ios_prebuilt_flavor_unknown "$PODS" > "$WORK/out" 2>&1
code=$?
check "exit 0 ($code)" "$([ "$code" = 0 ] && echo 0)"
got=$(marker "$PODS/React-Core-prebuilt")
check "React-Core-prebuilt: the Release marker becomes in-progress ($got)" "$([ "$got" = in-progress ] && echo 0)"
got=$(marker "$PODS/hermes-engine")
check "hermes-engine: no marker becomes in-progress ($got)" "$([ "$got" = in-progress ] && echo 0)"
check "ReactNativeDependencies is not made" "$([ ! -e "$PODS/ReactNativeDependencies" ] && echo 0)"

echo "== a Debug marker also becomes in-progress"
mkdir -p "$PODS/ReactNativeDependencies"
printf 'Debug' > "$PODS/ReactNativeDependencies/.last_build_configuration"
ios_prebuilt_flavor_unknown "$PODS" > "$WORK/out" 2>&1
code=$?
got=$(marker "$PODS/ReactNativeDependencies")
check "ReactNativeDependencies: the Debug marker becomes in-progress ($code, $got)" \
    "$([ "$code" = 0 ] && [ "$got" = in-progress ] && echo 0)"

echo "== no Pods dir"
ios_prebuilt_flavor_unknown "$WORK/none" > "$WORK/out" 2>&1
code=$?
check "exit 0 ($code)" "$([ "$code" = 0 ] && echo 0)"
check "nothing is made" "$([ ! -e "$WORK/none" ] && echo 0)"

echo "== in the shell mode of build-binaries.sh (set -euo pipefail, a bare call), a missing pod or Pods dir is no failure"
rm -rf "$PODS"
mkdir -p "$PODS/React-Core-prebuilt"
(
    set -euo pipefail
    ios_prebuilt_flavor_unknown "$PODS" > /dev/null
    ios_prebuilt_flavor_unknown "$WORK/none" > /dev/null
    echo after
) > "$WORK/out" 2>&1
code=$?
check "the line after the calls runs ($code, $(tr '\n' ';' < "$WORK/out"))" \
    "$([ "$code" = 0 ] && [ "$(cat "$WORK/out")" = after ] && echo 0)"

echo "== build-binaries.sh calls it in the iOS branch before xcodebuild"
BUILD="$HERE/../build-binaries.sh"
call=$(grep -nE '^[[:space:]]+ios_prebuilt_flavor_unknown "[$]FIXTURE/ios/Pods"' "$BUILD" | cut -d: -f1)
build=$(grep -nE '^[[:space:]]+SKIP_BUNDLING=1 xcodebuild ' "$BUILD" | cut -d: -f1)
branch=$(grep -nE '^if \[ "[$]PLATFORM" = ios \]; then$' "$BUILD" | cut -d: -f1 | tail -1)
check "one call, between the last iOS branch ($branch) and xcodebuild ($build) (call: ${call:-none})" \
    "$([ -n "$call" ] && [ -n "$build" ] && [ -n "$branch" ] && [ "$(echo "$call" | wc -l)" -eq 1 ] \
        && [ "$call" -gt "$branch" ] && [ "$call" -lt "$build" ] && echo 0)"

if [ "$FAILED" = 0 ]; then
    echo "ios-prebuilt-test: $PASSED checks ok"
else
    echo "ios-prebuilt-test: $PASSED checks ok, $FAILED failed"
    exit 1
fi
