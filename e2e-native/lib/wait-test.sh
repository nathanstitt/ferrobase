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
    exec 7>&- 5>&- 2> /dev/null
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

# shellcheck source=SCRIPTDIR/wait.sh
source "$HERE/wait.sh" || exit 1

# The stand-in server: it writes each line that the test puts into its input FIFO, and ends at the line `end`. At the
# line `burst` it writes 2 MiB (2048 lines of 1 KiB), then `{"burst":"done"}`.
mkfifo "$WORK/server-in"
exec 7<> "$WORK/server-in"
standin_server() {
    local line
    while IFS= read -r line <&7; do
        [ "$line" != end ] || return 0
        if [ "$line" = burst ]; then
            python3 -I -c 'import sys; sys.stdout.write(("{\"fill\":\"" + "x" * 1012 + "\"}\n") * 2048)'
            printf '%s\n' '{"burst":"done"}'
            continue
        fi
        printf '%s\n' "$line"
    done
}
say() { printf '%s\n' "$1" >&7; }

stream_open "$WORK/stream"
stream_server "$WORK/server.jsonl" standin_server

# 1. A line that matches ends the read with 0.
say '{"event":"other"}'
say '{"served":"ios","bytes":3}'
code=0
wait_event '.served == "ios"' '.event == "failed"' || code=$?
if [ "$code" = 0 ] && [ "$WAIT_MATCH" = '{"served":"ios","bytes":3}' ]; then status=0; else status=1; fi
check "a line that matches ends the read with 0, and WAIT_MATCH is that line ($WAIT_MATCH)" "$status"

# 2. A line of the failure filter ends the read with 1.
say '{"event":"failed","n":2}'
wait_event '.served == "ios"' '.event == "failed"'
code=$?
if [ "$code" = 1 ] && [ "$(jq -r .n <<< "$WAIT_FAILURE")" = 2 ]; then status=0; else status=1; fi
check "a line of the failure filter ends the read with 1 ($WAIT_FAILURE)" "$status"

# 3. kill -9 of the stand-in app ends the read with 1 and app-ended.
mkfifo "$WORK/app-in"
exec 5<> "$WORK/app-in"
python3 -I -c 'import sys; sys.stdin.read()' <&5 &
STANDIN_APP=$!
app_pid() { echo "$STANDIN_APP"; }
app_watch ios
kill -9 "$STANDIN_APP"
wait "$STANDIN_APP" 2> /dev/null
wait_event '.served == "never"'
code=$?
if [ "$code" = 1 ] && [ "$(jq -r .runner <<< "$WAIT_FAILURE")" = app-ended ] && [ "$(jq -r .pid <<< "$WAIT_FAILURE")" = "$STANDIN_APP" ]; then
    status=0
else
    status=1
fi
check "the end of the app ends the read with 1 ($WAIT_FAILURE)" "$status"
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
if [ "$code" = 1 ] && [ "$(jq -r .runner <<< "$WAIT_FAILURE")" = app-ended ] && [ "$(jq -r .pid <<< "$WAIT_FAILURE")" = 4242 ] \
    && [[ "$(jq -r .detail <<< "$WAIT_FAILURE")" == *"am_kill"*"4242"* ]]; then
    status=0
else
    status=1
fi
check "android: the line of the end of the app ends the read with 1 ($WAIT_FAILURE)" "$status"
app_unwatch
app_watch android
watcher=$WATCH_PID
app_unwatch
left=$(pgrep -P "$watcher" || true)
[ -z "$left" ] && ! kill -0 "$watcher" 2> /dev/null
check "android: a stopped watcher leaves no process (${left:-none})" $?
if grep -q watcher-ended "$WORK/stream"; then status=1; else status=0; fi
check "android: a stopped watcher writes no watcher-ended line" "$status"

# 3c. Android: logcat ends (the device went away) with no line of the end of the app: the read ends with 1 and
# watcher-ended (the review's probe: the read waited for ever).
adb_device() { echo "logcat started then ended"; return 1; }
# The watcher starts under errexit, as in run-dev.sh and run.sh (set -euo pipefail): the watcher's subshell inherits it.
set -e
app_watch android
set +e
# The watcher ends by itself here (logcat ended). The test waits for that end and then reads the stream, so a watcher
# that ends with no line is a failed check, not a read that waits for ever.
wait "$WATCH_PID" 2> /dev/null
WATCH_PID=
if grep -q '"runner":"watcher-ended"' "$WORK/stream"; then
    wait_event '.served == "never"'
    code=$?
else
    code=none
    WAIT_FAILURE='{"runner":"no line"}'
fi
if [ "$code" = 1 ] && [ "$(jq -r .runner <<< "$WAIT_FAILURE")" = watcher-ended ] && [ "$(jq -r .pid <<< "$WAIT_FAILURE")" = 4242 ]; then
    status=0
else
    status=1
fi
check "android: the end of logcat ends the read with 1, also under errexit ($WAIT_FAILURE)" "$status"

# 3d. The server's output never blocks it: the stand-in server writes 2 MiB of lines and then `{"burst":"done"}`
# before any read; the test waits for that line in the server's log file (a kernel event of the file), and only then
# reads the stream, which has the line.
say burst
burst=0
python3 -I "$HERE/assert-log.py" wait "$WORK/server.jsonl" 0 '^\{"burst":"done"\}$' "$STREAM_SERVER_PID" > /dev/null || burst=$?
read_code=0
wait_event '.burst == "done"' || read_code=$?
if [ "$burst" = 0 ] && [ "$read_code" = 0 ]; then status=0; else status=1; fi
check "a server that writes 2 MiB while no read runs is not blocked, and the read gets its last line" "$status"

# 3e. A wait on a path that does not exist has its own exit (5) and says "log file missing": exit 1 means that the
# process ended first, and a missing file must not read as that.
missing=0
python3 -I "$HERE/assert-log.py" wait "$WORK/no-such-file" 0 'x' "$$" > /dev/null 2> "$WORK/missing.err" || missing=$?
if [ "$missing" = 5 ] && grep -q "^log file missing: .*no-such-file" "$WORK/missing.err"; then status=0; else status=1; fi
check "a wait on a missing file exits 5 with 'log file missing' (exit $missing: $(tail -1 "$WORK/missing.err"))" "$status"

# 3e2. A group leader that ended, whose number is still the number of its group (a member lives), is an ended process:
# the guard of the device lock waits for such a runner. The member waits for a line of the FIFO `hold`.
mkfifo "$WORK/hold"
exec 4<> "$WORK/hold"
set -m
bash -c 'read -r _ <&4 &' &
leader=$!
set +m
wait "$leader"
: > "$WORK/leader.out"
# A wait-pid.py that waits for the group would wait for the member, which waits for this test: the guard of 3f (30 s).
(
    code=0
    python3 -I "$HERE/wait-pid.py" "$leader" 2> "$WORK/leader.err" || code=$?
    echo "code=$code" >> "$WORK/leader.out"
) &
waiter=$!
outer=0
python3 -I "$HERE/assert-log.py" wait "$WORK/leader.out" 0 '^code=' "$waiter" --guard=30 > /dev/null 2>&1 || outer=$?
if [ "$outer" = 4 ]; then
    pkill -P "$waiter" 2> /dev/null
    kill "$waiter" 2> /dev/null
fi
wait "$waiter" 2> /dev/null
echo go >&4
exec 4>&-
result=$(head -1 "$WORK/leader.out")
check "wait-pid.py takes a reaped group leader with a live group as ended (outer guard exit $outer; got: ${result:-nothing} $(tail -1 "$WORK/leader.err"))" \
    "$([ "$result" = code=0 ] && echo 0)"

# 3f. The hang guard: the stream stays open (the server runs, as a dev server that hangs) and never gives the line.
# The read must end with 1 and hang-guard after HANG_GUARD seconds (1 here: the guard is what this check tests). The
# read runs in a subshell; the test waits for its result line with assert-log.py, whose own guard (30 s) ends a read
# that the hang guard did not end, so that the check fails and does not hang.
: > "$WORK/guard.out"
(
    code=0
    HANG_GUARD=1 wait_event '.served == "never"' || code=$?
    printf 'code=%s\t%s\n' "$code" "$WAIT_FAILURE" >> "$WORK/guard.out"
) 2> "$WORK/guard.err" &
reader=$!
outer=0
python3 -I "$HERE/assert-log.py" wait "$WORK/guard.out" 0 '^code=' "$reader" --guard=30 > /dev/null 2>&1 || outer=$?
if [ "$outer" = 4 ]; then
    # The read did not end: stop it and its stream-read.py.
    pkill -P "$reader" 2> /dev/null
    kill "$reader" 2> /dev/null
fi
wait "$reader" 2> /dev/null
result=$(head -1 "$WORK/guard.out")
failure=${result#*$'\t'}
check "an open stream with no line ends the read in its hang guard (outer guard exit $outer; got: ${result:-nothing})" \
    "$([ "${result%%$'\t'*}" = code=1 ] && [ "$(jq -r .runner <<< "$failure" 2> /dev/null)" = hang-guard ] \
        && [ "$(jq -r .seconds <<< "$failure" 2> /dev/null)" = 1 ] && echo 0)"
check "the guard's message on stderr gives the HANG_GUARD of the runner (got: $(tr '\n' ' ' < "$WORK/guard.err"))" \
    "$(grep -q 'hang guard: .*HANG_GUARD=1 s' "$WORK/guard.err" && echo 0)"

# 3g. Lines that do not match do not make the read longer: a writer appends such lines to a stream of their own as
# fast as it can, until the read has written its result (no sleep). The read must still end with hang-guard. The
# outer guard of 3f (30 s) ends a read that the hang guard did not end.
: > "$WORK/noise"
: > "$WORK/noise.out"
(
    code=0
    WAIT_FILE="$WORK/noise" WAIT_LINE=0 HANG_GUARD=2 wait_event '.served == "never"' || code=$?
    printf 'code=%s\t%s\n' "$code" "$WAIT_FAILURE" >> "$WORK/noise.out"
) 2> /dev/null &
reader=$!
(
    while [ ! -s "$WORK/noise.out" ]; do printf '%s\n' '{"noise":1}' >> "$WORK/noise"; done
) &
writer=$!
outer=0
python3 -I "$HERE/assert-log.py" wait "$WORK/noise.out" 0 '^code=' "$reader" --guard=30 > /dev/null 2>&1 || outer=$?
if [ "$outer" = 4 ]; then
    pkill -P "$reader" 2> /dev/null
    kill "$reader" "$writer" 2> /dev/null
fi
wait "$reader" "$writer" 2> /dev/null
result=$(head -1 "$WORK/noise.out")
failure=${result#*$'\t'}
noise=$(wc -l < "$WORK/noise" | tr -d ' ')
check "lines that do not match ($noise of them) do not make the read longer: it ends in its hang guard (outer guard exit $outer; got: ${result:-nothing})" \
    "$([ "$noise" -gt 1 ] && [ "${result%%$'\t'*}" = code=1 ] && [ "$(jq -r .runner <<< "$failure" 2> /dev/null)" = hang-guard ] \
        && [ "$(jq -r .seconds <<< "$failure" 2> /dev/null)" = 2 ] && echo 0)"

# 3h. HANG_GUARD must be a positive integer of seconds: else the source of wait.sh fails, with a message, and a runner
# under set -e ends there.
for value in abc 1.5 0 -3 08 '3 4'; do
    # shellcheck disable=SC2016 # $1 is for the inner bash
    out=$(env HANG_GUARD="$value" "$BASH" -c 'set -euo pipefail; source "$1"; echo after' bad-guard "$HERE/wait.sh" 2>&1)
    status=$?
    check "HANG_GUARD='$value': the runner ends at the source of wait.sh with a message (exit $status: $out)" \
        "$([ "$status" != 0 ] && [[ "$out" != *after* ]] && [[ "$out" == *"HANG_GUARD must be a positive integer"*"'$value'"* ]] && echo 0)"
done
# shellcheck disable=SC2016 # $1 is for the inner bash
out=$(env HANG_GUARD=7 "$BASH" -c 'set -euo pipefail; source "$1"; echo "after $HANG_GUARD"' good-guard "$HERE/wait.sh" 2>&1)
check "HANG_GUARD=7 is kept (got: $out)" "$([ "$out" = 'after 7' ] && echo 0)"

# The guard of the reads is the guard of the other waits (lib/ota.sh), also when the runner sets none.
# shellcheck disable=SC2016 # $1 and $HANG_GUARD are for the inner bash
default=$(env -u HANG_GUARD "$BASH" -c 'source "$1" && echo "${HANG_GUARD:-}"' wait-default "$HERE/wait.sh")
ota=$(sed -n 's/^export HANG_GUARD=\([0-9][0-9]*\)$/\1/p' "$HERE/ota.sh")
check "with no HANG_GUARD set, wait.sh sets the one of lib/ota.sh (got: ${default:-none}, ota.sh: ${ota:-none})" \
    "$([ -n "$ota" ] && [ "$default" = "$ota" ] && echo 0)"
# The stream is still usable after a read that the guard ended: the next line is read.
say '{"after":"guard"}'
code=0
wait_event '.after == "guard"' || code=$?
check "after a guard, the next read gets its line (exit $code)" "$([ "$code" = 0 ] && echo 0)"

# 4. The end of the stand-in server ends the read with 1.
say end
wait_event '.served == "never"'
code=$?
if [ "$code" = 1 ] && [ "$(jq -r .runner <<< "$WAIT_FAILURE")" = server-ended ]; then status=0; else status=1; fi
check "the end of the server ends the read with 1 ($WAIT_FAILURE)" "$status"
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
