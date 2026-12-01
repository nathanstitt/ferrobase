#!/bin/bash
# t8-phone.sh <ios|android> [part] — Task 8 of spike 2: the update flow of Tasks 5 and 6 on a REAL phone, against an
# HTTPS update server on this Mac's LAN address with the dev CA (scripts/t8-dev-tls.sh), and the app's start time.
#
# Parts (default: all, in this order; a comma list such as install,prime,updates runs those, in this order):
#   preflight  tools, binary, fingerprint, certificate, exactly one connected and unlocked device
#   trust      put the dev CA on the device (a person taps; see spike/answers2/Q7-phone-checklist.md)
#   install    clean install of the phone binary
#   prime      first start with the deep link: iOS asks for local-network access (a person taps Allow); proves that
#              the app's fetch reaches the HTTPS server (426 from an empty server)
#   updates    Task 5: 1 A, 2 B newer, 3 roll back to A, 4 server 2 with older C, 5 back to A with no download,
#              6 same (check none), 7 server 1 down
#   refusal    Task 6: the server has no bundle for (99, fingerprint): 426, "Update the app", A keeps running
#   starttime  5 cold starts with the bytecode bundle A, then 5 with the plain JS bundle J; the median of each
#
# Environment:
#   TARGET=device (default) | sim  — sim: the dry run on the iOS simulator / Android emulator (no pauses)
#   APP_BIN   the binary (default: reference/bin/Fixture-phone.app, fixture-phone.apk; sim: Fixture-phone-sim.app)
#   IP        the Mac's LAN address for the phone (default: the address of the default-route interface)
#   WAIT      seconds that each step lets the app run (default 20 on a device, 14 on sim)
#   LOGMODE   iOS only: syslog (default on a device: idevicesyslog) | file (Documents/spike-log.txt of the app)
#   OUT       output directory (default /tmp/spike2-t8-<platform>-<target>)
# Asserts every step from the app's log AND the server's request log; exits non-zero when one assertion fails.
# Must run outside the agent sandbox.
set -u
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
P="${1:?usage: t8-phone.sh <ios|android> [part]}"; PART="${2:-all}"
TARGET="${TARGET:-device}"
OUT="${OUT:-/tmp/spike2-t8-$P-$TARGET}"
APP=org.ferrobase.spike.fixture
SIM_U=0093DC8B-A6DC-4CCF-90E3-DB6FDB777FEB
export JAVA_HOME="${JAVA_HOME:-/Library/Java/JavaVirtualMachines/zulu-17.jdk/Contents/Home}"
PORT1=4443; PORT2=4444; PORT_CA=8080
if [ "$TARGET" = sim ]; then WAIT="${WAIT:-14}"; else WAIT="${WAIT:-20}"; fi
if [ "$P" = ios ]; then
    if [ "$TARGET" = sim ]; then APP_BIN="${APP_BIN:-$ROOT/reference/bin/Fixture-phone-sim.app}"; LOGMODE="${LOGMODE:-sim}"
    else APP_BIN="${APP_BIN:-$ROOT/reference/bin/Fixture-phone.app}"; LOGMODE="${LOGMODE:-syslog}"; fi
else
    APP_BIN="${APP_BIN:-$ROOT/reference/bin/fixture-phone.apk}"; LOGMODE=logcat
fi
mkdir -p "$OUT"
FAILS=0
say() { echo "== $*" | tee -a "$OUT/summary.txt"; }
die() { echo "t8-phone: $*" | tee -a "$OUT/summary.txt" >&2; exit 1; }
pause() { # a step that needs a person
    if [ "$TARGET" = sim ]; then echo "   (dry run, no pause) PERSON: $1"; return; fi
    printf '\n>>> PERSON: %s\n>>> Press Enter when done. ' "$1"; read -r _ < /dev/tty
}
ask_yes() { # ask_yes <question>; returns 0 for y
    printf '\n>>> PERSON: %s [y/n] ' "$1"; read -r a < /dev/tty; [ "$a" = y ] || [ "$a" = Y ]
}
want() { [ "$PART" = all ] && return 0; case ",$PART," in *",$1,"*) return 0 ;; esac; return 1; }

# ---------- the Mac side ----------
if [ -z "${IP:-}" ]; then
    IF=$(route -n get default 2>/dev/null | awk '/interface:/ {print $2}')
    IP=$(ipconfig getifaddr "$IF" 2>/dev/null)
fi
[ -n "$IP" ] || die "no LAN address (set IP=...)"
HOSTNAME_LOCAL="$(scutil --get LocalHostName).local"
TLS="$ROOT/dev-tls"
RV=$("$ROOT/target/release/fingerprint" --app "$ROOT/fixture" --bytecode-version 99 \
    --native-file "$ROOT/scripts/t8-native/network_security_config.xml" 2>/dev/null)
S1="https://$IP:$PORT1"; S2="https://$IP:$PORT2"

servers_pids=""
stop_servers() { for p in $servers_pids; do kill "$p" 2>/dev/null; done; servers_pids=""; }
LOGPID=""
cleanup() { stop_servers; [ -n "$LOGPID" ] && kill "$LOGPID" 2>/dev/null; }
trap cleanup EXIT
start_srv() { # start_srv <root> <port> <log>
    python3 -I "$ROOT/scripts/update-server.py" --root "$1" --port "$2" --log "$3" --host "$IP" \
        --tls-cert "$TLS/server.pem" --tls-key "$TLS/server.key" 2>> "$OUT/servers.err" &
    servers_pids="$servers_pids $!"
    eval "SRVPID_$2=$!"
    for _ in 1 2 3 4 5 6 7 8 9 10; do
        curl -s -o /dev/null --cacert "$TLS/ca.pem" "https://$IP:$2/" && return 0
        sleep 0.3
    done
    die "the HTTPS server on $IP:$2 does not answer (see $OUT/servers.err)"
}
start_ca_page() { # plain HTTP: the CA file and a page with the deep links, for the phone's browser
    mkdir -p "$TLS/public"
    cat > "$TLS/public/index.html" <<EOF
<!doctype html><meta name="viewport" content="width=device-width"><title>Ferrobase spike</title>
<h1>Ferrobase spike: phone set-up</h1>
<p><a href="ferrobase-dev-ca.cer">1. The dev CA (ferrobase-dev-ca.cer)</a></p>
<p>2. Open the app with server 1: <a href="fixture:///?server=$S1">fixture:///?server=$S1</a></p>
<p>3. Open the app with server 2: <a href="fixture:///?server=$S2">fixture:///?server=$S2</a></p>
<p>4. Test the HTTPS server in the browser (must open with no warning once the CA is trusted):
<a href="$S1/hbc-99/$P/$RV/manifest.json">$S1/hbc-99/$P/$RV/manifest.json</a></p>
EOF
    # .cer as application/x-x509-ca-cert: iOS Safari then offers to install it as a profile
    python3 -I -c '
import functools, http.server, sys
H = http.server.SimpleHTTPRequestHandler
H.extensions_map[".cer"] = "application/x-x509-ca-cert"
H.extensions_map[".pem"] = "application/x-pem-file"
http.server.ThreadingHTTPServer((sys.argv[1], int(sys.argv[2])), functools.partial(H, directory=sys.argv[3])).serve_forever()
' "$IP" "$PORT_CA" "$TLS/public" > "$OUT/ca-page.log" 2>&1 &
    servers_pids="$servers_pids $!"
    sleep 0.5
}

# ---------- the device side ----------
DEV=""
pick_device() {
    if [ "$P" = ios ] && [ "$TARGET" = sim ]; then
        xcrun simctl list devices booted | grep -q "$SIM_U" || die "the simulator $SIM_U is not booted"
        DEV=$SIM_U; return
    fi
    if [ "$P" = ios ]; then
        xcrun devicectl list devices --json-output "$OUT/devices.json" > /dev/null 2>&1 || die "devicectl list devices failed"
        DEV=$(python3 -I -c '
import json, sys
d = json.load(open(sys.argv[1]))["result"]["devices"]
ok = [x["hardwareProperties"]["udid"] for x in d
      if x["hardwareProperties"].get("reality") == "physical" and x["hardwareProperties"].get("platform") == "iOS"
      and x["connectionProperties"].get("tunnelState") == "connected"]
print(" ".join(ok))' "$OUT/devices.json")
        [ "$(echo "$DEV" | wc -w | tr -d ' ')" = 1 ] || die "need exactly one connected iPhone, found: '${DEV}' (cable in, phone unlocked, 'Trust this computer' accepted)"
        xcrun devicectl device info lockState --device "$DEV" --json-output "$OUT/lock.json" > /dev/null 2>&1
        if python3 -I -c 'import json,sys; r=json.load(open(sys.argv[1]))["result"]; sys.exit(0 if r.get("passcodeRequired") is True else 1)' "$OUT/lock.json" 2>/dev/null; then
            pause "Unlock the iPhone and keep it unlocked (Settings > Display & Brightness > Auto-Lock > Never)."
        fi
    else
        if [ "$TARGET" = sim ]; then DEV=$(adb devices | awk '$2 == "device" && $1 ~ /^emulator-/ {print $1}')
        else DEV=$(adb devices | awk '$2 == "device" && $1 !~ /^emulator-/ {print $1}'); fi
        [ "$(echo "$DEV" | wc -w | tr -d ' ')" = 1 ] || die "need exactly one Android device ($TARGET), found: '${DEV}'; adb devices: $(adb devices | tail -n +2 | tr '\n' ' ') (USB debugging on, 'Allow USB debugging' accepted)"
        if adb -s "$DEV" shell dumpsys window 2>/dev/null | grep -qE "mDreamingLockscreen=true|isKeyguardShowing=true|mKeyguardShowing=true|KeyguardShowing=true"; then
            pause "Unlock the Android phone and keep the screen on (Developer options > Stay awake)."
        fi
    fi
}
DEVLOG="$OUT/device-syslog.txt"
start_device_log() { # iOS device: the system log over USB, the whole session
    [ "$P" = ios ] && [ "$TARGET" = device ] && [ "$LOGMODE" = syslog ] || return 0
    : > "$DEVLOG"
    idevicesyslog -u "$DEV" --no-colors -p Fixture >> "$DEVLOG" 2> "$OUT/idevicesyslog.err" &
    LOGPID=$!
}
install_clean() {
    case "$P-$TARGET" in
        ios-sim) xcrun simctl terminate "$DEV" $APP > /dev/null 2>&1; xcrun simctl uninstall "$DEV" $APP > /dev/null 2>&1
                 xcrun simctl install "$DEV" "$APP_BIN" ;;
        ios-device) xcrun devicectl device uninstall app --device "$DEV" $APP > /dev/null 2>&1
                    xcrun devicectl device install app --device "$DEV" "$APP_BIN" > "$OUT/install.log" 2>&1 || { cat "$OUT/install.log"; return 1; } ;;
        android-*) adb -s "$DEV" uninstall $APP > /dev/null 2>&1; adb -s "$DEV" install "$APP_BIN" > "$OUT/install.log" 2>&1 || { cat "$OUT/install.log"; return 1; } ;;
    esac
}
ios_pids() { # the pids of the app on the iPhone
    xcrun devicectl device info processes --device "$DEV" --json-output "$OUT/procs.json" > /dev/null 2>&1
    python3 -I -c '
import json, sys
for p in json.load(open(sys.argv[1]))["result"]["runningProcesses"]:
    if "/Fixture.app/Fixture" in p.get("executable", ""):
        print(p["processIdentifier"])' "$OUT/procs.json" 2>/dev/null
}
stop_app() {
    case "$P-$TARGET" in
        ios-sim) xcrun simctl terminate "$DEV" $APP > /dev/null 2>&1 ;;
        ios-device) for pid in $(ios_pids); do xcrun devicectl device process terminate --device "$DEV" --pid "$pid" > /dev/null 2>&1; done ;;
        android-*) adb -s "$DEV" shell am force-stop $APP ;;
    esac
    sleep 1
}
open_app() { # open_app [deep link]
    [ "$P" = android ] && adb -s "$DEV" logcat -c
    case "$P-$TARGET" in
        ios-sim) if [ -n "${1:-}" ]; then xcrun simctl openurl "$DEV" "$1"; else xcrun simctl launch "$DEV" $APP > /dev/null; fi ;;
        ios-device) if [ -n "${1:-}" ]; then
                        xcrun devicectl device process launch --device "$DEV" --terminate-existing --payload-url "$1" $APP > "$OUT/launch.log" 2>&1
                    else xcrun devicectl device process launch --device "$DEV" --terminate-existing $APP > "$OUT/launch.log" 2>&1; fi \
                    || { echo "   launch failed: $(tail -3 "$OUT/launch.log")"; } ;;
        android-*) if [ -n "${1:-}" ]; then adb -s "$DEV" shell am start -a android.intent.action.VIEW -d "'$1'" $APP > /dev/null
                   else adb -s "$DEV" shell monkey -p $APP -c android.intent.category.LAUNCHER 1 > /dev/null 2>&1; fi ;;
    esac
}
FILELOG_N=0
file_log_lines() { # iOS: the app's own log file (Documents/spike-log.txt), new lines since the last call
    local f="$OUT/spike-log.txt"
    if [ "$TARGET" = sim ]; then
        cp "$(xcrun simctl get_app_container "$DEV" $APP data)/Documents/spike-log.txt" "$f" 2>/dev/null || : > "$f"
    else
        xcrun devicectl device copy from --device "$DEV" --domain-type appDataContainer --domain-identifier $APP \
            --source Documents/spike-log.txt --destination "$f" > /dev/null 2>&1 || : > "$f"
    fi
    tail -n +"$((FILELOG_N + 1))" "$f"; FILELOG_N=$(wc -l < "$f" | tr -d ' ')
}
crash_count() { # LOGMODE=file has no crash lines: count the app's crash reports instead
    if [ "$TARGET" = sim ]; then ls ~/Library/Logs/DiagnosticReports 2> /dev/null | grep -c '^Fixture'
    else
        # a failed listing gives a value that never equals the last one: the check fails, it does not pass unseen
        xcrun devicectl device info files --device "$DEV" --domain-type systemCrashLogs --json-output "$OUT/crashes.json" \
            > /dev/null 2>&1 || { echo "ERR-$RANDOM"; return; }
        grep -o '"Fixture[^"]*' "$OUT/crashes.json" 2> /dev/null | sort -u | wc -l | tr -d ' '
    fi
}
MARK=0; CRASHES=0
log_mark() { # remember where the device log is before a step
    case "$LOGMODE" in
        syslog) MARK=$(wc -l < "$DEVLOG" | tr -d ' ') ;;
        file) file_log_lines > /dev/null; CRASHES=$(crash_count) ;;
    esac
    SINCE="$(date '+%Y-%m-%d %H:%M:%S')"
}
applog() { # applog <file>: the app's log since log_mark (unfiltered copy in <file>.full)
    case "$LOGMODE" in
        sim) xcrun simctl spawn "$DEV" log show --start "$SINCE" --predicate 'process == "Fixture"' --style compact 2> /dev/null > "$1.full" ;;
        syslog) tail -n +"$((MARK + 1))" "$DEVLOG" > "$1.full" ;;
        file) file_log_lines > "$1.full" ;;
        logcat) adb -s "$DEV" logcat -d -v threadtime | grep -v "unknown:ReactNative" > "$1.full" ;;
    esac
    grep -E "spike-upd|OneUpdates|FATAL|Terminating app|Unhandled JS|Start proc [0-9]+:$APP" "$1.full" > "$1"
}

# ---------- steps and assertions (as t5-server-wins.sh) ----------
RD="$OUT/steps"; mkdir -p "$RD"
step() { # step <name> <deep link or "">
    NAME=$1
    N1=$(wc -l < "$OUT/srv1.log"); N2=$(wc -l < "$OUT/srv2.log")
    stop_app; log_mark
    open_app "${2:-}"; sleep "$WAIT"
    applog "$RD/$NAME.app.log"
    tail -n +"$((N1 + 1))" "$OUT/srv1.log" > "$RD/$NAME.srv1.log"
    tail -n +"$((N2 + 1))" "$OUT/srv2.log" > "$RD/$NAME.srv2.log"
}
expect() { # expect <description> <command...>
    local d=$1; shift
    if "$@"; then echo "  ok   $NAME: $d" | tee -a "$OUT/result.txt"
    else echo "  FAIL $NAME: $d" | tee -a "$OUT/result.txt"; FAILS=$((FAILS + 1)); fi
}
labels() { grep -o "start label=[A-Za-z0-9]*" "$RD/$NAME.app.log" | sed 's/start label=//' | tr '\n' ' '; }
last_label() { grep -o "start label=[A-Za-z0-9]*" "$RD/$NAME.app.log" | tail -1 | sed 's/start label=//'; }
is() { [ "$1" = "$2" ]; }
count() { grep -c -- "$1" "$2"; }
nocrash() {
    grep -qE "FATAL|Terminating app|Unhandled JS" "$RD/$NAME.app.log" && return 1
    if [ "$LOGMODE" = file ]; then [ "$(crash_count)" = "$CRASHES" ] || return 1; fi
    return 0
}
no_tls_fail() { ! grep -q TLS-FAIL "$RD/$NAME.srv1.log" "$RD/$NAME.srv2.log"; }
serve1() { ln -sfn "$OUT/pub-$1/hbc-99" "$OUT/srv1/hbc-99"; }

# ---------- parts ----------
if true; then # preflight: always
    say "t8-phone $P target=$TARGET part=$PART $(date -u +%Y-%m-%dT%H:%M:%SZ) IP=$IP fingerprint=$RV binary=$APP_BIN"
    [ -n "$RV" ] || die "no fingerprint (cargo build --release -p fingerprint)"
    [ -e "$APP_BIN" ] || die "no binary $APP_BIN"
    if [ "$P" = ios ]; then EMB=$(cat "$APP_BIN/one-updates-embedded.json")
    else EMB=$(unzip -p "$APP_BIN" assets/one-updates-embedded.json); fi
    echo "$EMB" | grep -q "\"runtimeVersion\":\"$RV\"" || die "the binary's runtimeVersion is not the fingerprint $RV: $EMB"
    [ -f "$TLS/ca.pem" ] || die "no dev CA: run scripts/t8-dev-tls.sh"
    if ! grep -qx "$IP" "$TLS/server.sans" 2>/dev/null; then
        echo "   the server certificate does not name $IP: a new one is made (the CA stays)"
        "$ROOT/scripts/t8-dev-tls.sh" > /dev/null || die "t8-dev-tls.sh failed"
    fi
    for port in $PORT1 $PORT2 $PORT_CA; do
        if nc -z "$IP" "$port" 2> /dev/null; then die "port $port on $IP is in use"; fi
    done
    pick_device
    say "device: $DEV"
fi
start_device_log

# the bundles: A (now), B (now + 1 h), C (2020), J (plain JS); ids from the build inputs
if [ ! -f "$OUT/pub-ready-$RV" ]; then
    rm -rf "$OUT"/pub-*; NOW=$(date -u +%Y-%m-%dT%H:%M:%S.000Z); LATER=$(date -u -v+1H +%Y-%m-%dT%H:%M:%S.000Z)
    for X in A:$NOW B:$LATER C:2020-01-01T00:00:00.000Z J:$NOW; do
        L=${X%%:*}; T=${X#*:}; H=99; [ "$L" = J ] && H=js
        HBC=$H RV=$RV ID_FROM_INPUTS=1 CREATED_AT=$T "$ROOT/scripts/publish-update.sh" "$P" "$L" "$OUT/pub-$L/hbc-99" \
            > "$OUT/publish-$L.log" 2>&1 || { cat "$OUT/publish-$L.log"; die "publish $L failed"; }
    done
    mkdir -p "$OUT/pub-none/hbc-99/$P/0000000000other"   # a server with no bundle for this binary
    touch "$OUT/pub-ready-$RV"
fi
for L in A B C J; do
    eval "H_$L=\$(python3 -I -c \"import json,sys;print(json.load(open(sys.argv[1]))['launchAsset']['hash'])\" $OUT/pub-$L/hbc-99/$P/$RV/manifest.json)"
done
echo "bytecode version of A: $(od -An -tu4 -j8 -N4 "$OUT/pub-A/hbc-99/$P/$RV/assets/$H_A" | tr -d ' '); J starts with: $(head -c 40 "$OUT/pub-J/hbc-99/$P/$RV/assets/$H_J" | tr -d '\n')" | tee "$OUT/bundles.txt"

mkdir -p "$OUT/srv1" "$OUT/srv2"; touch "$OUT/srv1.log" "$OUT/srv2.log"
serve1 none; ln -sfn "$OUT/pub-C/hbc-99" "$OUT/srv2/hbc-99"
start_srv "$OUT/srv1" $PORT1 "$OUT/srv1.log"
start_srv "$OUT/srv2" $PORT2 "$OUT/srv2.log"
start_ca_page
say "servers: $S1 (server 1), $S2 (server 2), CA page http://$IP:$PORT_CA/"

if want trust; then
    NAME=trust
    case "$P-$TARGET" in
        ios-sim) xcrun simctl keychain "$DEV" add-root-cert "$TLS/ca.pem" && echo "  ok   trust: CA added to the simulator's keychain" ;;
        ios-device) pause "iPhone: open Safari at http://$IP:$PORT_CA/ , tap '1. The dev CA', Allow. Then Settings > General > VPN & Device Management > 'Ferrobase spike dev CA' > Install. Then Settings > General > About > Certificate Trust Settings > turn ON 'Ferrobase spike dev CA'. Then in Safari tap link 4: it must open with no warning." ;;
        android-*) adb -s "$DEV" push "$TLS/ca.cer" /sdcard/Download/ferrobase-dev-ca.cer > /dev/null && echo "   CA file copied to the phone's Download folder"
                   pause "Android: Settings > Security & privacy > More security & privacy > Encryption & credentials > Install a certificate > CA certificate > INSTALL ANYWAY > enter the PIN > Downloads > ferrobase-dev-ca.cer. (Or search Settings for 'CA certificate'. The phone needs a screen lock PIN.) Check: Encryption & credentials > Trusted credentials > User lists 'Ferrobase spike dev CA (charlie-brown)'." ;;
    esac
fi

if want install; then
    NAME=install
    expect "clean install of $(basename "$APP_BIN")" install_clean
fi

if want prime; then
    serve1 none
    if [ "$P" = ios ] && [ "$TARGET" = device ]; then
        N1=$(wc -l < "$OUT/srv1.log"); log_mark
        open_app "fixture:///?server=$S1"
        pause "iPhone: the app asks 'Fixture would like to find and connect to devices on your local network'. Tap Allow."
    fi
    step prime "fixture:///?server=$S1"
    expect "the app's log has the start marker (log mode $LOGMODE)" grep -q "start label=v1" "$RD/$NAME.app.log"
    expect "the HTTPS server got the app's report: GET /hbc-99/$P/$RV/manifest.json 426" grep -q "GET /hbc-99/$P/$RV/manifest.json 426" "$RD/$NAME.srv1.log"
    expect "no TLS failure in the server log (the device trusts the dev CA)" no_tls_fail
    expect "app log: update-app status=426" grep -q "update-app status=426" "$RD/$NAME.app.log"
    if grep -q TLS-FAIL "$RD/$NAME.srv1.log"; then
        echo "   The device did not trust the server certificate: $(grep TLS-FAIL "$RD/$NAME.srv1.log" | tail -1)"
        echo "   Do the 'trust' part again, then: scripts/t8-phone.sh $P prime"
    fi
    if [ "$P" = ios ] && [ "$TARGET" = device ] && [ "$LOGMODE" = syslog ] && ! grep -q "start label=" "$RD/$NAME.app.log"; then
        echo "   idevicesyslog shows no app line ($(head -c 300 "$OUT/idevicesyslog.err")). Run again with LOGMODE=file."
    fi
fi

if want updates; then
    serve1 A
    step 1-A "fixture:///?server=$S1"
    expect "runs A (labels: $(labels))" is "$(last_label)" A
    expect "A's bundle downloaded from server 1 over HTTPS" [ "$(count "assets/$H_A 200" "$RD/$NAME.srv1.log")" -ge 1 ]
    expect "no TLS failure" no_tls_fail

    serve1 B
    step 2-B ""
    expect "runs B (labels: $(labels))" is "$(last_label)" B
    expect "B's bundle downloaded" [ "$(count "assets/$H_B 200" "$RD/$NAME.srv1.log")" -ge 1 ]

    serve1 A
    step 3-rollback ""
    expect "runs A, older than B (labels: $(labels))" is "$(last_label)" A
    expect "no asset downloaded (A kept on disk)" is "$(count "/assets/" "$RD/$NAME.srv1.log")" 0

    step 4-C "fixture:///?server=$S2"
    expect "runs C, older than A and the embedded bundle (labels: $(labels))" is "$(last_label)" C
    expect "C's bundle downloaded from server 2" [ "$(count "assets/$H_C 200" "$RD/$NAME.srv2.log")" -ge 1 ]

    step 5-back "fixture:///?server=$S1"
    expect "runs A (labels: $(labels))" is "$(last_label)" A
    expect "server 1: manifest requests only, no asset" is "$(count "/assets/" "$RD/$NAME.srv1.log")" 0
    expect "server 1: the manifest was asked" [ "$(count "manifest.json 200" "$RD/$NAME.srv1.log")" -ge 1 ]

    step 6-same ""
    expect "runs A (labels: $(labels))" is "$(labels)" "A "
    expect "check none, no fetch, no reload" sh -c "grep -q 'check none' '$RD/$NAME.app.log' && ! grep -qE 'fetch |reload' '$RD/$NAME.app.log'"
    expect "no asset downloaded" is "$(count "/assets/" "$RD/$NAME.srv1.log")" 0

    kill "$SRVPID_4443" 2> /dev/null; wait "$SRVPID_4443" 2> /dev/null
    step 7-down ""
    expect "runs A with server 1 down (labels: $(labels))" is "$(labels)" "A "
    expect "an error line" grep -q "spike-upd\] error" "$RD/$NAME.app.log"
    expect "no crash" nocrash
    start_srv "$OUT/srv1" $PORT1 "$OUT/srv1.log"
fi

if want refusal; then
    serve1 none
    step refusal ""
    expect "the report: GET /hbc-99/$P/$RV/manifest.json answered 426" grep -q "GET /hbc-99/$P/$RV/manifest.json 426" "$RD/$NAME.srv1.log"
    expect "no asset requested" sh -c "! grep -q /assets/ '$RD/$NAME.srv1.log'"
    expect "app log: update-app status=426 error=update-app" grep -q "update-app status=426 error=update-app" "$RD/$NAME.app.log"
    expect "A keeps running (labels: $(labels))" is "$(labels)" "A "
    expect "no crash" nocrash
    if [ "$P" = ios ] && [ "$TARGET" = device ]; then
        expect "the screen shows 'Update the app' (seen by the person)" ask_yes "Does the iPhone show the text 'This server has no bundle for this app binary...' (the Update the app screen)?"
    else
        expect "the screen shows 'Update the app' (Maestro)" sh -c "cd '$OUT' && maestro --device '$DEV' test --test-output-dir '$OUT/maestro-refusal' -e APP_ID=$APP '$ROOT/e2e/maestro/update-app.yaml' > '$OUT/refusal.maestro.log' 2>&1"
    fi
    if [ "$P" = android ]; then adb -s "$DEV" exec-out screencap -p > "$OUT/refusal-screen.png" 2> /dev/null; fi
    serve1 A
fi

if want starttime; then
    NAME=starttime
    : > "$OUT/starttime.txt"
    for L in A J; do
        serve1 "$L"
        if [ "$L" = J ]; then # take J: one start downloads it and reloads
            step take-J ""
            expect "J (plain JS) downloaded and running (labels: $(labels))" is "$(last_label)" J
        fi
        VALUES=""
        for i in 1 2 3 4 5; do
            step "start-$L-$i" ""
            NAME=starttime
            V=$(python3 -I "$ROOT/scripts/t8-log.py" starttime "$P" "$RD/start-$L-$i.app.log.full" "$L")
            echo "  $L cold start $i: $V" | tee -a "$OUT/starttime.txt"
            case "$V" in NA*) ;; *) VALUES="$VALUES ${V%% *}" ;; esac
        done
        KIND=bytecode; [ "$L" = J ] && KIND="plain JS"
        N=$(echo $VALUES | wc -w | tr -d ' ')
        echo "  $L ($KIND): median $(python3 -I "$ROOT/scripts/t8-log.py" median $VALUES) ms of $N cold starts (process start -> first marker)" | tee -a "$OUT/starttime.txt"
        expect "$L: 5 of 5 cold starts measured" is "$N" 5
    done
fi

stop_app
say "$P ($TARGET): $FAILS failed assertion(s); results in $OUT/result.txt"
[ "$FAILS" = 0 ]
