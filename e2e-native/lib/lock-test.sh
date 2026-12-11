#!/bin/bash
# lock-test.sh — the checks of the device lock (lib/lock.sh). No device, no sleep: each wait is a read of a FIFO line.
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
export LOCK_SH
unset FERROBASE_DEVICE_LOCKED
FAILED=0
PASSED=0
cleanup() {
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

mkfifo "$WORK/fifo1" "$WORK/fifo2"
export FIFO1="$WORK/fifo1" FIFO2="$WORK/fifo2"
exec 3<> "$FIFO1" 4<> "$FIFO2"

# The holder: takes the lock, writes `locked <its pid> <the pid of lockf>`, then waits for one line on FIFO 2.
cat > "$WORK/holder.sh" << 'SH'
#!/bin/bash
set -euo pipefail
source "$LOCK_SH"
device_lock "$@"
echo "locked $$ $PPID" > "$FIFO1"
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
chmod +x "$WORK/holder.sh" "$WORK/runner.sh"

start_holder() {
    { "$WORK/holder.sh" one two; echo "ended $?" > "$FIFO1"; } &
}

# run_runner <name>: runs the runner; sets RUN_CODE, RUN_OUT and RUN_ERR.
run_runner() {
    RUN_CODE=0
    RUN_OUT=$("$WORK/runner.sh" 2> "$WORK/$1.err") || RUN_CODE=$?
    RUN_ERR=$(cat "$WORK/$1.err")
}

MESSAGE="error: another device run holds $FERROBASE_DEVICE_LOCK_DIR/device.lock; this run did not start"

# 1. Holder A holds the lock.
start_holder
read -r line <&3
echo "A: $line"
A_LOCKED=0
[[ "$line" != locked* ]] || A_LOCKED=1
[ "$A_LOCKED" = 1 ]
check "holder A holds the lock" $?

# 2. Runner B does not run while A holds the lock.
run_runner b
echo "B: exit $RUN_CODE, stdout '$RUN_OUT', stderr '$RUN_ERR'"
[ "$RUN_CODE" = 75 ] && [ -z "$RUN_OUT" ] && [ "$RUN_ERR" = "$MESSAGE" ]
check "runner B exits 75 with the message and does not run" $?

# 3. A ends with 0 after its line on FIFO 2. When A did not hold the lock, its `ended` line was read in step 1.
if [ "$A_LOCKED" = 1 ]; then
    echo go >&4
    read -r line <&3
    echo "A: $line"
    [ "$line" = "ended 0" ]
    check "holder A ends with 0" $?
else
    check "holder A ends with 0" 1
fi

# 4. Runner C runs after A.
run_runner c
echo "C: exit $RUN_CODE, stdout '$RUN_OUT'"
[ "$RUN_CODE" = 0 ] && [ "$RUN_OUT" = ran ]
check "runner C runs after A ended" $?

# 5. Holder D holds the lock; kill -9 of lockf and of its child.
start_holder
read -r line <&3
echo "D: $line"
read -r word child lockf_pid <<< "$line"
if [ "$word" = locked ]; then
    kill -9 "$lockf_pid" "$child"
    read -r line <&3
    echo "D: $line"
    [ "$line" = "ended 137" ]
    check "holder D ends when lockf and its child are killed" $?
else
    check "holder D ends when lockf and its child are killed" 1
fi
wait

# 6. Runner E runs: the lock ended with the process.
run_runner e
echo "E: exit $RUN_CODE, stdout '$RUN_OUT'"
[ "$RUN_CODE" = 0 ] && [ "$RUN_OUT" = ran ]
check "runner E runs after the kill" $?

if [ "$FAILED" != 0 ]; then
    echo "lock-test: $PASSED checks ok, $FAILED failed"
    exit 1
fi
echo "lock-test: $PASSED checks ok"
