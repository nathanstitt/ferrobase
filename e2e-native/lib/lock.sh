# shellcheck shell=bash
# Sourced. One device run at a time on this machine (spec 21). Call it as the first step: device_lock "$@".
#
# The lock is an flock(2) lock on descriptor 8, which the runner's own shell opens on the lock file
# ${FERROBASE_DEVICE_LOCK_DIR:-$HOME/Library/Caches/ferrobase}/device.lock (lib/device-lock.py takes it). Each child of
# the runner inherits the descriptor, so the lock is free only when the last process that holds it ended: a kill -9 of
# the runner leaves no child that runs with no lock.
#
# The runner then runs in a process group of its own (a new start of the script with setpgrp, as a child, when it is not
# the leader of its group; the first shell stays in its caller's group and forwards INT, TERM and HUP to the runner's
# group, so ^C on a terminal reaches the runner), and a guard process (FERROBASE_DEVICE_LOCK_GUARD) waits for the end of the runner and then stops the
# whole group with kill -9: also after a kill -9 of the runner, no server, log reader or Maestro of the run stays. A
# process that leaves the group (a daemon) keeps the lock until it ends: start a daemon with `8>&-`.
#
# A script that a locked runner starts (descriptor 8 inherited) takes the same lock again at once.
#
# A held lock: a message on stderr and the code 75 (EX_TEMPFAIL). Only that refusal gives 75 from here; a setup error
# gives 1.
DEVICE_LOCK_LIB="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

device_lock() {
    local dir="${FERROBASE_DEVICE_LOCK_DIR:-$HOME/Library/Caches/ferrobase}" code=0
    local file="$dir/device.lock"
    command -v python3 > /dev/null || { echo "error: python3 not found (the device lock needs it)" >&2; exit 1; }
    command -v perl > /dev/null || { echo "error: perl not found (the device lock needs it)" >&2; exit 1; }
    # Descriptor 8 inherited and open on the lock file: a script of a locked runner, or this script after its new
    # start below. The flock of the same open file is granted again.
    if [ -e "$file" ]; then
        python3 -I "$DEVICE_LOCK_LIB/device-lock.py" "$file" 2> /dev/null || code=$?
        if [ "$code" = 0 ]; then
            # The new start that the first shell (the parent) made: the value is the parent's pid.
            if [ "${FERROBASE_DEVICE_LOCK_LEADER:-}" = "$PPID" ]; then
                unset FERROBASE_DEVICE_LOCK_LEADER
                device_lock_guard
            fi
            return 0
        fi
    fi
    mkdir -p "$dir" 2> /dev/null || { echo "error: cannot make the lock directory $dir" >&2; exit 1; }
    exec 8>> "$file" || { echo "error: cannot open the lock file $file" >&2; exit 1; }
    code=0
    python3 -I "$DEVICE_LOCK_LIB/device-lock.py" "$file" || code=$?
    case "$code" in
        0) ;;
        75)
            exec 8>&-
            echo "error: another device run holds $file; this run did not start" >&2
            exit 75
            ;;
        *)
            exec 8>&-
            echo "error: the device lock $file could not be taken (device-lock.py exited $code)" >&2
            exit 1
            ;;
    esac
    if [ "$(ps -o pgid= -p $$ | tr -d ' ')" = "$$" ]; then
        device_lock_guard
        return 0
    fi
    # A new start of the script, as a child that leads a group of its own, with descriptor 8 (and so the lock) kept.
    # This shell stays in the group of its caller: on a terminal that is the foreground group, which gets the signal of
    # ^C, and the runner's group is not. So this shell forwards INT, TERM and HUP to the runner's group (Review 7,
    # item 3), waits for the runner, and exits with its status. It does not hold the lock.
    export FERROBASE_DEVICE_LOCK_LEADER=$$
    # A background job of a shell starts with INT and QUIT ignored, and a script cannot trap a signal that was ignored at
    # its start: the runner gets them back to the default before the exec.
    perl -e '$SIG{INT} = $SIG{QUIT} = "DEFAULT"; setpgrp(0, 0) or die "setpgrp: $!\n"; exec { $ARGV[0] } @ARGV or die "exec: $!\n"' \
        "$BASH" "$0" "$@" &
    local runner=$! status=0
    unset FERROBASE_DEVICE_LOCK_LEADER
    exec 8>&-
    # A signal that comes before the child made its group goes to the child alone.
    trap 'kill -INT -- "-$runner" 2> /dev/null || kill -INT "$runner" 2> /dev/null' INT
    trap 'kill -TERM -- "-$runner" 2> /dev/null || kill -TERM "$runner" 2> /dev/null' TERM
    trap 'kill -HUP -- "-$runner" 2> /dev/null || kill -HUP "$runner" 2> /dev/null' HUP
    # A trapped signal ends `wait` early; the loop waits again until the runner ended.
    while :; do
        wait "$runner"
        status=$?
        kill -0 "$runner" 2> /dev/null || break
    done
    exit "$status"
}

# The guard: out of the lock (descriptor 8 closed) and with no open output of the runner but descriptor 9, a copy of
# the runner's stderr for its one error line, it waits for the end of the runner (a kernel event, lib/wait-pid.py) and
# then stops the runner's process group, itself included. Descriptor 9 keeps no pipe open after the run: the guard ends
# in the same kill as the group. When wait-pid.py fails, the guard names the error and stops the group at once (fail
# closed). In the subshell, $$ is the pid of the runner.
device_lock_guard() {
    [ "$(ps -o pgid= -p $$ | tr -d ' ')" = "$$" ] \
        || { echo "error: the device runner is not the leader of its process group" >&2; exit 1; }
    (
        # This subshell inherits the runner's `set -e`: no command before the kill may end it. A runner started with its
        # stderr closed has no descriptor 2 to copy, so the error line then goes nowhere.
        exec 9>&2 || exec 9> /dev/null
        exec 8>&- < /dev/null > /dev/null 2>&1
        # A signal to the whole group (^C forwarded, a TERM or HUP) is for the runner, whose own traps clean up; the guard
        # stops the group only after the runner ended. Only SIGKILL ends the guard, and no process can trap it.
        trap '' INT TERM HUP
        # A write that fails (a closed descriptor, a broken pipe) must not end the guard before its kill either.
        python3 -I "$DEVICE_LOCK_LIB/wait-pid.py" "$$" \
            || echo "error: the device lock guard cannot wait for the end of the runner (lib/wait-pid.py exited $?); it stops the runner's process group now" >&9 \
            || :
        kill -9 -- "-$$"
    ) &
    export FERROBASE_DEVICE_LOCK_GUARD=$!
}
