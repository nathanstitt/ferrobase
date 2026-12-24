# shellcheck shell=bash
# The iOS simulator half of e2e-native/run.sh (sourced; bash). Port of spike/scripts/ios-try.sh and the iOS parts of
# check-native.sh and q6-device.sh.
#
# Device: FERROBASE_E2E_IOS_DEVICE (a name or a UDID), default "iPhone 17 Pro Max" of the newest iOS runtime.

# The values below that only the runners read (run.sh, run-dev.sh, trust-check.sh) are exported: they are the
# interface of this file, and a check of this file alone (shellcheck) sees that they are used outside it.
BINARY="$HERE/bin/Fixture-release.app"
# The debug binary (build-binaries.sh ios debug): no embedded bundle; it loads its bundle from the dev server.
export DEBUG_BINARY="$HERE/bin/Fixture-debug.app"
IOS_DEVICE_NAME="${FERROBASE_E2E_IOS_DEVICE:-iPhone 17 Pro Max}"
# iOS has no log line for the end of the app: the runner asks whether the app's process still runs (app_pid).
export APP_END_PATTERN=
# A fatal error of the app (the log has only the app's process and the runner's markers).
export APP_FATAL='FATAL'
# The host's loopback as the app reaches it (the sync and update servers of run.sh): the simulator shares the host's
# network.
export HOST_LOOPBACK=127.0.0.1

platform_tools() {
    command -v xcrun > /dev/null || fail_setup "xcrun not found: install Xcode"
}

# The system dialog check of lib/device-gate.sh has no iOS form, so this prints nothing: the simulator shows no "not
# responding" or crash dialog (a hung app is ended with no dialog, and the simulator runs no watchdog), its system
# alerts come from the app's own requests (the flows handle them), and no cheap reader exists without Maestro's XCTest
# driver.
system_dialog_windows() { :; }

# The binary's runtime version (Info.plist OneUpdatesRuntimeVersion), or nothing when the binary is missing.
binary_runtime_version() {
    [ -f "$BINARY/Info.plist" ] || return 0
    plutil -extract OneUpdatesRuntimeVersion raw "$BINARY/Info.plist"
}

# The id of the binary's embedded manifest (one-updates-embedded.json).
binary_embedded_id() {
    python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["id"])' "$BINARY/one-updates-embedded.json"
}

# The sorted `<path> <sha256>` list of the files below a directory.
tree_hashes() {
    (cd "$1" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 shasum -a 256)
}

# prepare_binary <build-native out dir> <embedded manifest> <copy dir>: a copy of the release app in <copy dir> with
# the new bundle, its assets and the embedded manifest (the text of `ferrobase ota embed`, written as it is). The copy
# also allows landscape (the iPhone build of One's prebuild is portrait only), for the breakpoint step. Each step is
# checked here (the caller runs this in a `||` list, where `set -e` does not act), and the result is compared with
# the build output: the bundle byte for byte, the assets by hash, the manifest byte for byte.
prepare_binary() {
    local bundle="$1" embedded="$2"
    local INSTALL_APP="$3/Fixture.app"
    rm -rf "$3" && mkdir -p "$3" || return 1
    cp -R "$BINARY" "$INSTALL_APP" || return 1
    cp "$bundle/bundle.hbc" "$INSTALL_APP/main.jsbundle" || return 1
    rm -rf "$INSTALL_APP/assets" || return 1
    if [ -d "$bundle/assets" ]; then cp -R "$bundle/assets" "$INSTALL_APP/" || return 1; fi
    printf '%s' "$embedded" > "$INSTALL_APP/one-updates-embedded.json" || return 1
    plutil -replace UISupportedInterfaceOrientations -json \
        '["UIInterfaceOrientationPortrait","UIInterfaceOrientationLandscapeLeft","UIInterfaceOrientationLandscapeRight"]' \
        "$INSTALL_APP/Info.plist" || return 1
    codesign --force --sign - --timestamp=none "$INSTALL_APP" > /dev/null || return 1
    codesign --verify "$INSTALL_APP" || return 1
    cmp "$bundle/bundle.hbc" "$INSTALL_APP/main.jsbundle" || { echo "the app copy does not hold this run's bundle.hbc" >&2; return 1; }
    local want got
    want=$(tree_hashes "$bundle/assets") || return 1
    got=$(tree_hashes "$INSTALL_APP/assets") || return 1
    [ "$want" = "$got" ] || { echo "the assets of the app copy are not those of the build" >&2; return 1; }
    got=$(cat "$INSTALL_APP/one-updates-embedded.json") || return 1
    [ "$got" = "$embedded" ] || { echo "the embedded manifest is $got, not $embedded" >&2; return 1; }
}

# Finds the simulator. `simctl bootstatus -b` boots it when it is not booted (with no window: it does not open
# Simulator.app) and returns when the boot has completed.
device_start() {
    local found
    found=$(xcrun simctl list devices available -j | python3 -I -c '
import json, re, sys
want = sys.argv[1]
devices = json.load(sys.stdin)["devices"]
def version(runtime):
    return [int(n) for n in re.findall(r"\d+", runtime.rsplit(".", 1)[-1])]
best = None
for runtime, items in devices.items():
    if "iOS" not in runtime:
        continue
    for d in items:
        if d["udid"] == want or d["name"] == want:
            if best is None or version(runtime) > version(best[0]):
                best = (runtime, d)
if best:
    print(best[1]["udid"], best[1]["state"])
' "$IOS_DEVICE_NAME")
    [ -n "$found" ] || fail_setup "no available simulator '$IOS_DEVICE_NAME' (set FERROBASE_E2E_IOS_DEVICE to a name or UDID of 'xcrun simctl list devices')"
    DEVICE=${found% *}
    if [ "${found#* }" = Booted ]; then STARTED_DEVICE=0; else STARTED_DEVICE=1; fi
    [ "$STARTED_DEVICE" = 0 ] || echo "boot simulator $IOS_DEVICE_NAME ($DEVICE), no window"
    xcrun simctl bootstatus "$DEVICE" -b > /dev/null || fail_setup "simctl bootstatus -b $DEVICE failed"
}

device_stop() {
    [ "${STARTED_DEVICE:-0}" = 1 ] || return 0
    xcrun simctl shutdown "$DEVICE" || true
}

# install_clean <copy dir>: installs the copy of prepare_binary in place of the app and its data.
install_clean() {
    xcrun simctl terminate "$DEVICE" "$APP_ID" > /dev/null 2>&1 || true
    xcrun simctl uninstall "$DEVICE" "$APP_ID" > /dev/null 2>&1 || true
    xcrun simctl install "$DEVICE" "$1/Fixture.app"
}

# log_dump <file> <start time> <end marker, not used>: the app's lines and the runner's markers from the simulator's log store, from the
# start time (YYYY-MM-DD HH:MM:SS, a lower bound only: the runner cuts the window at its markers). The app's lines
# are console.error, which React Native writes with os_log at the error level (subsystem com.facebook.react.log):
# the store keeps that level (`log show` without --info/--debug). The process name is the binary's name, Fixture (as
# the spike app's: do not run that app at the same time). The runner's markers come from the simulator's `syslog`
# tool (runner_log) at the notice (default) level, which the store also keeps.
log_reader_start() { :; }
log_reader_stop() { :; }
# `log show` writes a backslash of a message as \134 (an octal escape); the dump holds the bytes that the app wrote.
log_dump() {
    xcrun simctl spawn "$DEVICE" log show --style compact --start "$2" \
        --predicate 'process == "Fixture" OR (process == "syslog" AND eventMessage BEGINSWITH "e2e-runner ")' \
        > "$1.raw" 2> "$1.err" || return 1
    python3 -I "$HERE/lib/assert-log.py" oslog-decode "$1.raw" "$1"
}

# log_wait_start <file>: a reader of the live device log (the app's [fixture…] lines, the runner's markers, and the
# line of launchd_sim for the end of the app's process) into <file>; sets LOG_WAIT_PID. `log stream` writes
# `Filtering the log data using …` when it starts to read (its column header comes only with the first event); after
# that line the runner writes its marker `wait <nonce>`, and the function returns when the reader has it (the reader
# is attached), 1 when the reader ended first, or 4 when the hang guard ended a wait (`log stream` lost a line).
# The reason is the last line of <file>.wait-err.
LOG_WAIT_PID=
LOG_WAIT_AFTER=0
log_wait_start() {
    # The file exists before the wait below opens it (the redirect of a background job runs in the child).
    : > "$1"
    xcrun simctl spawn "$DEVICE" log stream --style compact \
        --predicate "eventMessage CONTAINS \"[fixture\" OR eventMessage BEGINSWITH \"e2e-runner \" OR (process == \"launchd_sim\" AND eventMessage CONTAINS \"UIKitApplication:${APP_ID}[\")" \
        > "$1" 2> "$1.err" &
    LOG_WAIT_PID=$!
    python3 -I "$HERE/lib/assert-log.py" wait "$1" 0 '^Filtering the log data ' "$LOG_WAIT_PID" "--guard=$HANG_GUARD" \
        > /dev/null 2> "$1.wait-err" || return $?
    log_wait_attached "$1"
}

# log_wait_line <file> <regex> [<stop regex>]: returns when a line of the reader after the marker matches
# (lib/assert-log.py wait); 1 when the reader ended first, 2 when a line matched the stop regex first, 4 when the
# hang guard ended the wait, 5 when the log file is missing.
log_wait_line() {
    python3 -I "$HERE/lib/assert-log.py" wait "$1" "$LOG_WAIT_AFTER" "$2" "$LOG_WAIT_PID" ${3:+"$3"} "--guard=$HANG_GUARD" \
        > /dev/null 2> "$1.wait-err"
}

# app_ended_pattern: the reader's line for the end of the process that app_launch started (launchd_sim writes
# `[…UIKitApplication:<app id>[…] [<pid>]:] exited due to …` for a crash, a kill or an exit).
app_ended_pattern() {
    echo "UIKitApplication:${APP_ID//./\\.}\\[.*\\[${APP_LAUNCHED_PID:-unknown}\\]:\\] exited "
}

log_wait_stop() {
    [ -n "$LOG_WAIT_PID" ] || return 0
    kill "$LOG_WAIT_PID" 2> /dev/null || true
    wait "$LOG_WAIT_PID" 2> /dev/null || true
    LOG_WAIT_PID=
}

# log_wait_attached <file>: writes the marker `wait <nonce>`, waits until the reader has it, and keeps its line
# number in LOG_WAIT_AFTER (a later wait reads only the lines after it). A marker that `log stream` loses ends with
# the hang guard (exit 4; <file>.wait-err names the marker).
log_wait_attached() {
    local marker
    marker="e2e-runner wait $(od -An -N4 -tx1 /dev/urandom | tr -d ' \n')"
    runner_log "${marker#e2e-runner }" > /dev/null || { echo "cannot write the marker $marker" > "$1.wait-err"; return 1; }
    LOG_WAIT_AFTER=$(python3 -I "$HERE/lib/assert-log.py" wait "$1" 0 "$marker" "$LOG_WAIT_PID" "--guard=$HANG_GUARD" \
        2> "$1.wait-err")
}

# app_launch: starts the app with no link and does not wait (its URL file stays); keeps the process id that simctl
# prints (`<app id>: <pid>`) in APP_LAUNCHED_PID.
APP_LAUNCHED_PID=
app_launch() {
    local out
    out=$(xcrun simctl launch "$DEVICE" "$APP_ID") || return 1
    APP_LAUNCHED_PID=${out##*: }
}

# marker_time <dump file> <marker>: the store's own time of the marker line, to the second.
marker_time() {
    grep -m1 -F "$2" "$1" | cut -c1-19
}

# runner_log <text>: writes one line `e2e-runner <text>` into the device log.
runner_log() {
    xcrun simctl spawn "$DEVICE" syslog -s -l notice "e2e-runner $1"
}

# The host process id of the running app (a simulator app is a process of the Mac), or nothing.
app_pid() {
    xcrun simctl spawn "$DEVICE" launchctl list | awk -v app="UIKitApplication:${APP_ID}[" \
        'index($3, app) == 1 && $1 ~ /^[0-9]+$/ { print $1; exit }'
}

appearance() {
    xcrun simctl ui "$DEVICE" appearance "$1"
}

# Ends the app's process (as the system does; no clean exit of the app).
app_stop() {
    xcrun simctl terminate "$DEVICE" "$APP_ID" > /dev/null
}

orientation_prepare() { :; }
orientation_restore() { :; }

# The flow files-save-ios saves into "On My iPhone" of the Files app. On the simulator that folder is a directory of the
# host, below a shared app group of the device: `File Provider Storage`. saved_file_path <name>: the path of each file
# <name> there.
saved_file_path() {
    find "$HOME/Library/Developer/CoreSimulator/Devices/$DEVICE/data/Containers/Shared/AppGroup" \
        -path '*/File Provider Storage/*' -type f -name "$1"
}

# saved_file_sha256 <name>: the SHA-256 of the saved file <name> (nothing and not 0 when there is not exactly one).
saved_file_sha256() {
    local found
    found=$(saved_file_path "$1") || return 1
    [ -n "$found" ] && [ "$(grep -c . <<< "$found")" = 1 ] || return 1
    shasum -a 256 "$found" | awk '{ print $1 }'
}

# saved_file_remove <name>: deletes each saved file <name> (the Files storage is not the app's, so a new install
# keeps it).
saved_file_remove() {
    local found file
    found=$(saved_file_path "$1") || return 1
    while IFS= read -r file; do
        [ -z "$file" ] || rm -f "$file" || return 1
    done <<< "$found"
}
