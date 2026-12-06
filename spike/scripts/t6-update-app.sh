#!/bin/sh
# t6-update-app.sh <ios|android> — Task 6 of spike 2: the client report and the "update the app" refusal.
# The binary's runtimeVersion is its fingerprint (RV). The app reports its bytecode version and fingerprint in the
# manifest path: /hbc-<n>/<platform>/<fingerprint>/manifest.json (lib/spike-updates.ts). The server
# (update-server.py) answers 426 + JSON when it has no bundle for that pair.
# Cases, each from a clean install (the embedded bundle has label v1):
#   known      the server has a bundle for (99, RV)                  -> the app downloads it and runs F
#   new-module the server has only the bundle of the project with react-native-maps (another fingerprint)
#                                                                     -> 426, "Update the app" screen, v1 keeps running
#   hbc-98     the server has only a bytecode-98 bundle for RV        -> 426, screen, v1 keeps running
#   after      the app runs F (downloaded); the server then has only the maps bundle
#                                                                     -> 426, screen, F keeps running
# Asserted from the app log, the server log and a Maestro flow (the screen). Exits non-zero on a failed assertion.
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
P="$1"
RV="${RV:?RV is required}"; MAPS="${MAPS:?MAPS (out root of t6-maps-bundle.sh) is required}"
OUT="${OUT:-/tmp/spike2-t6-$P}"
APP=org.ferrobase.spike.fixture
U=0093DC8B-A6DC-4CCF-90E3-DB6FDB777FEB
AD=emulator-5554
export JAVA_HOME="${JAVA_HOME:-/Library/Java/JavaVirtualMachines/zulu-17.jdk/Contents/Home}"
FPM=$(ls "$MAPS/hbc-99/$P")
mkdir -p "$OUT"
if [ ! -f "$OUT/ready" ]; then
    rm -rf "$OUT"; mkdir -p "$OUT"
    RV=$RV ID_FROM_INPUTS=1 "$ROOT/scripts/publish-update.sh" "$P" F "$OUT/pub-F/hbc-99" > "$OUT/publish-F.log" 2>&1 || exit 1
    RV=$RV ID_FROM_INPUTS=1 HBC=98 "$ROOT/scripts/publish-update.sh" "$P" F98 "$OUT/pub-F98/hbc-98" > "$OUT/publish-F98.log" 2>&1 || exit 1
    touch "$OUT/ready"
fi
H_F=$(python3 -I -c "import json,sys;print(json.load(open(sys.argv[1]))['launchAsset']['hash'])" "$OUT/pub-F/hbc-99/$P/$RV/manifest.json")
echo "binary fingerprint $RV; maps project fingerprint $FPM; F98 bytecode version: $(od -An -tu4 -j8 -N4 "$OUT/pub-F98/hbc-98/$P/$RV/assets/$(python3 -I -c "import json,sys;print(json.load(open(sys.argv[1]))['launchAsset']['hash'])" "$OUT/pub-F98/hbc-98/$P/$RV/manifest.json")" | tr -d ' ')" | tee "$OUT/info.txt"

SRV="$OUT/srv"; : > "$OUT/srv.log"
layout() { # layout <known|maps|hbc98>
    rm -rf "$SRV"; mkdir -p "$SRV/hbc-99/$P" "$SRV/hbc-98/$P"
    case $1 in
        known) cp -R "$OUT/pub-F/hbc-99/$P/$RV" "$SRV/hbc-99/$P/$RV" ;;
        maps) cp -R "$MAPS/hbc-99/$P/$FPM" "$SRV/hbc-99/$P/$FPM" ;;
        hbc98) cp -R "$OUT/pub-F98/hbc-98/$P/$RV" "$SRV/hbc-98/$P/$RV" ;;
    esac
}
layout known
python3 -I "$ROOT/scripts/update-server.py" --root "$SRV" --port 4180 --log "$OUT/srv.log" 2>/dev/null & S=$!
trap 'kill $S 2>/dev/null' EXIT
sleep 1

applog() {
    if [ "$P" = ios ]; then xcrun simctl spawn $U log show --start "$1" --predicate 'process == "Fixture"' --style compact 2>/dev/null
    else adb -s $AD logcat -d -v time | grep -v "unknown:ReactNative"; fi | grep -E "spike-upd|OneUpdates|FATAL|Terminating app|Unhandled JS" > "$2"
}
install_clean() {
    if [ "$P" = ios ]; then
        xcrun simctl terminate $U $APP >/dev/null 2>&1; xcrun simctl uninstall $U $APP >/dev/null 2>&1; xcrun simctl install $U "${APP_BIN:?}"
        DEVICE=$U
    else
        adb -s $AD uninstall $APP >/dev/null 2>&1; adb -s $AD install "${APP_BIN:?}" >/dev/null
        adb -s $AD reverse tcp:4180 tcp:4180 >/dev/null; DEVICE=$AD
    fi
}
stop_app() { if [ "$P" = ios ]; then xcrun simctl terminate $U $APP >/dev/null 2>&1; else adb -s $AD shell am force-stop $APP; fi; sleep 1; }
open_app() {
    [ "$P" = android ] && adb -s $AD logcat -c
    if [ -n "$1" ]; then
        if [ "$P" = ios ]; then xcrun simctl openurl $U "$1"; else adb -s $AD shell am start -a android.intent.action.VIEW -d "'$1'" $APP >/dev/null; fi
    else
        if [ "$P" = ios ]; then xcrun simctl launch $U $APP >/dev/null; else adb -s $AD shell monkey -p $APP -c android.intent.category.LAUNCHER 1 >/dev/null 2>&1; fi
    fi
}
FAIL=0
expect() { D=$1; shift; if "$@"; then echo "  ok   $CASE: $D"; else echo "  FAIL $CASE: $D"; FAIL=1; fi; }
run_case() { # run_case <name> <deep link or ""> ; leaves $L (app log) and $SL (server log of the case)
    CASE=$1; N=$(wc -l < "$OUT/srv.log")
    stop_app; SINCE="$(date '+%Y-%m-%d %H:%M:%S')"; open_app "$2"; sleep 12
    L="$OUT/$CASE.app.log"; SL="$OUT/$CASE.srv.log"
    applog "$SINCE" "$L"; tail -n +"$((N + 1))" "$OUT/srv.log" > "$SL"
}
labels() { grep -o "start label=[A-Za-z0-9]*" "$L" | sed 's/start label=//' | tr '\n' ' '; }
screen() { (cd "$OUT" && maestro --device "$DEVICE" test --test-output-dir "$OUT/maestro-$CASE" -e APP_ID=$APP "$ROOT/e2e/maestro/update-app.yaml") > "$OUT/$CASE.maestro.log" 2>&1; }
nocrash() { ! grep -qE "FATAL|Terminating app|Unhandled JS" "$L"; }
refused() {
    expect "the report: GET /hbc-$1/$P/$RV/manifest.json answered 426" grep -q "GET /hbc-$1/$P/$RV/manifest.json 426" "$SL"
    expect "no asset requested" sh -c "! grep -q /assets/ '$SL'"
    expect "app log: update-app" grep -q "update-app status=426 error=update-app" "$L"
    expect "screen 'Update the app' (Maestro)" screen
    expect "no crash" nocrash
}

layout known; install_clean
run_case known "fixture:///?server=http://localhost:4180"
expect "runs F (labels: $(labels))" [ "$(labels)" = "v1 F " ]
expect "F's bundle downloaded" grep -q "assets/$H_F 200" "$SL"

layout maps; install_clean
run_case new-module "fixture:///?server=http://localhost:4180"
refused 99
expect "v1 keeps running (labels: $(labels))" [ "$(labels)" = "v1 " ]

layout hbc98; install_clean
run_case hbc-98 "fixture:///?server=http://localhost:4180"
refused 99
expect "v1 keeps running (labels: $(labels))" [ "$(labels)" = "v1 " ]

layout known; install_clean
run_case after-1 "fixture:///?server=http://localhost:4180"
expect "runs F first (labels: $(labels))" [ "$(labels)" = "v1 F " ]
layout maps
run_case after ""
refused 99
expect "F keeps running (labels: $(labels))" [ "$(labels)" = "F " ]

echo "$P: $([ $FAIL = 0 ] && echo pass || echo FAIL)"
exit $FAIL
