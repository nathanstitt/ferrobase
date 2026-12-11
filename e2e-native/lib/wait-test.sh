#!/bin/bash
# wait-test.sh — the checks of the reads of a device runner (lib/wait.sh). No device, no sleep: a stand-in server
# writes the lines that the test gives it, and a stand-in app is a python3 process that reads its stdin.
#
# Usage: bash e2e-native/lib/wait-test.sh
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
WORK=$(mktemp -d "${TMPDIR:-/tmp}/ferrobase-wait-test.XXXXXX")
export FERROBASE_DEVICE_LOCK_DIR="$WORK/lock"
unset FERROBASE_DEVICE_LOCKED
PASSED=0
FAILED=0
cleanup() {
    [ -z "${STANDIN_APP:-}" ] || kill "$STANDIN_APP" 2> /dev/null
    exec 7>&- 2> /dev/null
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

# shellcheck source=wait.sh
source "$HERE/wait.sh" || exit 1

# The stand-in server: it writes each line that the test puts into its input FIFO, and ends at the line `end`.
mkfifo "$WORK/server-in"
exec 7<> "$WORK/server-in"
standin_server() {
    local line
    while IFS= read -r line <&7; do
        [ "$line" != end ] || return 0
        printf '%s\n' "$line"
    done
}
say() { printf '%s\n' "$1" >&7; }

stream_open "$WORK/stream"
stream_server "$WORK/server.jsonl" standin_server

# 1. A line that matches ends the read with 0.
say '{"event":"other"}'
say '{"served":"ios","bytes":3}'
wait_event '.served == "ios"' '.event == "failed"'
check "a line that matches ends the read with 0" $?

# 2. A line of the failure filter ends the read with 1.
say '{"event":"failed","n":2}'
wait_event '.served == "ios"' '.event == "failed"'
code=$?
[ "$code" = 1 ] && [ "$(jq -r .n <<< "$WAIT_FAILURE")" = 2 ]
check "a line of the failure filter ends the read with 1 ($WAIT_FAILURE)" $?

# 3. kill -9 of the stand-in app ends the read with 1 and app-ended.
mkfifo "$WORK/app-in"
exec 8<> "$WORK/app-in"
python3 -I -c 'import sys; sys.stdin.read()' <&8 &
STANDIN_APP=$!
app_pid() { echo "$STANDIN_APP"; }
app_watch ios
kill -9 "$STANDIN_APP"
wait "$STANDIN_APP" 2> /dev/null
wait_event '.served == "never"'
code=$?
[ "$code" = 1 ] && [ "$(jq -r .runner <<< "$WAIT_FAILURE")" = app-ended ] && [ "$(jq -r .pid <<< "$WAIT_FAILURE")" = "$STANDIN_APP" ]
check "the end of the app ends the read with 1 ($WAIT_FAILURE)" $?
STANDIN_APP=
app_unwatch

# 3b. Android: a stand-in logcat (it writes the lines that the test gives it, and does not end, as logcat does). The
# line of the end of the app ends the read with 1 and app-ended, and the watcher leaves no process when it is stopped.
mkfifo "$WORK/logcat-in"
exec 6<> "$WORK/logcat-in"
adb_device() {
    local line
    while IFS= read -r line <&6; do printf '%s\n' "$line"; done
}
APP_END_PATTERN='Process org\.ferrobase\.e2e\.fixture \(pid [0-9]+\) has died'
app_pid() { echo 4242; }
app_watch android
watcher=$WATCH_PID
printf '%s\n' 'I/am_proc_died( 629): [0,1111,other.app,975,19]' 'I/am_kill ( 629): [0,4242,org.ferrobase.e2e.fixture,0,stop]' >&6
wait_event '.served == "never"'
code=$?
[ "$code" = 1 ] && [ "$(jq -r .runner <<< "$WAIT_FAILURE")" = app-ended ] && [ "$(jq -r .pid <<< "$WAIT_FAILURE")" = 4242 ] \
    && [[ "$(jq -r .detail <<< "$WAIT_FAILURE")" == *"am_kill"*"4242"* ]]
check "android: the line of the end of the app ends the read with 1 ($WAIT_FAILURE)" $?
app_unwatch
app_watch android
watcher=$WATCH_PID
app_unwatch
left=$(pgrep -P "$watcher" || true)
[ -z "$left" ] && ! kill -0 "$watcher" 2> /dev/null
check "android: a stopped watcher leaves no process (${left:-none})" $?

# 4. The end of the stand-in server ends the read with 1.
say end
wait_event '.served == "never"'
code=$?
[ "$code" = 1 ] && [ "$(jq -r .runner <<< "$WAIT_FAILURE")" = server-ended ]
check "the end of the server ends the read with 1 ($WAIT_FAILURE)" $?
stream_close

# 5. A script that holds the device lock and whose read failed exits non-zero, and the next run gets the lock.
cat > "$WORK/runner.sh" << SH
#!/bin/bash
set -uo pipefail
source "$HERE/lock.sh"
device_lock "\$@"
source "$HERE/wait.sh"
[ "\${1:-}" = read ] || { echo ran; exit 0; }
stream_open "$WORK/stream-5"
stream_server "$WORK/server-5.jsonl" true
wait_event '.served == "never"' || exit 3
SH
chmod +x "$WORK/runner.sh"
code=0
"$WORK/runner.sh" read > /dev/null 2>&1 || code=$?
out=$("$WORK/runner.sh" 2>&1)
[ "$code" = 3 ] && [ "$out" = ran ]
check "a runner whose read failed exits $code and the next run gets the lock ($out)" $?

if [ "$FAILED" != 0 ]; then
    echo "wait-test: $PASSED checks ok, $FAILED failed"
    exit 1
fi
echo "wait-test: $PASSED checks ok"
