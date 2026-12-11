#!/bin/bash
# dev-spike.sh <ios|android> — fact N1 (plan of part 5e, Task 3): the debug binary of the fixture loads its bundle from
# the scratch server (crates/ferrobase/examples/native_dev_spike.rs), which serves the native dev bundle of DevNative.
# A local command, not CI. Task 21 deletes it.
#
# Usage (macOS; the caller's CARGO_HOME is used):
#   env CARGO_HOME=... JAVA_HOME=<JDK 17> e2e-native/spike/dev-spike.sh ios
#   env CARGO_HOME=... JAVA_HOME=<JDK 17> ANDROID_HOME=<Android SDK> e2e-native/spike/dev-spike.sh android
# Needs: the debug binary (e2e-native/build-binaries.sh <platform> debug), Maestro, python3, jq, the fixture's
# node_modules. Results: e2e-native/out/spike-dev-<platform>/ (server-*.jsonl, red.png, the step log, result.txt).
#
# Checks of the first run (the bundle of the dev engine):
#  1. the start line of the app has the nonce of this run (the app runs this bundle, not an embedded one);
#  2. the log has no line of ERRORS;
#  3. the log has `[fixture] dynamic-import <value>` (import() works on the device);
#  4. the mark line of the step (a positive control: the log of the step was read);
#  5. the watcher: a read for a line that the server never writes ends with app-ended when the runner ends the app;
#  6. the binary asked for /status before its bundle.
# Then a second run with --fail: the binary asked for /status (7), and the Maestro flow asserts the message of the JSON
# error on the red screen and takes a screenshot of it into red.png.
# Each read ends on its line, on the end of the app or on the end of the server (lib/wait.sh): no deadline.
set -euo pipefail

PLATFORM="${1:-}"
case "$PLATFORM" in
    ios | android) ;;
    *) echo "usage: e2e-native/spike/dev-spike.sh <ios|android>" >&2; exit 2 ;;
esac

HERE="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=../lib/lock.sh
source "$HERE/lib/lock.sh"
device_lock "$@"
REPO="$(cd "$HERE/.." && pwd)"
FIXTURE="$HERE/fixture"
APP_ID=org.ferrobase.e2e.fixture
RUN="$HERE/out/spike-dev-$PLATFORM"
SPIKE="$REPO/target/release/examples/native_dev_spike"
ASSERT=(python3 -I "$HERE/lib/assert-log.py")
ERRORS='View config (not found|getter)|both static and native view config are missing|Failed to find native component|Unhandled JS'

fail_setup() {
    echo "error: $*" >&2
    echo "$PLATFORM: setup failed, no check ran" >&2
    exit 1
}

# shellcheck source=../lib/ios.sh
source "$HERE/lib/$PLATFORM.sh"
ERRORS="$ERRORS|$APP_FATAL"
# shellcheck source=../lib/wait.sh
source "$HERE/lib/wait.sh"

rm -rf "$RUN"
mkdir -p "$RUN"
RESULT="$RUN/result.txt"
: > "$RESULT"
PASSED=0
FAILED=0
record() { # record <ok|FAIL> <text>
    if [ "$1" = ok ]; then PASSED=$((PASSED + 1)); else FAILED=$((FAILED + 1)); fi
    printf '  %-4s %s\n' "$1" "$2" | tee -a "$RESULT"
}

echo "== tools"
[ "$(uname -s)" = Darwin ] || fail_setup "dev-spike.sh runs on macOS only"
[ -n "${CARGO_HOME:-}" ] || fail_setup "set CARGO_HOME (the runner builds the scratch server with the caller's cargo home)"
MAESTRO=$(command -v maestro || true)
[ -n "$MAESTRO" ] || MAESTRO="$HOME/.maestro/bin/maestro"
[ -x "$MAESTRO" ] || fail_setup "Maestro not found (on PATH or in ~/.maestro/bin)"
[ -n "${JAVA_HOME:-}" ] || fail_setup "set JAVA_HOME to a JDK 17 (Maestro)"
export JAVA_HOME
command -v jq > /dev/null || fail_setup "jq not found"
platform_tools
[ -e "$DEBUG_BINARY" ] && [ -f "$DEBUG_BINARY.record" ] \
    || fail_setup "no debug binary $DEBUG_BINARY with its record: run e2e-native/build-binaries.sh $PLATFORM debug"
[ -d "$FIXTURE/node_modules" ] || fail_setup "the fixture has no node_modules: run pnpm install --frozen-lockfile in $FIXTURE"

echo "== the scratch server"
(cd "$REPO" && cargo build --release -p ferrobase --example native_dev_spike) || fail_setup "the build of the example native_dev_spike failed"

echo "== device"
cleanup() {
    app_unwatch
    stream_server_stop
    stream_close
    log_reader_stop
    [ -z "${DEVICE:-}" ] || device_stop
}
trap cleanup EXIT
device_start
echo "device $DEVICE (started by this run: $STARTED_DEVICE)"
mkdir -p "$RUN/copy"
if [ "$PLATFORM" = ios ]; then
    cp -R "$DEBUG_BINARY" "$RUN/copy/Fixture.app"
    install_clean "$RUN/copy"
    # The stock dev server address of a simulator (fact P1), written so that no older value of the app is read.
    xcrun simctl spawn "$DEVICE" defaults write "$APP_ID" RCT_jsLocation localhost:8081
else
    # -g grants the runtime permissions at the install. On API 37 a connection to the dev server asks for
    # ACCESS_LOCAL_NETWORK ("nearby devices"), and the prompt pauses the app before its bundle request. Maestro's
    # launchApp grants them in run.sh; this runner starts the app itself.
    adb_device uninstall "$APP_ID" > /dev/null 2>&1 || true
    adb_device install -g "$DEBUG_BINARY" > /dev/null
    adb_device reverse tcp:8081 tcp:8081 > /dev/null
fi

app_start() {
    if [ "$PLATFORM" = ios ]; then
        xcrun simctl launch "$DEVICE" "$APP_ID" > /dev/null
    else
        # -W returns when the activity has started (so app_pid finds the process).
        adb_device shell am start -W -n "$APP_ID/.MainActivity" > /dev/null
    fi
}
app_stop() {
    if [ "$PLATFORM" = ios ]; then
        xcrun simctl terminate "$DEVICE" "$APP_ID" > /dev/null 2>&1 || true
    else
        adb_device shell am force-stop "$APP_ID"
    fi
}

# server_run <name> [--fail]: a new stream, the server with a new nonce, then the app and its watcher. Returns 1 when
# the server or the app ended before the bundle answer ended.
server_run() {
    local name="$1"
    shift
    NONCE=$(uuidgen | tr 'A-Z' 'a-z')
    stream_open "$RUN/stream-$name"
    stream_server "$RUN/server-$name.jsonl" env FERROBASE_PUBLIC_E2E_NONCE="$NONCE" "$SPIKE" --app "$FIXTURE" --platform "$PLATFORM" --port 8081 "$@"
    wait_event '.listening' '.failed' || { record FAIL "$name: the server did not start: $WAIT_FAILURE"; return 1; }
    app_start
    app_watch "$PLATFORM"
    wait_event ".served == \"$PLATFORM\"" || { record FAIL "$name: no bundle answer ended: $WAIT_FAILURE"; return 1; }
}

# status_check <name>: the binary asked for /status before its bundle (fact P3), as the server's request lines show.
status_check() {
    local first
    first=$(jq -r 'select(.request) | .request' "$RUN/server-$1.jsonl" | grep -m1 -E '^GET (/status|/index\.bundle)' || true)
    if [ "$first" = "GET /status" ]; then
        record ok "$1: the binary asked for /status before its bundle"
    else
        record FAIL "$1: no GET /status before the bundle request (first: ${first:-none})"
    fi
}

# maestro_flow <name> <MODE> <SHOT>
maestro_flow() {
    # Maestro writes a screenshot below its test output directory; the runner copies it to <SHOT>.png.
    if (cd "$RUN" && "$MAESTRO" --device "$DEVICE" test --test-output-dir "$RUN/maestro-$1" -e APP_ID="$APP_ID" -e MARK=1 \
        -e MODE="$2" -e SHOT="$3" "$HERE/maestro/dev-spike.yaml") > "$RUN/maestro-$1.log" 2>&1; then
        echo "  Maestro $1: passed"
        local shot
        shot=$(find "$RUN/maestro-$1" -name "$3.png" | head -1)
        [ -z "$shot" ] || cp "$shot" "$RUN/$3.png"
    else
        record FAIL "$1: the Maestro flow failed: $(grep -E 'FAILED|Assertion is false|not found' "$RUN/maestro-$1.log" | head -2 | tr '\n' ' ')"
    fi
}

log_reader_start
BEGIN="e2e-runner begin-spike $$"
BEGIN_TIME=$(date '+%Y-%m-%d %H:%M:%S')
runner_log "begin-spike $$" > /dev/null || fail_setup "cannot write the begin marker to the device log"

echo "== the bundle of the dev engine"
if server_run home; then
    status_check home
    maestro_flow home home home
    END="e2e-runner end-spike $$"
    runner_log "end-spike $$" > /dev/null
    if log_dump "$RUN/dump.txt" "$BEGIN_TIME" "$END" \
        && "${ASSERT[@]}" window "$RUN/dump.txt" "$BEGIN" "$END" "$RUN/home.log" > "$RUN/window.out" 2>&1; then
        status=0
        "${ASSERT[@]}" check home "$RUN/home.log" "line:^\\[fixture\\] start .* nonce=$NONCE\$" "noline:$ERRORS" \
            "line:^\\[fixture\\] dynamic-import " "line:^\\[fixture\\] mark 1\$" > "$RUN/check.out" 2>&1 || status=$?
        while IFS= read -r line; do
            case "$line" in
                "  ok "*) record ok "${line#  ok   }" ;;
                "  FAIL "*) record FAIL "${line#  FAIL }" ;;
            esac
        done < "$RUN/check.out"
        [ "$status" = 0 ] || [ "$status" = 3 ] || record FAIL "the log checker exited $status: $(tail -1 "$RUN/check.out")"
    else
        record FAIL "the device log of the step could not be read: $(tail -1 "$RUN/window.out" 2> /dev/null)"
    fi
    # The watcher: a read for a line that the server never writes ends when the app ends.
    app_stop
    if wait_event '.served == "never"'; then
        record FAIL "the read for a line that never comes ended with a match"
    elif [ "$(jq -r '.runner // empty' <<< "$WAIT_FAILURE")" = app-ended ]; then
        record ok "the end of the app ended the read: $WAIT_FAILURE"
    else
        record FAIL "the read ended with another line: $WAIT_FAILURE"
    fi
    app_unwatch
    app_start
    app_watch "$PLATFORM"
fi
app_unwatch
app_stop
stream_server_stop
stream_close

echo "== the red screen (--fail)"
if server_run red --fail; then
    status_check red
    # The flow asserts the message of the JSON error on the red screen.
    maestro_flow red red red
    [ -f "$RUN/red.png" ] || record FAIL "no screenshot red.png"
fi
app_unwatch
app_stop

echo "$PLATFORM: $PASSED checks ok, $FAILED failed" | tee -a "$RESULT"
# An explicit exit: else the status would be that of the last command of the EXIT trap.
if [ "$FAILED" = 0 ] && [ "$PASSED" = 7 ]; then exit 0; fi
exit 1
