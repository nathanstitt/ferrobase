#!/bin/sh
# t4-faults.sh <ios|android> <case>... — Task 4 of spike 2: try to make an update fail on purpose, and record what the
# app does then. Each case starts from a clean install of the release binary whose embedded bundle is replaced by a
# spike-build bundle with build label v1 (so the old bundle also writes a start marker). The update server serves
# bundle B (label v2) with the fault of the case. After the update attempt the app is stopped and started cold.
# Prints one result line for each case:
#   end=<last update log line>  cold=<label of the bundle that runs after a cold start>  crash=<count>
# A case passes when the app never crashes and the cold start runs v1 (update failed) or v2 (update complete),
# never anything else, and v2 only when the server log shows B's bundle with status 200 and full length.
# After a failed case (cold start runs v1) the script tries again with a good server and expects v2.
# Cases: nowait ok slow manifest-delay-35 ctype corrupt cut kill swap-delete server-late
# Must run outside the agent sandbox.
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
P="$1"; shift
OUT="${OUT:-/tmp/spike2-t4f-$P}"
PORT=4180
APP=org.ferrobase.spike.fixture
U=0093DC8B-A6DC-4CCF-90E3-DB6FDB777FEB
A=emulator-5554
export JAVA_HOME="${JAVA_HOME:-/Library/Java/JavaVirtualMachines/zulu-17.jdk/Contents/Home}"
BT="$ANDROID_HOME/build-tools/$(ls "$ANDROID_HOME/build-tools" | tail -1)"
mkdir -p "$OUT"

# v1 with markers as the embedded bundle; B (v2) and C (v3) published once
if [ ! -f "$OUT/ready" ]; then
    rm -rf "$OUT" && mkdir -p "$OUT"
    "$ROOT/scripts/publish-update.sh" "$P" v1 "$OUT/pub-v1" >/dev/null 2>&1 || exit 1
    "$ROOT/scripts/publish-update.sh" "$P" v2 "$OUT/pub-v2" >/dev/null 2>&1 || exit 1
    "$ROOT/scripts/publish-update.sh" "$P" v3 "$OUT/pub-v3" >/dev/null 2>&1 || exit 1
    if [ "$P" = ios ]; then
        cp -R "$ROOT/reference/bin/Fixture-release.app" "$OUT/Fixture.app"
        cp /tmp/spike-update-ios-v1/main.jsbundle "$OUT/Fixture.app/main.jsbundle"
    else
        mkdir -p "$OUT/apk/assets" && cp /tmp/spike-update-android-v1/main.jsbundle "$OUT/apk/assets/index.android.bundle"
        cp "$ROOT/reference/bin/fixture-release-t4.apk" "$OUT/f.apk"
        (cd "$OUT/apk" && zip -q -0 ../f.apk assets/index.android.bundle)
        "$BT/zipalign" -f 4 "$OUT/f.apk" "$OUT/f-aligned.apk"
        "$BT/apksigner" sign --ks "$ROOT/fixture/android/app/debug.keystore" --ks-pass pass:android "$OUT/f-aligned.apk"
    fi
    touch "$OUT/ready"
fi
LAUNCH=$(python3 -I -c "import json,sys;print(json.load(open(sys.argv[1]))['launchAsset']['hash'])" "$OUT/pub-v2/$P/spike-1/manifest.json")
SIZE=$(wc -c < "$OUT/pub-v2/$P/spike-1/assets/$LAUNCH" | tr -d ' ')

applog() { # applog <since> <file>
    if [ "$P" = ios ]; then
        xcrun simctl spawn $U log show --start "$1" --predicate 'process == "Fixture"' --style compact > "$2" 2>/dev/null
    else
        adb -s $A logcat -d -v time > "$2"
    fi
}
install_clean() {
    if [ "$P" = ios ]; then
        xcrun simctl terminate $U $APP >/dev/null 2>&1; xcrun simctl uninstall $U $APP >/dev/null 2>&1
        xcrun simctl install $U "$OUT/Fixture.app"; DEVICE=$U
    else
        adb -s $A uninstall $APP >/dev/null 2>&1; adb -s $A install "$OUT/f-aligned.apk" >/dev/null
        adb -s $A reverse tcp:$PORT tcp:$PORT >/dev/null; adb -s $A logcat -c; DEVICE=$A
    fi
}
stop_app() { if [ "$P" = ios ]; then xcrun simctl terminate $U $APP >/dev/null 2>&1; else adb -s $A shell am force-stop $APP; fi; }
start_app() {
    if [ "$P" = ios ]; then xcrun simctl launch $U $APP >/dev/null
    else adb -s $A logcat -c; adb -s $A shell monkey -p $APP -c android.intent.category.LAUNCHER 1 >/dev/null 2>&1; fi
}
maestro_flow() { (cd "$R" && maestro --device "$DEVICE" test --test-output-dir "$R" -e APP_ID=$APP "$ROOT/e2e/maestro/$1.yaml") > "$R/maestro-$1.log" 2>&1; }
serve() { python3 -I "$ROOT/scripts/update-server.py" --root "$SRV" --port $PORT --log "$R/requests.log" 2>/dev/null & SRVPID=$!; sleep 1; }

FAILS=0
for CASE in "$@"; do
    R="$OUT/case-$CASE"; rm -rf "$R"; mkdir -p "$R"
    SRV="$R/srv"; mkdir -p "$SRV"; cp -R "$OUT/pub-v2/$P" "$SRV/$P"
    : > "$R/requests.log"
    case "$CASE" in
        slow) echo '{"asset_bps": 150000}' > "$SRV/_faults.json" ;;
        manifest-delay-35) echo '{"manifest_delay": 35}' > "$SRV/_faults.json" ;;
        ctype) echo '{"manifest_type": "text/html", "asset_type": "text/plain"}' > "$SRV/_faults.json" ;;
        corrupt) echo '{"corrupt_assets": true}' > "$SRV/_faults.json" ;;
        cut) echo '{"asset_cut_after": 100000}' > "$SRV/_faults.json" ;;
        kill|swap-delete) echo '{"asset_bps": 300000}' > "$SRV/_faults.json" ;;
    esac
    install_clean
    START="$(date '+%Y-%m-%d %H:%M:%S')"
    SRVPID=
    [ "$CASE" != server-late ] && serve
    if [ "$CASE" = kill ]; then
        maestro_flow update-tap; sleep 4; stop_app
        grep -q " GET /$P/spike-1/assets/$LAUNCH " "$R/requests.log" || echo "  note: no bundle request before the kill" >> "$R/notes"
    elif [ "$CASE" = swap-delete ]; then
        # a new deploy replaces the served directory while B downloads: B's files are gone, C is served
        ( sleep 12; rm -rf "$SRV/$P"; cp -R "$OUT/pub-v3/$P" "$SRV/$P"; echo "$(date -u +%H:%M:%S) swapped" >> "$R/notes" ) &
        maestro_flow update-fault
    elif [ "$CASE" = nowait ]; then
        # the first spike's flow before it waited for an end state: assertVisible build:v2 right after the tap
        maestro_flow update-a-nowait; echo "nowait maestro exit $?" >> "$R/notes"
    elif [ "$CASE" = server-late ]; then
        # the app checks before the server listens; the server starts 20 s later
        ( sleep 20; python3 -I "$ROOT/scripts/update-server.py" --root "$SRV" --port $PORT --log "$R/requests.log" 2>/dev/null & echo $! > "$R/late.pid" ) &
        maestro_flow update-fault
        sleep 21
        SRVPID=$(cat "$R/late.pid" 2>/dev/null)
    else
        maestro_flow update-fault
    fi
    sleep 2
    applog "$START" "$R/app-update.log"
    stop_app; sleep 1
    COLD="$(date '+%Y-%m-%d %H:%M:%S')"
    start_app; sleep 7
    applog "$COLD" "$R/app-cold.log"
    if [ "$P" = ios ]; then
        DATA=$(xcrun simctl get_app_container $U $APP data 2>/dev/null)
        ls -la "$DATA/Library/Application Support/one-updates" > "$R/updates-dir.txt" 2>&1
    fi
    # a later good update must still work: no faults, B served, try again without clearing the app's data
    AGAIN=-
    COLDL0=$(grep -o "\[spike-upd\] start label=[a-z0-9]*" "$R/app-cold.log" | tail -1 | sed 's/.*label=//')
    if [ "$COLDL0" = v1 ]; then
        [ -z "$SRVPID" ] && serve
        rm -f "$SRV/_faults.json"; rm -rf "$SRV/$P"; cp -R "$OUT/pub-v2/$P" "$SRV/$P"
        [ "$P" = android ] && adb -s $A logcat -c
        AG="$(date '+%Y-%m-%d %H:%M:%S')"
        maestro_flow update-again; sleep 3
        applog "$AG" "$R/app-again.log"
        AGAIN=$(grep -q "start label=v2" "$R/app-again.log" && echo v2 || echo FAIL)
    fi
    kill $SRVPID 2>/dev/null; wait $SRVPID 2>/dev/null
    END=$(grep -o "\[spike-upd\] \(check\|fetch\|error\|reload\)[^\"]*" "$R/app-update.log" | tail -1 | cut -c13-160)
    COLDL=$(grep -o "\[spike-upd\] start label=[a-z0-9]*" "$R/app-cold.log" | tail -1 | sed 's/.*label=//')
    CRASH=$(cat "$R/app-update.log" "$R/app-cold.log" | grep -ciE "Terminating app due to|FATAL EXCEPTION|SIGABRT|Unhandled JS Exception")
    FULL=$(grep -c " GET /$P/spike-1/assets/$LAUNCH 200 $SIZE " "$R/requests.log")
    ok=FAIL
    if [ "$CRASH" = 0 ] && [ "$AGAIN" != FAIL ] && { [ "$COLDL" = v1 ] || { [ "$COLDL" = v2 ] && [ "$FULL" -ge 1 ]; }; }; then ok=pass; else FAILS=$((FAILS + 1)); fi
    echo "$P $CASE: $ok cold=$COLDL end=[$END] crash=$CRASH later-good-update=$AGAIN bundle-complete-200=$FULL requests=$(wc -l < "$R/requests.log" | tr -d ' ')" | tee -a "$OUT/summary.txt"
done
[ "$FAILS" = 0 ]
