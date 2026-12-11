# shellcheck shell=bash
# The reads of a device runner (sourced; bash). A read never waits for ever: it ends on its line, and also on a line
# of failure, on the end of the app (a watcher), and on the end of the server. No deadline, no sleep, no poll.
#
#   stream_open <fifo>             makes the FIFO of the stream and opens it for reading and writing (fd WAIT_FD)
#   stream_server <log> <cmd...>   starts the server in the background (STREAM_SERVER_PID); its stdout goes through
#                                  tee to <log> and into the stream; when it ends, the line
#                                  {"runner":"server-ended","code":<n>} goes into the stream
#   stream_server_stop             stops that server
#   stream_close                   closes the stream
#   app_watch <ios|android>        reads the pid of the app with app_pid (lib/ios.sh, lib/android.sh) and starts the
#                                  watcher: when that process ends, {"runner":"app-ended","pid":<n>,"detail":"<text>"}
#                                  goes into the stream (at once when no app runs)
#   app_unwatch                    stops the watcher (call it before the runner stops or starts the app itself)
#   wait_event <jq> [<jq fail>]    reads lines until one matches <jq> (returns 0); returns 1 with the line in
#                                  WAIT_FAILURE on a line of <jq fail>, on app-ended and on server-ended
#
# The stream is open for reading AND writing, so that no open blocks and the server and the watcher can each end
# without an end of file for the reader: each end is a line.

WAIT_LIB="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

stream_open() {
    WAIT_FIFO="$1"
    rm -f "$WAIT_FIFO"
    mkfifo "$WAIT_FIFO" || return 1
    # A fixed descriptor: /bin/bash of macOS (3.2) has no `{name}<>` form. A runner uses no other fd 9.
    WAIT_FD=9
    exec 9<> "$WAIT_FIFO"
}

stream_server() {
    local log="$1"
    shift
    # The server's stderr goes to <log>.err; the shell's own note of a stopped job goes nowhere.
    {
        local code=0
        "$@" 2> "$log.err" | tee "$log" || code=$?
        printf '{"runner":"server-ended","code":%s}\n' "$code"
    } >&"$WAIT_FD" 2> /dev/null &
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
    [ -z "${WAIT_FD:-}" ] || exec 9>&-
    WAIT_FD=
    [ -z "${WAIT_FIFO:-}" ] || rm -f "$WAIT_FIFO"
}

# The watcher writes its line only when its wait ended by itself (exit 0); app_unwatch kills the wait first, so a
# stopped watcher writes nothing.
app_watch() {
    local platform="$1" pid
    pid=$(app_pid)
    if [ -z "$pid" ]; then
        printf '{"runner":"app-ended","pid":null,"detail":"no app process"}\n' >&"$WAIT_FD"
        WATCH_PID=
        return 0
    fi
    case "$platform" in
        ios)
            (python3 -I "$WAIT_LIB/wait-pid.py" "$pid" \
                && printf '{"runner":"app-ended","pid":%s,"detail":"the process ended"}\n' "$pid" >&"$WAIT_FD") 2> /dev/null &
            ;;
        android)
            # logcat writes to a file, and assert-log.py waits on the file's growth (kqueue) for the line of the end.
            # Not `logcat | grep -m1` in a command substitution: that waits for logcat too, which ends only at its
            # next write after grep (a quiet log never comes back).
            local file="$WAIT_FIFO.watch-$pid"
            (
                adb_device logcat -b events -b main -T 1 > "$file" &
                reader=$!
                if n=$(python3 -I "$WAIT_LIB/assert-log.py" wait "$file" 0 \
                    "am_proc_died.*[\\[,]$pid,|am_kill.*[\\[,]$pid,|$APP_END_PATTERN" "$reader"); then
                    kill "$reader"
                    line=$(sed -n "${n}p" "$file")
                    printf '{"runner":"app-ended","pid":%s,"detail":%s}\n' "$pid" "$(jq -Rn --arg l "$line" '$l')" >&"$WAIT_FD"
                else
                    kill "$reader"
                fi
            ) 2> /dev/null &
            ;;
        *) echo "app_watch: unknown platform $platform" >&2; return 2 ;;
    esac
    WATCH_PID=$!
}

app_unwatch() {
    [ -n "${WATCH_PID:-}" ] || return 0
    local children
    children=$(pgrep -P "$WATCH_PID" || true)
    # The children: the wait (wait-pid.py, or assert-log.py and logcat on Android), and their own children.
    for child in $children; do pkill -P "$child" 2> /dev/null || true; done
    [ -z "$children" ] || kill $children 2> /dev/null || true
    wait "$WATCH_PID" 2> /dev/null || true
    WATCH_PID=
}

wait_event() {
    local want="$1" fail="${2:-false}" line
    WAIT_FAILURE=
    while IFS= read -r line <&"$WAIT_FD"; do
        if jq -e "$want" <<< "$line" > /dev/null 2>&1; then
            return 0
        fi
        if jq -e '.runner == "app-ended" or .runner == "server-ended"' <<< "$line" > /dev/null 2>&1 \
            || jq -e "$fail" <<< "$line" > /dev/null 2>&1; then
            WAIT_FAILURE="$line"
            return 1
        fi
    done
    WAIT_FAILURE='{"runner":"stream-closed"}'
    return 1
}
