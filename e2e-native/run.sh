#!/bin/bash
# run.sh <ios|android> [flow ...] — proves the bundle of `ferrobase build-native` in the fixture's release binary on
# the iOS simulator or the Android emulator, with Maestro flows and the app's log. A local command, not CI.
#
# Usage (macOS):
#   JAVA_HOME=<JDK 17> e2e-native/run.sh ios
#   JAVA_HOME=<JDK 17> ANDROID_HOME=<Android SDK> e2e-native/run.sh android
#   e2e-native/run.sh ios smoke gesture        only these flows (names below)
#   e2e-native/run.sh ios ota                  the OTA updates against `ferrobase serve` (lib/ota.sh; alone)
# Flows: smoke native-views gesture styled assets depfix memo worklet location deep-link q6 sqlite queue packages
# safe-area live files files-save (q6 = the 13 uniwind steps; safe-area = One's <Stack> and <Tabs> with One's copy of
# the safe area package; live = a live query of @tanstack/react-db with the app's @tanstack/db through a tsconfig
# alias; memo = the React Compiler lab page with the compiler on, then with the compiler off; sqlite = two steps of
# op-sqlite, the second after a stop of the app; queue = two steps of the offline write queue on SQLite:
# writes with no server, then a start of the app with the runner's server; packages = the nav entry, the help topic
# and the route of the fixture's package notes; files = two steps of downloadToFile against lib/files-server.py: the
# cases of maestro/files.yaml, then a JS reload during a download; files-save = saveFile through the system dialog,
# and the runner checks the SHA-256 of the saved file on the device and deletes it). The flow ota must be the only
# flow of its run: it has its own bundles, servers and checks (the header of lib/ota.sh); the steps below from 2 on are
# those of the other flows.
# The flows files and files-save start the test server lib/files-server.py (two origins on ports from the system) at
# their first step and stop it at the end of the run; the app gets origin A in its start link (maestro/files-open.yaml).
# Needs: Maestro (on PATH or in ~/.maestro/bin), python3, cargo (the caller's CARGO_HOME), the fixture's
# node_modules (`pnpm install --frozen-lockfile` in e2e-native/fixture), the example app's node_modules (the default
# update server and the server of the flow queue are `ferrobase serve` of example/), and the release binary of
# e2e-native/build-binaries.sh <platform>. Device: lib/ios.sh and lib/android.sh (environment variables there).
# Other devices of the machine (lib/maestro.sh): on iOS Maestro cannot reach any adb or emulator port. On Android,
# Maestro 2.6.1 asks each device of the adb server on port 5037 for its properties before it takes the run's device,
# so an Android run talks to the emulators of other sessions too. There is no clean way to stop this: Maestro's adb
# library has the server port 5037 fixed (ANDROID_ADB_SERVER_PORT is not read), and a private adb server would
# connect to each emulator of the machine as well.
#
# What it does:
#  1. Builds target/release/ferrobase when a source of crates/ or the Hermes compiler is newer than it.
#  2. Runs `ferrobase fingerprint` and `ferrobase build-native` for the fixture with PATH=/usr/bin:/bin and no other
#     environment than TMPDIR, FERROBASE_PUBLIC_E2E_NONCE and FERROBASE_PUBLIC_E2E_SERVER (it stops when node, bun,
#     deno, npm, npx or pnpm is on that PATH): no Node in the build. The nonce is new for each run; the build inlines
#     it into the bundle's code, and the app logs it in its start line: so the checks prove that the running app
#     executes THIS run's bundle. The server value is the WebSocket address of the server of the flow queue: the
#     port of the runner's relay (lib/relay.py, bound at the start and held to the end), on the host's loopback as
#     the device reaches it.
#     It runs `build-native` two times: with React Compiler on (the bundle of every step) and with
#     `--no-react-compiler` (the bundle of the step memo-off only). The JSON of each build must show its state.
#  3. Stale check of the binary: the binary and its record (bin/<binary>.record, written by build-binaries.sh,
#     lib/record.sh) must exist, and the record must equal the one of this run's build: the fingerprint (the native
#     side) and, on Android, the path and SHA-256 of each drawable-*/ and raw/ file (resources of the APK). Also the
#     binary's own runtime version must be the fingerprint. Else it stops and names `e2e-native/build-binaries.sh
#     <platform>`. A change of JavaScript only needs no new binary: step 4 puts the new bundle in.
#  4. Puts bundle.hbc (and on iOS the assets) into a copy of the binary, with the embedded manifest of `ferrobase ota
#     embed` (its id is the update id of the new bundle). Each step of the copy is checked, and the copy is compared
#     with the build output: the bundle byte for byte, the iOS assets by hash, the manifest byte for byte. The
#     manifest alone does not prove the bundle (the runner writes it); the nonce of the start line does.
#  5. The default update server: a binary with no data has no server (the updates module's state is `no-server`, and
#     the screens are closed). The runner starts `ferrobase serve --app example --prebuilt-native <this run's bundle>`
#     on a free port (with the bundle of the compiler off published to the channel `compiler-off`, and on iOS the
#     binary's link-set record registered), and each flow opens the app with the start link
#     `ferrobasefixture:///?server=<url>` (maestro/open.yaml): the server names the bundle that the copy embeds, so the
#     state is `current` and the app downloads nothing.
#  6. Starts the device from the command line with no window when none runs (and shuts it down at the end), installs
#     the copy clean, writes a begin marker into the device log, and runs the flows. The flow memo installs the copy
#     with the bundle of the compiler off for its step memo-off (start link with `&channel=compiler-off`), and then the
#     first copy again.
# Each flow ends with a mark (maestro/mark.yaml): the app writes `[fixture] mark <n>` after every line of the step and
# before it shows `mark:<n>`. After the flow, the runner writes its own end marker into the device log and then reads
# the log: iOS from the simulator's log store with `log show`, which ends by itself (the app's lines are console.error,
# which the store keeps); Android from the file of a logcat reader that runs for the whole run (Maestro clears the
# log buffers during a flow), after the end marker is in it, or a failure when the reader ends. The step's window is the lines after the previous marker up to the step's
# end marker, so every line of the run is in exactly one step, and nothing waits on the log. The step's checks read
# only its window; the mark line is a positive control in each window. A missing marker stops the run; a missing mark
# line fails the step (and says when the app's process has ended). The script holds the number of checks of each step
# and of a whole run; another number is a failed check. Results: e2e-native/out/run-<platform>/ (result.txt, the steps' log lines, Maestro's logs). The last
# line is `<platform>: <n> checks ok, <m> failed`; the exit is non-zero when a check failed or a step did not run.
set -euo pipefail

PLATFORM="${1:-}"
case "$PLATFORM" in
    ios | android) shift ;;
    *) echo "usage: e2e-native/run.sh <ios|android> [flow ...]" >&2; exit 2 ;;
esac

HERE="$(cd "$(dirname "$0")" && pwd)"
# One device run at a time on this machine (lib/lock.sh): a held lock stops this run (code 75).
# shellcheck source=lib/lock.sh
source "$HERE/lib/lock.sh"
device_lock "$PLATFORM" "$@"
REPO="$(cd "$HERE/.." && pwd)"
FIXTURE="$HERE/fixture"
RUN="$HERE/out/run-$PLATFORM"
FB="$REPO/target/release/ferrobase"
APP_ID=org.ferrobase.e2e.fixture
ASSERT=(python3 -I "$HERE/lib/assert-log.py")
# A line of these is a failed check in every step: a component with no view config, a JS error that was not
# caught, a crash of the app (APP_FATAL, from the platform's file: on Android the log also has other processes).
ERRORS='View config (not found|getter)|both static and native view config are missing|Failed to find native component|Unhandled JS'
# The build warnings that the fixture has on purpose or from a dependency; any other warning is a failed check.
# lib/app-log.ts reads three names that this build does not set: FIXTURE_NOT_SET, and the two values of the bundles
# of the flow `ota` (FERROBASE_PUBLIC_E2E_LABEL and FERROBASE_PUBLIC_E2E_FAIL).
EXPECTED_WARNINGS='eval node_modules/react-native-worklets/src/memory/valueUnpacker.native.ts
env_not_public lib/app-log.ts
env_not_public lib/app-log.ts
env_not_public lib/app-log.ts'
STARTED_AT=$(date +%s)

fail_setup() {
    echo "error: $*" >&2
    echo "$PLATFORM: setup failed, no flow ran" >&2
    exit 1
}

# shellcheck source=lib/ios.sh
source "$HERE/lib/$PLATFORM.sh"
ERRORS="$ERRORS|$APP_FATAL"
# shellcheck source=lib/device-gate.sh
source "$HERE/lib/device-gate.sh"
# shellcheck source=lib/record.sh
source "$HERE/lib/record.sh"

# The number of log checks of each step that the checker evaluates (the mark line control, the error line check, the
# step's own checks, and for a step that starts the app the two start line checks; asset-scale is three); the Maestro
# flow is one more check. Then the number of steps and checks of a whole run of all flows.
expected_checks() {
    case "$1" in
        smoke | native-views | gesture | deep-link | live | q6-dark | q6-portrait) echo 5 ;;
        sqlite | sqlite-again | safe-area) echo 6 ;;
        queue-write) echo 8 ;;
        queue-read) echo 9 ;;
        styled | depfix | packages | location-ios | location-android | q6-system-light | q6-ocean-system-dark | q6-ocean-system-light \
            | q6-system | q6-hold | q6-disabled) echo 4 ;;
        assets | q6-system-dark) echo 10 ;;
        q6-open) echo 42 ;;
        q6-ocean) echo 8 ;;
        q6-sunset | q6-landscape) echo 7 ;;
        memo | memo-off | worklet) echo 8 ;;
        files | files-save-ios | files-save-android) echo 6 ;;
        files-reload) echo 7 ;;
        *) echo 0 ;;
    esac
}
ALL_FLOWS=(smoke native-views gesture styled assets depfix memo worklet location deep-link q6 sqlite queue packages safe-area live
    files files-save)
EXPECTED_STEPS_ALL=34
# 10 checks before the device (ota patch --check, bytecode, native.json, warnings, React Compiler on, the build with
# the compiler off, binary record, the copy, the copy with the compiler off, the default server is ready), 271 of the
# 34 steps, 1 that the server of the flow queue was ready, 1 that the server of the files flows was ready, 1 for the
# bytes of the saved file, 3 of the whole log, 1 that steps ran.
EXPECTED_CHECKS_ALL=288

rm -rf "$RUN"
mkdir -p "$RUN/steps"
RESULT="$RUN/result.txt"
: > "$RESULT"

record() { # record <ok|FAIL> <text>
    local line
    if [ "$1" = ok ]; then line="  ok   runner: $2"; else line="  FAIL runner: $2"; fi
    echo "$line" | tee -a "$RESULT"
}

# read_window <step>: writes the step's end marker, reads the log store and writes the step's messages to
# steps/<step>.log. A missing marker, or a mark line that is not in the window, is a failed check; when the app's
# process has ended, that is said.
read_window() {
    local name="$1" status=0 pid
    pid=$(app_pid || true)
    if ! runner_log "end $name $NONCE" > /dev/null; then
        record FAIL "$name: cannot write the runner's end marker to the device log; the run stops"
        STOPPED=1
        return 1
    fi
    log_dump "$RUN/dump-$name.txt" "$PREV_TIME" "e2e-runner end $name $NONCE" || { record FAIL "$name: the read of the device log failed"; STOPPED=1; return 1; }
    "${ASSERT[@]}" window "$RUN/dump-$name.txt" "$PREV_MARKER" "e2e-runner end $name $NONCE" "$RUN/steps/$name.log" \
        > "$RUN/window.out" 2>&1 || status=$?
    case "$status" in
        0) ;;
        6) record FAIL "$name: the device log no longer has the previous marker '$PREV_MARKER' (lines were lost); the run stops"
           STOPPED=1; return 1 ;;
        7) record FAIL "$name: the device log does not have the end marker; the run stops"; STOPPED=1; return 1 ;;
        *) record FAIL "$name: the window read failed (exit $status): $(tail -1 "$RUN/window.out")"; STOPPED=1; return 1 ;;
    esac
    STEP_LOGS+=("$RUN/steps/$name.log")
    PREV_MARKER="e2e-runner end $name $NONCE"
    PREV_TIME=$(marker_time "$RUN/dump-$name.txt" "$PREV_MARKER")
    if ! grep -q "^\\[fixture\\] mark $MARK\$" "$RUN/steps/$name.log"; then
        if [ -n "$pid" ] && [ -z "$(app_pid || true)" ]; then
            record FAIL "$name: the app's process (pid $pid) ended before the mark line $MARK"
        elif [ -n "$APP_END_PATTERN" ] && grep -qE "$APP_END_PATTERN" "$RUN/steps/$name.log"; then
            record FAIL "$name: the app's process ended before the mark line $MARK: $(grep -m1 -E "$APP_END_PATTERN" "$RUN/steps/$name.log" | cut -c1-160)"
        fi
        echo "  no mark line $MARK before the end marker; last lines of the step:"
        tail -15 "$RUN/steps/$name.log" | cut -c1-200 | sed 's/^/    /'
    fi
}

# windows_begin: no step has a window yet, and the first window starts at the runner's begin marker (written next).
# Call it after log_reader_start (also lib/ota.sh).
windows_begin() {
    STEP_LOGS=()
    PREV_MARKER="e2e-runner begin $NONCE"
    PREV_TIME=$(date '+%Y-%m-%d %H:%M:%S')
}

# check_lines <name> <messages file> <check ...>: runs the checker; an exit other than "all evaluated" (0: all pass,
# 3: one failed) is a failed check.
check_lines() {
    local status=0
    "${ASSERT[@]}" check "$@" > "$RUN/check.out" 2> "$RUN/check.err" || status=$?
    tee -a "$RESULT" < "$RUN/check.out"
    case "$status" in
        0 | 3) ;;
        *) record FAIL "$1: the log checker exited $status, so its checks were not all evaluated: $(tail -1 "$RUN/check.err")" ;;
    esac
}

FLOWS=("$@")
for flow in "${FLOWS[@]+"${FLOWS[@]}"}"; do
    if [ "$flow" = ota ] && [ ${#FLOWS[@]} != 1 ]; then
        fail_setup "the flow ota must be the only flow of the run (got: ${FLOWS[*]})"
    fi
done

echo "== tools"
[ "$(uname -s)" = Darwin ] || fail_setup "run.sh runs on macOS only"
MAESTRO=$(command -v maestro || true)
[ -n "$MAESTRO" ] || MAESTRO="$HOME/.maestro/bin/maestro"
[ -x "$MAESTRO" ] || fail_setup "Maestro not found (on PATH or in ~/.maestro/bin)"
# Maestro talks only to $DEVICE (lib/maestro.sh): on iOS in a sandbox that refuses the adb and emulator ports.
# shellcheck source=lib/maestro.sh
source "$HERE/lib/maestro.sh"
[ "$PLATFORM" != ios ] || [ -x /usr/bin/sandbox-exec ] || fail_setup "no /usr/bin/sandbox-exec (Maestro runs in a sandbox on iOS)"
[ -n "${JAVA_HOME:-}" ] || fail_setup "set JAVA_HOME to a JDK 17 (Maestro)"
JAVA_RELEASE=$(sed -n 's/^JAVA_VERSION="\(.*\)"$/\1/p' "$JAVA_HOME/release" 2> /dev/null || true)
case "$JAVA_RELEASE" in
    17 | 17.*) ;;
    *) fail_setup "JAVA_HOME ($JAVA_HOME) is not a JDK 17 (its release file says '${JAVA_RELEASE:-nothing}')" ;;
esac
export JAVA_HOME
platform_tools
load_max > /dev/null || fail_setup "the load gate has no limit (see the line above)"
for tool in node bun deno npm npx pnpm; do
    if found=$(env -i PATH=/usr/bin:/bin /bin/sh -c "command -v $tool"); then
        fail_setup "$tool is on the build PATH /usr/bin:/bin ($found): the build must run with no Node"
    fi
done
# The fixture's node_modules is read (the checks below, ota patch --check, fingerprint, build-native, ota embed) only
# while this run holds its lock (review 19, item 2): build-binaries.sh and the Rust tests change or read the tree under
# the same lock. The lock is released before a server or a device starts (a process that keeps descriptor 7 keeps it).
# shellcheck source=lib/fixture-lock.sh
source "$HERE/lib/fixture-lock.sh"
export FIXTURE_LOCK="${FIXTURE_LOCK:-$HERE/out/fixture-node-modules.lock}"
fixture_lock_take "e2e-native/run.sh $PLATFORM" || fail_setup "the fixture's node_modules is in use (the line above names the holder)"
[ -d "$FIXTURE/node_modules" ] || fail_setup "no $FIXTURE/node_modules: run 'pnpm install --frozen-lockfile' there"
PATCHED=$(find "$FIXTURE/node_modules" -name '*.vxrn.original' -print -quit)
[ -z "$PATCHED" ] || fail_setup "$FIXTURE/node_modules is patched ($PATCHED): run 'rm -rf node_modules && pnpm install --frozen-lockfile' there"
[ -d "$REPO/example/node_modules" ] || fail_setup "no $REPO/example/node_modules (the default update server serves the example app): run 'pnpm install --frozen-lockfile' there"

echo "== ferrobase (release)"
if [ ! -x "$FB" ] || [ -n "$(find "$REPO/crates" -path '*/tests' -prune -o -type f -newer "$FB" -print -quit)" ] \
    || { [ -f "$REPO/target/hermesc/hermesc" ] && [ "$REPO/target/hermesc/hermesc" -nt "$FB" ]; } \
    || [ "$REPO/Cargo.lock" -nt "$FB" ] || [ "$REPO/Cargo.toml" -nt "$FB" ]; then
    (cd "$REPO" && cargo build --release -p ferrobase) || fail_setup "cargo build --release -p ferrobase failed"
else
    echo "target/release/ferrobase is newer than its sources"
fi

echo "== fingerprint and build-native (PATH=/usr/bin:/bin, no Node)"
NONCE=$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')
[ ${#NONCE} = 16 ] || fail_setup "no nonce from /dev/urandom"
BUILD_ENV=(env -i PATH=/usr/bin:/bin TMPDIR="${TMPDIR:-/tmp}" FERROBASE_PUBLIC_E2E_NONCE="$NONCE")
if [ "${FLOWS[*]+"${FLOWS[*]}"}" = ota ]; then
    # The flow ota has its own bundles, servers, steps and checks (lib/ota.sh). It has no step of the flow queue, so
    # its builds get no server of that flow.
    # shellcheck source=lib/ota.sh
    source "$HERE/lib/ota.sh"
    # Not in a `||` list: `set -e` must act inside the function. Its last command fails when a check failed.
    ota_main
    exit 0
fi

# The server of the flow queue. The build inlines its address, so the address must exist before the build, and no
# server may run before the step queue-read. The relay (lib/relay.py) binds port 0 at the start of the run, prints
# the port that it got, and holds it to the end: no other process can take it. Until the server is ready it closes
# each connection at once (a host with no server); then it relays to the server's own port (`--port 0`, read from
# the server's ready line), which the runner writes into the relay's target file. This sync server is not the
# default update server below.
QUEUE_RELAY_PID=
QUEUE_SERVER_PID=
QUEUE_DRAIN_PID=
QUEUE_TARGET="$RUN/queue-relay.target"
# queue_relay_start: starts the relay and reads its port (the first line of its output: an event) into QUEUE_PORT.
queue_relay_start() {
    local fifo="$RUN/queue-relay.fifo"
    rm -f "$QUEUE_TARGET"
    mkfifo "$fifo"
    python3 -I "$HERE/lib/relay.py" "$QUEUE_TARGET" > "$fifo" 2> "$RUN/queue-relay.err" &
    QUEUE_RELAY_PID=$!
    exec 4< "$fifo"
    IFS= read -r QUEUE_PORT <&4 || QUEUE_PORT=
    exec 4<&-
    case "$QUEUE_PORT" in '' | *[!0-9]*) return 1 ;; esac
}
queue_relay_stop() {
    if [ -n "$QUEUE_RELAY_PID" ]; then
        kill "$QUEUE_RELAY_PID" 2> /dev/null || true
        wait "$QUEUE_RELAY_PID" 2> /dev/null || true
        QUEUE_RELAY_PID=
    fi
}
# queue_server_start: starts `ferrobase serve` of the example app (a new data directory, port 0) and waits for its
# ready line on stdout (an event: the line, or the end of the server's output when it exits first); then the relay
# forwards to the port of that line. Its output: queue-server.log and queue-server.err in $RUN.
queue_server_start() {
    local data fifo="$RUN/queue-server.fifo" line ready='' port
    data=$(mktemp -d "${TMPDIR:-/tmp}/ferrobase-queue-XXXXXX") || return 1
    echo "$data" > "$RUN/queue-server.data"
    mkfifo "$fifo"
    # The public URL is the relay's address that the device uses: React Native on Android sends that origin
    # (`http://10.0.2.2:<relay port>`) in the upgrade, and the server lets in the origin of its public URL.
    local public="http://$HOST_LOOPBACK:$QUEUE_PORT"
    # Alice of example/lib/users.ts, with her password: the fixture's page signs in as her.
    printf '%s\n' 'alice example password 1' | "$FB" auth create-user --data "$data" --app "$REPO/example" \
        --public-url "$public" --id 0616C696365000000000000000 --email alice@example.test --role member --name Alice \
        --password-stdin > /dev/null 2>> "$RUN/queue-server.err" || return 1
    "$FB" serve --app "$REPO/example" --data "$data" --port 0 --public-url "$public" > "$fifo" 2>> "$RUN/queue-server.err" &
    QUEUE_SERVER_PID=$!
    echo "  waiting for the ready line of the server (pid $QUEUE_SERVER_PID; $RUN/queue-server.err)"
    exec 3< "$fifo"
    while IFS= read -r line <&3; do
        echo "$line" >> "$RUN/queue-server.log"
        case "$line" in *'"event":"ready"'*) ready=1; break ;; esac
    done
    if [ -z "$ready" ]; then
        exec 3<&-
        return 1
    fi
    # The rest of the server's output, so that a later line never blocks it.
    cat <&3 >> "$RUN/queue-server.log" &
    QUEUE_DRAIN_PID=$!
    exec 3<&-
    port=$(sed -n 's/.*"url":"http:\/\/127\.0\.0\.1:\([0-9]*\)".*/\1/p' <<< "$line")
    [ -n "$port" ] || return 1
    QUEUE_SERVER_PORT=$port
    # A whole file at once: the relay reads it at each new connection.
    echo "$port" > "$QUEUE_TARGET.tmp"
    mv "$QUEUE_TARGET.tmp" "$QUEUE_TARGET"
}
# queue_server_stop: the relay closes new connections again; the server ends (SIGTERM); its data directory goes.
queue_server_stop() {
    rm -f "$QUEUE_TARGET"
    if [ -n "$QUEUE_SERVER_PID" ]; then
        kill "$QUEUE_SERVER_PID" 2> /dev/null || true
        wait "$QUEUE_SERVER_PID" 2> /dev/null || true
        QUEUE_SERVER_PID=
    fi
    if [ -n "$QUEUE_DRAIN_PID" ]; then
        wait "$QUEUE_DRAIN_PID" 2> /dev/null || true
        QUEUE_DRAIN_PID=
    fi
    if [ -f "$RUN/queue-server.data" ]; then
        rm -rf "$(cat "$RUN/queue-server.data")"
        rm -f "$RUN/queue-server.data"
    fi
}
# The test server of the flows files and files-save (lib/files-server.py): two origins on ports from the system, on the
# host's loopback; its URLs use the host as the device reaches it ($HOST_LOOPBACK). It starts at the first step that
# needs it (with one check) and runs to the end of the run. FILES_STATE: '' (not started), ok or failed.
FILES_SERVER_PID=
FILES_STATE=
# files_server_start: starts the server and reads its ready line (an event: the line, or the end of the process).
# Sets FILES_LINK (origin A, percent-encoded for the start link), FILES_BIG_SHA, FILES_A and FILES_B.
files_server_start() {
    local facts
    : > "$RUN/files-server.out"
    python3 -I "$HERE/lib/files-server.py" --host "$HOST_LOOPBACK" > "$RUN/files-server.out" 2> "$RUN/files-server.log" &
    FILES_SERVER_PID=$!
    "${ASSERT[@]}" wait "$RUN/files-server.out" 0 '"event": "ready"' "$FILES_SERVER_PID" > /dev/null \
        2> "$RUN/files-server-wait.err" || return 1
    facts=$(python3 -I - "$RUN/files-server.out" <<'PY'
import json, sys, urllib.parse
ready = json.loads(open(sys.argv[1]).readline())
print(urllib.parse.quote(ready['a'], safe=''), ready['big']['sha256'], ready['a'], ready['b'])
PY
) || return 1
    read -r FILES_LINK FILES_BIG_SHA FILES_A FILES_B <<< "$facts"
}
files_server_stop() {
    [ -n "$FILES_SERVER_PID" ] || return 0
    kill "$FILES_SERVER_PID" 2> /dev/null || true
    wait "$FILES_SERVER_PID" 2> /dev/null || true
    FILES_SERVER_PID=
}
# files_ready: 0 when the server runs; it starts it at the first call.
files_ready() {
    if [ -z "$FILES_STATE" ]; then
        if files_server_start; then
            FILES_STATE=ok
            record ok "files: the test server is ready: A $FILES_A, B $FILES_B"
        else
            FILES_STATE=failed
            record FAIL "files: the test server gave no ready line: $(tail -3 "$RUN/files-server.log" | tr '\n' ' ')(see $RUN/files-server.log); its steps do not run"
            files_server_stop
        fi
    fi
    [ "$FILES_STATE" = ok ]
}
trap 'queue_server_stop; queue_relay_stop' EXIT
queue_relay_start || fail_setup "the relay of the flow queue gave no port: $(cat "$RUN/queue-relay.err")"
echo "the relay of the flow queue listens on port $QUEUE_PORT"
QUEUE_SERVER="ws://$HOST_LOOPBACK:$QUEUE_PORT/ws"
BUILD_ENV+=(FERROBASE_PUBLIC_E2E_SERVER="$QUEUE_SERVER")
# The installed One has the launcher patch: else the binary's launcher would not read the app's URL file.
if "${BUILD_ENV[@]}" "$FB" ota patch --app "$FIXTURE" --check > "$RUN/ota-patch-check.out" 2>&1; then
    record ok "ota patch --check: $(tail -1 "$RUN/ota-patch-check.out")"
else
    record FAIL "ota patch --check: $(tail -1 "$RUN/ota-patch-check.out")"
fi
RV=$("${BUILD_ENV[@]}" "$FB" fingerprint --app "$FIXTURE" --platform "$PLATFORM" 2> "$RUN/fingerprint.err") \
    || fail_setup "ferrobase fingerprint failed: $(cat "$RUN/fingerprint.err")"
"${BUILD_ENV[@]}" "$FB" build-native --app "$FIXTURE" --platform "$PLATFORM" --out "$RUN/bundle" \
    --fingerprint "$RV" --json > "$RUN/build.json" 2> "$RUN/build.err" \
    || fail_setup "ferrobase build-native failed: $(grep -E '^error' "$RUN/build.err" | head -5)"
BUILD_FACTS=$(python3 -I - "$RUN/build.json" "$RUN/bundle/native.json" <<'PY'
import json, sys
result, manifest = (json.load(open(path)) for path in sys.argv[1:])
print(result['bundleId'], result['bytecodeVersion'], manifest['bundleId'], manifest.get('fingerprint'), result['updateId'])
for warning in result['warnings']:
    print('warning', warning['code'], warning.get('file', '-'))
PY
)
read -r BUNDLE_ID BYTECODE MANIFEST_ID MANIFEST_RV UPDATE_ID <<< "$(head -1 <<< "$BUILD_FACTS")"
WARNINGS=$(grep '^warning ' <<< "$BUILD_FACTS" | cut -d' ' -f2- | sort || true)
echo "fingerprint $RV, bundle id $BUNDLE_ID, update id $UPDATE_ID, bytecode $BYTECODE, nonce $NONCE"
if [ "$BYTECODE" = 99 ]; then
    record ok "build-native: bytecode 99"
else
    record FAIL "build-native: bytecode $BYTECODE (want 99)"
fi
if [ "$MANIFEST_ID" = "$BUNDLE_ID" ] && [ "$MANIFEST_RV" = "$RV" ]; then
    record ok "native.json: bundle id $MANIFEST_ID and fingerprint $MANIFEST_RV"
else
    record FAIL "native.json: bundle id $MANIFEST_ID / fingerprint $MANIFEST_RV (want $BUNDLE_ID / $RV)"
fi
if [ "$WARNINGS" = "$(sort <<< "$EXPECTED_WARNINGS")" ]; then
    record ok "build-native: only the expected warnings ($(tr '\n' ';' <<< "$WARNINGS"))"
else
    record FAIL "build-native warnings: '$(tr '\n' ';' <<< "$WARNINGS")' (want '$(tr '\n' ';' <<< "$EXPECTED_WARNINGS")'; see $RUN/build.err)"
fi
# The second bundle, for the step memo-off: the same sources, nonce and fingerprint, with React Compiler off.
"${BUILD_ENV[@]}" "$FB" build-native --app "$FIXTURE" --platform "$PLATFORM" --out "$RUN/bundle-off" \
    --fingerprint "$RV" --no-react-compiler --json > "$RUN/build-off.json" 2> "$RUN/build-off.err" \
    || fail_setup "ferrobase build-native --no-react-compiler failed: $(grep -E '^error' "$RUN/build-off.err" | head -5)"
# Three lines: the result of the check of each build's React Compiler report (`ok <text>` or `FAIL <text>`), then the
# update id of the build with the compiler off. With the compiler on, the compiler skips exactly five functions:
# Violator of the lab page (it breaks a rule of React on purpose), Home (a dynamic import), Q6 (a ref in render), and
# Depfix and LocationScreen (each uses a catch parameter: the stale-catch guard of crates/ferrobase-react-compiler).
# So the components of app/worklet.tsx, app/sqlite.tsx and the other parents of the lab page are compiled.
COMPILER_FACTS=$(python3 -I - "$RUN/build.json" "$RUN/build-off.json" <<'PY'
import json, sys
on, off = (json.load(open(path)) for path in sys.argv[1:])
report, off_report = on['reactCompiler'], off['reactCompiler']
skipped = sorted((s['file'], s.get('name')) for s in report['skipped'])
want = [('app/depfix.tsx', 'Depfix'), ('app/index.tsx', 'Home'), ('app/location.tsx', 'LocationScreen'),
        ('app/memo.tsx', 'Violator'), ('app/q6.tsx', 'Q6')]
if report['state'] == 'on' and report['compiledFiles'] > 0 and report['failedFiles'] == 0 and skipped == want:
    print(f"ok build-native: React Compiler on, {report['compiledFiles']} files, skipped {skipped}")
else:
    print(f"FAIL build-native: React Compiler state {report['state']!r}, {report['compiledFiles']} files, "
          f"{report['failedFiles']} failed, skipped {skipped} (want on, more than 0, 0, {want})")
warnings = lambda result: sorted((w['code'], w.get('file')) for w in result['warnings'])
if off_report['state'] == 'off (option)' and off_report['compiledFiles'] == 0 and off['bundleId'] != on['bundleId'] \
        and warnings(off) == warnings(on):
    print(f"ok build-native --no-react-compiler: React Compiler off (option), bundle id {off['bundleId']}")
else:
    print(f"FAIL build-native --no-react-compiler: state {off_report['state']!r}, {off_report['compiledFiles']} files, "
          f"bundle id {off['bundleId']} (on: {on['bundleId']}), warnings {warnings(off)} (on: {warnings(on)})")
print(off['updateId'])
PY
) || fail_setup "cannot read the React Compiler reports of $RUN/build.json and $RUN/build-off.json"
for line in 1 2; do
    fact=$(sed -n "${line}p" <<< "$COMPILER_FACTS")
    record "${fact%% *}" "${fact#* }"
done
OFF_UPDATE_ID=$(sed -n 3p <<< "$COMPILER_FACTS")

echo "== the release binary"
BINARY_RV=$(binary_runtime_version) || fail_setup "cannot read the runtime version of $BINARY"
[ -n "$BINARY_RV" ] || fail_setup "no release binary of the fixture for $PLATFORM: run e2e-native/build-binaries.sh $PLATFORM"
[ -f "$BINARY.record" ] || fail_setup "the release binary has no record $BINARY.record: run e2e-native/build-binaries.sh $PLATFORM"
binary_record "$PLATFORM" "$RV" "$RUN/bundle" > "$RUN/binary.record" || fail_setup "cannot compute the binary record of this build"
if ! cmp -s "$BINARY.record" "$RUN/binary.record"; then
    diff "$BINARY.record" "$RUN/binary.record" > "$RUN/binary.record.diff" || true
    fail_setup "the release binary is stale: its record differs from this build ($(grep -c '^[<>]' "$RUN/binary.record.diff") lines, \
first: $(grep -m1 '^[<>]' "$RUN/binary.record.diff"); see $RUN/binary.record.diff); run e2e-native/build-binaries.sh $PLATFORM"
fi
[ "$BINARY_RV" = "$RV" ] \
    || fail_setup "the release binary is stale: its runtime version is $BINARY_RV, the fingerprint of the sources is $RV; run e2e-native/build-binaries.sh $PLATFORM"
record ok "the binary record equals this build's (fingerprint $RV$([ "$PLATFORM" = android ] && echo ", $(grep -c '^asset ' "$RUN/binary.record") assets"))"
# The embedded manifest of each copy: the output of `ota embed`. On iOS it also checks the bundle's link set against
# what the Release pod compiled, and needs a file for the link-set record (the binary keeps its own).
RECORD_OUT=()
RECORD_OUT_OFF=()
if [ "$PLATFORM" = ios ]; then
    RECORD_OUT=(--record-out "$RUN/link-set.json")
    RECORD_OUT_OFF=(--record-out "$RUN/link-set-off.json")
fi
EMBEDDED=$("${BUILD_ENV[@]}" "$FB" ota embed --app "$FIXTURE" --bundle "$RUN/bundle" ${RECORD_OUT[@]+"${RECORD_OUT[@]}"} 2> "$RUN/embed.err") \
    || fail_setup "ferrobase ota embed failed: $(tail -3 "$RUN/embed.err")"
EMBEDDED_OFF=$("${BUILD_ENV[@]}" "$FB" ota embed --app "$FIXTURE" --bundle "$RUN/bundle-off" ${RECORD_OUT_OFF[@]+"${RECORD_OUT_OFF[@]}"} \
    2> "$RUN/embed-off.err") || fail_setup "ferrobase ota embed (compiler off) failed: $(tail -3 "$RUN/embed-off.err")"
# The last read of the fixture's node_modules.
fixture_lock_release
# prepare_binary checks each of its steps itself: in a `||` or `!` context, `set -e` does not act inside a function.
if ! prepare_binary "$RUN/bundle" "$EMBEDDED" "$RUN/copy" > "$RUN/prepare.log" 2>&1; then
    fail_setup "the copy of the binary failed: $(tail -3 "$RUN/prepare.log" | tr '\n' ' ') (see $RUN/prepare.log)"
fi
case "$EMBEDDED" in
    *"\"id\":\"$UPDATE_ID\""*) record ok "the copy holds this run's bundle.hbc (byte for byte), its assets and the update id $UPDATE_ID" ;;
    *) record FAIL "the embedded manifest of the copy is $EMBEDDED, whose id is not the update id $UPDATE_ID" ;;
esac
if ! prepare_binary "$RUN/bundle-off" "$EMBEDDED_OFF" "$RUN/copy-off" > "$RUN/prepare-off.log" 2>&1; then
    fail_setup "the copy of the binary with the compiler off failed: $(tail -3 "$RUN/prepare-off.log" | tr '\n' ' ') (see $RUN/prepare-off.log)"
fi
case "$EMBEDDED_OFF" in
    *"\"id\":\"$OFF_UPDATE_ID\""*) record ok "the copy with the compiler off holds its bundle.hbc (byte for byte), its assets and the update id $OFF_UPDATE_ID" ;;
    *) record FAIL "the embedded manifest of the copy with the compiler off is $EMBEDDED_OFF, whose id is not $OFF_UPDATE_ID" ;;
esac

echo "== the default update server"
# A binary with no data has no server: each flow opens the app with a start link to this server, which names the
# bundle that the copy embeds (state `current`, no download). The bundle of the compiler off is in the channel
# `compiler-off` of the same store, for the step memo-off.
SERVER_DATA="$RUN/server-data"
SERVER_PID=
stop_server() {
    [ -n "$SERVER_PID" ] || return 0
    kill "$SERVER_PID" 2> /dev/null || true
    wait "$SERVER_PID" 2> /dev/null || true
    SERVER_PID=
}
mkdir -p "$SERVER_DATA"
if [ "$PLATFORM" = ios ]; then
    # The store imports an iOS update only for a fingerprint with the binary's link-set record (spec section 6).
    "$FB" ota register --data "$SERVER_DATA" --fingerprint "$RV" --record "$BINARY/ferrobase-link-set.json" \
        > "$RUN/server-register.log" 2>&1 || fail_setup "ota register failed: $(tail -3 "$RUN/server-register.log")"
fi
"$FB" ota publish --data "$SERVER_DATA" --bundle "$RUN/bundle-off" --channel compiler-off > "$RUN/server-publish.log" 2>&1 \
    || fail_setup "ota publish of the bundle of the compiler off failed: $(tail -3 "$RUN/server-publish.log")"
: > "$RUN/server.out"
# The update server serves no sync client, so its public URL is only the one that `serve` needs to start.
(cd "$REPO" && exec "$FB" serve --app example --data "$SERVER_DATA" --port 0 --public-url http://localhost \
    --prebuilt-native "$RUN/bundle" > "$RUN/server.out" 2> "$RUN/server.log") &
SERVER_PID=$!
trap 'stop_server; queue_server_stop; queue_relay_stop' EXIT
# The first line on stdout is the ready line; the end of the process first is a failure.
"${ASSERT[@]}" wait "$RUN/server.out" 0 '"event":"ready"' "$SERVER_PID" > /dev/null 2> "$RUN/server-wait.err" \
    || { SERVER_PID=; fail_setup "the default update server ended before its ready line: $(tail -3 "$RUN/server.log")"; }
SERVER_FACTS=$(python3 -I - "$RUN/server.out" "$PLATFORM" <<'PY'
import json, sys
from urllib.parse import urlsplit
ready = json.loads(open(sys.argv[1]).readline())
update = ready.get('updates', {}).get(sys.argv[2], {})
print(urlsplit(ready['url']).port, update.get('updateId', 'none'))
PY
) || fail_setup "cannot read the ready line of the default update server ($RUN/server.out)"
read -r SERVER_PORT SERVED_ID <<< "$SERVER_FACTS"
SERVER_URL="http://$HOST_LOOPBACK:$SERVER_PORT"
# The start link's query (maestro/open.yaml): the server URL, percent-encoded.
QUERY="?server=$(python3 -I -c 'import sys, urllib.parse; print(urllib.parse.quote(sys.argv[1], safe=""))' "$SERVER_URL")"
if [ "$SERVED_ID" = "$UPDATE_ID" ]; then
    record ok "the default server is ready at $SERVER_URL and names the update $UPDATE_ID for $PLATFORM"
else
    record FAIL "the default server names the update $SERVED_ID for $PLATFORM, not $UPDATE_ID (see $RUN/server.out)"
fi

echo "== device"
cleanup() {
    files_server_stop
    queue_server_stop
    queue_relay_stop
    log_reader_stop
    stop_server
    if [ -n "${DEVICE:-}" ]; then
        appearance light 2> /dev/null || true
        orientation_restore 2> /dev/null || true
        device_stop
    fi
}
trap cleanup EXIT
load_gate boot || fail_setup "the load gate before the boot failed (see the line above)"
device_start
echo "device $DEVICE (started by this run: $STARTED_DEVICE)"
appearance light
orientation_prepare
device_gate install
install_clean "$RUN/copy"
# The app's log is read after each step. iOS: from the simulator's log store, by `log show`, which ends by itself (no
# line can be lost to a stream that was not yet reading, and nothing waits). Android: Maestro clears the log
# buffers during a flow, so a logcat reader runs for the whole run (lib/android.sh) and the read waits for the end
# marker in its file. The runner writes markers into the same log; a step's window is the lines after the previous
# marker (this begin marker for the first step) up to the step's end marker. The host time below is only the lower
# bound of the first iOS read; the windows are cut at the markers, and the next lower bound is the store's own time
# of the last marker.
log_reader_start
windows_begin
runner_log "begin $NONCE" > /dev/null || fail_setup "cannot write the runner's begin marker to the device log"

start_line() { # start_line <update id>: the start line of an embedded launch of that bundle (a regex)
    echo "^\\[fixture\\] start updateId=$1 embedded=true runtimeVersion=$RV hbc=99 at=[0-9]+ nonce=$NONCE label=undefined\$"
}
# The start line of a step that launches the app: of the installed copy (memo_steps changes it for memo-off).
START_LINE=$(start_line "$UPDATE_ID")
# Every start line of the run is one of the two bundles'.
ANY_START_LINE=$(start_line "($UPDATE_ID|$OFF_UPDATE_ID)")
MARK=0
LAUNCHES=0
STEPS_RUN=0
STOPPED=

# step <name> <flow> <launches: 0|1|2> [NAME=value ...] -- <check ...>
# Launches is the number of JS starts of the step: 2 for a step whose flow reloads the JS once (files-reload).
# Each flow gets QUERY, the query of the start link (maestro/open.yaml); QUERY=<text> sets it for the step only.
# SCHEME=<light|dark> also sets the device's appearance at the start of the step (after the previous end marker):
# the lines that the change makes belong to the step. Each step checks its own mark line: a positive control that
# the window was read and the app was logging, so a `noline:` check cannot pass on an empty window.
step() {
    [ -z "$STOPPED" ] || return 0
    local name="$1" flow="$2" launches="$3" status scheme='' query="$QUERY"
    shift 3
    local envs=()
    while [ "$1" != -- ]; do
        case "$1" in
            SCHEME=*) scheme=${1#SCHEME=}; envs+=(-e "$1") ;;
            # The start link's query of the step (default: the default server, channel production).
            QUERY=*) query=${1#QUERY=} ;;
            *) envs+=(-e "$1") ;;
        esac
        shift
    done
    shift
    STEPS_RUN=$((STEPS_RUN + 1))
    echo "== $name"
    local file="$HERE/maestro/$flow.yaml"
    if [ ! -f "$file" ]; then
        record FAIL "$name: the flow file $file is missing"
        return 0
    fi
    if [ "$launches" != 0 ]; then
        MARK=0
        LAUNCHES=$((LAUNCHES + launches))
        set -- "$@" "count:$launches:^\\[fixture\\] start " "line:$START_LINE"
    fi
    MARK=$((MARK + 1))
    [ -z "$scheme" ] || appearance "$scheme"
    device_gate "$name"
    local began
    began=$(date +%s)
    if (cd "$RUN" && maestro_on_device test -e APP_ID="$APP_ID" -e MARK="$MARK" -e QUERY="$query" ${envs[@]+"${envs[@]}"} "$file") \
        > "$RUN/maestro-$name.log" 2>&1; then
        record ok "$name: Maestro flow $flow ($(($(date +%s) - began)) s)"
    else
        status=$?
        record FAIL "$name: Maestro flow $flow, exit $status: $(grep -E 'FAILED|Assertion is false|not found' "$RUN/maestro-$name.log" | head -2 | tr '\n' ' ')"
        device_dialog_check "$name"
    fi
    read_window "$name" || return 0
    check_lines "$name" "$RUN/steps/$name.log" "line:^\\[fixture\\] mark $MARK\$" "noline:$ERRORS" "$@"
    local got want
    got=$(grep -c '^  \(ok\|FAIL\)' "$RUN/check.out" || true)
    want=$(expected_checks "$name")
    [ "$got" = "$want" ] || record FAIL "$name: the checker evaluated $got log checks, want $want"
}

q6_steps() {
    local plat_width=48
    [ "$PLATFORM" = android ] && plat_width=56
    step q6-open q6-open 1 -- \
        'line:^Q6 boot id=[0-9]+$' 'line:^Q6 theme light adaptive=true boot=' \
        'style:root:light:backgroundColor="#ffffff"' 'style:root:light:paddingTop=64' 'style:root:light:gap=12' \
        'style:title:light:fontSize=24' 'style:title:light:fontWeight=700' 'style:title:light:color="#111827"' \
        'style:sub:light:color="#6a7282"' 'style:sub:light:fontStyle="italic"' \
        'style:card:light:borderColor="#2563eb"' 'style:card:light:borderWidth=2' 'style:card:light:backgroundColor="#ffffff"' 'style:card:light:borderRadius=16' \
        'style:boxA:light:opacity=0.75' 'style:boxA:light:backgroundColor="#fb2c36"' \
        'style:boxB:light:transform=[{"rotateZ":"45deg"}]' 'style:boxC:light:transform=[{"scaleX":1.1},{"scaleY":1.1}]' 'style:boxC:light:borderRadius=99999' \
        'style:badge:light:position="absolute"' 'style:badgeText:light:textTransform="uppercase"' \
        'style:body:light:textDecorationLine="underline"' 'style:body:light:textAlign="center"' 'style:body:light:lineHeight=24' \
        'style:border:light:borderStyle="dashed"' 'style:themeRow:light:flexWrap="wrap"' \
        'style:bp:light:width=80' 'style:bp:light:backgroundColor="#f6339a"' \
        "style:plat:light:width=$plat_width" 'style:calc:light:width=38' \
        'layout:boxA:w=64:h=64' 'layout:boxB:w=48:h=48' 'layout:boxC:w=40:h=40' 'layout:bp:w=80:h=32' \
        "layout:plat:w=$plat_width:h=24" 'layout:calc:w=38:h=24' \
        'layout:press:w=160:h=48' 'layout:disabled:w=128:h=48'
    local boot
    boot=$(grep -o '^Q6 boot id=[0-9]*' "$RUN/steps/q6-open.log" | head -1 | sed 's/.*=//' || true)
    [ -n "$boot" ] || boot=none
    echo "  boot id $boot"

    step q6-system-dark q6-system 0 SCHEME=dark EXPECT=dark -- "line:^Q6 theme dark adaptive=true boot=$boot " 'noline:^Q6 boot' \
        'style:root:dark:backgroundColor="#0b1120"' 'style:card:dark:backgroundColor="#1d293d"' 'style:card:dark:borderColor="#60a5fa"' \
        'style:sub:dark:color="#99a1af"' 'style:body:dark:color="#f9fafb"' 'style:themeBtn:dark:backgroundColor="#364153"'
    step q6-system-light q6-system 0 SCHEME=light EXPECT=light -- "line:^Q6 theme light adaptive=true boot=$boot " 'noline:^Q6 boot'
    step q6-ocean q6-theme 0 THEME=ocean EXPECT=ocean -- "line:^Q6 theme ocean adaptive=false boot=$boot " 'noline:^Q6 boot' \
        'style:root:ocean:backgroundColor="#cffafe"' 'style:card:ocean:borderColor="#0891b2"' 'style:title:ocean:color="#164e63"' 'style:card:ocean:backgroundColor="#ffffff"'
    # uniwind: a named theme is not adaptive, so a change of the system setting changes nothing.
    step q6-ocean-system-dark q6-system 0 SCHEME=dark EXPECT=ocean -- 'noline:^Q6 theme ' 'noline:^Q6 boot'
    step q6-ocean-system-light q6-system 0 SCHEME=light EXPECT=ocean -- 'noline:^Q6 theme ' 'noline:^Q6 boot'
    step q6-sunset q6-theme 0 THEME=sunset EXPECT=sunset -- "line:^Q6 theme sunset adaptive=false boot=$boot " 'noline:^Q6 boot' \
        'style:root:sunset:backgroundColor="#ffedd5"' 'style:card:sunset:borderColor="#ea580c"' 'style:title:sunset:color="#7c2d12"'
    step q6-dark q6-theme 0 THEME=dark EXPECT=dark -- "line:^Q6 theme dark adaptive=false boot=$boot " 'style:root:dark:backgroundColor="#0b1120"' 'noline:^Q6 boot'
    step q6-system q6-theme 0 THEME=system EXPECT=light -- "line:^Q6 theme light adaptive=true boot=$boot " 'noline:^Q6 boot'
    step q6-hold q6-hold 0 -- 'order:^Q6 press in|^Q6 layout press w=224 h=48|^Q6 press out|^Q6 layout press w=160 h=48' 'noline:^Q6 boot'
    step q6-disabled q6-tap-disabled 0 -- 'noline:^Q6 press' 'noline:^Q6 boot'
    step q6-landscape q6-orientation 0 ORIENTATION=LANDSCAPE_LEFT MD=yes -- \
        'line:^Q6 window w=(7[7-9][0-9]|[89][0-9][0-9]|1[0-9]{3}) ' 'last-layout:bp:w=256' \
        'style:bp:light:width=256' 'style:bp:light:backgroundColor="#7f22fe"' 'noline:^Q6 boot'
    step q6-portrait q6-orientation 0 ORIENTATION=PORTRAIT MD=no -- 'last-layout:bp:w=80' 'style:bp:light:width=80' 'noline:^Q6 boot'
}

assets_step() {
    local checks=('noline:^\[fixture-assets\] error' "asset-scale:$PLATFORM")
    if [ "$PLATFORM" = ios ]; then
        checks+=('line:^\[fixture-assets\] resolve marker uri=.*/assets/marker\.bmp scale=1 '
            'line:^\[fixture-assets\] load marker w=16 h=16 uri=.*/assets/marker\.bmp$')
    else
        checks+=('line:^\[fixture-assets\] resolve marker uri=assets_marker scale=1 '
            'line:^\[fixture-assets\] load marker w=16 h=16 uri=android\.resource://org\.ferrobase\.e2e\.fixture/raw/assets_marker$')
    fi
    step assets assets 1 -- "${checks[@]}"
}

# The lab page of React Compiler (docs/plans/2026-12-06-build-react-compiler.md, D14) in the bundle of the compiler
# on, then in the bundle of the compiler off. Only the compiled parent changes its numbers: on, React does not
# render its child with equal props again. The parents with "use no memo" and with a broken rule are not compiled in
# the two bundles.
memo_steps() {
    local same=('line:^\[fixture\] memo opted-out fixed=4 changing=4$' 'line:^\[fixture\] memo violator fixed=4 changing=4$')
    step memo memo 1 FIXED_FIRST=1 CHANGING_FIRST=4 FIXED_SECOND=1 CHANGING_SECOND=5 -- \
        'line:^\[fixture\] memo compiled fixed=1 changing=4$' 'line:^\[fixture\] memo compiled fixed=1 changing=5$' "${same[@]}"
    [ -z "$STOPPED" ] || return 0
    device_gate memo-off-install
    if ! install_clean "$RUN/copy-off" > "$RUN/install-off.log" 2>&1; then
        record FAIL "memo-off: the install of the copy with the compiler off failed (see $RUN/install-off.log); the run stops"
        STOPPED=1
        return 0
    fi
    START_LINE=$(start_line "$OFF_UPDATE_ID")
    # The channel compiler-off of the default server names the bundle of this copy.
    step memo-off memo 1 "QUERY=$QUERY&channel=compiler-off" FIXED_FIRST=4 CHANGING_FIRST=4 FIXED_SECOND=6 CHANGING_SECOND=6 -- \
        'line:^\[fixture\] memo compiled fixed=4 changing=4$' 'line:^\[fixture\] memo compiled fixed=6 changing=6$' "${same[@]}"
    START_LINE=$(start_line "$UPDATE_ID")
    [ -z "$STOPPED" ] || return 0
    device_gate memo-on-install
    if ! install_clean "$RUN/copy" > "$RUN/install-on.log" 2>&1; then
        record FAIL "memo-off: the install of the copy with the compiler on failed (see $RUN/install-on.log); the run stops"
        STOPPED=1
    fi
}

# Spike S4, part 1 (docs/plans/2026-12-07-sync-2c-offline.md, Task 4): op-sqlite stores rows that stay over a stop of
# the app. The first step starts with no app data; the second stops the app and starts it with its data.
sqlite_steps() {
    step sqlite sqlite 1 -- 'line:^\[fixture\] sqlite rows=0 last=0 journal=wal$' 'line:^\[fixture\] sqlite added n=2$'
    step sqlite-again sqlite-again 1 -- 'line:^\[fixture\] sqlite rows=1 last=2 journal=wal$' \
        'line:^\[fixture\] sqlite added n=3$'
}

# Spike S4, part 2 (docs/plans/2026-12-07-sync-2c-offline.md, Task 19): the offline write queue on SQLite. The step
# queue-write makes two writes with no server and stops the app (its flow); the runner then starts the server; the
# step queue-read starts the app with its data. The rows of the subscription come only from the server, so `rows=2`
# with the two titles proves that the stored writes reached it, each one time.
queue_steps() {
    step queue-write queue-write 1 -- 'line:^\[fixture\] queue entries=2 mode=persistent socket=(connecting|closed)$' \
        'line:^\[fixture\] queue stored=2$' 'noline:^\[fixture\] queue rows=' 'noline:^\[fixture\] queue error'
    [ -z "$STOPPED" ] || return 0
    if queue_server_start; then
        record ok "queue: the server of example/ is ready on port $QUEUE_SERVER_PORT, behind the relay on port $QUEUE_PORT"
    else
        record FAIL "queue: the server ended before its ready line: $(tail -3 "$RUN/queue-server.err" | tr '\n' ' ')(see $RUN/queue-server.err); queue-read does not run"
        queue_server_stop
        return 0
    fi
    # The first status line after the load has the two stored writes; the last, after the server's answers, none.
    step queue-read queue-read 1 -- 'line:^\[fixture\] queue entries=2 mode=persistent socket=(connecting|open)$' \
        'line:^\[fixture\] queue entries=0 mode=persistent socket=open$' 'line:^\[fixture\] queue rows=2$' \
        'line:^\[fixture\] queue titles=native 1,native 2$' 'noline:^\[fixture\] queue error'
    queue_server_stop
}

# downloadToFile against the test server (maestro/files.yaml: 11 cases, each logs `pass` or `fail`), then a JS reload
# during a download (maestro/files-reload.yaml: two JS starts; the check passes as kept or gone, app/files.tsx).
files_steps() {
    files_ready || return 0
    step files files 1 "FILES=$FILES_LINK" -- \
        'count:11:^\[fixture\] files [a-z0-9-]+ pass( |$)' 'noline:^\[fixture\] files [a-z0-9-]+ fail'
    step files-reload files-reload 2 "FILES=$FILES_LINK" -- \
        'line:^\[fixture\] files reload-check pass (kept|gone) ' 'line:^\[fixture\] files slow-stop pass' \
        'noline:^\[fixture\] files [a-z0-9-]+ fail'
}

# saveFile through the system dialog (maestro/files-save-<platform>.yaml), then the bytes of the saved file on the
# device: its SHA-256 must be the one of the server's big body. The runner deletes the file (it is not the app's, so
# the next install keeps it).
files_save_step() {
    files_ready || return 0
    local name="files-save-$PLATFORM" saved="fixture-save-$NONCE.bin" sha
    step "$name" "$name" 1 "FILES=$FILES_LINK" -- \
        'line:^\[fixture\] files save-[0-9]+ saved uri=' 'noline:^\[fixture\] files [a-z0-9-]+ fail'
    [ -z "$STOPPED" ] || return 0
    sha=$(saved_file_sha256 "$saved") || sha=
    if [ "$sha" = "$FILES_BIG_SHA" ]; then
        record ok "$name: the saved file $saved has the SHA-256 of the big body"
    else
        record FAIL "$name: the saved file $saved has the SHA-256 '${sha:-none: not found}' (want $FILES_BIG_SHA)"
    fi
    saved_file_remove "$saved" > /dev/null 2>&1 || record FAIL "$name: cannot delete the saved file $saved"
}

run_flow() {
    case "$1" in
        smoke) step smoke smoke 1 -- 'line:^\[fixture\] env FIXTURE_NOT_SET=undefined$' ;;
        native-views) step native-views native-views 1 -- 'noline:^\[fixture-native-views\] err' ;;
        gesture) step gesture gesture 1 -- 'noline:^\[fixture-gesture\] err' ;;
        styled) step styled styled 1 -- ;;
        assets) assets_step ;;
        depfix) step depfix depfix 1 -- ;;
        memo) memo_steps ;;
        worklet) step worklet worklet 1 -- 'line:^\[fixture\] worklet box w=50$' 'line:^\[fixture\] worklet box w=100$' \
            'line:^\[fixture\] worklet box w=120$' 'line:^\[fixture\] worklet entered size=60 finished=true$' ;;
        location) step "location-$PLATFORM" "location-$PLATFORM" 1 -- ;;
        deep-link) step deep-link deep-link 1 -- 'noline:^\[fixture-gesture\] err' ;;
        q6) q6_steps ;;
        sqlite) sqlite_steps ;;
        queue) queue_steps ;;
        # HOST: the host of the server address that the build inlines (lib/server-url.ts), which the help topic shows.
        packages) step packages packages 1 "HOST=$HOST_LOOPBACK:$QUEUE_PORT" -- ;;
        safe-area) step safe-area safe-area 1 -- 'line:^\[fixture\] safe-area same=true$' 'noline:RNCSafeArea' ;;
        live) step live live 1 -- 'noline:^\[fixture-live\] err' ;;
        files) files_steps ;;
        files-save) files_save_step ;;
        *) record FAIL "unknown flow '$1' (${ALL_FLOWS[*]}; ota alone)" ;;
    esac
}

[ ${#FLOWS[@]} -gt 0 ] || FLOWS=("${ALL_FLOWS[@]}")
for flow in "${FLOWS[@]}"; do
    run_flow "$flow"
done

echo "== the whole log"
# The windows follow one another (each starts at the previous end marker), so together they are the whole log of the
# run from the begin marker to the last end marker.
: > "$RUN/steps/all.log"
for log in ${STEP_LOGS[@]+"${STEP_LOGS[@]}"}; do cat "$log" >> "$RUN/steps/all.log"; done
check_lines all "$RUN/steps/all.log" "noline:$ERRORS" "count:$LAUNCHES:^\\[fixture\\] start " \
    "every:^\\[fixture\\] start ::$ANY_START_LINE"
if [ "$STEPS_RUN" -gt 0 ]; then
    record ok "$STEPS_RUN steps ran"
else
    record FAIL "no step ran"
fi
if [ "${FLOWS[*]}" = "${ALL_FLOWS[*]}" ]; then
    CHECKS=$(grep -c '^  \(ok\|FAIL\)' "$RESULT" || true)
    if [ "$STEPS_RUN" = "$EXPECTED_STEPS_ALL" ] && [ "$CHECKS" = "$EXPECTED_CHECKS_ALL" ]; then
        record ok "a whole run: $STEPS_RUN steps and $CHECKS checks"
    else
        record FAIL "a whole run: $STEPS_RUN steps and $CHECKS checks, want $EXPECTED_STEPS_ALL steps and $EXPECTED_CHECKS_ALL checks"
    fi
fi

OK=$(grep -c '^  ok' "$RESULT" || true)
FAILED=$(grep -c '^  FAIL' "$RESULT" || true)
echo "run time: $(($(date +%s) - STARTED_AT)) s; results in $RUN"
echo "$PLATFORM: $OK checks ok, $FAILED failed" | tee -a "$RESULT"
[ "$FAILED" = 0 ] && [ "$STEPS_RUN" -gt 0 ]
