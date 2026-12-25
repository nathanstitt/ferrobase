#!/bin/bash
# ota-killed-test.sh — the checks of the launches of the step ota-killed (lib/ota.sh, ota_killed_step). No device, no
# sleep: each launch of the stand-in app appends recorded log lines to the file of the log reader, and the reader is a
# process that has ended, so a wait reads the whole file and never blocks.
#
# Usage: bash e2e-native/lib/ota-killed-test.sh
set -uo pipefail

LIB="$(cd "$(dirname "$0")" && pwd)"
# The variables that lib/ota.sh and lib/android.sh read.
HERE="$(dirname "$LIB")"
APP_ID=org.ferrobase.e2e.fixture
# run.sh's error pattern and the fingerprint: lib/ota.sh reads them.
export ERRORS=FATAL
RV=098b1d33ce1c9973d91c
WORK=$(mktemp -d "${TMPDIR:-/tmp}/ferrobase-ota-killed-test.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
PASSED=0
FAILED=0

check() { # check <name> <0 when good>
    if [ "$2" = 0 ]; then
        PASSED=$((PASSED + 1))
        echo "  ok   $1"
    else
        FAILED=$((FAILED + 1))
        echo "  FAIL $1"
    fi
}

# shellcheck source=SCRIPTDIR/android.sh
source "$LIB/android.sh" || exit 1
# shellcheck source=SCRIPTDIR/ota.sh
source "$LIB/ota.sh" || exit 1

# The stand-ins of the device and of the runner. log_wait_line and app_ended_pattern are the ones of lib/android.sh.
ota_begin() { STEP="$1"; }
ota_cmd() { :; }
ota_flow() { echo "flow $*" >> "$RUN/flows"; }
ota_app_checks() { :; }
ota_server_checks() { :; }
ota_end() { :; }
device_gate() { :; }
app_stop() { :; }
record() { echo "$1 $2" >> "$RUN/records"; }
log_wait_start() {
    WAIT_LOG="$1"
    : > "$WAIT_LOG"
    LOG_WAIT_AFTER=0
    LOG_WAIT_PID=$ENDED_PID
}
log_wait_stop() { :; }
app_launch() {
    LAUNCHES=$((LAUNCHES + 1))
    [ ! -f "$RUN/launch-$LAUNCHES" ] || sed 's/^/I\/ReactNativeJS( 100): /' "$RUN/launch-$LAUNCHES" >> "$WAIT_LOG"
}

true &
ENDED_PID=$!
wait "$ENDED_PID"

H_ID=3e154a7f0d79c77cffed8217a37e153b
ID[E]=c2dc43ff2303ef70c52fee7514e9e2a4
ID[H]=$H_ID
NONCE=64c22d1e4566cbce
LAUNCH[H]=unused
DIR[H]="$WORK/bundle-H"

# The recorded lines of a first launch up to the fetch (run nb1r3, Android).
START_E="[fixture] start updateId=c2dc43ff2303ef70c52fee7514e9e2a4 embedded=true runtimeVersion=098b1d33ce1c9973d91c hbc=99 at=1798164355842 nonce=64c22d1e4566cbce label=E
[fixture] env FIXTURE_NOT_SET=undefined
[fixture-ota] url http://10.0.2.2:59654/ota/v1/production/hbc-99
[fixture-ota] foreground skip check-in-flight
[fixture-ota] check available id=$H_ID"
GATE="[fixture-ota] gate
[fixture-ota] state offline code=E_UPDATES_GATE usable=true"
FETCHED="[fixture-ota] fetch fetched id=$H_ID"
STAGED="[fixture-ota] state staged updateId=$H_ID"
RELOAD="[fixture-ota] reload"
HANG="[fixture] start updateId=$H_ID embedded=false runtimeVersion=098b1d33ce1c9973d91c hbc=99 at=1798165155997 nonce=64c22d1e4566cbce label=H
[fixture] env FIXTURE_NOT_SET=undefined
[fixture] hang"

# run_step <name> <launches wanted> <failed checks wanted> <lines of launch 1> [<lines of launch 2>]
run_step() {
    local name="$1" want_launches="$2" want_fails="$3" fails
    RUN="$WORK/$name"
    mkdir -p "$RUN/steps"
    printf '%s\n' "$4" > "$RUN/launch-1"
    [ "$#" -lt 5 ] || printf '%s\n' "$5" > "$RUN/launch-2"
    : > "$RUN/records"
    : > "$RUN/flows"
    LAUNCHES=0
    ota_killed_step
    fails=$(grep -c '^FAIL ' "$RUN/records" || true)
    check "$name: $want_launches launch(es) with no link (got $LAUNCHES)" "$([ "$LAUNCHES" = "$want_launches" ] && echo 0)"
    check "$name: $want_fails failed check(s) (got $fails: $(tr '\n' ';' < "$RUN/records"))" \
        "$([ "$fails" = "$want_fails" ] && echo 0)"
    check "$name: the step runs its start flow" "$([ "$(cat "$RUN/flows")" = 'flow ota-start ota:offline' ] && echo 0)"
}

# The fetch ends before the gate: the client reloads, and H hangs in the first launch.
run_step started 1 0 "$START_E
$FETCHED
$RELOAD
$HANG"
# The client's `staged` state can follow its `reload` line before the old JS context ends.
run_step started-with-staged-state 1 0 "$START_E
$FETCHED
$RELOAD
$STAGED
$HANG"
# The gate fires while the reload runs: the reload line is what counts.
run_step gate-during-reload 1 0 "$START_E
$FETCHED
$RELOAD
$GATE
$HANG"
# The fetch ends after the gate: the update is staged, and H hangs in the second launch.
run_step staged-then-started 2 0 "$START_E
$GATE
$FETCHED
$STAGED" "$HANG"
# The client reloads, but H does not hang: a failed check, and no second launch.
run_step reload-no-hang 1 1 "$START_E
$FETCHED
$RELOAD"
# Neither order: a failed check, and no second launch.
run_step no-fetch 1 1 "$START_E"
# Staged, but the second launch does not start H: a failed check.
run_step staged-not-started 2 1 "$START_E
$GATE
$FETCHED
$STAGED" "$START_E"

if [ "$FAILED" != 0 ]; then
    echo "ota-killed-test: $PASSED checks ok, $FAILED failed"
    exit 1
fi
echo "ota-killed-test: $PASSED checks ok"
