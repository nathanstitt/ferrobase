#!/bin/sh
# check-native.sh <ios|android> [spike-build native flags] — builds the native bundle with spike-build (no Node),
# puts it in One's release binary, and runs the Maestro flows.
# With HBC=<bytecode version> in env, the bundle is compiled to Hermes bytecode first by the embedded compiler.
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PLATFORM="$1"; shift
cd "$ROOT"
cargo build --release -p spike-build 2>&1 | tail -1
rm -rf /tmp/spike-native-$PLATFORM
# The native stylesheet module (Tailwind + uniwind). Default: spike-build makes it in QuickJS, with no Node.
# STYLES=oracle uses uniwind's own compiler in Node, for comparison.
mkdir -p /tmp/uniwind
if [ "$STYLES" = oracle ]; then
    (cd fixture && node e2e/uniwind-oracle.mjs "$PLATFORM" /tmp/uniwind/$PLATFORM.out)
else
    scripts/no-node.sh "$ROOT/target/release/spike-build" uniwind-probe --app "$ROOT/fixture" --platform "$PLATFORM" --out /tmp/uniwind/$PLATFORM.out
fi
set -- "$@" --css-module "$ROOT/fixture/global.css=/tmp/uniwind/$PLATFORM.out"
scripts/no-node.sh "$ROOT/target/release/spike-build" native --platform "$PLATFORM" --app "$ROOT/fixture" --out /tmp/spike-native-$PLATFORM/bundle.js "$@" 2>&1 | tail -1
if [ -n "$HBC" ]; then
    mv /tmp/spike-native-$PLATFORM/bundle.js /tmp/spike-native-$PLATFORM/bundle.src.js
    scripts/no-node.sh "$ROOT/target/release/spike-build" hermes --bytecode-version "$HBC" --in /tmp/spike-native-$PLATFORM/bundle.src.js --out /tmp/spike-native-$PLATFORM/bundle.js
    echo "bytecode version in the bundle: $(od -A n -t u4 -j 8 -N 4 /tmp/spike-native-$PLATFORM/bundle.js | tr -d ' ')"
fi
if [ "$PLATFORM" = ios ]; then
    scripts/ios-try.sh /tmp/spike-native-ios/bundle.js
    DEVICE=0093DC8B-A6DC-4CCF-90E3-DB6FDB777FEB
else
    scripts/android-try.sh /tmp/spike-native-android/bundle.js
    DEVICE=emulator-5554
fi
STATUS=0
: > /tmp/spike-maestro-$PLATFORM.log
for FLOW in smoke location-$PLATFORM styled deep-link; do
    (cd /tmp && maestro --device "$DEVICE" test -e APP_ID=org.ferrobase.spike.fixture "$ROOT/e2e/maestro/$FLOW.yaml") >> /tmp/spike-maestro-$PLATFORM.log 2>&1 || STATUS=$?
done
grep -E "COMPLETED|FAILED|Assertion is" /tmp/spike-maestro-$PLATFORM.log
echo "$PLATFORM: $(grep -c COMPLETED /tmp/spike-maestro-$PLATFORM.log) steps passed, maestro exit $STATUS"
exit $STATUS
