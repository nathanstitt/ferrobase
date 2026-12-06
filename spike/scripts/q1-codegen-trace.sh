#!/bin/sh
# q1-codegen-trace.sh <ios|android> — builds the native bundle with a trace line in React Native's run-time
# codegenNativeComponent, runs the Maestro flows, and prints each component that took the run-time path
# (view config read from native), and each component that failed to render.
# Default: NO view-config codegen (as the first spike). Exit 0 only when every flow passes, at least one
# component took the run-time path, and no view-config error is in the log.
# CODEGEN=1: spike-build runs swc_react_native_codegen on each spec. Exit 0 only when every flow passes,
# NO component took the run-time path, and no view-config error is in the log.
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
P="$1"
OUT=/tmp/s2-trace-$P
rm -rf "$OUT" && mkdir -p "$OUT"
"$ROOT/scripts/no-node.sh" "$ROOT/target/release/spike-build" uniwind-probe --app "$ROOT/fixture" --platform "$P" --out "$OUT/uniwind.out"
"$ROOT/scripts/no-node.sh" /usr/bin/env SPIKE_CODEGEN_TRACE=1 ${CODEGEN:+SPIKE_CODEGEN=1} "$ROOT/target/release/spike-build" native --platform "$P" --app "$ROOT/fixture" \
    --out "$OUT/bundle.js" --css-module "$ROOT/fixture/global.css=$OUT/uniwind.out" 2>&1 | tail -1
grep -q "spike-codegen-fallback" "$OUT/bundle.js" || { echo "FAIL: trace not in bundle"; exit 1; }
START="$(date '+%Y-%m-%d %H:%M:%S')"
if [ "$P" = ios ]; then
    U=0093DC8B-A6DC-4CCF-90E3-DB6FDB777FEB
    "$ROOT/scripts/ios-try.sh" "$OUT/bundle.js" >/dev/null
    DEVICE=$U
    FLOWS="smoke location-ios styled native-views"
else
    "$ROOT/scripts/android-try.sh" "$OUT/bundle.js" >/dev/null
    adb -s emulator-5554 logcat -c
    DEVICE=emulator-5554
    FLOWS="smoke location-android styled native-views"
fi
STATUS=0
for FLOW in $FLOWS; do
    (cd /tmp && maestro --device "$DEVICE" test -e APP_ID=org.ferrobase.spike.fixture "$ROOT/e2e/maestro/$FLOW.yaml") > "$OUT/maestro-$FLOW.log" 2>&1 || STATUS=1
    echo "flow $FLOW: $(grep -c COMPLETED "$OUT/maestro-$FLOW.log") steps completed, $(grep -c FAILED "$OUT/maestro-$FLOW.log") failed"
done
if [ "$P" = ios ]; then
    xcrun simctl spawn $U log show --start "$START" --predicate 'process == "Fixture"' > "$OUT/device.log" 2>/dev/null
else
    adb -s emulator-5554 logcat -d > "$OUT/device.log"
fi
echo "--- components built at run time from the native view config (count of log lines):"
grep -o "spike-codegen-fallback\] [A-Za-z0-9_]*" "$OUT/device.log" | sort | uniq -c
echo "--- view-config errors:"
grep -E "spike-native-views|is not available in the new React Native architecture" "$OUT/device.log" | sed "s/.*javascript\] //" | cut -c1-200 | sort | uniq -c || true
if [ -n "$CODEGEN" ]; then
    if grep -q "spike-codegen-fallback\] " "$OUT/device.log"; then echo "FAIL: a component took the run-time path"; STATUS=1; fi
else
    grep -q "spike-codegen-fallback\] " "$OUT/device.log" || { echo "FAIL: no trace line in the device log"; exit 1; }
fi
if grep -qE "View config (not found|getter)|both static and native view config are missing|Failed to find native component" "$OUT/device.log"; then STATUS=1; fi
echo "$P: exit $STATUS"
exit $STATUS
