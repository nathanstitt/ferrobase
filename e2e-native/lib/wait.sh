# shellcheck shell=bash
# The reads of a device runner (sourced; bash). A read never waits for ever: it ends on its line, and also on a line
# of failure, on the end of the app (a watcher), on the end of the watcher's own source (logcat), and on the end of the
# server. No sleep, no poll. Its one bound is the hang guard HANG_GUARD (seconds): a server that hangs and does not end
# (a dev server whose binary lost its code pages spun and wrote nothing) gives none of those events.
#
#   stream_open <file>             makes the stream: a file that each writer appends whole lines to
#   stream_server <log> <cmd...>   starts the server in the background (STREAM_SERVER_PID); its stdout goes through
#                                  tee to <log> and into the stream; when it ends, the line
#                                  {"runner":"server-ended","code":<n>} goes into the stream
#   stream_server_stop             stops that server
#   stream_close                   ends the use of the stream (the file stays as a record of the run)
#   app_watch <ios|android>        reads the pid of the app with app_pid (lib/ios.sh, lib/android.sh) and starts the
#                                  watcher: when that process ends, {"runner":"app-ended","pid":<n>,"detail":"<text>"}
#                                  goes into the stream (at once when no app runs); when the watcher's own wait ends
#                                  first (logcat ended: the device went away), {"runner":"watcher-ended",...}
#   app_unwatch                    stops the watcher (call it before the runner stops or starts the app itself)
#   wait_event <jq> [<jq fail>]    reads lines until one matches <jq> (returns 0, with the line in WAIT_MATCH); returns
#                                  1 with the line in WAIT_FAILURE on a line of <jq fail>, on app-ended, watcher-ended
#                                  and server-ended, and with {"runner":"hang-guard","seconds":<n>} when no line
#                                  matches in HANG_GUARD seconds
#
# The stream is a file, so a writer never waits for a reader: a server that writes much while no read runs goes on.
# wait_event keeps its place in the file (WAIT_LINE) and waits for the file to grow with lib/stream-read.py (a kernel
# event of the file).

WAIT_LIB="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# The hang guard of wait_event: the guard of the log waits (lib/ota.sh, the same value and the same meaning: it only
# fails a run that hangs; it is not an assertion on time). A runner can set its own. Exported, as in lib/ota.sh.
export HANG_GUARD="${HANG_GUARD:-120}"
# A positive integer only: in $(( )) a word counts as 0 (a guard of 1 s with no error), a fraction is an error, and a
# leading 0 is octal. The source fails, so a runner under set -e ends here.
case "$HANG_GUARD" in
    '' | *[!0-9]* | 0*)
        echo "lib/wait.sh: HANG_GUARD must be a positive integer of seconds (got '$HANG_GUARD')" >&2
        return 2
        ;;
esac
# The failure line of the last wait_event. Exported: only the callers read it, and a check of this file alone
# (shellcheck) then sees that it is used outside it.
export WAIT_FAILURE=
# The line that the last wait_event matched (the stream's own line, not a later read of the server's log file).
export WAIT_MATCH=

stream_open() {
    WAIT_FILE="$1"
    WAIT_LINE=0
    rm -f "$WAIT_FILE"
    : > "$WAIT_FILE"
}

stream_server() {
    local log="$1"
    shift
    # The server's stderr goes to <log>.err; the shell's own note of a stopped job goes nowhere.
    {
        local code=0
        "$@" 2> "$log.err" | tee "$log" || code=$?
        printf '{"runner":"server-ended","code":%s}\n' "$code"
    } >> "$WAIT_FILE" 2> /dev/null &
    STREAM_SERVER_PID=$!
}

# Stops the server of stream_server (its command and tee); the server-ended line then goes into the stream.
stream_server_stop() {
    [ -n "${STREAM_SERVER_PID:-}" ] || return 0
    pkill -P "$STREAM_SERVER_PID" 2> /dev/null || true
    wait "$STREAM_SERVER_PID" 2> /dev/null || true
    STREAM_SERVER_PID=
}

stream_close() {
    WAIT_FILE=
    WAIT_LINE=0
}

# The watcher writes its line only when its wait ended by itself; app_unwatch stops the watcher's shell first, so a
# stopped watcher writes nothing.
app_watch() {
    local platform="$1" pid
    pid=$(app_pid)
    if [ -z "$pid" ]; then
        printf '{"runner":"app-ended","pid":null,"detail":"no app process"}\n' >> "$WAIT_FILE"
        WATCH_PID=
        return 0
    fi
    case "$platform" in
        ios)
            (
                if python3 -I "$WAIT_LIB/wait-pid.py" "$pid"; then
                    printf '{"runner":"app-ended","pid":%s,"detail":"the process ended"}\n' "$pid" >> "$WAIT_FILE"
                else
                    printf '{"runner":"watcher-ended","pid":%s,"detail":"wait-pid.py failed"}\n' "$pid" >> "$WAIT_FILE"
                fi
            ) 2> /dev/null &
            ;;
        android)
            # logcat writes to a file, and assert-log.py waits on the file's growth (lib/watch.py) for the line of the end.
            # Not `logcat | grep -m1` in a command substitution: that waits for logcat too, which ends only at its
            # next write after grep (a quiet log never comes back). When logcat ends first (the device went away),
            # assert-log.py exits 1, and the watcher says so.
            local file="$WAIT_FILE.watch-$pid"
            (
                # The file exists before the wait opens it. The redirect of a background job runs in the child, so
                # with no file made here the wait can open the path first and fail (exit 5, log file missing).
                : > "$file"
                # The stderr of logcat and of the wait are kept: a watcher that ends early names its cause.
                adb_device logcat -b events -b main -T 1 > "$file" 2> "$file.err" &
                reader=$!
                code=0
                n=$(python3 -I "$WAIT_LIB/assert-log.py" wait "$file" 0 \
                    "am_proc_died.*[\\[,]$pid,|am_kill.*[\\[,]$pid,|$APP_END_PATTERN" "$reader" 2> "$file.wait-err") || code=$?
                # logcat can have ended already; under the caller's errexit a failed kill would end the watcher.
                kill "$reader" 2> /dev/null || true
                if [ "$code" = 0 ]; then
                    line=$(sed -n "${n}p" "$file")
                    printf '{"runner":"app-ended","pid":%s,"detail":%s}\n' "$pid" "$(jq -Rn --arg l "$line" '$l')" >> "$WAIT_FILE"
                else
                    cause="logcat ended before the end of the app"
                    [ "$code" != 5 ] || cause="the log file of the watch is missing"
                    printf '{"runner":"watcher-ended","pid":%s,"detail":%s}\n' "$pid" \
                        "$(jq -Rn --arg c "$cause" --arg e "$(head -c 400 "$file.err")" --arg w "$(tail -c 400 "$file.wait-err")" \
                            '$c + "; logcat stderr: " + $e + "; wait stderr: " + $w')" \
                        >> "$WAIT_FILE"
                fi
            ) 2> /dev/null &
            ;;
        *) echo "app_watch: unknown platform $platform" >&2; return 2 ;;
    esac
    WATCH_PID=$!
}

app_unwatch() {
    [ -n "${WATCH_PID:-}" ] || return 0
    local children grandchildren=""
    # The children: the wait (wait-pid.py, or assert-log.py and logcat on Android), and their own children. They are
    # read before the watcher's shell ends (then they have another parent).
    children=$(pgrep -P "$WATCH_PID" || true)
    for child in $children; do grandchildren="$grandchildren $(pgrep -P "$child" || true)"; done
    # The shell first: a wait that ends because its peer was stopped must not write a line.
    kill "$WATCH_PID" 2> /dev/null || true
    wait "$WATCH_PID" 2> /dev/null || true
    # shellcheck disable=SC2086
    [ -z "${children// /}${grandchildren// /}" ] || kill $children $grandchildren 2> /dev/null || true
    WATCH_PID=
}

# wait_guard_failure <seconds>: the end of a read by the hang guard (the same message as stream-read.py's).
wait_guard_failure() {
    echo "hang guard: no line ended the read of $WAIT_FILE in HANG_GUARD=$1 s" >&2
    WAIT_FAILURE="{\"runner\":\"hang-guard\",\"seconds\":$1}"
}

wait_event() {
    local want="$1" fail="${2:-false}" lines line verdict left code=0
    local test="if ($want) then \"match\" elif (.runner == \"app-ended\" or .runner == \"server-ended\" or .runner == \"watcher-ended\") or ($fail) then \"fail\" else \"\" end"
    # The guard bounds the whole read, not each read of stream-read.py: lines that never match do not extend it. SECONDS
    # counts whole seconds, so the end is one more: the read waits at least HANG_GUARD seconds.
    local guard="$HANG_GUARD" end=$((SECONDS + HANG_GUARD + 1))
    WAIT_FAILURE=
    WAIT_MATCH=
    [ -n "${WAIT_FILE:-}" ] || { WAIT_FAILURE='{"runner":"stream-closed"}'; return 1; }
    while :; do
        left=$((end - SECONDS))
        [ "$left" -gt 0 ] || { wait_guard_failure "$guard"; return 1; }
        code=0
        lines=$(python3 -I "$WAIT_LIB/stream-read.py" "$WAIT_FILE" "$WAIT_LINE" "--guard=$left" "--hang-guard=$guard") \
            || code=$?
        # stream-read.py has said it on stderr.
        [ "$code" != 4 ] || { WAIT_FAILURE="{\"runner\":\"hang-guard\",\"seconds\":$guard}"; return 1; }
        [ "$code" = 0 ] || break
        while IFS= read -r line; do
            WAIT_LINE=$((WAIT_LINE + 1))
            verdict=$(jq -r "$test" <<< "$line" 2> /dev/null | head -1)
            case "$verdict" in
                match)
                    WAIT_MATCH="$line"
                    return 0
                    ;;
                fail)
                    WAIT_FAILURE="$line"
                    return 1
                    ;;
            esac
            # Also within a batch: a writer that adds lines faster than jq reads them makes each batch longer.
            [ "$SECONDS" -lt "$end" ] || { wait_guard_failure "$guard"; return 1; }
        done <<< "$lines"
    done
    WAIT_FAILURE='{"runner":"stream-closed"}'
    return 1
}
