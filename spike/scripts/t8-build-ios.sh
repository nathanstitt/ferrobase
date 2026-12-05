#!/bin/sh
# t8-build-ios.sh [device|sim|sign-check] — Task 8 of spike 2: the fixture's iOS Release binary for a real iPhone
# (arm64, iphoneos, automatic signing for team YSNF4RS6C2), or for the simulator (the dry run).
# Needs: scripts/t8-native-config.sh applied (it is run here), an Apple account session in Xcode for the signing
# (Xcode > Settings > Accounts). Output: reference/bin/Fixture-phone.app or Fixture-phone-sim.app.
# Keeps fixture/ios/build/dd (derived data) so that a second run (e.g. after the account sign-in) is incremental;
# delete it after the phone session: rm -rf spike/fixture/ios/build/dd (never all of ios/build: see Q4).
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
KIND="${1:-device}"
TEAM="${TEAM:-YSNF4RS6C2}"
RV=$("$ROOT/scripts/t8-native-config.sh" | sed -n 's/^ios //p')
[ -n "$RV" ] || { echo "t8-native-config.sh failed" >&2; exit 1; }
echo "fingerprint (runtimeVersion): $RV"
df -h "$HOME" | tail -1
cd "$ROOT/fixture/ios"
case "$KIND" in
    device)
        xcodebuild -workspace Fixture.xcworkspace -scheme Fixture -configuration Release -destination 'generic/platform=iOS' \
            -derivedDataPath build/dd -allowProvisioningUpdates DEVELOPMENT_TEAM="$TEAM" CODE_SIGN_STYLE=Automatic build \
            > build/t8-device-build.log 2>&1 || { grep -E "error:" build/t8-device-build.log | sort -u; exit 1; }
        SRC=build/dd/Build/Products/Release-iphoneos/Fixture.app; DST="$ROOT/reference/bin/Fixture-phone.app" ;;
    sim)
        xcodebuild -workspace Fixture.xcworkspace -scheme Fixture -configuration Release -sdk iphonesimulator \
            -destination 'generic/platform=iOS Simulator' -derivedDataPath build/dd build \
            > build/t8-sim-build.log 2>&1 || { grep -E "error:" build/t8-sim-build.log | sort -u; exit 1; }
        SRC=build/dd/Build/Products/Release-iphonesimulator/Fixture.app; DST="$ROOT/reference/bin/Fixture-phone-sim.app" ;;
    *) echo "usage: t8-build-ios.sh [device|sim]" >&2; exit 2 ;;
esac
rm -rf "$DST"; cp -R "$SRC" "$DST"
grep -q "\"runtimeVersion\":\"$RV\"" "$DST/one-updates-embedded.json" || { echo "embedded runtimeVersion is not $RV" >&2; exit 1; }
plutil -extract OneUpdatesRuntimeVersion raw "$DST/Info.plist"
plutil -extract OneUpdatesURL raw "$DST/Info.plist"
plutil -extract NSLocalNetworkUsageDescription raw "$DST/Info.plist"
if [ "$KIND" = device ]; then
    codesign --verify --deep --strict "$DST" && echo "codesign: valid"
    codesign -dvv "$DST" 2>&1 | grep -E "^Authority=Apple Development|^TeamIdentifier"
    security cms -D -i "$DST/embedded.mobileprovision" | plutil -extract Name raw -o - -
fi
echo "$DST"
