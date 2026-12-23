# shellcheck shell=bash
# The ports of the dev server of run-dev.sh and trust-check.sh (sourced; bash). `ferrobase dev --port 0` (and
# `--tls-port 0`) takes a free port from the OS and its `ready` line gives the URL with that port, so no other process
# on a fixed port (8081, 8443) can stop a run, and no probe of a free port has a window in which another process takes
# it.
#
#   dev_ready_port <ready line>          prints the port of the URL of a `ready` line (the line that wait_event matched,
#                                        WAIT_MATCH); 1 when the line has no URL of the loopback listener with a port
#   dev_ready_tls_port <ready line>      the same for the `tlsUrl` of the line (the HTTPS listener of `--tls`)
#   android_dev_host_prefs <host:port>   prints the default shared preferences of a React Native debug app with
#                                        `debug_http_host` set to <host:port> (the app asks that address for its bundle)
#   point_app <port>                     at its next start, the stopped app asks the dev server on <port> of the host
#                                        for its bundle (iOS: RCT_jsLocation; Android: dev_reverse and debug_http_host)
#   dev_reverse <port>                   `adb reverse tcp:<port> tcp:<port>` on the device of the run (adb_device of
#                                        lib/android.sh); the port goes into REVERSED_PORTS before the call, so a signal
#                                        between the two cannot leave a reverse that unreverse does not know
#   unreverse                            removes each reverse of REVERSED_PORTS, on that device only
#
# The device side of a reverse has the same port as the host side: the guard of the dev server accepts only a Host
# with the listener's own port, and the app's sync URL is the origin of its bundle.

REVERSED_PORTS=()

# _dev_url_port <scheme> <url>: the port of <scheme>://127.0.0.1:<port>[/] (the URL of a loopback listener), or 1.
_dev_url_port() {
    local prefix="$1://127.0.0.1:" port
    port=${2#"$prefix"}
    port=${port%/}
    [ "$port" != "$2" ] || return 1
    case "$port" in
        '' | 0 | 0* | *[!0-9]*) return 1 ;;
    esac
    [ "${#port}" -le 5 ] && [ "$port" -le 65535 ] || return 1
    printf '%s\n' "$port"
}

dev_ready_port() {
    local url
    url=$(jq -r 'select(.event == "ready") | .url // empty' <<< "$1" 2> /dev/null) || return 1
    _dev_url_port http "$url"
}

dev_ready_tls_port() {
    local url
    url=$(jq -r 'select(.event == "ready") | .tlsUrl // empty' <<< "$1" 2> /dev/null) || return 1
    _dev_url_port https "$url"
}

android_dev_host_prefs() {
    case "$1" in
        *[!A-Za-z0-9.:-]* | '') return 1 ;;
    esac
    printf '%s\n' "<?xml version='1.0' encoding='utf-8' standalone='yes' ?>" '<map>' \
        "    <string name=\"debug_http_host\">$1</string>" '</map>'
}

# The caller sets PLATFORM, DEVICE and APP_ID. The setting stays after the run (`RCT_jsLocation` on iOS,
# `debug_http_host` on Android), for the fixture app only: no cleanup restores it, as the next run installs the app
# again (Android: uninstall first) and writes it again.
point_app() {
    if [ "$PLATFORM" = ios ]; then
        # For the domain of the app only (never NSGlobalDomain, and never another simulator than the one that this run
        # found).
        xcrun simctl spawn "$DEVICE" defaults write "$APP_ID" RCT_jsLocation "localhost:$1"
        return
    fi
    dev_reverse "$1" || return 1
    # The preference `debug_http_host` of the debug app (with no preference the emulator asks 10.0.2.2:8081). Written
    # while the app is stopped, so that the app does not write its own copy over it.
    local prefs="shared_prefs/${APP_ID}_preferences.xml" written
    android_dev_host_prefs "localhost:$1" | adb_device shell "run-as $APP_ID sh -c 'mkdir -p shared_prefs && cat > $prefs'" \
        || return 1
    # Read whole, then matched: `adb | grep -q` can end adb with SIGPIPE, a failure under pipefail.
    written=$(adb_device shell "run-as $APP_ID cat $prefs") || return 1
    [[ "$written" == *">localhost:$1<"* ]]
}

dev_reverse() {
    REVERSED_PORTS+=("$1")
    adb_device reverse "tcp:$1" "tcp:$1" > /dev/null
}

unreverse() {
    local port
    # bash 3.2 (/bin/bash of macOS) with `set -u` refuses "${a[@]}" of an empty array.
    [ "${#REVERSED_PORTS[@]}" -gt 0 ] || return 0
    for port in "${REVERSED_PORTS[@]}"; do
        adb_device reverse --remove "tcp:$port" > /dev/null 2>&1 || true
    done
    REVERSED_PORTS=()
}
