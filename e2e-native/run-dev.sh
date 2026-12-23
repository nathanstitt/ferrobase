#!/bin/bash
# run-dev.sh <ios|android> [flow ...] — proves native dev mode (`ferrobase dev --native`) on the iOS simulator or the
# Android emulator: the stock debug binary of the fixture loads its bundle from the real dev server, and a change of
# a file of the app shows on the device. A local command, not CI.
#
# Usage (macOS; the caller's CARGO_HOME is used):
#   env CARGO_HOME=... JAVA_HOME=<JDK 17> e2e-native/run-dev.sh ios
#   env CARGO_HOME=... JAVA_HOME=<JDK 17> ANDROID_HOME=<Android SDK> e2e-native/run-dev.sh android
#   e2e-native/run-dev.sh ios start error         only these flows
# Flows (each has its own dev server, its own copy of the fixture app and its own data directory, and starts the app):
#   start    the binary loads its bundle from the dev server: the nonce of this run is in the start line, import() works,
#            the server has a `native` event (connected) with the debug fingerprint of the app and no warning, and a
#            `bundle` event for the platform
#   refresh  a change of a text of the lab is a Fast Refresh: the `applied` event says `refresh`, the new text shows, the
#            counter keeps its value, and the app has no new start line
#   hooks    a second `useState` in the counter is a Fast Refresh that starts the state of the counter again (count 0)
#   helper   a change of a module that is no component (lib/dev-helper.ts) is a Fast Refresh: the new value shows and the
#            counter keeps its value
#   error    a syntax error gives the `failed` event and an error on the screen; the fix is a Fast Refresh, and the
#            counter has the value that it had before the error
#   route    a new route file gives a reload, and the new route is in the sitemap and opens
#   class    a new class of a view (the style module and the component change) is a Fast Refresh: the view reports its new
#            place, the counter keeps its value, and the app has no new start line
#   server   a change of a rule of the schema starts the backend again; the app loads again and reads the rows of a
#            second client (lib/second-client.mjs) and of its own write
#   unused   a new file that no module uses (native-lab/notes.md) starts no build: the next edit of app/dev.tsx is a Fast
#            Refresh with no `failed` event, and the screen shows no error. Then an import of a file that is not there
#            gives a `failed` event, and the new file (lib/fresh-value.ts) repairs it with no edit of the importer
# Needs: Maestro (on PATH or in ~/.maestro/bin), python3, jq, node (the second client), cargo (it builds the release
# binary), the fixture's node_modules (`pnpm install --frozen-lockfile` in e2e-native/fixture), and the debug binary of
# e2e-native/build-binaries.sh <platform> debug. Device: lib/ios.sh and lib/android.sh.
#
# The device log is read as in run.sh: the runner writes markers into it, and the window between two markers is
# checked with lib/assert-log.py. The server's side is read from its event lines (stdout of `ferrobase dev`), with
# lib/wait.sh: each read ends on its line, on the end of the app or on the end of the server. No sleep, no deadline.
# Results: e2e-native/out/run-dev-<platform>/. The last line is `<platform>: <n> checks ok, <m> failed`.
set -euo pipefail

PLATFORM="${1:-}"
case "$PLATFORM" in
    ios | android) shift ;;
    *) echo "usage: e2e-native/run-dev.sh <ios|android> [flow ...]" >&2; exit 2 ;;
esac

HERE="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=lib/lock.sh
source "$HERE/lib/lock.sh"
device_lock "$PLATFORM" "$@"
REPO="$(cd "$HERE/.." && pwd)"
FIXTURE="$HERE/fixture"
RUN="$HERE/out/run-dev-$PLATFORM"
FB="$REPO/target/release/ferrobase"
APP_ID=org.ferrobase.e2e.fixture
# Alice, the user of the dev server and of the lab's connection: made with `ferrobase auth create-user` before each
# start (part 1c: the server makes no user), and signed in with her password by the lab (fixture/lib/dev-notes.ts).
USER_ID=0616C696365000000000000000
USER_EMAIL=alice@example.test
USER_PASSWORD='alice example password 1'
ASSERT=(python3 -I "$HERE/lib/assert-log.py")
# A dev bundle on Android can end a console.error line with the text "Error Stack:" (and the stack on the lines after it).
STACK='( Error Stack:)?'
ERRORS='View config (not found|getter)|both static and native view config are missing|Failed to find native component|Unhandled JS'

fail_setup() {
    echo "error: $*" >&2
    echo "$PLATFORM: setup failed, no flow ran" >&2
    exit 1
}

# shellcheck source=lib/ios.sh
source "$HERE/lib/$PLATFORM.sh"
ERRORS="$ERRORS|$APP_FATAL"
# shellcheck source=lib/wait.sh
source "$HERE/lib/wait.sh"
# shellcheck source=lib/fixture.sh
source "$HERE/lib/fixture.sh"
# shellcheck source=lib/record.sh
source "$HERE/lib/record.sh"
# shellcheck source=lib/dev-port.sh
source "$HERE/lib/dev-port.sh"

# A run that was killed with `kill -9` left its edits in the fixture, and a marker for each: put those files back before
# this run reads them. A fixture file that differs from HEAD with no marker is the edit of a developer: the run stops.
fixture_reset "$FIXTURE" || fail_setup "the fixture is not clean (the lines above name the file); no edit of yours was changed"

ALL_FLOWS=(start refresh hooks helper error route class server unused)
# The checks of each flow: the runner's own (events and Maestro) and the lines of the log checker. A different number
# is a failed run.
expected_checks() {
    case "$1" in
        start) echo 8 ;;
        refresh) echo 10 ;;
        hooks) echo 10 ;;
        helper) echo 11 ;;
        error) echo 12 ;;
        route) echo 7 ;;
        class) echo 10 ;;
        server) echo 11 ;;
        unused) echo 14 ;;
        *) echo 0 ;;
    esac
}
FLOWS=("$@")
[ ${#FLOWS[@]} -gt 0 ] || FLOWS=("${ALL_FLOWS[@]}")
for flow in "${FLOWS[@]}"; do
    [ "$(expected_checks "$flow")" != 0 ] || { echo "unknown flow: $flow (flows: ${ALL_FLOWS[*]})" >&2; exit 2; }
done

echo "== tools"
[ "$(uname -s)" = Darwin ] || fail_setup "run-dev.sh runs on macOS only"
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
command -v jq > /dev/null || fail_setup "jq not found"
command -v node > /dev/null || fail_setup "node not found (the second client of the flow server)"
platform_tools

echo "== the fixture"
# Each file that a flow reads or changes. A missing file is a setup error before any device starts.
for file in app/dev.tsx app/_layout.tsx lib/dev-helper.ts lib/dev-notes.ts lib/server-url.ts packages/notes/schema.ts \
    packages/notes/migrations/0001_init.sql; do
    [ -f "$FIXTURE/$file" ] || fail_setup "$file is not in the fixture"
done
for file in dev-files/extra.tsx lib/second-client.mjs maestro/dev-start.yaml maestro/dev-refresh.yaml maestro/dev-hooks.yaml \
    maestro/dev-helper.yaml maestro/dev-error.yaml maestro/dev-route.yaml maestro/dev-class.yaml maestro/dev-server.yaml; do
    [ -f "$HERE/$file" ] || fail_setup "$file is not in e2e-native"
done
for file in "${FIXTURE_ADDED_FILES[@]}"; do
    [ ! -e "$FIXTURE/$file" ] || fail_setup "$file is in the fixture: a flow adds it"
done
[ -d "$FIXTURE/node_modules" ] || fail_setup "the fixture has no node_modules: run pnpm install --frozen-lockfile in $FIXTURE"
[ -e "$DEBUG_BINARY" ] && [ -f "$DEBUG_BINARY.record" ] \
    || fail_setup "no debug binary $DEBUG_BINARY with its record: run e2e-native/build-binaries.sh $PLATFORM debug"

echo "== the release binary"
(cd "$REPO" && cargo build --release -p ferrobase) || fail_setup "the build of target/release/ferrobase failed"

echo "== the debug binary's record"
# The record of build-binaries.sh (lib/record.sh) must equal the record of the sources: the fingerprint and, on
# Android, the files of the debug network overlay, which are no input of the fingerprint.
RV=$(env PATH=/usr/bin:/bin "$FB" fingerprint --app "$FIXTURE" --platform "$PLATFORM" --configuration debug) \
    || fail_setup "cannot compute the fingerprint of the fixture"
mkdir -p "$HERE/out"
binary_record "$PLATFORM" "$RV" "$FIXTURE/e2e-network/debug" debug > "$HERE/out/run-dev-$PLATFORM.record" \
    || fail_setup "cannot compute the record of the debug binary"
cmp -s "$DEBUG_BINARY.record" "$HERE/out/run-dev-$PLATFORM.record" \
    || fail_setup "the debug binary is stale: its record differs from the sources (first: \
$(diff "$DEBUG_BINARY.record" "$HERE/out/run-dev-$PLATFORM.record" | grep -m1 '^[<>]')); run e2e-native/build-binaries.sh $PLATFORM debug"

rm -rf "$RUN"
mkdir -p "$RUN"
RESULT="$RUN/result.txt"
: > "$RESULT"
PASSED=0
FAILED=0
FLOW_PASSED=0
record() { # record <ok|FAIL> <text>
    if [ "$1" = ok ]; then
        PASSED=$((PASSED + 1))
        FLOW_PASSED=$((FLOW_PASSED + 1))
    else
        FAILED=$((FAILED + 1))
    fi
    printf '  %-4s %s\n' "$1" "$2" | tee -a "$RESULT"
}
# record_checks <file>: records each ok and FAIL line of an output of assert-log.py check.
record_checks() {
    while IFS= read -r line; do
        case "$line" in
            "  ok "*) record ok "${line#  ok   }" ;;
            "  FAIL "*) record FAIL "${line#  FAIL }" ;;
        esac
    done < "$1"
}

echo "== device"
# The EXIT trap below calls it; shellcheck 0.11 does not count a trap as a call.
# shellcheck disable=SC2329
cleanup() {
    app_unwatch
    stream_server_stop
    unreverse
    # A run that ended in the middle of a flow: the fixture's files go back.
    fixture_restore
    stream_close
    log_reader_stop
    [ -z "${DEVICE:-}" ] || device_stop
}
trap cleanup EXIT
CHANGED_FILES=()
D="$RUN"
device_start
echo "device $DEVICE (started by this run: $STARTED_DEVICE)"
mkdir -p "$RUN/copy"
if [ "$PLATFORM" = ios ]; then
    cp -R "$DEBUG_BINARY" "$RUN/copy/Fixture.app"
    install_clean "$RUN/copy"
else
    # -g grants the runtime permissions at the install: on API 37 a connection to the dev server asks for
    # ACCESS_LOCAL_NETWORK, and the prompt pauses the app before its bundle request.
    adb_device uninstall "$APP_ID" > /dev/null 2>&1 || true
    adb_device install -g "$DEBUG_BINARY" > /dev/null
fi

# point_app <port>: at its next start, the stopped app asks the dev server on <port> of the host for its bundle. The
# device side has the same port as the host side: the guard of the dev server accepts only a Host with the listener's
# own port, and the app's sync URL is the origin of its bundle, so `adb reverse tcp:8081 tcp:<port>` cannot work.
# The setting stays after the run (`RCT_jsLocation` on iOS, `debug_http_host` on Android), for the fixture app only:
# no cleanup restores it, as the next run installs the app again (Android: uninstall first) and writes it again.
point_app() {
    if [ "$PLATFORM" = ios ]; then
        # For the domain of the app only (never NSGlobalDomain, and never another simulator than the one that this run
        # found).
        xcrun simctl spawn "$DEVICE" defaults write "$APP_ID" RCT_jsLocation "localhost:$1"
        return
    fi
    # Set before the reverse: a signal between the two must not leave a reverse that unreverse does not know.
    REVERSED_PORT="$1"
    adb_device reverse "tcp:$1" "tcp:$1" > /dev/null || return 1
    # The preference `debug_http_host` of the debug app (with no preference the emulator asks 10.0.2.2:8081). Written
    # while the app is stopped, so that the app does not write its own copy over it.
    local prefs="shared_prefs/${APP_ID}_preferences.xml" written
    android_dev_host_prefs "localhost:$1" | adb_device shell "run-as $APP_ID sh -c 'mkdir -p shared_prefs && cat > $prefs'" \
        || return 1
    # Read whole, then matched: `adb | grep -q` can end adb with SIGPIPE, a failure under pipefail.
    written=$(adb_device shell "run-as $APP_ID cat $prefs") || return 1
    [[ "$written" == *">localhost:$1<"* ]]
}
# unreverse: removes the adb reverse of point_app.
unreverse() {
    [ -n "${REVERSED_PORT:-}" ] || return 0
    adb_device reverse --remove "tcp:$REVERSED_PORT" > /dev/null 2>&1 || true
    REVERSED_PORT=
}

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

log_reader_start

# ---- one flow ----------------------------------------------------------------------------------------------------

# flow_begin <flow>: the dev server of the fixture app with a new nonce and data directory, and the app. The flows
# change the fixture's own files (the build refuses a copy of the app: the scan of the copy's node_modules runs past
# the time limit of the uniwind step); `fixture_restore` puts them back at the end of each flow and of the run.
flow_begin() {
    FLOW="$1"
    D="$RUN/$FLOW"
    APPDIR="$FIXTURE"
    FLOW_PASSED=0
    rm -rf "$D"
    mkdir -p "$D/data" "$D/orig"
    CHANGED_FILES=()
    NONCE=$(uuidgen | tr '[:upper:]' '[:lower:]')
    stream_open "$D/stream"
    # The direct path of create-user needs a public URL to load the settings, and stores no URL. The port of the dev
    # server is not known before the server starts.
    printf '%s\n' "$USER_PASSWORD" | "$FB" auth create-user --data "$D/data" --app "$APPDIR" --public-url http://127.0.0.1 \
        --id "$USER_ID" --email "$USER_EMAIL" --role member --name Alice --password-stdin > /dev/null 2> "$D/create-user.err" || {
        record FAIL "$FLOW: ferrobase auth create-user failed: $(cat "$D/create-user.err")"
        flow_end
        return 1
    }
    stream_server "$D/server.jsonl" env FERROBASE_PUBLIC_E2E_NONCE="$NONCE" "$FB" dev --app "$APPDIR" --data "$D/data" \
        --port 0 --native "$PLATFORM"
    if ! wait_event '.event == "ready"'; then
        record FAIL "$FLOW: the dev server did not start: $WAIT_FAILURE"
        flow_end
        return 1
    fi
    # The ready line as the stream gave it (wait_event), not a later read of server.jsonl: tee can write the stream
    # before the file.
    READY_LINE="$WAIT_MATCH"
    # The first build of the platform must be good (the ready line says it), or no app can load a bundle.
    if [ "$(jq -r --arg p "$PLATFORM" '.native[] | select(.platform == $p) | .state' <<< "$READY_LINE")" != ok ]; then
        # The stream has each line up to the ready line, so it has the failed events of the first build.
        record FAIL "$FLOW: the first build of $PLATFORM failed: $(jq -cn 'first(inputs | select(.event == "failed"))' "$D/stream" | cut -c1-600)"
        flow_end
        return 1
    fi
    if ! DEV_PORT=$(dev_ready_port "$READY_LINE"); then
        record FAIL "$FLOW: the ready line gives no port: $(jq -c '.url' <<< "$READY_LINE")"
        flow_end
        return 1
    fi
    if ! point_app "$DEV_PORT"; then
        record FAIL "$FLOW: the app could not be pointed at the dev server on port $DEV_PORT"
        flow_end
        return 1
    fi
    echo "  $FLOW: the dev server listens on port $DEV_PORT"
    BEGIN_TIME=$(date '+%Y-%m-%d %H:%M:%S')
    marker begin
    app_start
    app_watch "$PLATFORM"
    if ! wait_event ".event == \"native\" and .state == \"connected\" and .platform == \"$PLATFORM\""; then
        record FAIL "$FLOW: the app did not connect to the dev socket: $WAIT_FAILURE"
        flow_end
        return 1
    fi
}

# marker <name>: a line in the device log. A window is the lines between two markers.
marker() {
    runner_log "$FLOW-$1 $$" > /dev/null || { record FAIL "$FLOW: the marker $1 could not be written"; return 1; }
}
MARKER_TEXT() { printf 'e2e-runner %s-%s %s' "$FLOW" "$1" "$$"; }

# flow_dump: the end marker, and the dump of the device log of the flow.
flow_dump() {
    marker end
    DUMP_OK=1
    if ! log_dump "$D/dump.txt" "$BEGIN_TIME" "$(MARKER_TEXT end)"; then
        record FAIL "$FLOW: the device log could not be read"
        DUMP_OK=0
    fi
}

# window <from marker> <to marker> <name>: the lines between two markers, in $D/<name>.log.
window() {
    if "${ASSERT[@]}" window "$D/dump.txt" "$(MARKER_TEXT "$1")" "$(MARKER_TEXT "$2")" "$D/$3.log" > "$D/$3.out" 2>&1; then
        return 0
    fi
    record FAIL "$FLOW: the window $3 could not be cut: $(tail -1 "$D/$3.out")"
    return 1
}

# checks <window name> <check>...: runs the log checker on the window and records its lines.
checks() {
    local name="$1" status=0
    shift
    "${ASSERT[@]}" check "$FLOW-$name" "$D/$name.log" "$@" > "$D/$name.check" 2>&1 || status=$?
    record_checks "$D/$name.check"
    [ "$status" = 0 ] || [ "$status" = 3 ] || record FAIL "$FLOW: the log checker exited $status: $(tail -1 "$D/$name.check")"
}

# maestro <flow file> <step> [mark]: one part of a Maestro flow. Sets MAESTRO_OK; records one check.
maestro() {
    local file="$1" step="$2" mark="${3:-1}" label="$FLOW: the screen shows the $2 state"
    # MAESTRO_DRIVER_STARTUP_TIMEOUT is the hang guard of Maestro's own wait for its XCTest driver, and nothing more: it
    # only fails a driver that hangs ("iOS driver not ready in time"). It is no tolerance for a loaded host, and no flow
    # waits on it.
    if (cd "$D" && MAESTRO_DRIVER_STARTUP_TIMEOUT=600000 maestro_on_device test --test-output-dir "$D/maestro-$step" -e APP_ID="$APP_ID" -e MARK="$mark" \
        -e STEP="$step" "$HERE/maestro/$file") > "$D/maestro-$step.log" 2>&1; then
        record ok "$label"
    else
        record FAIL "$label: $(grep -E 'FAILED|Assertion is false|not found' "$D/maestro-$step.log" | head -2 | tr '\n' ' ')"
        # The state of the device at the failure, for the one who reads the result.
        if [ "$PLATFORM" = android ]; then
            adb_device logcat -d -t 300 > "$D/diag-$step-logcat.txt" 2>&1 || true
            adb_device shell dumpsys window windows 2>&1 | grep -E 'mCurrentFocus|mFocusedApp|Window #' > "$D/diag-$step-windows.txt" || true
        fi
    fi
}

# edit <file of the fixture> <from> <to>: a change of the text of a file, as an editor does. The first change of a file
# keeps the original in $D/orig.
edit() {
    if [ ! -e "$D/orig/$1" ]; then
        # The marker comes before the change: a run that is killed in between leaves it, and the next run restores the file.
        fixture_mark "$FIXTURE" "$1" || fail_setup "edit: the marker of $1 was not written"
        mkdir -p "$D/orig/$(dirname "$1")"
        cp "$APPDIR/$1" "$D/orig/$1"
        CHANGED_FILES+=("$1")
    fi
    python3 -I - "$APPDIR/$1" "$2" "$3" << 'PY' || fail_setup "edit: $1 has no text $2"
import sys
path, old, new = sys.argv[1:4]
text = open(path, encoding='utf-8').read()
if old not in text:
    sys.exit(1)
open(path, 'w', encoding='utf-8').write(text.replace(old, new, 1))
PY
    # The hash of the text that the runner wrote: a reset after a kill keeps a file that a developer changed since.
    fixture_record "$FIXTURE" "$1" || fail_setup "edit: the hash of $1 was not recorded"
}

# fixture_restore: the files that the flow changed go back, and the files that it added go away.
fixture_restore() {
    local file
    for file in ${CHANGED_FILES[@]+"${CHANGED_FILES[@]}"}; do
        cp "$D/orig/$file" "$FIXTURE/$file"
        fixture_unmark "$FIXTURE" "$file"
    done
    CHANGED_FILES=()
    for file in "${FIXTURE_ADDED_FILES[@]}"; do
        fixture_remove_added "$FIXTURE" "$file"
        fixture_unmark "$FIXTURE" "$file"
    done
}

# add <file of the fixture> <text>: a new file of the fixture, as an editor writes it. The marker comes before the file,
# and the hash of its text after it (as in `edit`); `fixture_restore` removes it.
add() {
    fixture_mark "$FIXTURE" "$1" || fail_setup "add: the marker of $1 was not written"
    mkdir -p "$(dirname "$FIXTURE/$1")"
    printf '%s\n' "$2" > "$FIXTURE/$1"
    fixture_record "$FIXTURE" "$1" || fail_setup "add: the hash of $1 was not recorded"
}

# built <file> <action>: the next `built` event of this platform that has <file> in `changed` has the action.
built() {
    local file="$1" want="$2" line
    if ! wait_event ".event == \"built\" and .platform == \"$PLATFORM\" and ((.changed // []) | index(\"$file\")) != null" \
        ".event == \"failed\" and .platform == \"$PLATFORM\""; then
        record FAIL "$FLOW: no build for $file: $WAIT_FAILURE"
        return 1
    fi
    line=$(jq -c "select(.event == \"built\" and .platform == \"$PLATFORM\" and ((.changed // []) | index(\"$file\")) != null)" "$D/server.jsonl" | tail -1)
    if [ "$(jq -r .action <<< "$line")" = "$want" ]; then
        record ok "$FLOW: the build of $file has the action $want"
    else
        record FAIL "$FLOW: the build of $file has the action $(jq -r .action <<< "$line"), not $want"
    fi
}

# applied <result>: the next `applied` event of this platform has the result (the app did what the server said).
applied() {
    if wait_event ".event == \"applied\" and .platform == \"$PLATFORM\" and .result == \"$1\"" \
        ".event == \"applied\" and .platform == \"$PLATFORM\" and .result != \"$1\""; then
        record ok "$FLOW: the app reported the result $1"
        [ "$1" != reload ] || reconnected
    else
        record FAIL "$FLOW: the app did not report the result $1: $WAIT_FAILURE"
    fi
}

# reconnected: after a reload the app runs again, and its new context says hello on the dev socket. A flow step that
# reads the screen starts after that line (else it reads the screen of the context that ends).
reconnected() {
    wait_event ".event == \"native\" and .state == \"connected\" and .platform == \"$PLATFORM\"" \
        || record FAIL "$FLOW: the app did not connect again after the reload: $WAIT_FAILURE"
}

# flow_end: the checks of the count, and the stop of the app and the server.
flow_end() {
    local want
    want=$(expected_checks "$FLOW")
    app_unwatch
    app_stop
    stream_server_stop
    unreverse
    stream_close
    fixture_restore
    if [ "$FLOW_PASSED" = "$want" ]; then
        echo "  $FLOW: $FLOW_PASSED checks" | tee -a "$RESULT"
    else
        record FAIL "$FLOW: $FLOW_PASSED checks passed, $want expected"
    fi
}

# ---- the flows ---------------------------------------------------------------------------------------------------

flow_start() {
    flow_begin start || return 0
    if maestro dev-start.yaml run 1; then :; fi
    flow_dump
    # The server's lines: the app asked for the bundle of its platform, and said hello on the dev socket.
    if [ "$(jq -r "select(.event == \"bundle\" and .platform == \"$PLATFORM\") | .bytes" "$D/server.jsonl" | head -1)" -gt 0 ] 2> /dev/null; then
        record ok "start: the server answered a bundle request of $PLATFORM"
    else
        record FAIL "start: no bundle event of $PLATFORM with bytes"
    fi
    if [ "$(jq -r "select(.event == \"native\" and .state == \"connected\" and .platform == \"$PLATFORM\") | .warning // \"none\"" "$D/server.jsonl" | head -1)" = none ]; then
        record ok "start: the app connected to the dev socket, and the server had no warning about it"
    else
        record FAIL "start: no native event of $PLATFORM without a warning"
    fi
    # The debug binary reports its runtime version, which the build step set to the debug fingerprint of the app
    # (part 5e, Task 36): the event carries it, and it is the value that `ferrobase fingerprint --configuration debug` gave.
    FP=$(jq -r "select(.event == \"native\" and .state == \"connected\" and .platform == \"$PLATFORM\") | .fingerprint // \"none\"" "$D/server.jsonl" | head -1)
    if [ "$FP" = "$RV" ]; then
        record ok "start: the native event has the fingerprint of the debug binary ($RV)"
    else
        record FAIL "start: the native event has the fingerprint '$FP', not the debug fingerprint $RV"
    fi
    if [ "$DUMP_OK" = 1 ] && window begin end all; then
        checks all "line:^\\[fixture\\] start .* nonce=$NONCE label=[^ ]*$STACK\$" "noline:$ERRORS" "line:^\\[fixture\\] dynamic-import " "line:^\\[fixture\\] mark 1$STACK\$"
    fi
    flow_end
}

flow_refresh() {
    flow_begin refresh || return 0
    maestro dev-refresh.yaml before
    marker changed
    edit app/dev.tsx DEV_LAB_TEXT_A DEV_LAB_TEXT_B
    built app/dev.tsx refresh
    applied refresh
    maestro dev-refresh.yaml after 1
    flow_dump
    if [ "$DUMP_OK" = 1 ] && window begin changed before && window changed end after; then
        checks before "line:^\\[fixture\\] start .* nonce=$NONCE label=[^ ]*$STACK\$" "line:^\\[fixture\\] dev-lab mounted 1$STACK\$"
        # No reload: no new start line, and the app does not mount the lab again (a mount line of any number is new).
        checks after "noline:^\\[fixture\\] start " "noline:^\\[fixture\\] dev-lab mounted " "line:^\\[fixture\\] mark 1$STACK\$" "noline:$ERRORS"
    fi
    flow_end
}

flow_hooks() {
    flow_begin hooks || return 0
    maestro dev-hooks.yaml before
    marker changed
    edit app/dev.tsx 'const [count, setCount] = useState(0)' 'const [count, setCount] = useState(0)
    const [other] = useState(0)
    void other'
    built app/dev.tsx refresh
    applied refresh
    maestro dev-hooks.yaml after 1
    flow_dump
    if [ "$DUMP_OK" = 1 ] && window begin changed before && window changed end after; then
        checks before "line:^\\[fixture\\] start .* nonce=$NONCE label=[^ ]*$STACK\$" "line:^\\[fixture\\] dev-lab mounted 1$STACK\$"
        # Only the counter starts its state again: the lab does not mount again.
        checks after "noline:^\\[fixture\\] start " "noline:^\\[fixture\\] dev-lab mounted " "line:^\\[fixture\\] mark 1$STACK\$" "noline:$ERRORS"
    fi
    flow_end
}

flow_helper() {
    flow_begin helper || return 0
    maestro dev-helper.yaml before
    marker changed
    edit lib/dev-helper.ts HELPER_A HELPER_B
    built lib/dev-helper.ts refresh
    applied refresh
    maestro dev-helper.yaml after 1
    flow_dump
    if [ "$DUMP_OK" = 1 ] && window begin changed before && window changed end after; then
        checks before "line:^\\[fixture\\] start .* nonce=$NONCE label=[^ ]*$STACK\$" "line:^\\[fixture\\] dev-lab mounted 1$STACK\$"
        # The symbolicated stack of the error of the changed module names the line of its `throw` in the source file, which
        # the patch's map gives.
        local throw_line
        throw_line=$(grep -n "throw new Error('N6_DEVICE')" "$FIXTURE/lib/dev-helper.ts" | head -1 | cut -d: -f1)
        checks after "noline:^\\[fixture\\] start " "noline:^\\[fixture\\] dev-lab mounted " "line:^\\[fixture\\] mark 1$STACK\$" \
            "line:^\\[fixture\\] dev-stack lib/dev-helper\\.ts:${throw_line:-0}$STACK\$" "noline:$ERRORS"
    fi
    flow_end
}

flow_error() {
    flow_begin error || return 0
    maestro dev-error.yaml before
    marker broken
    edit app/dev.tsx "export default function DevLab" "export default function DevLab ) ("
    if wait_event ".event == \"failed\" and .platform == \"$PLATFORM\""; then
        record ok "error: the server gave a failed event for the syntax error"
    else
        record FAIL "error: no failed event: $WAIT_FAILURE"
    fi
    if [ "$(jq -r "select(.event == \"failed\" and .platform == \"$PLATFORM\") | .errors[0].file // empty" "$D/server.jsonl" | head -1)" = app/dev.tsx ]; then
        record ok "error: the failed event names app/dev.tsx"
    else
        record FAIL "error: the failed event does not name app/dev.tsx"
    fi
    maestro dev-error.yaml red
    marker fixed
    edit app/dev.tsx "export default function DevLab ) (" "export default function DevLab"
    built app/dev.tsx refresh
    applied refresh
    maestro dev-error.yaml fixed 1
    flow_dump
    if [ "$DUMP_OK" = 1 ] && window begin broken before && window fixed end after; then
        checks before "noline:$ERRORS" "line:^\\[fixture\\] dev-lab mounted "
        # The error did not reload the app, and its fix does not: no new start line.
        checks after "line:^\\[fixture\\] mark 1$STACK\$" "noline:^\\[fixture\\] start " "noline:^\\[fixture\\] dev-lab mounted "
    fi
    flow_end
}

flow_route() {
    flow_begin route || return 0
    maestro dev-route.yaml before
    marker added
    fixture_mark "$FIXTURE" app/extra.tsx || fail_setup "the marker of app/extra.tsx was not written"
    cp "$HERE/dev-files/extra.tsx" "$FIXTURE/app/extra.tsx"
    fixture_record "$FIXTURE" app/extra.tsx || fail_setup "the hash of app/extra.tsx was not recorded"
    built app/extra.tsx reload
    reconnected
    maestro dev-route.yaml after 1
    flow_dump
    if [ "$DUMP_OK" = 1 ] && window begin added before && window added end after; then
        checks before "line:^\\[fixture\\] start .* nonce=$NONCE label=[^ ]*$STACK\$" "noline:$ERRORS"
        checks after "count:1:^\\[fixture\\] start .* nonce=$NONCE label=[^ ]*$STACK\$" "line:^\\[fixture\\] mark 1$STACK\$"
    fi
    flow_end
}

flow_class() {
    flow_begin class || return 0
    maestro dev-class.yaml before
    marker changed
    edit app/dev.tsx 'className="p-4 bg-amber-300"' 'className="p-4 pt-[37px] bg-amber-300"'
    built app/dev.tsx refresh
    applied refresh
    maestro dev-class.yaml after 1
    flow_dump
    if [ "$DUMP_OK" = 1 ] && window begin changed before && window changed end after; then
        # The child of the box is at the top padding: 16 (p-4), then 37 (pt-[37px]).
        checks before "line:^\\[fixture\\] dev-pad 16$STACK\$"
        checks after "line:^\\[fixture\\] dev-pad 37$STACK\$" "noline:^\\[fixture\\] start " "noline:^\\[fixture\\] dev-lab mounted " "line:^\\[fixture\\] mark 1$STACK\$" "noline:$ERRORS"
    fi
    flow_end
}

flow_server() {
    flow_begin server || return 0
    maestro dev-server.yaml before
    marker restarted
    edit packages/notes/schema.ts "eq(user.role, 'admin')" "eq(user.role, 'owner')"
    if wait_event '.event == "backend" and .state == "restarted"' '.event == "backend" and .state != "restarted"'; then
        record ok "server: the backend started again with the new rule"
    else
        record FAIL "server: the backend did not start again: $WAIT_FAILURE"
    fi
    reconnected
    maestro dev-server.yaml reloaded
    local url
    url=$(jq -r '.url' <<< "$READY_LINE")
    if node "$HERE/lib/second-client.mjs" "ws://${url#http://}/ws" "$USER_ID" "$USER_EMAIL" "$USER_PASSWORD" "second client" > "$D/second.json" 2>&1; then
        record ok "server: a second client wrote a note: $(cat "$D/second.json")"
    else
        record FAIL "server: the second client failed: $(cat "$D/second.json")"
    fi
    maestro dev-server.yaml second 1
    flow_dump
    if [ "$DUMP_OK" = 1 ] && window begin restarted before && window restarted end after; then
        checks before "line:^\\[fixture\\] dev-notes rows=0$STACK\$" "noline:$ERRORS"
        checks after "line:^\\[fixture\\] dev-notes rows=1$STACK\$" "line:^\\[fixture\\] dev-notes rows=2$STACK\$" "line:^\\[fixture\\] mark 1$STACK\$" "noline:$ERRORS"
    fi
    flow_end
}

flow_unused() {
    flow_begin unused || return 0
    # The lab first: app/dev.tsx is the module of a route that only a tap opens. Before that tap the module has not run,
    # so a refresh of it changes nothing and the app reports `none` (rule 3 of spec 11).
    maestro dev-error.yaml before
    marker written
    local from failed
    from=$(wc -l < "$D/server.jsonl")
    # A file that no module uses: the engine would scan it as an entry, and that build fails (G40).
    add native-lab/notes.md '# Notes of the lab: no module imports this file.'
    edit app/dev.tsx DEV_LAB_TEXT_A DEV_LAB_TEXT_B
    built app/dev.tsx refresh
    applied refresh
    # The server's lines from the new file to the build of the edit: no `failed` event of this platform.
    failed=$(tail -n +"$((from + 1))" "$D/server.jsonl" | jq -n --arg p "$PLATFORM" \
        '[inputs | select(.platform == $p)]
         | (map(.event == "built" and ((.changed // []) | index("app/dev.tsx")) != null) | index(true)) as $end
         | .[:$end] | map(select(.event == "failed")) | length')
    if [ "$failed" = 0 ]; then
        record ok "unused: no failed event of $PLATFORM for native-lab/notes.md"
    else
        record FAIL "unused: $failed failed event(s) of $PLATFORM after native-lab/notes.md: $(tail -n +"$((from + 1))" "$D/server.jsonl" | jq -c 'select(.event == "failed")' | head -1 | cut -c1-600)"
    fi
    marker broken
    # A side-effect import: the transform keeps it, so the resolve of the missing file fails.
    edit app/dev.tsx "export default function DevLab" "import '../lib/fresh-value'

export default function DevLab"
    if wait_event ".event == \"failed\" and .platform == \"$PLATFORM\""; then
        record ok "unused: the server gave a failed event for the import of a missing file"
    else
        record FAIL "unused: no failed event for the import of a missing file: $WAIT_FAILURE"
    fi
    marker fixed
    # The repair: the file that the failed import names. The importer does not change.
    add lib/fresh-value.ts "export const freshValue = 'fresh'"
    built lib/fresh-value.ts refresh
    applied refresh
    maestro dev-error.yaml fixed 1
    flow_dump
    if [ "$DUMP_OK" = 1 ] && window begin broken before && window fixed end after; then
        checks before "line:^\\[fixture\\] start .* nonce=$NONCE label=[^ ]*$STACK\$" "line:^\\[fixture\\] dev-lab mounted " "noline:$ERRORS"
        # The repair is a Fast Refresh: no new start line, and the lab does not mount again.
        checks after "line:^\\[fixture\\] mark 1$STACK\$" "noline:^\\[fixture\\] start " "noline:^\\[fixture\\] dev-lab mounted "
    fi
    flow_end
}

echo "== flows: ${FLOWS[*]}"
for flow in "${FLOWS[@]}"; do
    echo "== $flow"
    # A call by name, not "flow_$flow": shellcheck sees each flow (and each helper that a flow calls) as used.
    case "$flow" in
        start) flow_start ;;
        refresh) flow_refresh ;;
        hooks) flow_hooks ;;
        helper) flow_helper ;;
        error) flow_error ;;
        route) flow_route ;;
        class) flow_class ;;
        server) flow_server ;;
        unused) flow_unused ;;
    esac
done

echo "$PLATFORM: $PASSED checks ok, $FAILED failed" | tee -a "$RESULT"
# The status of the script is that of its last command: the EXIT trap does not change it.
[ "$FAILED" = 0 ]
