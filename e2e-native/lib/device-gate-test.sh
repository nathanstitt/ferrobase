#!/bin/bash
# device-gate-test.sh — the checks of the gates of the device steps (lib/device-gate.sh). No device, no sleep: the
# load source and the pause are stub functions defined after the file is sourced (a counter file gives a sequence of
# loads; the pause only counts).
#
# Usage: bash e2e-native/lib/device-gate-test.sh
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
WORK=$(mktemp -d "${TMPDIR:-/tmp}/ferrobase-device-gate-test.XXXXXX")
PASSED=0
FAILED=0
trap 'rm -rf "$WORK"' EXIT

check() { # check <name> <0 when good>
    if [ "$2" = 0 ]; then
        PASSED=$((PASSED + 1))
        echo "  ok   $1"
    else
        FAILED=$((FAILED + 1))
        echo "  FAIL $1"
    fi
}

# shellcheck source=SCRIPTDIR/device-gate.sh
source "$HERE/device-gate.sh" || exit 1

# --- load_parse: the recorded macOS text (sysctl -n vm.loadavg) and the Linux form (/proc/loadavg).
out=$(load_parse '{ 100.72 103.72 181.99 }')
check "load_parse of the macOS text is 100.72 ($out)" "$([ "$out" = 100.72 ] && echo 0)"
out=$(load_parse '3.45 2.10 1.98 2/345 6789')
check "load_parse of the Linux text is 3.45 ($out)" "$([ "$out" = 3.45 ] && echo 0)"
code=0
load_parse 'nothing' > /dev/null 2>&1 || code=$?
check "load_parse of a text with no number exits 1 ($code)" "$([ "$code" = 1 ] && echo 0)"

# --- load_max: 2 x the CPUs, or the override.
load_cpus() { echo 14; }
unset FERROBASE_E2E_LOAD_MAX
out=$(load_max)
check "load_max with 14 CPUs and no override is 28 ($out)" "$([ "$out" = 28 ] && echo 0)"
for value in 40 12.5; do
    out=$(FERROBASE_E2E_LOAD_MAX=$value load_max)
    check "load_max with the override $value is $value ($out)" "$([ "$out" = "$value" ] && echo 0)"
done
code=0
out=$(FERROBASE_E2E_LOAD_MAX=0 load_max 2>&1) || code=$?
check "load_max with the override 0 (off) prints 0 and exits 0 ($out, $code)" \
    "$([ "$out" = 0 ] && [ "$code" = 0 ] && echo 0)"
for value in abc -3 1e3 '' ' 5' 5x; do
    code=0
    err=$(FERROBASE_E2E_LOAD_MAX=$value load_max 2>&1 > /dev/null) || code=$?
    check "load_max with the override '$value' exits 1 and names FERROBASE_E2E_LOAD_MAX ($code: $err)" \
        "$([ "$code" = 1 ] && [[ "$err" == *FERROBASE_E2E_LOAD_MAX* ]] && echo 0)"
done

# --- load_gate: a sequence of loads (one a line in $WORK/loads), a pause that only counts.
load_read() {
    local n
    n=$(($(cat "$WORK/reads") + 1))
    echo "$n" > "$WORK/reads"
    sed -n "${n}p" "$WORK/loads" | grep . || return 1
}
load_pause() { echo x >> "$WORK/pauses"; }
gate() { # gate <label> <load>...: runs load_gate with the loads; sets code, out, err, pauses
    local label=$1
    shift
    printf '%s\n' "$@" > "$WORK/loads"
    echo 0 > "$WORK/reads"
    : > "$WORK/pauses"
    code=0
    load_gate "$label" > "$WORK/out" 2> "$WORK/err" || code=$?
    out=$(cat "$WORK/out")
    err=$(cat "$WORK/err")
    pauses=$(wc -l < "$WORK/pauses" | tr -d ' ')
}

gate step-x 40 30 27.9
check "load_gate with the loads 40 30 27.9 exits 0 after 2 pauses ($code, $pauses)" \
    "$([ "$code" = 0 ] && [ "$pauses" = 2 ] && echo 0)"
waits=$(grep -c 'waits for' <<< "$out")
check "load_gate prints 2 wait lines ($waits)" "$([ "$waits" = 2 ] && echo 0)"
line1=$(sed -n 1p <<< "$out")
line2=$(sed -n 2p <<< "$out")
line3=$(sed -n 3p <<< "$out")
check "the first wait line names step-x, 40 and 28 ($line1)" \
    "$([ "$line1" = 'load gate (step-x): 1-min load 40, waits for < 28 (FERROBASE_E2E_LOAD_MAX overrides)' ] && echo 0)"
check "the second wait line names step-x, 30 and 28 ($line2)" \
    "$([ "$line2" = 'load gate (step-x): 1-min load 30, waits for < 28 (FERROBASE_E2E_LOAD_MAX overrides)' ] && echo 0)"
check "the go-on line names 27.9 and the wait of 30 s ($line3)" \
    "$([ "$line3" = 'load gate (step-x): 1-min load 27.9 < 28, go on after 30 s' ] && echo 0)"
check "load_gate prints 3 lines and no error ($(wc -l <<< "$out"), $err)" \
    "$([ "$(wc -l <<< "$out" | tr -d ' ')" = 3 ] && [ -z "$err" ] && echo 0)"

gate step-y 28 27.99
check "load_gate with the loads 28 27.99 pauses once (28 is not < 28) ($code, $pauses)" \
    "$([ "$code" = 0 ] && [ "$pauses" = 1 ] && echo 0)"

gate step-z 27.99
check "load_gate with the load 27.99 does not pause and prints nothing ($code, $pauses, '$out$err')" \
    "$([ "$code" = 0 ] && [ "$pauses" = 0 ] && [ -z "$out$err" ] && echo 0)"

gate step-r
check "load_gate with a load that cannot be read exits 1 with no pause ($code, $pauses)" \
    "$([ "$code" = 1 ] && [ "$pauses" = 0 ] && echo 0)"
check "its error names the load ($err)" "$([[ "$err" == *load* ]] && [[ "$err" == *step-r* ]] && echo 0)"

FERROBASE_E2E_LOAD_MAX=12.5
gate step-o 20 12.4
check "load_gate with the override 12.5 waits at 20 and goes on at 12.4 ($code, $pauses)" \
    "$([ "$code" = 0 ] && [ "$pauses" = 1 ] && [[ "$out" == *'waits for < 12.5'* ]] && echo 0)"
FERROBASE_E2E_LOAD_MAX=0
gate step-off
check "load_gate with the override 0 (off) reads no load and goes on ($code, $(cat "$WORK/reads"), '$out$err')" \
    "$([ "$code" = 0 ] && [ "$(cat "$WORK/reads")" = 0 ] && [ -z "$out$err" ] && echo 0)"
FERROBASE_E2E_LOAD_MAX=abc
gate step-bad 1
check "load_gate with a bad override exits 1 with no read ($code, $(cat "$WORK/reads"), $err)" \
    "$([ "$code" = 1 ] && [ "$(cat "$WORK/reads")" = 0 ] && [[ "$err" == *FERROBASE_E2E_LOAD_MAX* ]] && echo 0)"
unset FERROBASE_E2E_LOAD_MAX

if [ "$FAILED" != 0 ]; then
    echo "device-gate-test: $PASSED checks ok, $FAILED failed"
    exit 1
fi
echo "device-gate-test: $PASSED checks ok"
