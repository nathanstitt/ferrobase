#!/bin/sh
# t5-server-wins.sh <ios|android> [runs] — Task 5 of spike 2: "the connected server's bundle wins".
# Needs the release binary with spike/patches/one-2.24.0-updates-server-wins.patch and runtimeVersion = the fixture's
# fingerprint (APP_BIN, RV). The app (lib/spike-updates.ts) asks its server at each start and runs what it names.
# Bundles: A (createdAt now), B (createdAt now + 1 h: newer), C (createdAt 2020: older than A and than the embedded
# bundle). Ids are bundle ids (hash of the build inputs). Server 1 (port 4180) serves A or B; server 2 (4181) serves C.
# Each run, from a clean install:
#   1 A          deep link server=4180 (A)        -> runs A, A downloaded
#   2 B          server 1 now serves B (newer)    -> runs B, B downloaded
#   3 rollback   server 1 serves A again (older)  -> runs A, nothing downloaded (A kept on disk)
#   4 C          deep link server=4181 (C, older) -> runs C, C downloaded
#   5 back       deep link server=4180 (A)        -> runs A, NO download (server 1 log: manifest requests only)
#   6 same       cold start, server names A       -> runs A, check "none", no fetch, no reload
#   7 down       server 1 stopped, cold start     -> runs A (the last bundle), an error line, no crash
#   8 damaged    A's bundle file overwritten      -> next start runs the embedded bundle (v1), downloads A again, runs A
# Each step is asserted from the app's log AND the server's request log. Exits non-zero when one assertion fails.
# Must run outside the agent sandbox.
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
P="$1"; RUNS="${2:-1}"
RV="${RV:?RV (the binary runtimeVersion) is required}"
OUT="${OUT:-/tmp/spike2-t5-$P}"
APP=org.ferrobase.spike.fixture
U=0093DC8B-A6DC-4CCF-90E3-DB6FDB777FEB
AD=emulator-5554
WAIT="${WAIT:-14}"
mkdir -p "$OUT"

if [ ! -f "$OUT/ready" ]; then
    rm -rf "$OUT"; mkdir -p "$OUT"
    NOW=$(date -u +%Y-%m-%dT%H:%M:%S.000Z); LATER=$(date -u -v+1H +%Y-%m-%dT%H:%M:%S.000Z)
    for X in A:$NOW B:$LATER C:2020-01-01T00:00:00.000Z; do
        L=${X%%:*}; T=${X#*:}
        RV=$RV ID_FROM_INPUTS=1 CREATED_AT=$T "$ROOT/scripts/publish-update.sh" "$P" "$L" "$OUT/pub-$L/hbc-99" > "$OUT/publish-$L.log" 2>&1 || { cat "$OUT/publish-$L.log"; exit 1; }
    done
    touch "$OUT/ready"
fi
for L in A B C; do
    eval "ID_$L=\$(python3 -I -c \"import json,sys;print(json.load(open(sys.argv[1]))['id'])\" $OUT/pub-$L/hbc-99/$P/$RV/manifest.json)"
    eval "H_$L=\$(python3 -I -c \"import json,sys;print(json.load(open(sys.argv[1]))['launchAsset']['hash'])\" $OUT/pub-$L/hbc-99/$P/$RV/manifest.json)"
done
echo "ids: A=$ID_A B=$ID_B C=$ID_C" | tee "$OUT/ids.txt"
grep -h '"createdAt"' "$OUT"/pub-*/hbc-99/$P/$RV/manifest.json | tee -a "$OUT/ids.txt"

mkdir -p "$OUT/srv1" "$OUT/srv2"
ln -sfn "$OUT/pub-A/hbc-99" "$OUT/srv1/hbc-99"
ln -sfn "$OUT/pub-C/hbc-99" "$OUT/srv2/hbc-99"
: > "$OUT/srv1.log"; : > "$OUT/srv2.log"
start_srv1() { python3 -I "$ROOT/scripts/update-server.py" --root "$OUT/srv1" --port 4180 --log "$OUT/srv1.log" 2>/dev/null & S1=$!; }
start_srv1
python3 -I "$ROOT/scripts/update-server.py" --root "$OUT/srv2" --port 4181 --log "$OUT/srv2.log" 2>/dev/null & S2=$!
trap 'kill $S1 $S2 2>/dev/null' EXIT
sleep 1

applog() {
    if [ "$P" = ios ]; then xcrun simctl spawn $U log show --start "$1" --predicate 'process == "Fixture"' --style compact 2>/dev/null
    else adb -s $AD logcat -d -v time | grep -v "unknown:ReactNative"; fi | grep -E "spike-upd|OneUpdates|FATAL|Terminating app|Unhandled JS" > "$2"
}
stop_app() { if [ "$P" = ios ]; then xcrun simctl terminate $U $APP >/dev/null 2>&1; else adb -s $AD shell am force-stop $APP; fi; sleep 1; }
open_app() { # open_app [deep link]
    [ "$P" = android ] && adb -s $AD logcat -c
    if [ -n "$1" ]; then
        if [ "$P" = ios ]; then xcrun simctl openurl $U "$1"; else adb -s $AD shell am start -a android.intent.action.VIEW -d "'$1'" $APP >/dev/null; fi
    else
        if [ "$P" = ios ]; then xcrun simctl launch $U $APP >/dev/null; else adb -s $AD shell monkey -p $APP -c android.intent.category.LAUNCHER 1 >/dev/null 2>&1; fi
    fi
}

TOTAL_FAIL=0
for run in $(seq 1 "$RUNS"); do
    RD="$OUT/run-$run"; rm -rf "$RD"; mkdir -p "$RD"
    FAIL=0
    if [ "$P" = ios ]; then
        xcrun simctl terminate $U $APP >/dev/null 2>&1; xcrun simctl uninstall $U $APP >/dev/null 2>&1
        xcrun simctl install $U "${APP_BIN:?}" || exit 1
    else
        adb -s $AD uninstall $APP >/dev/null 2>&1; adb -s $AD install "${APP_BIN:?}" >/dev/null || exit 1
        adb -s $AD reverse tcp:4180 tcp:4180 >/dev/null; adb -s $AD reverse tcp:4181 tcp:4181 >/dev/null
    fi
    ln -sfn "$OUT/pub-A/hbc-99" "$OUT/srv1/hbc-99"
    step() { # step <name> <deep link or ""> ; runs the app, collects the logs of the step
        NAME=$1
        N1=$(wc -l < "$OUT/srv1.log"); N2=$(wc -l < "$OUT/srv2.log")
        stop_app
        SINCE="$(date '+%Y-%m-%d %H:%M:%S')"
        open_app "$2"; sleep "$WAIT"
        applog "$SINCE" "$RD/$NAME.app.log"
        tail -n +"$((N1 + 1))" "$OUT/srv1.log" > "$RD/$NAME.srv1.log"
        tail -n +"$((N2 + 1))" "$OUT/srv2.log" > "$RD/$NAME.srv2.log"
    }
    expect() { # expect <description> <command...>
        D=$1; shift
        if "$@"; then echo "  ok   $NAME: $D" >> "$RD/result.txt"; else echo "  FAIL $NAME: $D" >> "$RD/result.txt"; FAIL=1; fi
    }
    last_label() { grep -o "start label=[A-Za-z0-9]*" "$RD/$NAME.app.log" | tail -1 | sed 's/start label=//'; }
    labels() { grep -o "start label=[A-Za-z0-9]*" "$RD/$NAME.app.log" | sed 's/start label=//' | tr '\n' ' '; }
    is() { [ "$1" = "$2" ]; }
    count() { grep -c "$1" "$2"; }
    nocrash() { ! grep -qE "FATAL|Terminating app|Unhandled JS" "$RD/$NAME.app.log"; }

    step 1-A "fixture:///?server=http://localhost:4180"
    expect "runs A (labels: $(labels))" is "$(last_label)" A
    expect "A's bundle downloaded from server 1" [ "$(count "assets/$H_A 200" "$RD/$NAME.srv1.log")" -ge 1 ]

    ln -sfn "$OUT/pub-B/hbc-99" "$OUT/srv1/hbc-99"
    step 2-B ""
    expect "runs B (labels: $(labels))" is "$(last_label)" B
    expect "B's bundle downloaded" [ "$(count "assets/$H_B 200" "$RD/$NAME.srv1.log")" -ge 1 ]

    ln -sfn "$OUT/pub-A/hbc-99" "$OUT/srv1/hbc-99"
    step 3-rollback ""
    expect "runs A, older than B (labels: $(labels))" is "$(last_label)" A
    expect "no asset downloaded (A kept on disk)" is "$(count "/assets/" "$RD/$NAME.srv1.log")" 0

    step 4-C "fixture:///?server=http://localhost:4181"
    expect "runs C, older than A and the embedded bundle (labels: $(labels))" is "$(last_label)" C
    expect "C's bundle downloaded from server 2" [ "$(count "assets/$H_C 200" "$RD/$NAME.srv2.log")" -ge 1 ]

    step 5-back "fixture:///?server=http://localhost:4180"
    expect "runs A (labels: $(labels))" is "$(last_label)" A
    expect "server 1: manifest requests only, no asset" is "$(count "/assets/" "$RD/$NAME.srv1.log")" 0
    expect "server 1: the manifest was asked" [ "$(count "manifest.json 200" "$RD/$NAME.srv1.log")" -ge 1 ]

    step 6-same ""
    expect "runs A (labels: $(labels))" is "$(labels)" "A "
    expect "check none, no fetch, no reload" sh -c "grep -q 'check none' '$RD/$NAME.app.log' && ! grep -qE 'fetch |reload' '$RD/$NAME.app.log'"
    expect "no asset downloaded" is "$(count "/assets/" "$RD/$NAME.srv1.log")" 0

    kill $S1 2>/dev/null; wait $S1 2>/dev/null
    step 7-down ""
    expect "runs A with server 1 down (labels: $(labels))" is "$(labels)" "A "
    expect "an error line" grep -q "spike-upd\] error" "$RD/$NAME.app.log"
    expect "no crash" nocrash
    start_srv1; sleep 1

    step 8a-damage "fixture:///?damage=1"
    expect "the damage hook ran" grep -q "damaged $ID_A" "$RD/$NAME.app.log"
    step 8b-after-damage ""
    expect "first start after the damage runs the embedded bundle, then A (labels: $(labels))" is "$(labels)" "v1 A "
    expect "A's bundle downloaded again" [ "$(count "assets/$H_A 200" "$RD/$NAME.srv1.log")" -ge 1 ]
    expect "no crash" nocrash

    cat "$RD/result.txt"
    if [ "$FAIL" = 0 ]; then echo "run $run: pass" | tee -a "$OUT/summary.txt"; else echo "run $run: FAIL" | tee -a "$OUT/summary.txt"; TOTAL_FAIL=$((TOTAL_FAIL + 1)); fi
done
echo "$P: $((RUNS - TOTAL_FAIL))/$RUNS runs pass" | tee -a "$OUT/summary.txt"
[ "$TOTAL_FAIL" = 0 ]
