# shellcheck shell=bash
# The port of the dev server of run-dev.sh (sourced; bash). `ferrobase dev --port 0` takes a free port from the OS and
# its `ready` line gives the URL with that port, so no other process on a fixed port (8081) can stop a run, and no
# probe of a free port has a window in which another process takes it.
#
#   dev_ready_port <server.jsonl>        prints the port of the URL of the first `ready` line; 1 when there is none
#   android_dev_host_prefs <host:port>   prints the default shared preferences of a React Native debug app with
#                                        `debug_http_host` set to <host:port> (the app asks that address for its bundle)

dev_ready_port() {
    local url port
    url=$(jq -r 'select(.event == "ready") | .url' "$1" 2> /dev/null | head -1) || return 1
    # http://127.0.0.1:<port>/ (the URL of the loopback listener).
    port=${url#http://127.0.0.1:}
    port=${port%/}
    [ "$port" != "$url" ] || return 1
    case "$port" in
        '' | 0 | 0* | *[!0-9]*) return 1 ;;
    esac
    [ "${#port}" -le 5 ] && [ "$port" -le 65535 ] || return 1
    printf '%s\n' "$port"
}

android_dev_host_prefs() {
    case "$1" in
        *[!A-Za-z0-9.:-]* | '') return 1 ;;
    esac
    printf '%s\n' "<?xml version='1.0' encoding='utf-8' standalone='yes' ?>" '<map>' \
        "    <string name=\"debug_http_host\">$1</string>" '</map>'
}
