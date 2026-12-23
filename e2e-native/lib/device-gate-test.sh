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
    err=$(tr '\n' '|' < "$WORK/err")
    err=${err%|}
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

# --- system_dialog_parse: window lists in the AOSP form of `dumpsys window windows` (no recorded text with a dialog
# exists). A dialog window is titled `Application Not Responding: <process>` (AppNotRespondingDialog) or
# `Application Error: <process>` (AppErrorDialog); the titles are not localized.
cat > "$WORK/anr.txt" << 'TXT'
WINDOW MANAGER WINDOWS (dumpsys window windows)
  Window #3 Window{5e3a1c2 u0 Application Not Responding: com.android.systemui}:
    mDisplayId=0 rootTaskId=1 mSession=Session{8d1e2f0 581:1000} mOwnerUid=1000 showForAllUsers=true
    mAttrs={(0,0)(wrapxwrap) gr=CENTER sim={adjust=pan} ty=SYSTEM_ALERT fmt=TRANSLUCENT}
  Window #4 Window{3c4d5e6 u0 org.ferrobase.e2e.fixture/org.ferrobase.e2e.fixture.MainActivity}:
    mDisplayId=0 rootTaskId=12 mSession=Session{77a1b2c 4321:u0a190} mOwnerUid=10190 showForAllUsers=false
  mCurrentFocus=Window{5e3a1c2 u0 Application Not Responding: com.android.systemui}
  mFocusedApp=ActivityRecord{9f8e7d6 u0 org.ferrobase.e2e.fixture/.MainActivity t12}
TXT
cat > "$WORK/two.txt" << 'TXT'
WINDOW MANAGER WINDOWS (dumpsys window windows)
  Window #2 Window{a1b2c3d u0 Application Not Responding: org.ferrobase.e2e.fixture}:
  Window #3 Window{5e3a1c2 u0 Application Not Responding: com.android.systemui}:
  Window #4 Window{3c4d5e6 u0 org.ferrobase.e2e.fixture/org.ferrobase.e2e.fixture.MainActivity}:
  mCurrentFocus=Window{a1b2c3d u0 Application Not Responding: org.ferrobase.e2e.fixture}
TXT
cat > "$WORK/crash.txt" << 'TXT'
WINDOW MANAGER WINDOWS (dumpsys window windows)
  Window #3 Window{6b7c8d9 u0 Application Error: com.google.android.gms EXITING}:
  Window #4 Window{4d5e6f7 u0 Application Error: org.ferrobase.e2e.fixture}:
  mCurrentFocus=Window{4d5e6f7 u0 Application Error: org.ferrobase.e2e.fixture}
TXT
cat > "$WORK/normal.txt" << 'TXT'
WINDOW MANAGER WINDOWS (dumpsys window windows)
  Window #4 Window{3c4d5e6 u0 org.ferrobase.e2e.fixture/org.ferrobase.e2e.fixture.MainActivity}:
    mDisplayId=0 rootTaskId=12 mSession=Session{77a1b2c 4321:u0a190} mOwnerUid=10190 showForAllUsers=false
  mCurrentFocus=Window{3c4d5e6 u0 org.ferrobase.e2e.fixture/org.ferrobase.e2e.fixture.MainActivity}
  mFocusedApp=ActivityRecord{9f8e7d6 u0 org.ferrobase.e2e.fixture/.MainActivity t12}
TXT
# The recorded logcat line of the ANR of the NB-1 run: an ANR line outside a window entry does not count.
cat > "$WORK/logcat.txt" << 'TXT'
12-23 05:39:12.345   581   601 E ActivityManager: ANR in com.android.systemui
E/ActivityManager(  581): ANR in com.android.systemui
TXT
out=$(system_dialog_parse < "$WORK/anr.txt")
check "system_dialog_parse of one ANR gives its title ($out)" \
    "$([ "$out" = 'Application Not Responding: com.android.systemui' ] && echo 0)"
out=$(system_dialog_parse < "$WORK/two.txt" | sort)
want=$(printf '%s\n' 'Application Not Responding: com.android.systemui' \
    'Application Not Responding: org.ferrobase.e2e.fixture' | sort)
check "system_dialog_parse of two ANRs gives the set of both ($(tr '\n' ',' <<< "$out"))" \
    "$([ "$out" = "$want" ] && echo 0)"
out=$(system_dialog_parse < "$WORK/crash.txt" | sort)
want=$(printf '%s\n' 'Application Error: com.google.android.gms' 'Application Error: org.ferrobase.e2e.fixture' | sort)
check "system_dialog_parse of two crash dialogs gives the set of both ($(tr '\n' ',' <<< "$out"))" \
    "$([ "$out" = "$want" ] && echo 0)"
out=$(system_dialog_parse < "$WORK/normal.txt")
check "system_dialog_parse of a list with no dialog gives nothing ($out)" "$([ -z "$out" ] && echo 0)"
out=$(system_dialog_parse < "$WORK/logcat.txt")
check "system_dialog_parse of a logcat ANR line gives nothing ($out)" "$([ -z "$out" ] && echo 0)"

# --- device_gate and device_dialog_check: the load is below the limit; the window list is a fixture.
load_read() { echo 1; }
RUN="$WORK/run"
mkdir -p "$RUN"
DEVICE=emulator-5554
RESULT="$RUN/result.txt"
dialog() { # dialog <fixture or -fail> <gate|check> <label>: runs the gate in a subshell; sets code, out, err
    local fixture=$1 gate=$2 label=$3
    : > "$RESULT"
    code=0
    (
        if [ "$fixture" = -fail ]; then
            system_dialog_windows() { return 1; }
        else
            system_dialog_windows() { cat "$WORK/$fixture"; }
        fi
        if [ "$gate" = gate ]; then
            device_gate "$label"
        else
            device_dialog_check "$label"
        fi
    ) > "$WORK/out" 2> "$WORK/err" || code=$?
    out=$(cat "$WORK/out")
    err=$(cat "$WORK/err")
}

dialog anr.txt gate flow-x
check "device_gate with an ANR on the screen exits 1 ($code)" "$([ "$code" = 1 ] && echo 0)"
check "its error names flow-x, the dialog and that the run does not dismiss it ($err)" \
    "$([[ "$err" == *flow-x* ]] && [[ "$err" == *'"Application Not Responding: com.android.systemui"'* ]] \
        && [[ "$err" == *'does not dismiss'* ]] && [[ "$err" == *"$DEVICE"* ]] && echo 0)"
check "the result has the FAIL line ($(cat "$RESULT"))" \
    "$([ "$(cat "$RESULT")" = '  FAIL flow-x: a system dialog covers the screen: "Application Not Responding: com.android.systemui"; the run stops' ] && echo 0)"
check "the window list is in \$RUN/windows-flow-x.txt" "$(cmp -s "$WORK/anr.txt" "$RUN/windows-flow-x.txt" && echo 0)"
check "the error names the window list file" "$([[ "$err" == *"$RUN/windows-flow-x.txt"* ]] && echo 0)"

dialog crash.txt check 'ota-1 smoke'
check "device_dialog_check with a crash dialog exits 1 ($code)" "$([ "$code" = 1 ] && echo 0)"
check "its error names both dialogs ($err)" \
    "$([[ "$err" == *'"Application Error: com.google.android.gms"'* ]] \
        && [[ "$err" == *'"Application Error: org.ferrobase.e2e.fixture"'* ]] && echo 0)"
check "a label with a space gives a file-safe name (windows-ota-1_smoke.txt)" \
    "$(cmp -s "$WORK/crash.txt" "$RUN/windows-ota-1_smoke.txt" && echo 0)"

dialog normal.txt gate flow-n
check "device_gate with no dialog exits 0 with no output ($code, '$out$err')" \
    "$([ "$code" = 0 ] && [ -z "$out$err" ] && [ ! -s "$RESULT" ] && [ ! -e "$RUN/windows-flow-n.txt" ] && echo 0)"

dialog -fail gate flow-f
check "device_gate with an unreadable window list exits 1 ($code)" "$([ "$code" = 1 ] && echo 0)"
check "its error says that it cannot read the windows ($err)" \
    "$([[ "$err" == *'cannot read the windows'* ]] && [[ "$err" == *flow-f* ]] && echo 0)"

load_read() { return 1; }
dialog normal.txt gate flow-l
check "device_gate with an unreadable load exits 1 ($code, $err)" \
    "$([ "$code" = 1 ] && [[ "$err" == *'1-min load'* ]] && echo 0)"
load_read() { echo 1; }

# --- the platform readers: iOS prints nothing; Android asks adb (a stub) for the window list of $DEVICE. The
# platform files set their paths from HERE, so HERE is the work dir there and LIB is this directory.
LIB=$HERE
code=0
out=$(
    HERE=$WORK
    # shellcheck source=SCRIPTDIR/ios.sh
    source "$LIB/ios.sh" || exit 9
    device_gate flow-y 2>&1
) || code=$?
check "on iOS device_gate exits 0 with no output ($code, '$out')" "$([ "$code" = 0 ] && [ -z "$out" ] && echo 0)"

cat > "$WORK/adb" << 'SH'
#!/bin/sh
echo "adb $*"
SH
chmod +x "$WORK/adb"
out=$(
    HERE=$WORK
    APP_ID=org.ferrobase.e2e.fixture
    # shellcheck source=SCRIPTDIR/android.sh
    source "$LIB/android.sh" || exit 9
    ADB=$WORK/adb
    system_dialog_windows
)
check "on Android system_dialog_windows asks adb of the device for its windows ($out)" \
    "$([ "$out" = 'adb -s emulator-5554 shell dumpsys window windows' ] && echo 0)"

if [ "$FAILED" != 0 ]; then
    echo "device-gate-test: $PASSED checks ok, $FAILED failed"
    exit 1
fi
echo "device-gate-test: $PASSED checks ok"
