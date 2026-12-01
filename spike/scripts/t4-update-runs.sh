#!/bin/sh
# t4-update-runs.sh <ios|android> [runs] — Task 4 of spike 2: the whole update flow N times (default 20), each from a
# clean install. Each run: uninstall the app, install the release binary (as built, its embedded bundle shows
# build:v1), start the update server (the URL in the binary, port 4180) with bundle B (build label v2, made by
# spike-build: no Node), run the Maestro flow update-a.yaml (tap "Update": check, fetch, reload), then stop the
# app and start it cold. A run passes only when ALL of these are seen:
#   - Maestro passes (build:v2 on the screen after the reload);
#   - the app's log has bundle B's start marker "[spike-upd] start label=v2" after the reload AND after the cold start;
#   - the server's request log has the manifest request and B's bundle (launch asset) with status 200.
# Writes per-run evidence to $OUT/run-<n>/ and a summary to $OUT/summary.txt. Exits non-zero when one run fails.
# Must run outside the agent sandbox (simctl, emulator).
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
P="$1"; RUNS="${2:-20}"
OUT="${OUT:-/tmp/spike2-t4-$P}"
PORT=4180
APP=org.ferrobase.spike.fixture
U=0093DC8B-A6DC-4CCF-90E3-DB6FDB777FEB
A=emulator-5554
export JAVA_HOME="${JAVA_HOME:-/Library/Java/JavaVirtualMachines/zulu-17.jdk/Contents/Home}"
rm -rf "$OUT" && mkdir -p "$OUT/srv"

# Bundle B: published once, served for all runs.
if [ -z "$SKIP_PUBLISH" ]; then
    "$ROOT/scripts/publish-update.sh" "$P" v2 "$OUT/srv" > "$OUT/publish.log" 2>&1 || { cat "$OUT/publish.log"; exit 1; }
fi
MANIFEST="$OUT/srv/$P/spike-1/manifest.json"
[ -f "$MANIFEST" ] || { echo "FAIL: no manifest"; exit 1; }
# the launch asset (the bundle) must be downloaded; the other assets may be linked from files the app already has
# (iOS links assets of the app bundle whose hash matches: OneUpdatesLauncher.swift stage()).
LAUNCH=$(python3 -I -c "import json,sys;print(json.load(open(sys.argv[1]))['launchAsset']['hash'])" "$MANIFEST")
: > "$OUT/requests.log"
[ -n "$FAULTS" ] && echo "$FAULTS" > "$OUT/srv/_faults.json"
python3 -I "$ROOT/scripts/update-server.py" --root "$OUT/srv" --port $PORT --log "$OUT/requests.log" 2>"$OUT/server.err" &
SRV=$!
trap 'kill $SRV 2>/dev/null' EXIT
sleep 1

applog() { # applog <since> <file>
    if [ "$P" = ios ]; then
        xcrun simctl spawn $U log show --start "$1" --predicate 'process == "Fixture"' --style compact > "$2" 2>/dev/null
    else
        adb -s $A logcat -d -v time > "$2"
    fi
}

pass=0
for i in $(seq 1 "$RUNS"); do
    R="$OUT/run-$i"; mkdir -p "$R"
    LINES_BEFORE=$(wc -l < "$OUT/requests.log" 2>/dev/null || echo 0)
    START="$(date '+%Y-%m-%d %H:%M:%S')"
    T0=$(date +%s)
    if [ "$P" = ios ]; then
        xcrun simctl terminate $U $APP >/dev/null 2>&1
        xcrun simctl uninstall $U $APP >/dev/null 2>&1
        xcrun simctl install $U "${APP_BIN:-$ROOT/reference/bin/Fixture-release.app}" || { echo "run $i: install failed"; continue; }
        DEVICE=$U
    else
        adb -s $A uninstall $APP >/dev/null 2>&1
        adb -s $A install "${APP_BIN:-$ROOT/reference/bin/fixture-release.apk}" > /dev/null || { echo "run $i: install failed"; continue; }
        adb -s $A reverse tcp:$PORT tcp:$PORT >/dev/null
        adb -s $A logcat -c
        DEVICE=$A
    fi
    (cd "$R" && maestro --device "$DEVICE" test --test-output-dir "$R" -e APP_ID=$APP "$ROOT/e2e/maestro/update-a.yaml") > "$R/maestro.log" 2>&1
    MAESTRO=$?
    sleep 2
    applog "$START" "$R/app-after-reload.log"
    # cold start: stop the app, start it again, give it time to start
    if [ "$P" = ios ]; then
        xcrun simctl terminate $U $APP >/dev/null 2>&1; sleep 1
        COLD="$(date '+%Y-%m-%d %H:%M:%S')"
        xcrun simctl launch $U $APP >/dev/null
    else
        adb -s $A shell am force-stop $APP; sleep 1
        adb -s $A logcat -c
        COLD="$(date '+%Y-%m-%d %H:%M:%S')"
        adb -s $A shell monkey -p $APP -c android.intent.category.LAUNCHER 1 >/dev/null 2>&1
    fi
    sleep 6
    applog "$COLD" "$R/app-cold.log"
    tail -n +"$((LINES_BEFORE + 1))" "$OUT/requests.log" > "$R/requests.log"
    M_OK=$(grep -c " GET /$P/spike-1/manifest.json 200 " "$R/requests.log")
    A_OK=$(grep -c " GET /$P/spike-1/assets/$LAUNCH 200 " "$R/requests.log")
    B_RELOAD=$(grep -c "\[spike-upd\] start label=v2" "$R/app-after-reload.log")
    B_COLD=$(grep -c "\[spike-upd\] start label=v2" "$R/app-cold.log")
    CRASH=$(grep -ciE "Terminating app due to|FATAL EXCEPTION|SIGABRT|Unhandled JS Exception" "$R/app-after-reload.log" "$R/app-cold.log" | awk -F: '{s+=$NF} END {print s}')
    if [ "$MAESTRO" = 0 ] && [ "$M_OK" -ge 1 ] && [ "$A_OK" -ge 1 ] && [ "$B_RELOAD" -ge 1 ] && [ "$B_COLD" -ge 1 ] && [ "$CRASH" = 0 ]; then
        result=pass; pass=$((pass + 1))
    else
        result=FAIL
    fi
    echo "run $i: $result $(( $(date +%s) - T0 )) s maestro=$MAESTRO manifest200=$M_OK bundle200=$A_OK assets200=$(grep -cE " GET /$P/spike-1/assets/" "$R/requests.log") markerB_reload=$B_RELOAD markerB_cold=$B_COLD crash=$CRASH" | tee -a "$OUT/summary.txt"
done
echo "$P: passed $pass/$RUNS" | tee -a "$OUT/summary.txt"
[ "$pass" = "$RUNS" ]
