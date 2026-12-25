# shellcheck shell=bash
# The flow `ota` of e2e-native/run.sh (sourced by run.sh when `ota` is the only flow; bash): the fixture's release
# binary against `ferrobase serve` and the `ferrobase ota` commands on the simulator or the emulator (design 5c,
# section 17, item 8; plan Task 20). run.sh has built target/release/ferrobase, read the tools and set NONCE and
# BUILD_ENV; it gives record, fail_setup, read_window and check_lines.
#
# What it does:
#  1. The bundles, each with `build-native --fingerprint <the fingerprint of the sources>`, the run's nonce, and
#     FERROBASE_PUBLIC_E2E_LABEL: E (the copy of the binary embeds it), A, B, C, T (FERROBASE_PUBLIC_E2E_FAIL=throw:
#     it throws before the root layout), H (hang: its JS thread never ends before the root layout), and V (B through
#     lib/ota-bundle98.py: bytecode version 98 in the file, 99 in native.json). Check: the six built bundles have
#     bytecode 99, and the seven update ids are different.
#  2. The stale check of the binary (as run.sh), and the copy of the binary with bundle E and the embedded manifest of
#     `ota embed`. Two checks.
#  3. Three servers `ferrobase serve --app example --data <dir> --port 0 --public-url http://localhost`, with
#     RUST_LOG=info,ota=debug,rolldown=warn (stderr to server-<n>.log; each request below /ota/v1 is one debug line):
#     S1 (data-1, `--prebuilt-native` A), S2 (data-2, C), S3 (data-3, A in the channel `elsewhere` only: no update for
#     the channel production; the native flag reserves /ota/v1, final review S10). On iOS each store has the
#     binary's link-set record (`ota register`). The runner reads each port from the ready line. Check: the three
#     servers are ready, and `ota status` of data-1 names A.
#  4. The device, the copy installed clean, then the steps of ota_steps. Each step: the runner's actions, one Maestro
#     flow (maestro/ota-start.yaml: stop the app, start it, wait for the step's text of `ota-state`, tap the mark; or
#     maestro/ota-link.yaml: the same with a link), then the checks of the app log window (lib/assert-log.py, with the
#     mark line) and of the bytes of a server log since the step began (lib/ota-server-log.py). The script holds the
#     number of checks of each step; another number is a failed check.
#  5. A check that steps ran, and the line `a whole ota run: <steps> steps and <checks> checks`.
#
# A step's start lines name the update: `[fixture] start updateId=<id> embedded=<true for E> runtimeVersion=<the
# fingerprint> hbc=99 at=<ms> nonce=<the run's nonce> label=<the bundle>`.

EXPECTED_STEPS_OTA=19
# 4 runner checks before the device, 150 of the 19 steps, 1 that steps ran.
EXPECTED_CHECKS_OTA=155
# The hang guard (seconds) of the wait for the line `[fixture] hang` on the live device log (lib/<platform>.sh
# log_wait_*): such a reader can lose a line, and then no event would end the wait. It is not a time limit of a
# check: the wait ends on its event, and a wait that the guard ends is a failed check that names the line. It is the
# second named exception of the plan's Global Constraints (review 20), with Maestro's `extendedWaitUntil … timeout`:
# it only fails a run that hangs; it is not an assertion on time.
# Exported: the log waits of lib/android.sh and lib/ios.sh read it.
export HANG_GUARD=120

# The number of checks of each step: the Maestro flow, the mark line, the app log checks and the server checks.
ota_expected_checks() {
    case "$1" in
        ota-first | ota-rollback | ota-damaged | ota-embedded | ota-again | ota-bytecode | ota-404) echo 8 ;;
        ota-disconnect | ota-reset | ota-reconnect) echo 9 ;;
        ota-newer | ota-other-server | ota-back | ota-throws | ota-killed | ota-channel) echo 7 ;;
        ota-same) echo 9 ;;
        ota-down) echo 6 ;;
        ota-refusal) echo 10 ;;
        *) echo 0 ;;
    esac
}

# The bundles' facts: ID (update id), DIR (build output) and LAUNCH (the server path of the launch file, a regex),
# indexed by the bundle's label. macOS's /bin/bash (3.2) has no associative array: an index of an indexed array is
# arithmetic, so each label is a variable that holds its index (ID[A] is ID[1]).
E=0 A=1 B=2 C=3 T=4 H=5 V=6
ID=() DIR=() LAUNCH=()

SERVER_PIDS=("" "" "" "")
SERVER_PORTS=("" "" "" "")

ota_cleanup() {
    local n
    log_wait_stop
    log_reader_stop
    for n in 1 2 3; do ota_server_stop "$n"; done
    if [ -n "${DEVICE:-}" ]; then
        device_stop
    fi
}

# ota_server_start <n> <port> [serve argument ...]: starts server <n> on data-<n> (port 0: a free port), and waits for
# its ready line (stdout, server-<n>.out); its stderr is appended to server-<n>.log. Sets SERVER_PIDS[n] and
# SERVER_PORTS[n].
ota_server_start() {
    local n="$1" port="$2"
    shift 2
    : > "$RUN/server-$n.out"
    (cd "$REPO" && RUST_LOG=info,ota=debug,rolldown=warn exec "$FB" serve --app example --data "$RUN/data-$n" \
        --port "$port" --public-url http://localhost "$@" > "$RUN/server-$n.out" 2>> "$RUN/server-$n.log") &
    SERVER_PIDS[n]=$!
    # The first line on stdout is the ready line; the end of the process first is a failure.
    if ! "${ASSERT[@]}" wait "$RUN/server-$n.out" 0 '"event":"ready"' "${SERVER_PIDS[n]}" > /dev/null 2> "$RUN/server-$n.wait"; then
        SERVER_PIDS[n]=
        return 1
    fi
    SERVER_PORTS[n]=$(python3 -I -c '
import json, sys
from urllib.parse import urlsplit
print(urlsplit(json.loads(open(sys.argv[1]).readline())["url"]).port)' "$RUN/server-$n.out") || return 1
}

# ota_server_stop <n>: ends server <n> and waits for the end of its process.
ota_server_stop() {
    local pid="${SERVER_PIDS[$1]}"
    [ -n "$pid" ] || return 0
    kill "$pid" 2> /dev/null || true
    wait "$pid" 2> /dev/null || true
    SERVER_PIDS[$1]=
}

ota_server_url() {
    echo "http://$HOST_LOOPBACK:${SERVER_PORTS[$1]}"
}

# ota_query <n> [<more>]: the query of a start link to server <n>.
ota_query() {
    echo "?server=$(python3 -I -c 'import sys, urllib.parse; print(urllib.parse.quote(sys.argv[1], safe=""))' "$(ota_server_url "$1")")${2:-}"
}

# ota_bundle <label> <fail mode, or empty>: builds the bundle of the label into bundle-<label>; prints its update id
# and bytecode version.
ota_bundle() {
    local out="$RUN/bundle-$1" bundle_env=("${BUILD_ENV[@]}" FERROBASE_PUBLIC_E2E_LABEL="$1")
    [ -z "$2" ] || bundle_env+=(FERROBASE_PUBLIC_E2E_FAIL="$2")
    "${bundle_env[@]}" "$FB" build-native --app "$FIXTURE" --platform "$PLATFORM" --out "$out" --fingerprint "$RV" \
        --json > "$out.json" 2> "$out.err" \
        || fail_setup "ferrobase build-native of bundle $1 failed: $(grep -m3 -E '^error' "$out.err" | tr '\n' ' ')"
    python3 -I -c 'import json, sys; r = json.load(open(sys.argv[1])); print(r["updateId"], r["bytecodeVersion"])' "$out.json" \
        || fail_setup "cannot read the result of the build of bundle $1 ($out.json)"
}

# ota_launch_hash <bundle dir>: the asset hash of the bundle's launch file (base64url of its SHA-256); its path on a
# server is $PAIR/assets/<hash>.
ota_launch_hash() {
    python3 -I - "$1" << 'PY'
import base64, json, os, sys
native = json.load(open(os.path.join(sys.argv[1], 'native.json')))
digest = bytes.fromhex(native['files'][native['launch']]['sha256'])
print(base64.urlsafe_b64encode(digest).decode().rstrip('='))
PY
}

ota_setup() {
    echo "== fingerprint and the bundles E, A, B, C, T, H and V (PATH=/usr/bin:/bin, no Node)"
    RV=$("${BUILD_ENV[@]}" "$FB" fingerprint --app "$FIXTURE" --platform "$PLATFORM" 2> "$RUN/fingerprint.err") \
        || fail_setup "ferrobase fingerprint failed: $(cat "$RUN/fingerprint.err")"
    local label facts versions=() ids=()
    for label in E A B C T H; do
        # ota_bundle runs in a subshell: its fail_setup ends only that subshell and prints the reason.
        case "$label" in
            T) facts=$(ota_bundle T throw) || fail_setup "the bundle T was not built" ;;
            H) facts=$(ota_bundle H hang) || fail_setup "the bundle H was not built" ;;
            *) facts=$(ota_bundle "$label" '') || fail_setup "the bundle $label was not built" ;;
        esac
        ID[label]=${facts% *}
        DIR[label]="$RUN/bundle-$label"
        versions+=("$label:${facts#* }")
        ids+=("${ID[$label]}")
    done
    DIR[V]="$RUN/bundle-V"
    python3 -I "$HERE/lib/ota-bundle98.py" "${DIR[B]}" "${DIR[V]}" 2> "$RUN/bundle-V.err" \
        || fail_setup "lib/ota-bundle98.py failed: $(tail -1 "$RUN/bundle-V.err")"
    ID[V]=$(python3 -I "$REPO/tools/ota-update-id.py" "${DIR[V]}" 2> "$RUN/bundle-V-id.err") \
        || fail_setup "cannot compute the update id of bundle V: $(tail -1 "$RUN/bundle-V-id.err")"
    ids+=("${ID[V]}")
    local distinct
    distinct=$(printf '%s\n' "${ids[@]}" | sort -u | wc -l | tr -d ' ')
    echo "fingerprint $RV, nonce $NONCE; update ids: E ${ID[E]} A ${ID[A]} B ${ID[B]} C ${ID[C]} T ${ID[T]} H ${ID[H]} V ${ID[V]}"
    if [ "$(printf '%s\n' "${versions[@]}" | grep -cv ':99$')" = 0 ] && [ "$distinct" = 7 ]; then
        record ok "the bundles E, A, B, C, T and H have bytecode 99, and E, A, B, C, T, H and V have 7 different update ids"
    else
        record FAIL "the bundles: bytecode ${versions[*]} (want 99 each); $distinct different update ids of 7"
    fi

    echo "== the release binary and its copy with bundle E"
    BINARY_RV=$(binary_runtime_version) || fail_setup "cannot read the runtime version of $BINARY"
    [ -n "$BINARY_RV" ] || fail_setup "no release binary of the fixture for $PLATFORM: run e2e-native/build-binaries.sh $PLATFORM"
    [ -f "$BINARY.record" ] || fail_setup "the release binary has no record $BINARY.record: run e2e-native/build-binaries.sh $PLATFORM"
    binary_record "$PLATFORM" "$RV" "${DIR[E]}" > "$RUN/binary.record" || fail_setup "cannot compute the binary record of bundle E"
    if ! cmp -s "$BINARY.record" "$RUN/binary.record"; then
        diff "$BINARY.record" "$RUN/binary.record" > "$RUN/binary.record.diff" || true
        fail_setup "the release binary is stale: its record differs from this build (first: $(grep -m1 '^[<>]' "$RUN/binary.record.diff"); see $RUN/binary.record.diff); run e2e-native/build-binaries.sh $PLATFORM"
    fi
    [ "$BINARY_RV" = "$RV" ] \
        || fail_setup "the release binary is stale: its runtime version is $BINARY_RV, the fingerprint of the sources is $RV; run e2e-native/build-binaries.sh $PLATFORM"
    record ok "the binary record equals the record of bundle E (fingerprint $RV)"
    local record_out=()
    [ "$PLATFORM" != ios ] || record_out=(--record-out "$RUN/link-set.json")
    EMBEDDED=$("${BUILD_ENV[@]}" "$FB" ota embed --app "$FIXTURE" --bundle "${DIR[E]}" ${record_out[@]+"${record_out[@]}"} 2> "$RUN/embed.err") \
        || fail_setup "ferrobase ota embed failed: $(tail -3 "$RUN/embed.err")"
    # The last read of the fixture's node_modules: run.sh took its lock. The servers below must not inherit it.
    fixture_lock_release
    if ! prepare_binary "${DIR[E]}" "$EMBEDDED" "$RUN/copy" > "$RUN/prepare.log" 2>&1; then
        fail_setup "the copy of the binary failed: $(tail -3 "$RUN/prepare.log" | tr '\n' ' ') (see $RUN/prepare.log)"
    fi
    case "$EMBEDDED" in
        *"\"id\":\"${ID[E]}\""*) record ok "the copy holds bundle E (byte for byte), and its embedded id is the update id of E (${ID[E]})" ;;
        *) record FAIL "the embedded manifest of the copy is $EMBEDDED, whose id is not the update id of E (${ID[E]})" ;;
    esac

    echo "== the servers S1 (A), S2 (C) and S3 (no update)"
    local n
    for n in 1 2 3; do
        mkdir -p "$RUN/data-$n"
        : > "$RUN/server-$n.log"
        if [ "$PLATFORM" = ios ]; then
            # The store imports an iOS update only for a fingerprint with the binary's link-set record (spec section 6).
            "$FB" ota register --data "$RUN/data-$n" --fingerprint "$RV" --record "$BINARY/ferrobase-link-set.json" \
                > "$RUN/register-$n.log" 2>&1 || fail_setup "ota register in data-$n failed: $(tail -3 "$RUN/register-$n.log")"
        fi
    done
    ota_server_start 1 0 --prebuilt-native "${DIR[A]}" || fail_setup "S1 ended before its ready line: $(tail -3 "$RUN/server-1.log")"
    ota_server_start 2 0 --prebuilt-native "${DIR[C]}" || fail_setup "S2 ended before its ready line: $(tail -3 "$RUN/server-2.log")"
    # S3 serves updates (a native flag reserves /ota/v1: final review, S10) but has none for the channel production.
    ota_server_start 3 0 --prebuilt-native "${DIR[A]}" --native-channel elsewhere \
        || fail_setup "S3 ended before its ready line: $(tail -3 "$RUN/server-3.log")"
    local status_current
    status_current=$("$FB" ota status --data "$RUN/data-1" --json 2> "$RUN/status-1.err" | python3 -I -c '
import json, sys
index = json.load(sys.stdin)
print(index["channels"]["production"][sys.argv[1]][sys.argv[2]]["current"])' "$PLATFORM" "$RV" 2>> "$RUN/status-1.err") || status_current=none
    if [ "$status_current" = "${ID[A]}" ]; then
        record ok "S1, S2 and S3 are ready (ports ${SERVER_PORTS[1]}, ${SERVER_PORTS[2]}, ${SERVER_PORTS[3]}), and ota status of data-1 names A (${ID[A]})"
    else
        record FAIL "ota status of data-1 names $status_current for $PLATFORM $RV, not A (${ID[A]}) (see $RUN/status-1.err)"
    fi
    PAIR="/ota/v1/production/hbc-99/$PLATFORM/$RV"
    MANIFEST="$PAIR/manifest\\.json\$"
    PROBE="/ota/v1/production/hbc-99/$PLATFORM/$PROBE_FINGERPRINT/manifest\\.json\$"
    local label_hash
    for label_hash in A B C T H V; do
        LAUNCH[label_hash]="$PAIR/assets/$(ota_launch_hash "${DIR[$label_hash]}")\$"
    done
}

# start_of <label>: the start line of a JS context of that bundle (a regex).
start_of() {
    local embedded=false
    [ "$1" != E ] || embedded=true
    echo "^\\[fixture\\] start updateId=${ID[$1]} embedded=$embedded runtimeVersion=$RV hbc=99 at=[0-9]+ nonce=$NONCE label=$1\$"
}

# state_is <text>: the last state line of the window is `[fixture-ota] state <text>` (and maybe more after a space).
state_is() {
    echo "last:^\\[fixture-ota\\] state ::^\\[fixture-ota\\] state $1( |\$)"
}

START='^\[fixture\] start '
# "No error line" (run.sh's ERRORS), except in the module's report of a refused update: after T (ota-throws) the
# launcher's reason of the refusal is the text of T's error ("Unhandled JS Exception: …"), which the module logs with
# each E_UPDATES_BAD_UPDATE (ota-again), and that line is expected there.
NO_ERROR="noline:^(?!\\[fixture-ota\\] (error code=E_UPDATES_BAD_UPDATE|bad update) ).*($ERRORS)"

# ota_begin <step>: the start of a step: the offsets of the server logs, and the number of check lines so far.
ota_begin() {
    STEP="$1"
    echo "== $STEP"
    STEPS_RUN=$((STEPS_RUN + 1))
    MARK=1
    local n
    for n in 1 2 3; do
        SERVER_FROM[n]=$(wc -c < "$RUN/server-$n.log" | tr -d ' ')
    done
    STEP_CHECKS_BEFORE=$(grep -c '^  \(ok\|FAIL\)' "$RESULT" || true)
}

# ota_maestro <flow> [NAME=value ...]: one Maestro flow of the step; its result is not a check (ota_flows records it).
ota_maestro() {
    local flow="$1" envs=()
    shift
    for value in "$@"; do envs+=(-e "$value"); done
    device_gate "$STEP $flow"
    (cd "$RUN" && maestro_on_device test -e APP_ID="$APP_ID" -e MARK="$MARK" ${envs[@]+"${envs[@]}"} \
        "$HERE/maestro/$flow.yaml") > "$RUN/maestro-$STEP-$flow.log" 2>&1
}

# ota_flow <flow> <state text> [QUERY=<query>]: the Maestro check of the step.
ota_flow() {
    local flow="$1" state="$2" began
    shift 2
    began=$(date +%s)
    if ota_maestro "$flow" STATE="$state" "$@"; then
        record ok "$STEP: Maestro flow $flow until $state ($(($(date +%s) - began)) s)"
    else
        record FAIL "$STEP: Maestro flow $flow until $state: $(grep -E 'FAILED|Assertion is false|not found' "$RUN/maestro-$STEP-$flow.log" | head -2 | tr '\n' ' ')"
        device_dialog_check "$STEP $flow"
    fi
}

# ota_app_checks <check ...>: reads the step's window of the app log and checks it, with the mark line.
ota_app_checks() {
    read_window "$STEP" || return 1
    check_lines "$STEP" "$RUN/steps/$STEP.log" "line:^\\[fixture\\] mark $MARK\$" "$@"
}

# ota_server_checks <n> <check ...>: the checks of the bytes of server <n>'s log since the step began. An exit other
# than "all evaluated" (0, 3) is a failed check.
ota_server_checks() {
    local n="$1" status=0
    shift
    python3 -I "$HERE/lib/ota-server-log.py" "--step=$STEP S$n" "$RUN/server-$n.log" "${SERVER_FROM[n]}" "$@" \
        > "$RUN/server-check.out" 2> "$RUN/server-check.err" || status=$?
    tee -a "$RESULT" < "$RUN/server-check.out"
    case "$status" in
        0 | 3) ;;
        *) record FAIL "$STEP: the server log checker exited $status, so its checks were not all evaluated: $(tail -1 "$RUN/server-check.err")" ;;
    esac
}

# ota_end: the step evaluated its number of checks.
ota_end() {
    local got want
    got=$(($(grep -c '^  \(ok\|FAIL\)' "$RESULT" || true) - STEP_CHECKS_BEFORE))
    want=$(ota_expected_checks "$STEP")
    [ "$got" = "$want" ] || record FAIL "$STEP: the step evaluated $got checks, want $want"
}

# ota_cmd <what> <ferrobase ota argument ...>: a command of the runner in a step; a failure is a failed check.
ota_cmd() {
    local what="$1"
    shift
    if ! "$FB" ota "$@" > "$RUN/cmd-$STEP.log" 2>&1; then
        record FAIL "$STEP: $what failed: $(tail -2 "$RUN/cmd-$STEP.log" | tr '\n' ' ')"
    fi
}

ota_steps() {
    local d1="$RUN/data-1"
    ota_begin ota-first
    ota_flow ota-link ota:current "QUERY=$(ota_query 1)"
    ota_app_checks "order:$(start_of E)|$(start_of A)" "count:2:$START" "$(state_is "current updateId=${ID[A]}")" "$NO_ERROR"
    ota_server_checks 1 "count:1:200:${LAUNCH[A]}" "some:200:$MANIFEST"
    ota_end
    [ -z "$STOPPED" ] || return 0

    ota_begin ota-newer
    ota_cmd "ota publish --bundle B" publish --data "$d1" --bundle "${DIR[B]}"
    ota_flow ota-start ota:current
    ota_app_checks "order:$(start_of A)|$(start_of B)" "count:2:$START" "$(state_is "current updateId=${ID[B]}")" "$NO_ERROR"
    ota_server_checks 1 "count:1:200:${LAUNCH[B]}"
    ota_end
    [ -z "$STOPPED" ] || return 0

    ota_begin ota-rollback
    ota_cmd "ota rollback" rollback --data "$d1" --platform "$PLATFORM" --fingerprint "$RV"
    ota_flow ota-start ota:current
    ota_app_checks "order:$(start_of B)|$(start_of A)" "count:2:$START" "line:^\\[fixture-ota\\] fetch fetched id=${ID[A]}\$" \
        "$(state_is "current updateId=${ID[A]}")" "$NO_ERROR"
    ota_server_checks 1 'none:/assets/'
    ota_end
    [ -z "$STOPPED" ] || return 0

    ota_begin ota-other-server
    ota_flow ota-link ota:current "QUERY=$(ota_query 2)"
    ota_app_checks "order:$(start_of A)|$(start_of C)" "count:2:$START" "$(state_is "current updateId=${ID[C]}")" "$NO_ERROR"
    ota_server_checks 2 "count:1:200:${LAUNCH[C]}"
    ota_end
    [ -z "$STOPPED" ] || return 0

    ota_begin ota-back
    ota_flow ota-link ota:current "QUERY=$(ota_query 1)"
    ota_app_checks "order:$(start_of C)|$(start_of A)" "count:2:$START" "$(state_is "current updateId=${ID[A]}")" "$NO_ERROR"
    ota_server_checks 1 'none:/assets/'
    ota_end
    [ -z "$STOPPED" ] || return 0

    ota_begin ota-same
    ota_flow ota-start ota:current
    ota_app_checks "count:1:$START" "line:$(start_of A)" 'line:^\[fixture-ota\] check none$' 'noline:^\[fixture-ota\] fetch ' \
        'noline:^\[fixture-ota\] reload$' "$NO_ERROR"
    ota_server_checks 1 'none:/assets/'
    ota_end
    [ -z "$STOPPED" ] || return 0

    ota_begin ota-down
    ota_server_stop 1
    ota_flow ota-start ota:offline
    ota_app_checks "count:1:$START" "line:$(start_of A)" "$(state_is 'offline code=E_UPDATES_CHECK usable=true')" "$NO_ERROR"
    ota_end
    [ -z "$STOPPED" ] || return 0

    # The damage flow and the start of the step are two windows: the damage window has the damage line (its start
    # of A is not a start of the step).
    ota_begin ota-damaged
    ota_server_start 1 "${SERVER_PORTS[1]}" --prebuilt-native "${DIR[A]}" \
        || record FAIL "$STEP: S1 did not start again on port ${SERVER_PORTS[1]}: $(tail -3 "$RUN/server-1.log")"
    local damage_ok=1
    ota_maestro ota-damage || { damage_ok=0; device_dialog_check "$STEP ota-damage"; }
    local step="$STEP"
    STEP="$step-damage"
    read_window "$STEP" || return 0
    STEP="$step"
    ota_flow ota-start ota:current
    if [ "$damage_ok" = 0 ]; then
        record FAIL "$STEP: Maestro flow ota-damage: $(grep -E 'FAILED|Assertion is false|not found' "$RUN/maestro-$STEP-ota-damage.log" | head -2 | tr '\n' ' ')"
    fi
    check_lines "$STEP" "$RUN/steps/$STEP-damage.log" "line:^\\[fixture-ota\\] damaged ${ID[A]}\$"
    # The launcher refuses the damaged launch file of A and falls back to `previous` (C, since ota-back; design 5c,
    # section 10, change 7); C's check names A, which is downloaded again.
    ota_app_checks "order:$(start_of C)|$(start_of A)" "count:2:$START" "$(state_is "current updateId=${ID[A]}")" "$NO_ERROR"
    ota_server_checks 1 "count:1:200:${LAUNCH[A]}"
    ota_end
    [ -z "$STOPPED" ] || return 0

    ota_begin ota-refusal
    ota_cmd "ota retire" retire --data "$d1" --platform "$PLATFORM" --fingerprint "$RV"
    ota_flow ota-start ota:refused:update_app
    ota_app_checks "count:1:$START" "line:$(start_of A)" "$(state_is 'refused reason=update_app httpStatus=426')" \
        'noline:^\[fixture-ota\] fetch ' "$NO_ERROR"
    ota_server_checks 1 "count:1:426:$MANIFEST" 'none:/assets/' 'lines:1: WARN .*update_app'
    ota_cmd "ota publish --id A" publish --data "$d1" --id "${ID[A]}"
    ota_end
    [ -z "$STOPPED" ] || return 0

    ota_begin ota-embedded
    ota_cmd "ota publish --bundle E" publish --data "$d1" --bundle "${DIR[E]}"
    ota_flow ota-start ota:current
    ota_app_checks "order:$(start_of A)|$(start_of E)" "count:2:$START" "line:$(start_of E)" \
        "$(state_is "current updateId=${ID[E]}")" "$NO_ERROR"
    ota_server_checks 1 'none:/assets/'
    ota_end
    [ -z "$STOPPED" ] || return 0

    # T throws before the root layout: the launcher refuses it and starts `previous` (E) in the same session. No
    # check of error lines: the update fails on purpose. E and S1 are the last current pair (ota-embedded), so the
    # refusal follows the pair rule: offline and usable (final review, S1).
    ota_begin ota-throws
    ota_cmd "ota publish --bundle T" publish --data "$d1" --bundle "${DIR[T]}"
    ota_flow ota-start ota:offline
    ota_app_checks "order:$(start_of E)|$(start_of T)|$(start_of E)" "count:3:$START" \
        "error:E_UPDATES_BAD_UPDATE:\"id\":\"${ID[T]}\"" "$(state_is 'offline code=E_UPDATES_BAD_UPDATE usable=true')"
    ota_server_checks 1 "count:1:200:${LAUNCH[T]}"
    ota_end
    [ -z "$STOPPED" ] || return 0

    ota_begin ota-again
    ota_flow ota-start ota:offline
    ota_app_checks "count:1:$START" "line:$(start_of E)" "$(state_is 'offline code=E_UPDATES_BAD_UPDATE usable=true')" \
        "noline:$START.* label=T\$" "$NO_ERROR"
    ota_server_checks 1 'none:/assets/'
    ota_end
    [ -z "$STOPPED" ] || return 0

    ota_killed_step
    [ -z "$STOPPED" ] || return 0

    ota_begin ota-bytecode
    ota_cmd "ota publish --bundle V" publish --data "$d1" --bundle "${DIR[V]}"
    ota_flow ota-start ota:offline
    # usable: E and S1 are the last current pair of the module (ota-embedded): design 5c, section 11, step 6.
    ota_app_checks "count:1:$START" "line:$(start_of E)" 'error:E_UPDATES_FETCH:' \
        "$(state_is 'offline code=E_UPDATES_FETCH usable=true')" "$NO_ERROR"
    ota_server_checks 1 "count:1:200:${LAUNCH[V]}"
    ota_end
    [ -z "$STOPPED" ] || return 0

    ota_begin ota-channel
    ota_cmd "ota publish --id B --channel staging" publish --data "$d1" --id "${ID[B]}" --channel staging
    ota_flow ota-link ota:current "QUERY=$(ota_query 1 '&channel=staging')"
    ota_app_checks "order:$(start_of E)|$(start_of B)" "count:2:$START" "$(state_is "current updateId=${ID[B]}")" "$NO_ERROR"
    ota_server_checks 1 "some:200:^/ota/v1/staging/hbc-99/$PLATFORM/$RV/manifest\\.json\$"
    ota_end
    [ -z "$STOPPED" ] || return 0

    ota_begin ota-404
    ota_flow ota-link ota:refused:no_update "QUERY=$(ota_query 3)"
    ota_app_checks "count:1:$START" "line:$(start_of B)" "$(state_is 'refused reason=no_update httpStatus=404')" "$NO_ERROR"
    ota_server_checks 3 "count:1:404:$MANIFEST" 'none:/assets/'
    ota_end
    [ -z "$STOPPED" ] || return 0

    # disconnectUpdates (a test hook of the link): the state is no-server, and the next start runs the embedded
    # bundle (design 5c, section 10, change 10; ruling after Task 19), not B, which the launcher selected last.
    ota_begin ota-disconnect
    ota_flow ota-link ota:no-server 'QUERY=?disconnect=1'
    ota_app_checks "count:1:$START" "line:$(start_of B)" 'line:^\[fixture-ota\] disconnected$' "$(state_is no-server)" "$NO_ERROR"
    ota_probe 3
    ota_server_checks 3 "count:1:404:$PROBE" "none:/$RV/"
    ota_end
    [ -z "$STOPPED" ] || return 0

    ota_begin ota-reset
    ota_flow ota-start ota:no-server
    ota_app_checks "count:1:$START" "line:$(start_of E)" "$(state_is no-server)" 'noline:^\[fixture-ota\] check ' "$NO_ERROR"
    ota_probe 3
    ota_server_checks 3 "count:1:404:$PROBE" "none:/$RV/"
    ota_end
    [ -z "$STOPPED" ] || return 0

    # Review 20, item 2: after the reset the launcher has no selection, so a connect to S1 again starts from E, fetches
    # A (named again by a publish: S1's current is V since ota-bytecode) and reloads onto it.
    ota_begin ota-reconnect
    ota_cmd "ota publish --id A" publish --data "$d1" --id "${ID[A]}"
    ota_flow ota-link ota:current "QUERY=$(ota_query 1)"
    ota_app_checks "order:$(start_of E)|$(start_of A)" "count:2:$START" "line:^\\[fixture-ota\\] fetch fetched id=${ID[A]}\$" \
        "$(state_is "current updateId=${ID[A]}")" "$NO_ERROR"
    ota_server_checks 1 "some:200:$MANIFEST" "count:1:200:${LAUNCH[A]}"
    ota_end
}

# The path of the runner's probe request (ota_probe): the manifest of a fingerprint that no binary has.
PROBE_FINGERPRINT=00000000000000000000

# ota_probe <n>: one manifest request of the runner to server <n>, for a fingerprint that no binary has: the positive
# control of a step's `none:` check of the app's paths (the step read the bytes of a live server log). The server
# writes its request line before it sends the answer, so the line is in the log when the request ends.
ota_probe() {
    local url
    url="http://127.0.0.1:${SERVER_PORTS[$1]}/ota/v1/production/hbc-99/$PLATFORM/$PROBE_FINGERPRINT/manifest.json"
    python3 -I -c 'import sys, urllib.error, urllib.request
try:
    urllib.request.urlopen(sys.argv[1]).read()
except urllib.error.HTTPError as error:
    error.read()' "$url" > /dev/null 2>&1 || true
}

# ota_hang_wait <wait log> <regex>: waits for a line of <regex> from the launched app; a failed check names why none
# came.
ota_hang_wait() {
    local status=0
    # The app's process ends with no such line (a crash of H), or a fatal line comes: the wait ends on that line.
    log_wait_line "$1" "$2" "FATAL|$(app_ended_pattern)" || status=$?
    case "$status" in
        0) return 0 ;;
        1) record FAIL "$STEP: the reader of the device log ended before the line [fixture] hang" ;;
        2) record FAIL "$STEP: the line [fixture] hang did not come: the app's process ended first: $(tail -1 "$1.wait-err")" ;;
        4) record FAIL "$STEP: the line [fixture] hang did not come, and no end of the app's process either: $(tail -1 "$1.wait-err")" ;;
        *) record FAIL "$STEP: the wait for the line [fixture] hang failed (exit $status): $(tail -1 "$1.wait-err")" ;;
    esac
    return 1
}

# H hangs before the root layout: the runner starts the app with no link, waits for the line `[fixture] hang` (an
# event of a reader of the live device log, lib/<platform>.sh), and ends the app. The next start finds the launch of H
# not proved: the launcher refuses H and starts E.
#
# H hangs in the first launch or in the second, and the client's own lines say which. When its fetch of H ends before
# the start gate, it reloads (`reload`) and H hangs in that launch. When the fetch ends after the gate (a slow host), it
# only stages H (`state staged`, with no `reload` before it), and H starts at the next launch.
ota_killed_step() {
    ota_begin ota-killed
    ota_cmd "ota publish --bundle H" publish --data "$RUN/data-1" --bundle "${DIR[H]}"
    local hang='^.*\[fixture\] hang$' reload='^.*\[fixture-ota\] reload$'
    local staged="^.*\\[fixture-ota\\] state staged updateId=${ID[H]}( |\$)"
    local launch wait_log pattern first
    for launch in 1 2; do
        app_stop > /dev/null 2>&1 || true
        # Before the reader of the live log starts: the wait for the hang line must not hold the gate's wait.
        device_gate "$STEP launch"
        wait_log="$RUN/steps/ota-killed.wait-$launch.log"
        pattern="$hang"
        [ "$launch" != 1 ] || pattern="$hang|$reload|$staged"
        if ! log_wait_start "$wait_log"; then
            record FAIL "$STEP: the reader of the live device log did not start: $(tail -1 "$wait_log.wait-err")"
            break
        fi
        if ! app_launch; then
            record FAIL "$STEP: the app did not start"
            break
        fi
        ota_hang_wait "$wait_log" "$pattern" || break
        # The line on which the wait ended: the first one of the pattern after the reader's marker.
        first=$(tail -n "+$((LOG_WAIT_AFTER + 1))" "$wait_log" | grep -E -m1 "$pattern" || true)
        case "$first" in
            *'[fixture] hang') break ;;
            *'[fixture-ota] reload')
                ota_hang_wait "$wait_log" "$hang" || true
                break
                ;;
        esac
        # Staged: a new reader for the next launch.
        log_wait_stop
    done
    app_stop > /dev/null 2>&1 || true
    log_wait_stop
    # E and S1 are still the last current pair: the refusal of H follows the pair rule (final review, S1).
    ota_flow ota-start ota:offline
    ota_app_checks 'count:1:^\[fixture\] hang$' "order:$(start_of E)|$(start_of H)|$(start_of E)" "count:3:$START" \
        "$(state_is 'offline code=E_UPDATES_BAD_UPDATE usable=true')"
    ota_server_checks 1 "count:1:200:${LAUNCH[H]}"
    ota_end
}

ota_main() {
    STEPS_RUN=0
    STOPPED=
    MARK=0
    SERVER_FROM=(0 0 0 0)
    trap ota_cleanup EXIT
    ota_setup

    echo "== device"
    load_gate boot || fail_setup "the load gate before the boot failed (see the line above)"
    device_start
    echo "device $DEVICE (started by this run: $STARTED_DEVICE)"
    appearance light
    device_gate install
    install_clean "$RUN/copy" > "$RUN/install.log" 2>&1 || fail_setup "the install of the copy failed (see $RUN/install.log)"
    log_reader_start
    windows_begin
    runner_log "begin $NONCE" > /dev/null || fail_setup "cannot write the runner's begin marker to the device log"

    ota_steps

    if [ "$STEPS_RUN" -gt 0 ]; then
        record ok "$STEPS_RUN steps ran"
    else
        record FAIL "no step ran"
    fi
    local checks ok failed
    checks=$(grep -c '^  \(ok\|FAIL\)' "$RESULT" || true)
    if [ "$STEPS_RUN" = "$EXPECTED_STEPS_OTA" ] && [ "$checks" = "$EXPECTED_CHECKS_OTA" ]; then
        record ok "a whole ota run: $STEPS_RUN steps and $checks checks"
    else
        record FAIL "a whole ota run: $STEPS_RUN steps and $checks checks, want $EXPECTED_STEPS_OTA steps and $EXPECTED_CHECKS_OTA checks"
    fi
    ok=$(grep -c '^  ok' "$RESULT" || true)
    failed=$(grep -c '^  FAIL' "$RESULT" || true)
    echo "run time: $(($(date +%s) - STARTED_AT)) s; results in $RUN"
    echo "$PLATFORM: $ok checks ok, $failed failed" | tee -a "$RESULT"
    [ "$failed" = 0 ] && [ "$STEPS_RUN" -gt 0 ]
}
