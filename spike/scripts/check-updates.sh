#!/bin/sh
# check-updates.sh <ios|android> — One.Updates with updates made by spike-build:
#   server A (port 4180, the URL in the binary) has build v2; server B (port 4181, typed at run time) has build v3.
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PLATFORM="$1"
cd "$ROOT"
cargo build --release -p spike-build 2>&1 | tail -1
rm -rf /tmp/updates-a /tmp/updates-b
scripts/publish-update.sh "$PLATFORM" v2 /tmp/updates-a
scripts/publish-update.sh "$PLATFORM" v3 /tmp/updates-b
target/release/spike-build serve --dir /tmp/updates-a --port 4180 2>/dev/null & A=$!
target/release/spike-build serve --dir /tmp/updates-b --port 4181 2>/dev/null & B=$!
trap 'kill $A $B 2>/dev/null' EXIT
if [ "$PLATFORM" = ios ]; then
    DEVICE=0093DC8B-A6DC-4CCF-90E3-DB6FDB777FEB
    xcrun simctl install $DEVICE reference/bin/Fixture-release.app
else
    DEVICE=emulator-5554
    adb -s $DEVICE reverse tcp:4180 tcp:4180 >/dev/null
    adb -s $DEVICE reverse tcp:4181 tcp:4181 >/dev/null
    adb -s $DEVICE install -r reference/bin/fixture-release.apk | tail -1
fi
STATUS=0
: > /tmp/spike-updates-$PLATFORM.log
for FLOW in update-a update-b; do
    (cd /tmp && maestro --device "$DEVICE" test -e APP_ID=org.ferrobase.spike.fixture "$ROOT/e2e/maestro/$FLOW.yaml") >> /tmp/spike-updates-$PLATFORM.log 2>&1 || STATUS=$?
done
grep -E "COMPLETED|FAILED|Assertion is" /tmp/spike-updates-$PLATFORM.log
echo "$PLATFORM updates: $(grep -c COMPLETED /tmp/spike-updates-$PLATFORM.log) of 12 steps passed, maestro exit $STATUS"
exit $STATUS
