# shellcheck shell=bash
# The gates of the device steps of the runners (run.sh, run-dev.sh, trust-check.sh, lib/ota.sh; sourced; bash 3.2).
#
# Load gate: before each device step (a boot, an install, an app launch, a Maestro flow) the runner waits until the
# 1-min load average of the host is below the limit: FERROBASE_E2E_LOAD_MAX when it is set (0 turns the gate off),
# else 2 x the CPUs. While it waits it prints `load gate (<label>): 1-min load <l>, waits for < <max>
# (FERROBASE_E2E_LOAD_MAX overrides)` each LOAD_GATE_POLL s, and when it goes on after a wait `load gate (<label>):
# 1-min load <l> < <max>, go on after <n> s`. No line when the load is below the limit at once. No time bound. A limit
# or a load that cannot be read stops the run (fail closed).
#
# The runners call the gates at the call site of each device step, not inside the primitives (device_start,
# install_clean, maestro_on_device, ...): a primitive often runs with its output in a step log, so a wait line there
# would not show. The gates open no descriptor: a descriptor left open goes into the adb daemon (lib/android.sh).
#
# load_read, load_cpus and load_pause are functions so that a test can replace them after it sources this file.

LOAD_GATE_POLL=15
# A load or a limit: digits, with an optional fraction. Every value is checked with it before awk compares it.
LOAD_NUMBER='^[0-9]+([.][0-9]+)?$'

# load_parse <text>: prints the first number of the text (the 1-min load of `sysctl -n vm.loadavg` on macOS,
# `{ 1.23 4.56 7.89 }`, or of /proc/loadavg on Linux, `1.23 4.56 7.89 2/345 6789`); 1 when it has none.
load_parse() {
    awk '{ for (i = 1; i <= NF; i++) if ($i ~ /^[0-9]+([.][0-9]+)?$/) { print $i; found = 1; exit } }
        END { exit !found }' <<< "$1"
}

# macOS has vm.loadavg; Linux has no such sysctl key and has /proc/loadavg.
load_read() {
    local text
    text=$(sysctl -n vm.loadavg 2> /dev/null) || text=$(cat /proc/loadavg) || return 1
    load_parse "$text"
}

load_cpus() {
    sysctl -n hw.ncpu 2> /dev/null || getconf _NPROCESSORS_ONLN
}

# load_max: prints the limit (0 = the gate is off); 1 with an error line on a bad FERROBASE_E2E_LOAD_MAX.
load_max() {
    if [ -n "${FERROBASE_E2E_LOAD_MAX+set}" ]; then
        local value=$FERROBASE_E2E_LOAD_MAX
        if ! [[ "$value" =~ $LOAD_NUMBER ]]; then
            echo "error: FERROBASE_E2E_LOAD_MAX='$value' is not a number: set a positive number, or 0 to turn the load gate off" >&2
            return 1
        fi
        if awk -v v="$value" 'BEGIN { exit !(v + 0 == 0) }'; then
            echo 0
        else
            echo "$value"
        fi
        return 0
    fi
    local cpus
    cpus=$(load_cpus) || cpus=
    if ! [[ "$cpus" =~ ^[1-9][0-9]*$ ]]; then
        echo "error: cannot read the CPU count of the host ('$cpus'): set FERROBASE_E2E_LOAD_MAX" >&2
        return 1
    fi
    echo $((cpus * 2))
}

load_pause() {
    sleep "$LOAD_GATE_POLL"
}

load_now() {
    date +%s
}

# load_gate <label>: returns when the load is below the limit; 1 with an error line when the limit or the load cannot
# be read.
load_gate() {
    local label=$1 max load pauses=0 began
    max=$(load_max) || { echo "error: load gate ($label): no limit" >&2; return 1; }
    [ "$max" != 0 ] || return 0
    began=$(load_now)
    while :; do
        # An unread load is empty, so the number check below names it (also where `set -e` acts in this function).
        load=$(load_read) || load=
        if ! [[ "$load" =~ $LOAD_NUMBER ]]; then
            echo "error: load gate ($label): cannot read the 1-min load of the host ('$load')" >&2
            return 1
        fi
        awk -v l="$load" -v m="$max" 'BEGIN { exit !(l + 0 < m + 0) }' && break
        echo "load gate ($label): 1-min load $load, waits for < $max (FERROBASE_E2E_LOAD_MAX overrides)"
        load_pause || { echo "error: load gate ($label): the pause failed" >&2; return 1; }
        pauses=$((pauses + 1))
    done
    [ "$pauses" = 0 ] || echo "load gate ($label): 1-min load $load < $max, go on after $(($(load_now) - began)) s"
}

# system_dialog_parse: reads a window list (`dumpsys window windows`) on stdin and prints each distinct title of a
# system dialog window, one a line: `Application Not Responding: <process>` (AOSP AppNotRespondingDialog) or
# `Application Error: <process>` (AppErrorDialog, "keeps stopping"). The titles are not localized. Only a window
# entry `Window{<hash> u<user> <title>}` counts (a `Window #` line or `mCurrentFocus=`), not a logcat `ANR in` line.
# Exit 0 also when it finds no title (grep's exit 1); not 0 when grep fails (exit 2) or sed or sort fails.
system_dialog_parse() {
    { grep -oE 'Window\{[0-9a-f]+ u[0-9]+ (Application Not Responding|Application Error): [^} ]+' || [ $? = 1 ]; } \
        | sed -E 's/^Window\{[0-9a-f]+ u[0-9]+ //' | sort -u
}

# device_dialog_check <label>: stops the run (exit 1) when a system dialog covers the screen of $DEVICE, or when its
# window list cannot be read. Every flow after such a dialog fails, so going on would give a false result. The run
# does not dismiss the dialog: the saved window list ($RUN/windows-<label>.txt) and the screen show what it was.
# The FAIL line goes to $RESULT when it is set. Never call it in a subshell: its exit must stop the runner (whose
# EXIT trap then cleans up as always).
device_dialog_check() {
    local label=$1 windows titles file quoted
    if ! windows=$(system_dialog_windows); then
        echo "error: $label: cannot read the windows of $DEVICE. The run stops." >&2
        [ -z "${RESULT:-}" ] || echo "  FAIL $label: cannot read the windows of the device; the run stops" >> "$RESULT"
        exit 1
    fi
    if ! titles=$(printf '%s\n' "$windows" | system_dialog_parse); then
        echo "error: $label: cannot read the dialogs in the window list of $DEVICE (system_dialog_parse failed). The run stops." >&2
        [ -z "${RESULT:-}" ] || echo "  FAIL $label: cannot read the dialogs in the window list of the device; the run stops" >> "$RESULT"
        exit 1
    fi
    [ -n "$titles" ] || return 0
    file="$RUN/windows-$(printf '%s' "$label" | tr -c 'A-Za-z0-9._-' _).txt"
    printf '%s\n' "$windows" > "$file" || echo "error: $label: cannot write the window list to $file" >&2
    quoted=$(printf '%s\n' "$titles" | sed 's/.*/"&"/' | paste -sd , - | sed 's/,/, /g')
    echo "error: $label: a system dialog covers the screen of $DEVICE: $quoted. The run does not dismiss it. The window list is in $file. The run stops." >&2
    [ -z "${RESULT:-}" ] || echo "  FAIL $label: a system dialog covers the screen: $quoted; the run stops" >> "$RESULT"
    exit 1
}

# device_gate <label>: the gate before a device step that is not a boot: the load gate, then the system dialog check.
# Exits 1 when either stops the run. Never call it in a subshell.
device_gate() {
    load_gate "$1" || exit 1
    device_dialog_check "$1"
}
