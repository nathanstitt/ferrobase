#!/bin/bash
# trust-check.sh <ios|android> — proves dev TLS (`ferrobase dev --tls`) on the iOS simulator or the Android emulator
# that this run uses: the device refuses the HTTPS listener before the development CA is in its trust store, and
# accepts it after. A local command, not CI.
#
# It never runs `security` and never runs `ferrobase dev trust`: on macOS that command changes the trust settings of
# the user and opens a password dialog (spec 21 of 5e). The device gets the CA with the device commands of `dev trust`
# and no other, and only the device of this run:
#   ios       xcrun simctl keychain <udid> add-root-cert <ca.pem> (no prompt; only that simulator). The clean-up
#             is xcrun simctl keychain <udid> reset (no simctl command removes one root). The simulator named
#             "Dev iPhone" is refused.
#   android   a user CA through adb on the emulator of lib/android.sh: adb root, then <hash>.0 in
#             /data/misc/user/0/cacerts-added. An image of the Play Store refuses adb root: that is a setup failure.
#
# Usage (macOS; the caller's CARGO_HOME is used):
#   env CARGO_HOME=... JAVA_HOME=<JDK 17> e2e-native/trust-check.sh ios
#   env CARGO_HOME=... JAVA_HOME=<JDK 17> ANDROID_HOME=<Android SDK> [FERROBASE_E2E_AVD=<AVD, no Play Store>] \
#       e2e-native/trust-check.sh android      (default AVD: ferrobase_e2e_google_apis)
# The CA is made by `dev --tls` in a temporary FERROBASE_DEV_CA_DIR, so the CA of the user is not touched.
# The dev server takes free ports from the OS (`--port 0 --tls-port 0`); the runner reads both from the `ready` line, and
# the app reads the TLS port from the dev server (`GET /__ferrobase/dev/tls-port`), so a program on 8081 or 8443 does
# not stop the run.
# Checks: the host with the CA (curl --cacert: 200) and with no trust store entry (curl: a certificate error); the
# device before the install (`[fixture] dev-tls-failed`) and after it (`[fixture] dev-tls 200`).
# Results: e2e-native/out/trust-check-<platform>/. The last line is `<platform>: <n> checks ok, <m> failed`.
set -euo pipefail

PLATFORM="${1:-}"
case "$PLATFORM" in
    ios | android) shift ;;
    *) echo "usage: e2e-native/trust-check.sh <ios|android>" >&2; exit 2 ;;
esac

HERE="$(cd "$(dirname "$0")" && pwd)"
# Android: the AVD of this check is `ferrobase_e2e_google_apis` (a google_apis system image, no Play Store: a Play Store
# image refuses `adb root`, which this check needs). Make it once with
#   sdkmanager --install "system-images;android-35;google_apis;arm64-v8a"
#   avdmanager create avd -n ferrobase_e2e_google_apis -k "system-images;android-35;google_apis;arm64-v8a" -d medium_phone
# FERROBASE_E2E_AVD names another AVD.
export FERROBASE_E2E_AVD="${FERROBASE_E2E_AVD:-ferrobase_e2e_google_apis}"
# shellcheck source=lib/lock.sh
source "$HERE/lib/lock.sh"
device_lock "$PLATFORM" "$@"
REPO="$(cd "$HERE/.." && pwd)"
FIXTURE="$HERE/fixture"
RUN="$HERE/out/trust-check-$PLATFORM"
FB="$REPO/target/release/ferrobase"
APP_ID=org.ferrobase.e2e.fixture
USER_ID=0616C696365000000000000000
ASSERT=(python3 -I "$HERE/lib/assert-log.py")
STACK='( Error Stack:)?'
# The device files of the Android user CA store.
USER_CA_DIR=/data/misc/user/0/cacerts-added

fail_setup() {
    echo "error: $*" >&2
    echo "$PLATFORM: setup failed, no check ran" >&2
    exit 1
}

# shellcheck source=lib/ios.sh
source "$HERE/lib/$PLATFORM.sh"
# shellcheck source=lib/device-gate.sh
source "$HERE/lib/device-gate.sh"
# shellcheck source=lib/wait.sh
source "$HERE/lib/wait.sh"
# shellcheck source=lib/fixture.sh
source "$HERE/lib/fixture.sh"
# shellcheck source=lib/record.sh
source "$HERE/lib/record.sh"
# shellcheck source=lib/dev-port.sh
source "$HERE/lib/dev-port.sh"

fixture_reset "$FIXTURE" || fail_setup "the fixture is not clean (the lines above name the file); no edit of yours was changed"

echo "== tools"
[ "$(uname -s)" = Darwin ] || fail_setup "trust-check.sh runs on macOS only"
[ -n "${CARGO_HOME:-}" ] || fail_setup "set CARGO_HOME (the runner builds the release binary with the caller's cargo home)"
MAESTRO=$(command -v maestro || true)
[ -n "$MAESTRO" ] || MAESTRO="$HOME/.maestro/bin/maestro"
[ -x "$MAESTRO" ] || fail_setup "Maestro not found (on PATH or in ~/.maestro/bin)"
# Maestro talks only to $DEVICE (lib/maestro.sh): on iOS in a sandbox that refuses the adb and emulator ports.
# shellcheck source=lib/maestro.sh
source "$HERE/lib/maestro.sh"
[ "$PLATFORM" != ios ] || [ -x /usr/bin/sandbox-exec ] || fail_setup "no /usr/bin/sandbox-exec (Maestro runs in a sandbox on iOS)"
[ -n "${JAVA_HOME:-}" ] || fail_setup "set JAVA_HOME to a JDK 17 (Maestro)"
export JAVA_HOME
for tool in jq curl openssl; do
    command -v "$tool" > /dev/null || fail_setup "$tool not found"
done
platform_tools
load_max > /dev/null || fail_setup "the load gate has no limit (see the line above)"
if [ "$PLATFORM" = android ] && [ -z "${FERROBASE_E2E_ANDROID_SERIAL:-}" ]; then
    # An emulator of a Play Store image refuses adb root, so the user CA cannot be written: stop before the boot.
    AVD_CONFIG="$HOME/.android/avd/$ANDROID_AVD.avd/config.ini"
    if [ -f "$AVD_CONFIG" ] && grep -qx 'PlayStore.enabled=true' "$AVD_CONFIG"; then
        fail_setup "the AVD $ANDROID_AVD has a Play Store image ($(grep -m1 '^image.sysdir.1=' "$AVD_CONFIG" | cut -d= -f2)), which refuses adb root: set FERROBASE_E2E_AVD to an AVD of a google_apis image"
    fi
fi

echo "== the fixture and the binaries"
for file in maestro/dev-tls.yaml maestro/mark.yaml; do
    [ -f "$HERE/$file" ] || fail_setup "$file is not in e2e-native"
done
[ -d "$FIXTURE/node_modules" ] || fail_setup "the fixture has no node_modules: run pnpm install --frozen-lockfile in $FIXTURE"
[ -e "$DEBUG_BINARY" ] && [ -f "$DEBUG_BINARY.record" ] \
    || fail_setup "no debug binary $DEBUG_BINARY with its record: run e2e-native/build-binaries.sh $PLATFORM debug"
(cd "$REPO" && cargo build --release -p ferrobase) || fail_setup "the build of target/release/ferrobase failed"
RV=$(env PATH=/usr/bin:/bin "$FB" fingerprint --app "$FIXTURE" --platform "$PLATFORM" --configuration debug) \
    || fail_setup "cannot compute the fingerprint of the fixture"
mkdir -p "$HERE/out"
binary_record "$PLATFORM" "$RV" "$FIXTURE/e2e-network/debug" debug > "$HERE/out/trust-check-$PLATFORM.record" \
    || fail_setup "cannot compute the record of the debug binary"
cmp -s "$DEBUG_BINARY.record" "$HERE/out/trust-check-$PLATFORM.record" \
    || fail_setup "the debug binary is stale: its record differs from the sources; run e2e-native/build-binaries.sh $PLATFORM debug"

rm -rf "$RUN"
mkdir -p "$RUN/data"
RESULT="$RUN/result.txt"
: > "$RESULT"
PASSED=0
FAILED=0
record() { # record <ok|FAIL> <text>
    if [ "$1" = ok ]; then PASSED=$((PASSED + 1)); else FAILED=$((FAILED + 1)); fi
    printf '  %-4s %s\n' "$1" "$2" | tee -a "$RESULT"
}
record_checks() {
    while IFS= read -r line; do
        case "$line" in
            "  ok "*) record ok "${line#  ok   }" ;;
            "  FAIL "*) record FAIL "${line#  FAIL }" ;;
        esac
    done < "$1"
}

# The CA of this run only: a temporary directory that the clean-up deletes.
CA_PARENT=$(mktemp -d "${TMPDIR:-/tmp}/ferrobase-trust-check.XXXXXX")
CA_DIR="$CA_PARENT/dev-ca"
CA="$CA_DIR/ca.pem"
INSTALLED=
HASH=

app_start() {
    if [ "$PLATFORM" = ios ]; then
        device_gate app-start
        xcrun simctl launch "$DEVICE" "$APP_ID" > /dev/null
    else
        device_gate app-start
        adb_device shell am start -W -n "$APP_ID/.MainActivity" > /dev/null
    fi
}
app_stop() {
    if [ "$PLATFORM" = ios ]; then
        xcrun simctl terminate "$DEVICE" "$APP_ID" > /dev/null 2>&1 || true
    else
        adb_device shell am force-stop "$APP_ID" || true
    fi
}

# The undo of the install, on the device of this run only. Its result goes into the result file.
untrust() {
    [ -n "$INSTALLED" ] || return 0
    if [ "$PLATFORM" = ios ]; then
        if xcrun simctl keychain "$DEVICE" reset; then
            echo "  clean-up: xcrun simctl keychain $DEVICE reset: ok" | tee -a "$RESULT"
        else
            echo "  clean-up: xcrun simctl keychain $DEVICE reset: FAILED" | tee -a "$RESULT"
        fi
    else
        if adb_device shell rm -f "$USER_CA_DIR/$HASH.0"; then
            echo "  clean-up: adb -s $DEVICE shell rm -f $USER_CA_DIR/$HASH.0: ok" | tee -a "$RESULT"
        else
            echo "  clean-up: adb -s $DEVICE shell rm -f $USER_CA_DIR/$HASH.0: FAILED" | tee -a "$RESULT"
        fi
    fi
    INSTALLED=
}

cleanup() {
    app_unwatch
    [ -z "${DEVICE:-}" ] || app_stop
    [ -z "${DEVICE:-}" ] || untrust
    stream_server_stop
    # The reverses of this run, on its own device only (adb_device: -s $DEVICE).
    unreverse
    stream_close
    log_reader_stop
    [ -z "${DEVICE:-}" ] || device_stop
    rm -rf "$CA_PARENT"
}
trap cleanup EXIT

echo "== the dev server with --tls"
NONCE=$(uuidgen | tr '[:upper:]' '[:lower:]')
stream_open "$RUN/stream"
# Alice (part 1c: the server makes no user); the lab of the fixture signs in as her.
mkdir -p "$RUN/data"
# The direct path of create-user needs a public URL to load the settings, and stores no URL. The port of the dev server
# is not known before the server starts.
printf '%s\n' 'alice example password 1' | "$FB" auth create-user --data "$RUN/data" --app "$FIXTURE" --public-url http://127.0.0.1 \
    --id "$USER_ID" --email alice@example.test --role member --name Alice --password-stdin > /dev/null 2> "$RUN/create-user.err" \
    || fail_setup "ferrobase auth create-user failed: $(cat "$RUN/create-user.err")"
# Both ports are free ports of the OS (lib/dev-port.sh): a program on 8081 or 8443 cannot stop the run. The app reads the
# TLS port from the dev server at run time (GET /__ferrobase/dev/tls-port on the origin of its bundle).
stream_server "$RUN/server.jsonl" env FERROBASE_DEV_CA_DIR="$CA_DIR" FERROBASE_PUBLIC_E2E_NONCE="$NONCE" \
    "$FB" dev --app "$FIXTURE" --data "$RUN/data" --port 0 --native "$PLATFORM" --tls --tls-port 0
wait_event '.event == "ready"' || fail_setup "the dev server did not start: $WAIT_FAILURE ($(tail -3 "$RUN/server.jsonl.err" | tr '\n' ' '))"
# The ready line as the stream gave it (wait_event), not a later read of server.jsonl: tee can write the stream first.
READY_LINE="$WAIT_MATCH"
PORT=$(dev_ready_port "$READY_LINE") || fail_setup "the ready line gives no port: $(jq -c '.url' <<< "$READY_LINE")"
TLS_PORT=$(dev_ready_tls_port "$READY_LINE") || fail_setup "the ready line gives no TLS port: $(jq -c '.tlsUrl' <<< "$READY_LINE")"
echo "the dev server listens on port $PORT, and with TLS on port $TLS_PORT"
[ -f "$CA" ] || fail_setup "dev --tls made no CA in $CA_DIR"

echo "== the host, with no trust store"
code=$(curl -s -o /dev/null -w '%{http_code}' --cacert "$CA" "https://localhost:$TLS_PORT/status" || true)
if [ "$code" = 200 ]; then
    record ok "host: curl --cacert <ca.pem> https://localhost:$TLS_PORT/status is 200"
else
    record FAIL "host: curl --cacert <ca.pem> gave $code, not 200"
fi
status=0
curl -s -o /dev/null "https://localhost:$TLS_PORT/status" 2> "$RUN/curl-no-ca.err" || status=$?
# 60: the peer certificate cannot be verified with the known CA certificates.
if [ "$status" = 60 ]; then
    record ok "host: curl with no CA fails with a certificate error (exit 60)"
else
    record FAIL "host: curl with no CA exited $status, not 60 (a certificate error)"
fi

echo "== device"
load_gate boot || fail_setup "the load gate before the boot failed (see the line above)"
device_start
echo "device $DEVICE (started by this run: $STARTED_DEVICE)"
if [ "$PLATFORM" = ios ]; then
    NAME=$(xcrun simctl list devices -j | jq -r --arg u "$DEVICE" '.devices[][] | select(.udid == $u) | .name')
    if [ "$NAME" = "Dev iPhone" ]; then
        # The clean-up must not touch it either.
        DEVICE=
        fail_setup "the simulator of this run is the \"Dev iPhone\": set FERROBASE_E2E_IOS_DEVICE to another simulator"
    fi
    mkdir -p "$RUN/copy"
    cp -R "$DEBUG_BINARY" "$RUN/copy/Fixture.app"
    device_gate install
    install_clean "$RUN/copy"
    point_app "$PORT" || fail_setup "the app could not be pointed at the dev server on port $PORT"
else
    case "$DEVICE" in
        emulator-*) ;;
        *) fail_setup "$DEVICE is no emulator: the user CA goes only to the emulator of this run" ;;
    esac
    ROOT=$(adb_device root 2>&1 || true)
    case "$ROOT" in
        *"cannot run as root"*) fail_setup "adb root is refused on $DEVICE ($ROOT): its image is a Play Store image; use an AVD of a google_apis image" ;;
    esac
    adb_device wait-for-device
    [ "$(adb_device shell id -u | tr -d '\r')" = 0 ] || fail_setup "adb root did not give a root shell on $DEVICE"
    HASH=$(openssl x509 -subject_hash_old -noout -in "$CA") || fail_setup "openssl cannot read $CA"
    device_gate install
    adb_device uninstall "$APP_ID" > /dev/null 2>&1 || true
    adb_device install -g "$DEBUG_BINARY" > /dev/null
    # The reverse of the HTTP port and debug_http_host, then the reverse of the TLS port, so the app uses `localhost`,
    # a name of the server certificate. dev_reverse records each port before its call; cleanup removes each one.
    point_app "$PORT" || fail_setup "the app could not be pointed at the dev server on port $PORT"
    dev_reverse "$TLS_PORT" || fail_setup "adb reverse of the TLS port $TLS_PORT failed"
fi
log_reader_start

marker() { runner_log "trust-$1 $$" > /dev/null || { record FAIL "the marker $1 could not be written"; return 1; }; }
MARKER_TEXT() { printf 'e2e-runner trust-%s %s' "$1" "$$"; }
maestro() { # maestro <step>: the flow dev-tls.yaml; a failure is a FAIL (the log checks count the passes)
    device_gate "dev-tls $1"
    if ! (cd "$RUN" && MAESTRO_DRIVER_STARTUP_TIMEOUT=600000 maestro_on_device test \
        --test-output-dir "$RUN/maestro-$1" -e APP_ID="$APP_ID" -e MARK=1 -e STEP="$1" "$HERE/maestro/dev-tls.yaml") \
        > "$RUN/maestro-$1.log" 2>&1; then
        record FAIL "the flow dev-tls $1: $(grep -E 'FAILED|Assertion is false|not found' "$RUN/maestro-$1.log" | head -2 | tr '\n' ' ')"
        device_dialog_check "dev-tls $1"
    fi
}
connected() {
    wait_event ".event == \"native\" and .state == \"connected\" and .platform == \"$PLATFORM\"" \
        || record FAIL "the app did not connect to the dev socket: $WAIT_FAILURE"
}

BEGIN_TIME=$(date '+%Y-%m-%d %H:%M:%S')
marker begin
app_start
app_watch "$PLATFORM"
connected
maestro before

echo "== the install on $DEVICE"
marker installed
if [ "$PLATFORM" = ios ]; then
    xcrun simctl keychain "$DEVICE" add-root-cert "$CA" || fail_setup "simctl keychain add-root-cert failed"
    INSTALLED=1
else
    INSTALLED=1
    adb_device shell mkdir -p "$USER_CA_DIR"
    adb_device push "$CA" "$USER_CA_DIR/$HASH.0" > /dev/null || fail_setup "adb push of the CA failed"
    adb_device shell chown system:system "$USER_CA_DIR" "$USER_CA_DIR/$HASH.0"
    adb_device shell chmod 644 "$USER_CA_DIR/$HASH.0"
fi

# A running app does not read its trust store again: start it again.
app_unwatch
app_stop
app_start
app_watch "$PLATFORM"
connected
maestro after
marker end
app_unwatch

# check_window <from marker> <to marker> <name> <check>: one line of the log checker in the window between two markers.
check_window() {
    local status=0
    if ! "${ASSERT[@]}" window "$RUN/dump.txt" "$(MARKER_TEXT "$1")" "$(MARKER_TEXT "$2")" "$RUN/$3.log" > "$RUN/$3.out" 2>&1; then
        record FAIL "the window $3 could not be cut: $(tail -1 "$RUN/$3.out")"
        return 0
    fi
    "${ASSERT[@]}" check "trust-$3" "$RUN/$3.log" "$4" > "$RUN/$3.check" 2>&1 || status=$?
    record_checks "$RUN/$3.check"
    [ "$status" = 0 ] || [ "$status" = 3 ] || record FAIL "the log checker exited $status: $(tail -1 "$RUN/$3.check")"
}

if log_dump "$RUN/dump.txt" "$BEGIN_TIME" "$(MARKER_TEXT end)"; then
    check_window begin installed before "line:^\\[fixture\\] dev-tls-failed$STACK\$"
    check_window installed end after "line:^\\[fixture\\] dev-tls 200$STACK\$"
else
    record FAIL "the device log could not be read"
fi

echo "$PLATFORM: $PASSED checks ok, $FAILED failed" | tee -a "$RESULT"
# The status of the script is that of its last command: the EXIT trap does not change it.
[ "$FAILED" = 0 ] && [ "$PASSED" = 4 ]
