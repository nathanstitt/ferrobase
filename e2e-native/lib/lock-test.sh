#!/bin/bash
# lock-test.sh — the checks of the device lock (lib/lock.sh). No device, no sleep: each wait is a read of a FIFO line,
# the end of a process (lib/wait-pid.py, a kernel event), or a blocking flock(2) that the kernel ends when the lock is
# free.
#
# Usage: bash e2e-native/lib/lock-test.sh
# The test opens each FIFO for reading and writing on its own descriptor, so that no open blocks and a holder that
# fails before its line cannot make a read wait for ever: the wrapper of each holder writes `ended <code>` when the
# holder ends.
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
LOCK_SH="$HERE/lock.sh"
WORK=$(mktemp -d "${TMPDIR:-/tmp}/ferrobase-lock-test.XXXXXX")
export FERROBASE_DEVICE_LOCK_DIR="$WORK/lock"
export LOCK_SH WORK
FAILED=0
PASSED=0
# The stand-in children wait in the open of the FIFO `never`. An open for reading and writing (which does not wait) and
# its close give each of them an end of file, so each ends.
release() { [ ! -p "$WORK/never" ] || : 1<> "$WORK/never"; }
cleanup() {
    release
    exec 3>&- 4>&-
    rm -rf "$WORK"
}
trap cleanup EXIT

check() { # check <name> <0 when good>
    if [ "$2" = 0 ]; then
        PASSED=$((PASSED + 1))
        echo "  ok   $1"
    else
        FAILED=$((FAILED + 1))
        echo "  FAIL $1"
    fi
}

wait_pid() { python3 -I "$HERE/wait-pid.py" "$1"; }
# Blocks until no process holds the lock: a blocking flock(2) of a new open file, which the kernel grants when the last
# holder ended. Then it lets the lock go.
wait_free() {
    python3 -I -c 'import fcntl, sys; f = open(sys.argv[1], "a"); fcntl.flock(f, fcntl.LOCK_EX)' \
        "$FERROBASE_DEVICE_LOCK_DIR/device.lock"
}

mkfifo "$WORK/fifo1" "$WORK/fifo2" "$WORK/never"
export FIFO1="$WORK/fifo1" FIFO2="$WORK/fifo2" NEVER="$WORK/never"
exec 3<> "$FIFO1" 4<> "$FIFO2"

# The holder: takes the lock, starts the stand-in children of its first argument, writes
# `locked <its pid> <guard pid> <child pids...>`, then waits for one line on FIFO 2. The children wait in the open of
# the FIFO `never`, as a device run's server, log reader and Maestro wait on the device:
#   server   the form of wait.sh's stream_server: a command piped into tee, in a group
#   logcat   a reader in the background that writes to a file
#   maestro  a process with a child of its own
#   escaped  a child that leaves the runner's process group (as a daemon does) and keeps the descriptor
#   exit75   no child: the holder exits 75 itself after it took the lock
cat > "$WORK/holder.sh" << 'SH'
#!/bin/bash
set -euo pipefail
source "$LOCK_SH"
device_lock "$@"
pids=""
for kind in ${1:-}; do
    case "$kind" in
        server) { cat "$NEVER" | tee /dev/null; } > /dev/null & ;;
        logcat) cat "$NEVER" > "$WORK/logcat.txt" & ;;
        maestro) bash -c 'cat "$NEVER" & wait' & ;;
        escaped) perl -e 'setpgrp(0, 0) or die "setpgrp: $!"; exec @ARGV or die "exec: $!"' cat "$NEVER" & ;;
        exit75) exit 75 ;;
    esac
    pids="$pids $!"
done
echo "locked $$ ${FERROBASE_DEVICE_LOCK_GUARD:-none}$pids" > "$FIFO1"
read -r _ < "$FIFO2"
SH
# The runner: takes the lock and writes `ran`.
cat > "$WORK/runner.sh" << 'SH'
#!/bin/bash
set -euo pipefail
source "$LOCK_SH"
device_lock "$@"
echo ran
SH
# A runner that starts a second locked script.
cat > "$WORK/outer.sh" << 'SH'
#!/bin/bash
set -euo pipefail
source "$LOCK_SH"
device_lock "$@"
"$WORK/nested.sh"
SH
cat > "$WORK/nested.sh" << 'SH'
#!/bin/bash
set -euo pipefail
source "$LOCK_SH"
device_lock "$@"
echo nested-ran
SH
chmod +x "$WORK"/*.sh

# start_holder [<kinds>]: the holder in the background, with its stderr in holder-<first kind>.err.
start_holder() {
    local name
    name=$(echo "${1:-plain}" | cut -d' ' -f1)
    { "$WORK/holder.sh" "$@" 2> "$WORK/holder-$name.err"; echo "ended $?" > "$FIFO1"; } &
}

# read_line <name>: reads one line of FIFO 1 into LINE; a `locked` line also sets HOLDER, GUARD and CHILDREN.
read_line() {
    local word rest
    read -r LINE <&3
    echo "$1: $LINE"
    read -r word rest <<< "$LINE"
    WORD="$word"
    if [ "$word" = locked ]; then
        read -r HOLDER GUARD CHILDREN <<< "$rest"
    fi
}

# run_runner <name> [<env>...]: runs the runner; sets RUN_CODE, RUN_OUT and RUN_ERR.
run_runner() {
    local name="$1"
    shift
    RUN_CODE=0
    RUN_OUT=$(env "$@" "$WORK/runner.sh" 2> "$WORK/$name.err") || RUN_CODE=$?
    RUN_ERR=$(cat "$WORK/$name.err")
    echo "$name: exit $RUN_CODE, stdout '$RUN_OUT', stderr '$RUN_ERR'"
}

refused() { [ "$RUN_CODE" = 75 ] && [ -z "$RUN_OUT" ] && [ "$RUN_ERR" = "$MESSAGE" ]; }
ran() { [ "$RUN_CODE" = 0 ] && [ "$RUN_OUT" = ran ]; }

# end_holder <name>: the holder's line on FIFO 2 and its `ended` line; then the children end (the FIFO `never`) and the
# lock is free.
end_holder() {
    echo go >&4
    read_line "$1"
    release
    wait_free
}

# give_up <name>: after a failed check, the holder of a `locked` line and its children end, and the lock is free.
give_up() {
    if [ "$WORD" = locked ]; then
        local children
        read -ra children <<< "$CHILDREN"
        kill -9 "${children[@]}" 2> /dev/null
        echo go >&4
        read_line "$1"
    fi
    release
    wait_free
}

MESSAGE="error: another device run holds $FERROBASE_DEVICE_LOCK_DIR/device.lock; this run did not start"

# 1. Holder A holds the lock; runner B does not run; A ends; runner C runs.
start_holder
read_line A
if [ "$WORD" = locked ]; then status=0; else status=1; fi
check "holder A holds the lock" "$status"
run_runner b
refused
check "runner B exits 75 with the message and does not run" $?
end_holder A
if [ "$LINE" = "ended 0" ]; then status=0; else status=1; fi
check "holder A ends with 0" "$status"
run_runner c
ran
check "runner C runs after A ended" $?

# 2. An inherited value of the environment does not make a runner skip the lock.
start_holder
read_line D
run_runner d FERROBASE_DEVICE_LOCKED=1 FERROBASE_DEVICE_LOCK_LEADER=1
refused
check "a runner with the lock's variables in its environment is refused while D holds the lock" $?
end_holder D

# 3. kill -9 of each kind of child: the runner still holds the lock.
for kind in server logcat maestro; do
    start_holder "$kind"
    read_line "$kind"
    if [ "$WORD" = locked ]; then
        read -ra children <<< "$CHILDREN"
        kill -9 "${children[@]}"
        wait_pid "$CHILDREN"
        run_runner "$kind"
        refused
        check "kill -9 of the $kind child: the runner still holds the lock" $?
        end_holder "$kind"
    else
        check "kill -9 of the $kind child: the runner still holds the lock" 1
    fi
done

# 4. kill -9 of the runner. The guard stops the runner's process group: each child in it ends (each waits on the FIFO
# `never` and would not end by itself). A child that left the group (as a daemon does) keeps the descriptor, and while
# it lives no runner gets the lock; when it ended, the lock is free.
# (A stopped guard cannot hold the children for the check: the group becomes an orphan with a stopped member, and the
# kernel sends each member SIGHUP.)
start_holder "server logcat maestro escaped"
read_line E
if [ "$WORD" = locked ] && [ "$GUARD" != none ]; then
    read -r server logcat maestro escaped <<< "$CHILDREN"
    kill -9 "$HOLDER"
    read_line E
    wait_pid "$GUARD"
    for child in $server $logcat $maestro; do wait_pid "$child"; done
    check "the guard stops each child in the group of a runner killed with -9" 0
    run_runner e-held
    refused
    check "a child out of the process group holds the lock after the runner and its group ended" $?
    kill -9 "$escaped"
    wait_free
    run_runner e-free
    ran
    check "the lock is free when that child ended" $?
else
    check "the guard stops each child in the group of a runner killed with -9" 1
    check "a child out of the process group holds the lock after the runner and its group ended" 1
    check "the lock is free when that child ended" 1
    give_up E
fi

# 6. A script that a locked runner starts takes the lock again (the same open file).
NESTED_CODE=0
NESTED_OUT=$("$WORK/outer.sh" 2>&1) || NESTED_CODE=$?
echo "nested: exit $NESTED_CODE, '$NESTED_OUT'"
if [ "$NESTED_CODE" = 0 ] && [ "$NESTED_OUT" = nested-ran ]; then status=0; else status=1; fi
check "a script that a locked runner starts takes the lock" "$status"
wait_free

# 7. Only a refusal of the lock gives the message: a runner that exits 75 itself gives none.
start_holder exit75
read_line G
if [ "$LINE" = "ended 75" ] && [ ! -s "$WORK/holder-exit75.err" ]; then status=0; else status=1; fi
check "a runner's own exit 75 is not reported as a held lock" "$status"
wait_free

# 8. A lock directory that cannot be made is a setup error (not 75).
RUN_CODE=0
RUN_OUT=$(FERROBASE_DEVICE_LOCK_DIR=/dev/null/lock "$WORK/runner.sh" 2> "$WORK/bad.err") || RUN_CODE=$?
echo "bad dir: exit $RUN_CODE, '$(cat "$WORK/bad.err")'"
[ "$RUN_CODE" = 1 ] && [ -z "$RUN_OUT" ] && ! grep -q "another device run" "$WORK/bad.err"
check "a lock directory that cannot be made is a setup error, not a held lock" $?

# 9. ^C on a terminal reaches a locked runner that a wrapper started (Review 7, item 3): the runner gets INT, the
# wrapper sees its status 130, and the lock is free after it.
CTRLC_OUT=$(python3 -I "$HERE/ctrlc-test.py" "$LOCK_SH" "$WORK" 2>&1)
echo "ctrl-c: $(tr '\n' ';' <<< "$CTRLC_OUT")"
if [ "$CTRLC_OUT" = $'runner got INT\nwrapper status 130\nlock free' ]; then status=0; else status=1; fi
check "^C on a terminal reaches a locked runner and frees the lock" "$status"

# 10. A guard that cannot wait for the runner (lib/wait-pid.py fails) names the error, then stops the runner's group at
# once (fail closed). A copy of lib/lock.sh with a wait-pid.py that exits 3; the runner would wait for ever on `never`.
mkdir -p "$WORK/badlib"
cp "$LOCK_SH" "$HERE/device-lock.py" "$WORK/badlib/"
printf 'import sys\nsys.exit(3)\n' > "$WORK/badlib/wait-pid.py"
cat > "$WORK/stuck.sh" << 'SH'
#!/bin/bash
set -euo pipefail
source "$WORK/badlib/lock.sh"
device_lock "$@"
read -r _ < "$NEVER"
SH
chmod +x "$WORK/stuck.sh"
STUCK_CODE=0
"$WORK/stuck.sh" > "$WORK/stuck.out" 2> "$WORK/stuck.err" || STUCK_CODE=$?
# The first line: the wrapper shell adds its own `Killed: 9` line after it.
STUCK_ERR=$(head -1 "$WORK/stuck.err")
echo "stuck guard: exit $STUCK_CODE, stdout '$(cat "$WORK/stuck.out")', stderr '$(tr '\n' ';' < "$WORK/stuck.err")'"
if [ "$STUCK_CODE" = 137 ] \
    && [ "$STUCK_ERR" = "error: the device lock guard cannot wait for the end of the runner (lib/wait-pid.py exited 3); it stops the runner's process group now" ]; then
    status=0
else
    status=1
fi
check "a guard whose wait-pid.py fails names the error and stops the runner" "$status"
wait_free

# 11. A runner with its stderr closed, which leads its own group (a job of a shell with job control, as from a
# terminal): its guard still lives, and after a kill -9 of the runner it stops the runner's child.
cat > "$WORK/leader.sh" << 'SH'
#!/bin/bash
set -euo pipefail
source "$LOCK_SH"
device_lock "$@"
cat "$NEVER" > /dev/null &
echo "locked $$ ${FERROBASE_DEVICE_LOCK_GUARD:-none} $!" > "$FIFO1"
kill -9 $$
SH
chmod +x "$WORK/leader.sh"
set -m
"$WORK/leader.sh" 2>&- &
leader=$!
set +m
# No wrapper as in start_holder: under `set -m` a wrapper, not the runner, would lead the job's group. A watcher writes
# `ended` when the runner ended, so a runner that ends before its line makes no read wait for ever.
{
    wait_pid "$leader"
    echo ended > "$FIFO1"
} &
read_line L
name="the guard of a group-leader runner with a closed stderr stops its child after a kill -9 of the runner"
if [ "$WORD" = locked ] && [ "$GUARD" = none ]; then
    read_line L
    status=1
    name="$name (the runner has no guard)"
elif [ "$WORD" = locked ]; then
    # The watcher's line, so that no line stays in FIFO 1 for a later case.
    read_line L
    wait_pid "$GUARD"
    if kill -0 "$CHILDREN" 2> /dev/null; then
        status=1
        kill -9 "$CHILDREN"
    else
        status=0
    fi
elif [ "$WORD" = ended ]; then
    status=1
    name="$name (the runner ended before it wrote its line; its stderr is closed, so its error is not seen)"
else
    status=1
    name="$name (an unknown line: $LINE)"
fi
check "$name" "$status"
release
wait_free

if [ "$FAILED" != 0 ]; then
    echo "lock-test: $PASSED checks ok, $FAILED failed"
    exit 1
fi
echo "lock-test: $PASSED checks ok"
