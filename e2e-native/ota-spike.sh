#!/bin/bash
# ota-spike.sh <ios|android>... — the device run of the spike facts N1, N2, N3 and N6 of part 5c (design
# docs/specs/2026-12-07-build-5c-ota-design.md, section 5; plan docs/plans/2026-12-07-build-5c-ota.md, Tasks 2 to 6).
# A local command on macOS, not CI. Task 20 deletes it.
#
# Usage (macOS, from any directory; the platforms run one after the other):
#   JAVA_HOME=<JDK 17> ANDROID_HOME=<Android SDK> CARGO_HOME=<cargo home> e2e-native/ota-spike.sh ios android
# Needs: Xcode and an iOS simulator (FERROBASE_E2E_IOS_DEVICE, lib/ios.sh), the Android SDK and an emulator or AVD
# (lib/android.sh), Maestro, python3, curl, cargo and pnpm, and the tools of build-binaries.sh and run.sh. A device
# that does not run is started with no window and stopped at the end (as run.sh does).
#
# For each platform:
#  1. build-binaries.sh <platform>: the release binary with the launcher patch (Task 1). Its embedded bundle is E
#     (e2e-native/out/<platform>), and its embedded manifest id is the update id of E.
#  2. The bundles A (FERROBASE_PUBLIC_E2E_LABEL=A), T (label T, FERROBASE_PUBLIC_E2E_FAIL=throw) and H (label H,
#     FAIL=hang), with `ferrobase build-native --fingerprint <the binary's fingerprint>`.
#  3. A copy of the binary (lib/<platform>.sh prepare_binary, with the id of E), and the spike server
#     (spike/scripts/update-server.py) on a free port of 127.0.0.1. The runner waits for the server's log line of its
#     answer to `GET /` before an app starts. The app gets http://127.0.0.1:<port> (iOS) or http://10.0.2.2:<port>
#     (Android: the emulator's address of the host) in its start link ferrobasefixture:///?server=<url>.
#  4. The device: started when it does not run, the copy installed clean, a begin marker in the device log.
#  5. The steps N1, N2, N3 throws, N3 again, N3 killed and N6, in this order, on the same install. Each step reads
#     only its own window: the app's lines of the device log after the previous marker up to its own end marker
#     (as run.sh does), and the server's log lines after the previous step. Each check comes from the app log or the
#     server log, never from the screen only. The script holds the number of checks of each step; another number is
#     a failed check. A step that stops the run (a lost marker) leaves each later step "not reached", which fails.
#  6. run.sh <platform> smoke: the binary with the patch still passes the smoke flow of part 5b.
#
# Output: one line for each fact, `<platform>: <fact> ok` or `<platform>: <fact> FAIL: <reason>`, then
# `<platform>: smoke ok` (or FAIL), then `<platform>: ota-spike <n> checks ok, <m> failed`. The exit is non-zero
# when a check failed or a step did not run. Results: e2e-native/out/ota-spike-<platform>/ (result.txt, the windows
# in steps/, the server log, Maestro's logs).
#
# Dry run (no device): OTA_SPIKE_DRY=<file> sources <file> after the functions of this script and of
# lib/<platform>.sh, so that it can replace each function that calls a device, a native build or run.sh
# (lib/ota-spike-dry.sh; its test is lib/ota-spike-test.py). OTA_SPIKE_OUT moves the results directory.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/.." && pwd)"

usage() {
    echo "usage: e2e-native/ota-spike.sh <ios|android>..." >&2
    exit 2
}

# The platforms run one after the other, each in its own process: a setup failure of one stops only that one.
if [ "${1:-}" != --platform ]; then
    [ $# -gt 0 ] || usage
    seen=" "
    for platform in "$@"; do
        case "$platform" in ios | android) ;; *) usage ;; esac
        case "$seen" in *" $platform "*) usage ;; esac
        seen="$seen$platform "
    done
    status=0
    for platform in "$@"; do
        /bin/bash "$0" --platform "$platform" || status=1
    done
    exit "$status"
fi
PLATFORM="$2"

FIXTURE="$HERE/fixture"
OUT_ROOT="${OTA_SPIKE_OUT:-$HERE/out}"
# The results of this platform; lib/<platform>.sh writes its own files here too.
RUN="$OUT_ROOT/ota-spike-$PLATFORM"
FB="$REPO/target/debug/ferrobase"
APP_ID=org.ferrobase.e2e.fixture
ASSERT=(python3 -I "$HERE/lib/assert-log.py")
STARTED_AT=$(date +%s)

# The facts in the order of the run: the name in the output and the number of checks of its step (run_step names
# the step function).
FACT_NAMES=("N1" "N2" "N3 throws" "N3 again" "N3 killed" "N6")
FACT_CHECKS=(5 5 5 3 5 4)
# The checks before the device (10: the build, the fingerprint and the embedded id of E, the bundles A, T and H,
# four different ids, the copy, the server, the device), the 27 of the steps, the smoke run.
SETUP_CHECKS=10
EXPECTED_CHECKS=$((SETUP_CHECKS + 1))
for checks in "${FACT_CHECKS[@]}"; do EXPECTED_CHECKS=$((EXPECTED_CHECKS + checks)); done

rm -rf "$RUN"
mkdir -p "$RUN/steps"
RESULT="$RUN/result.txt"
: > "$RESULT"
# The checks that the run evaluated (not the lines that say that a step was not reached or had another count).
EVALUATED=0
# The check lines of the step that runs, to count them.
FACT_OUT=
FACT=
# The fact at which the run stopped; each later fact is not reached.
STOPPED=
SERVER_PID=
SERVER_LINES=0
NONCE=$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')

# shellcheck source=lib/ios.sh
source "$HERE/lib/$PLATFORM.sh"

result_line() { # result_line <ok|FAIL> <scope> <text>: a check line of result.txt
    local mark='ok  '
    [ "$1" = ok ] || mark=FAIL
    echo "  $mark $PLATFORM $2: $3" | tee -a "$RESULT" ${FACT_OUT:+"$FACT_OUT"}
}

# record <ok|FAIL> <scope> <text>: a check of the setup or of the smoke run.
record() {
    EVALUATED=$((EVALUATED + 1))
    result_line "$@"
}

# fail_meta <scope> <text>: a failed line that is not an evaluated check (another count, a step not reached).
fail_meta() {
    result_line FAIL "$1" "$2"
}

# owner <text>: a line that the owner reads, `<platform>: <text>`.
owner() {
    echo "$PLATFORM: $*" | tee -a "$RESULT"
}

# finish: the last line for the owner; returns 1 when a check failed.
finish() {
    local ok failed
    ok=$(grep -c '^  ok ' "$RESULT" || true)
    failed=$(grep -c '^  FAIL ' "$RESULT" || true)
    echo "run time: $(($(date +%s) - STARTED_AT)) s; results in $RUN"
    owner "ota-spike $ok checks ok, $failed failed"
    [ "$failed" = 0 ]
}

# fail_setup <reason>: the run cannot start its steps (lib/<platform>.sh calls it too). Each fact and the smoke run
# are not reached.
fail_setup() {
    result_line FAIL setup "$*"
    owner "setup FAIL: $*"
    local fact
    for fact in "${FACT_NAMES[@]}" smoke; do
        fail_meta "$fact" "not reached: setup failed"
        owner "$fact FAIL: not reached: setup failed"
    done
    finish || true
    exit 1
}

cleanup() {
    if [ -n "$SERVER_PID" ]; then
        kill "$SERVER_PID" 2> /dev/null || true
        wait "$SERVER_PID" 2> /dev/null || true
    fi
    log_reader_stop
    [ -z "${DEVICE:-}" ] || device_stop
}

# ---- setup

ota_tools() {
    [ "$(uname -s)" = Darwin ] || fail_setup "ota-spike.sh runs on macOS only"
    local tool
    for tool in python3 curl cargo pnpm; do
        command -v "$tool" > /dev/null || fail_setup "$tool not found on PATH"
    done
    MAESTRO=$(command -v maestro || true)
    [ -n "$MAESTRO" ] || MAESTRO="$HOME/.maestro/bin/maestro"
    [ -x "$MAESTRO" ] || fail_setup "Maestro not found (on PATH or in ~/.maestro/bin)"
    [ -n "${JAVA_HOME:-}" ] || fail_setup "set JAVA_HOME to a JDK 17 (Maestro, Gradle)"
    local release
    release=$(sed -n 's/^JAVA_VERSION="\(.*\)"$/\1/p' "$JAVA_HOME/release" 2> /dev/null || true)
    case "$release" in
        17 | 17.*) ;;
        *) fail_setup "JAVA_HOME ($JAVA_HOME) is not a JDK 17 (its release file says '${release:-nothing}')" ;;
    esac
    export JAVA_HOME
    platform_tools
}

# The release binary and bundle E (e2e-native/out/<platform>), about 7 (iOS) or 9 (Android) minutes.
build_binary() {
    echo "== build-binaries.sh $PLATFORM"
    "$HERE/build-binaries.sh" "$PLATFORM" > "$RUN/build-binaries.log" 2>&1 \
        || fail_setup "e2e-native/build-binaries.sh $PLATFORM failed: $(tail -2 "$RUN/build-binaries.log" | tr '\n' ' ')(see $RUN/build-binaries.log)"
    E_DIR="$HERE/out/$PLATFORM"
    record ok setup "build-binaries.sh $PLATFORM: $BINARY"
}

# build_bundle <label> <fail mode, or empty> <out dir>: a bundle of the fixture for the binary's fingerprint, built
# with no Node on PATH (as run.sh does).
build_bundle() {
    local build_env=(env -i PATH=/usr/bin:/bin TMPDIR="${TMPDIR:-/tmp}" FERROBASE_PUBLIC_E2E_LABEL="$1")
    [ -z "$2" ] || build_env+=(FERROBASE_PUBLIC_E2E_FAIL="$2")
    "${build_env[@]}" "$FB" build-native --app "$FIXTURE" --platform "$PLATFORM" --out "$3" --fingerprint "$RV" \
        --json > "$3.json" 2> "$3.err"
}

update_id() {
    python3 -I "$REPO/tools/ota-update-id.py" "$1"
}

# labelled_bundle <label> <fail mode, or empty> <out dir>: builds the bundle and prints its update id. On a failure
# it writes the reason to <out dir>.fail and returns 1 (it runs in a subshell: the caller stops the setup).
labelled_bundle() {
    if ! build_bundle "$@"; then
        echo "ferrobase build-native of bundle $1 failed: $(grep -m3 -E '^error' "$3.err" | tr '\n' ' ')" > "$3.fail"
        return 1
    fi
    local error
    if ! update_id "$3" 2> "$3.err-id"; then
        error=$(tail -1 "$3.err-id")
        echo "cannot compute the update id of bundle $1: $error" > "$3.fail"
        return 1
    fi
}

build_bundles() {
    echo "== the bundles E, A, T and H"
    RV=$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1])).get("fingerprint") or "")' "$E_DIR/native.json") \
        || fail_setup "cannot read the fingerprint of bundle E ($E_DIR/native.json)"
    BYTECODE=$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1])).get("bytecodeVersion"))' "$E_DIR/native.json") \
        || fail_setup "cannot read the bytecode version of bundle E ($E_DIR/native.json)"
    local binary_rv embedded
    binary_rv=$(binary_runtime_version) || fail_setup "cannot read the runtime version of $BINARY"
    [ -n "$RV" ] && [ "$binary_rv" = "$RV" ] \
        || fail_setup "bundle E has the fingerprint '$RV', the binary the runtime version '$binary_rv'"
    record ok setup "bundle E and the binary have the fingerprint $RV (bytecode $BYTECODE)"
    E_ID=$(update_id "$E_DIR") || fail_setup "cannot compute the update id of bundle E"
    embedded=$(binary_embedded_id) || fail_setup "cannot read the embedded manifest of $BINARY"
    [ "$embedded" = "$E_ID" ] || fail_setup "the binary's embedded id is '$embedded', the update id of bundle E is $E_ID"
    record ok setup "the binary's embedded id is the update id of bundle E ($E_ID)"
    A_DIR="$RUN/bundle-A"
    A_ID=$(labelled_bundle A '' "$A_DIR") || fail_setup "$(tail -1 "$A_DIR.fail")"
    record ok setup "bundle A (label A): update id $A_ID"
    T_DIR="$RUN/bundle-T"
    T_ID=$(labelled_bundle T throw "$T_DIR") || fail_setup "$(tail -1 "$T_DIR.fail")"
    record ok setup "bundle T (label T, fail throw): update id $T_ID"
    H_DIR="$RUN/bundle-H"
    H_ID=$(labelled_bundle H hang "$H_DIR") || fail_setup "$(tail -1 "$H_DIR.fail")"
    record ok setup "bundle H (label H, fail hang): update id $H_ID"
    [ "$(printf '%s\n' "$E_ID" "$A_ID" "$T_ID" "$H_ID" | sort -u | wc -l | tr -d ' ')" = 4 ] \
        || fail_setup "the update ids of E, A, T and H are not four different ids ($E_ID $A_ID $T_ID $H_ID)"
    record ok setup "E, A, T and H have four different update ids"
}

prepare_copy() {
    prepare_binary "$E_DIR" "$E_ID" "$RUN/copy" > "$RUN/prepare.log" 2>&1 \
        || fail_setup "the copy of the binary failed: $(tail -2 "$RUN/prepare.log" | tr '\n' ' ')(see $RUN/prepare.log)"
    record ok setup "the copy of the binary holds bundle E and the embedded id $E_ID"
}

free_port() {
    python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()'
}

server_start() {
    SERVER_ROOT="$RUN/server-root"
    SERVER_LOG="$RUN/server.log"
    mkdir -p "$SERVER_ROOT"
    : > "$SERVER_LOG"
    : > "$RUN/server.err"
    PORT="${OTA_SPIKE_PORT:-$(free_port)}"
    python3 -I "$REPO/spike/scripts/update-server.py" --root "$SERVER_ROOT" --port "$PORT" --log "$SERVER_LOG" \
        2> "$RUN/server.err" &
    SERVER_PID=$!
    # The server writes its first line after it has bound the port; a bind error ends the process.
    "${ASSERT[@]}" wait "$RUN/server.err" 0 '^update-server: ' "$SERVER_PID" > /dev/null 2>&1 \
        || fail_setup "the spike server ended before it listened on port $PORT: $(tail -1 "$RUN/server.err")"
    curl -s -o /dev/null "http://127.0.0.1:$PORT/" || fail_setup "no answer from the spike server on port $PORT"
    "${ASSERT[@]}" wait "$SERVER_LOG" 0 '^[^ ]+ GET / 404 ' "$SERVER_PID" > /dev/null 2>&1 \
        || fail_setup "the spike server ended before it logged its answer to GET /"
    SERVER_LINES=$(wc -l < "$SERVER_LOG" | tr -d ' ')
    SERVER_URL="http://$OTA_SERVER_HOST:$PORT"
    record ok setup "the spike server answers on port $PORT; the app gets $SERVER_URL"
}

device_prepare() {
    device_start
    echo "device $DEVICE (started by this run: $STARTED_DEVICE)"
    log_reader_start
    install_clean "$RUN/copy" > "$RUN/install.log" 2>&1 \
        || fail_setup "the install of the copy failed (see $RUN/install.log)"
    PREV_MARKER="e2e-runner begin $NONCE"
    PREV_TIME=$(date '+%Y-%m-%d %H:%M:%S')
    runner_log "begin $NONCE" > /dev/null || fail_setup "cannot write the runner's begin marker to the device log"
    record ok setup "device $DEVICE: the copy is installed, and the device log has the begin marker"
}

# ---- the helpers of the steps (Tasks 3 to 6)

# step_record <ok|FAIL> <text>: a check of the step that runs.
step_record() {
    result_line "$1" "$FACT" "$2"
}

# stop_run <text>: a failed check that ends the steps; each later fact is not reached.
stop_run() {
    step_record FAIL "$1; the run stops"
    STOPPED="$FACT"
}

# step_checks <messages file> <check>...: the checks of lib/assert-log.py on one window of the step. An exit other
# than "all evaluated" (0: all pass, 3: one failed) is a failed check.
step_checks() {
    local file="$1" status=0
    shift
    "${ASSERT[@]}" check "$PLATFORM $FACT" "$file" "$@" > "$RUN/check.out" 2> "$RUN/check.err" || status=$?
    tee -a "$RESULT" "$FACT_OUT" < "$RUN/check.out"
    case "$status" in
        0 | 3) ;;
        *) step_record FAIL "the log checker exited $status, so its checks were not all evaluated: $(tail -1 "$RUN/check.err")" ;;
    esac
}

slug() {
    tr 'A-Z ' 'a-z-' <<< "$1"
}

# read_window <name>: writes the end marker of <name>, reads the device log, and writes the app's lines since the
# previous marker to steps/<name>.log and the server's lines since the previous window to steps/<name>.server.log.
# A lost marker stops the run (returns 1).
read_window() {
    local name status=0
    name=$(slug "$1")
    local end="e2e-runner end $name $NONCE"
    runner_log "end $name $NONCE" > /dev/null || { stop_run "cannot write the end marker of $1 to the device log"; return 1; }
    log_dump "$RUN/dump-$name.txt" "$PREV_TIME" "$end" || { stop_run "the read of the device log for $1 failed"; return 1; }
    "${ASSERT[@]}" window "$RUN/dump-$name.txt" "$PREV_MARKER" "$end" "$RUN/steps/$name.log" > "$RUN/window.out" 2>&1 \
        || status=$?
    case "$status" in
        0) ;;
        6) stop_run "the device log no longer has the marker before $1 (lines were lost)"; return 1 ;;
        7) stop_run "the device log does not have the end marker of $1"; return 1 ;;
        *) stop_run "the window read of $1 failed (exit $status): $(tail -1 "$RUN/window.out")"; return 1 ;;
    esac
    PREV_MARKER="$end"
    PREV_TIME=$(marker_time "$RUN/dump-$name.txt" "$end")
    tail -n "+$((SERVER_LINES + 1))" "$SERVER_LOG" > "$RUN/steps/$name.server.log"
    SERVER_LINES=$((SERVER_LINES + $(wc -l < "$RUN/steps/$name.server.log")))
}

# publish <bundle dir> [--bytecode <m>]: puts the bundle on the server for the binary's pair; prints its update id.
publish() {
    python3 -I "$HERE/lib/ota-spike-publish.py" ${2:+"$2"} ${3:+"$3"} "$1" "$SERVER_ROOT"
}

# unpublish: the server has no update for the binary's pair (a manifest request gets 426).
unpublish() {
    rm -rf "${SERVER_ROOT:?}/hbc-$BYTECODE/$PLATFORM/$RV"
}

# run_maestro <flow> [NAME=value ...]: a Maestro flow of maestro/ (its log in maestro-<flow>-<step>.log). A failed
# flow is a failed check of the step.
run_maestro() {
    local flow="$1" envs=() log
    shift
    for value in "$@"; do envs+=(-e "$value"); done
    log="$RUN/maestro-$flow-$(slug "$FACT").log"
    if ! (cd "$RUN" && "$MAESTRO" --device "$DEVICE" test -e APP_ID="$APP_ID" ${envs[@]+"${envs[@]}"} "$HERE/maestro/$flow.yaml") \
        > "$log" 2>&1; then
        step_record FAIL "Maestro flow $flow failed: $(grep -E 'FAILED|Assertion is false|not found' "$log" | head -2 | tr '\n' ' ')(see $log)"
        return 1
    fi
}

# open_app [WAIT=end]: stops the app and opens it with the start link of the server (maestro/ota-spike-open.yaml);
# with WAIT=end, the flow waits until the app's update flow ended with no reload.
open_app() {
    local server
    server=$(python3 -I -c 'import sys, urllib.parse; print(urllib.parse.quote(sys.argv[1], safe=""))' "$SERVER_URL")
    run_maestro ota-spike-open SERVER="$server" "${1:-WAIT=end}"
}

# start_app: stops the app and starts it with no link; waits until its update flow ended (maestro/ota-spike-start.yaml).
start_app() {
    run_maestro ota-spike-start
}

# ---- the steps; Tasks 3 to 6 write them (each holds its number of checks in FACT_CHECKS)

# N1 (Task 3): the server has no update for the binary's fingerprint; the app gets E_UPDATES_REFUSED with the JSON.
n1_refusal() {
    step_record FAIL "not written (Task 3)"
}

# N2 (Task 4): the app runs A; then the server names E; the app selects E with no download.
n2_embedded() {
    step_record FAIL "not written (Task 4)"
}

# N3 throws (Task 5): T throws before the root layout; the launcher falls back to A and refuses T.
n3_throws() {
    step_record FAIL "not written (Task 5)"
}

# N3 again (Task 5): T is still named; no download, E_UPDATES_BAD_UPDATE.
n3_again() {
    step_record FAIL "not written (Task 5)"
}

# N3 killed (Task 5): H hangs; the runner ends the app before the proof; the next start runs A and refuses H.
n3_killed() {
    step_record FAIL "not written (Task 5)"
}

# N6 (Task 6): A, proved by its root layout, runs again after the app is ended and started.
n6_proof() {
    step_record FAIL "not written (Task 6)"
}

# ---- the run

run_step() {
    case "$1" in
        N1) n1_refusal ;;
        N2) n2_embedded ;;
        "N3 throws") n3_throws ;;
        "N3 again") n3_again ;;
        "N3 killed") n3_killed ;;
        N6) n6_proof ;;
        *) step_record FAIL "no step for the fact $1" ;;
    esac
}

# run_fact <index>: runs the step of a fact and writes its line for the owner. The step's checks must be exactly
# its number; a step that stopped the run leaves each later fact not reached.
run_fact() {
    local i="$1"
    FACT="${FACT_NAMES[$i]}"
    local want="${FACT_CHECKS[$i]}" got first
    if [ -n "$STOPPED" ]; then
        fail_meta "$FACT" "not reached: the run stopped at $STOPPED"
        owner "$FACT FAIL: not reached: the run stopped at $STOPPED"
        return 0
    fi
    echo "== $FACT"
    FACT_OUT="$RUN/steps/$(slug "$FACT").checks"
    : > "$FACT_OUT"
    # A step checks each of its own commands: in a `||` list, `set -e` does not act inside the function.
    run_step "$FACT" || true
    local checks="$FACT_OUT"
    FACT_OUT=
    got=$(grep -c '^  \(ok\|FAIL\)' "$checks" || true)
    EVALUATED=$((EVALUATED + got))
    first=$(grep -m1 '^  FAIL' "$checks" || true)
    [ "$got" = "$want" ] || fail_meta "$FACT" "the step evaluated $got checks, want $want"
    if [ -n "$first" ]; then
        owner "$FACT FAIL: ${first#"  FAIL $PLATFORM $FACT: "}"
    elif [ "$got" != "$want" ]; then
        owner "$FACT FAIL: the step evaluated $got checks, want $want"
    else
        owner "$FACT ok"
    fi
}

smoke_command() {
    "$HERE/run.sh" "$PLATFORM" smoke
}

# The smoke flow of run.sh with the patched binary (run.sh builds its own bundle, copy and install).
run_smoke() {
    FACT=smoke
    echo "== run.sh $PLATFORM smoke"
    log_reader_stop
    local status=0 last
    smoke_command > "$RUN/run-smoke.log" 2>&1 || status=$?
    last=$(tail -1 "$RUN/run-smoke.log")
    if [ "$status" = 0 ] && grep -Eq "^$PLATFORM: [1-9][0-9]* checks ok, 0 failed\$" <<< "$last"; then
        record ok smoke "run.sh $PLATFORM smoke: $last"
        owner "smoke ok"
    else
        record FAIL smoke "run.sh $PLATFORM smoke exited $status: $last (see $RUN/run-smoke.log)"
        owner "smoke FAIL: run.sh $PLATFORM smoke exited $status: $last"
    fi
}

main() {
    [ -z "${OTA_SPIKE_DRY:-}" ] || echo "== DRY RUN ($OTA_SPIKE_DRY): no device, no native build; the facts are not proved"
    echo "== tools"
    ota_tools
    build_binary
    build_bundles
    prepare_copy
    echo "== the spike server"
    server_start
    echo "== device"
    device_prepare
    local i
    for i in "${!FACT_NAMES[@]}"; do
        run_fact "$i"
    done
    run_smoke
    [ "$EVALUATED" = "$EXPECTED_CHECKS" ] || fail_meta run "the run evaluated $EVALUATED checks, want $EXPECTED_CHECKS"
    finish
}

if [ -n "${OTA_SPIKE_DRY:-}" ]; then
    # shellcheck source=lib/ota-spike-dry.sh
    source "$OTA_SPIKE_DRY"
fi
trap cleanup EXIT
main
