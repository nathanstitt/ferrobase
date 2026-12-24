# shellcheck shell=bash
# The Android emulator half of e2e-native/run.sh (sourced; bash). Port of spike/scripts/android-try.sh and the
# Android parts of check-native.sh and q6-device.sh.
#
# Device: the running emulator (FERROBASE_E2E_ANDROID_SERIAL, default the first `emulator-*` of `adb devices`), or
# else the AVD FERROBASE_E2E_AVD (default Medium_Phone) on port FERROBASE_E2E_EMULATOR_PORT (default 5554), started
# with no window and stopped at the end.

# The values below that only the runners read (run.sh, run-dev.sh, trust-check.sh) are exported: they are the
# interface of this file, and a check of this file alone (shellcheck) sees that they are used outside it.
BINARY="$HERE/bin/fixture-release.apk"
# The debug binary (build-binaries.sh android debug): no embedded bundle; it loads its bundle from the dev server.
export DEBUG_BINARY="$HERE/bin/fixture-debug.apk"
ANDROID_AVD="${FERROBASE_E2E_AVD:-Medium_Phone}"
# The end of the app's process in a step's window (the ActivityManager line, or a Java crash). An ActivityManager
# line is in the system buffer and can come after the end marker (main buffer), so the runner also asks the device
# whether the app's process still runs (app_pid).
APP_END_PATTERN="Process ${APP_ID//./\\.} \\(pid [0-9]+\\) has died|FATAL EXCEPTION"
# A fatal error of the app. The log has all processes (a crash of Google Play services on the emulator was seen in a
# run), so a Java crash counts by the `Process: <app id>, PID:` line that follows its FATAL EXCEPTION line, and React
# Native's own fatal lines by their tag.
export APP_FATAL="Process: ${APP_ID//./\\.}, PID:|^[A-Z]/ReactNative(JS)? *\\(.*FATAL"
# The host's loopback as the app reaches it (the sync and update servers of run.sh): the emulator's alias of the
# host's 127.0.0.1.
export HOST_LOOPBACK=10.0.2.2

platform_tools() {
    [ -n "${ANDROID_HOME:-}" ] || fail_setup "set ANDROID_HOME to the Android SDK"
    ADB="$ANDROID_HOME/platform-tools/adb"
    [ -x "$ADB" ] || fail_setup "no adb in $ANDROID_HOME/platform-tools"
    # The newest build-tools by version order (a text sort puts 9.0.0 after 36.0.0).
    BUILD_TOOLS=$(find "$ANDROID_HOME/build-tools" -mindepth 1 -maxdepth 1 -type d | sort -V | tail -1)
    [ -n "$BUILD_TOOLS" ] || fail_setup "no directory in $ANDROID_HOME/build-tools"
    [ -x "$BUILD_TOOLS/aapt2" ] && [ -x "$BUILD_TOOLS/zipalign" ] && [ -x "$BUILD_TOOLS/apksigner" ] \
        || fail_setup "no aapt2, zipalign or apksigner in $BUILD_TOOLS"
    # zipalign with no arguments prints its usage and exits 2: read the text, not the exit.
    local usage
    usage=$("$BUILD_TOOLS/zipalign" 2>&1 || true)
    grep -q -- '-P <pagesize_kb>' <<< "$usage" \
        || fail_setup "$BUILD_TOOLS/zipalign has no -P (16 KB pages of .so files): install build-tools 35 or newer"
    # One's prebuild writes the keystore, which can come after this check: prepare_binary (its user) checks that it
    # exists.
    KEYSTORE="$FIXTURE/android/app/debug.keystore"
}

# Each adb call runs without descriptor 8: a call can start the adb server again (after the server ended), and that
# daemon outlives the run, so it must not keep the device lock (lib/lock.sh; Review 7, item 8).
adb_any() { "$ADB" "$@" 8>&-; }
adb_device() { adb_any -s "$DEVICE" "$@"; }

# The window list of the device, for the system dialog check of lib/device-gate.sh (system_dialog_parse reads it).
system_dialog_windows() { adb_device shell dumpsys window windows; }

# The binary's runtime version (the string resource one_updates_runtime_version), or nothing when it is missing.
binary_runtime_version() {
    [ -f "$BINARY" ] || return 0
    "$BUILD_TOOLS/aapt2" dump resources "$BINARY" > "$RUN/apk-resources.txt" || return 1
    grep -A1 "string/one_updates_runtime_version" "$RUN/apk-resources.txt" | sed -n 's/.*"\(.*\)".*/\1/p' | head -1
}

# The id of the binary's embedded manifest (assets/one-updates-embedded.json).
binary_embedded_id() {
    unzip -p "$BINARY" assets/one-updates-embedded.json | python3 -I -c 'import json, sys; print(json.load(sys.stdin)["id"])'
}

# prepare_binary <build-native out dir> <embedded manifest> <copy dir>: a copy of the release APK in <copy dir> with
# the new bundle and the embedded manifest (the text of `ferrobase ota embed`, written as it is), both stored (not
# compressed), aligned (16 KB pages for the .so files) and signed with the debug keystore. Each step is checked here
# (the caller runs this in a `||` list, where `set -e` does not act), and the result is compared with the build output.
prepare_binary() {
    local bundle="$1" embedded="$2" copy="$3"
    local work="$copy/apk"
    [ -f "$KEYSTORE" ] || { echo "no $KEYSTORE (One's prebuild writes it): run e2e-native/build-binaries.sh android" >&2; return 1; }
    rm -rf "$copy" && mkdir -p "$work/assets" || return 1
    cp "$bundle/bundle.hbc" "$work/assets/index.android.bundle" || return 1
    printf '%s' "$embedded" > "$work/assets/one-updates-embedded.json" || return 1
    cp "$BINARY" "$copy/fixture.apk" || return 1
    (cd "$work" && zip -q -0 "$copy/fixture.apk" assets/index.android.bundle assets/one-updates-embedded.json) || return 1
    local INSTALL_APK="$copy/fixture-aligned.apk"
    "$BUILD_TOOLS/zipalign" -P 16 -f 4 "$copy/fixture.apk" "$INSTALL_APK" || return 1
    "$BUILD_TOOLS/zipalign" -c -P 16 4 "$INSTALL_APK" > /dev/null || { echo "zipalign -c -P 16 4 fails on the copy" >&2; return 1; }
    "$BUILD_TOOLS/apksigner" sign --ks "$KEYSTORE" --ks-pass pass:android "$INSTALL_APK" || return 1
    unzip -p "$INSTALL_APK" assets/index.android.bundle | cmp - "$bundle/bundle.hbc" \
        || { echo "the APK copy does not hold this run's bundle.hbc" >&2; return 1; }
    local got
    got=$(unzip -p "$INSTALL_APK" assets/one-updates-embedded.json) || return 1
    [ "$got" = "$embedded" ] || { echo "the embedded manifest is $got, not $embedded" >&2; return 1; }
}

device_start() {
    # The adb server is a daemon that outlives the run: it starts here, without descriptor 8, so that it does not
    # keep the device lock (lib/lock.sh). A later adb or Maestro uses that server.
    adb_any start-server > /dev/null 2>&1 || fail_setup "adb start-server failed"
    local serial="${FERROBASE_E2E_ANDROID_SERIAL:-}"
    if [ -z "$serial" ]; then
        serial=$(adb_any devices | awk '$1 ~ /^emulator-/ && $2 == "device" { print $1; exit }')
    fi
    if [ -n "$serial" ]; then
        DEVICE="$serial"
        STARTED_DEVICE=0
        adb_device wait-for-device
        [ "$(adb_device shell getprop sys.boot_completed | tr -d '\r')" = 1 ] \
            || fail_setup "$DEVICE has not completed its boot (sys.boot_completed is not 1)"
        return 0
    fi
    "$ANDROID_HOME/emulator/emulator" -list-avds | grep -qx "$ANDROID_AVD" \
        || fail_setup "no AVD '$ANDROID_AVD' (set FERROBASE_E2E_AVD to one of 'emulator -list-avds')"
    # No emulator runs, so the console port is chosen here and the serial is emulator-<port>.
    local port="${FERROBASE_E2E_EMULATOR_PORT:-5554}"
    echo "start emulator $ANDROID_AVD on port $port, no window"
    # The file exists before the wait below opens it (the redirect of a background job runs in the child).
    : > "$RUN/emulator.log"
    "$ANDROID_HOME/emulator/emulator" -avd "$ANDROID_AVD" -port "$port" -no-window -no-audio -no-boot-anim \
        -no-snapshot-save > "$RUN/emulator.log" 2>&1 &
    EMULATOR_PID=$!
    STARTED_DEVICE=1
    DEVICE="emulator-$port"
    # adb gives no wait for a property. The emulator itself waits for the guest's sys.boot_completed and then writes
    # `Boot completed in <n> ms`: that line is the completion event (read as a file event; the wait fails when the
    # emulator ends first). Then adb must reach the device and the property must be 1.
    python3 -I "$HERE/lib/assert-log.py" wait "$RUN/emulator.log" 0 '\| Boot completed in ' "$EMULATOR_PID" > /dev/null \
        2> "$RUN/emulator.wait-err" \
        || fail_setup "the wait for the boot of the emulator failed: $(tail -1 "$RUN/emulator.wait-err") (see $RUN/emulator.log)"
    adb_device wait-for-device
    [ "$(adb_device shell getprop sys.boot_completed | tr -d '\r')" = 1 ] \
        || fail_setup "the emulator logged the end of its boot, but sys.boot_completed is not 1"
}

device_stop() {
    [ "${STARTED_DEVICE:-0}" = 1 ] || return 0
    adb_device emu kill > /dev/null 2>&1 || true
    wait "$EMULATOR_PID" 2> /dev/null || true
}

# install_clean <copy dir>: installs the copy of prepare_binary in place of the app and its data.
install_clean() {
    adb_device uninstall "$APP_ID" > /dev/null 2>&1 || true
    adb_device install "$1/fixture-aligned.apk" > /dev/null
}

# The log on Android: Maestro clears the log buffers (`logcat -c` in its AndroidDriver.startDeviceLogCapture, during
# each flow), so a read of the buffers after a flow (`logcat -d`) misses lines. A logcat reader that runs on the
# host for the whole run keeps them: it starts before the runner's begin marker and replays the buffers from their
# start, so it cannot miss a line by a late connect. console.error is the logcat tag ReactNativeJS; React Native's
# own errors are ReactNative, a crash is AndroidRuntime, and the end of the app's process is an ActivityManager line.
# The lines of Maestro's driver (its instrumentation: AndroidJUnitRunner, TestRunner; the driver: Maestro) are kept
# too: in the first diagnosis run of G39 the instrumentation ended at once after `start instr` and Maestro waited for
# the driver until its timeout, and the log had nothing that said why.
LOG_READER_PID=
log_reader_start() {
    LOG_FILE="$RUN/logcat.txt"
    # The file exists before a wait opens it (the redirect of a background job runs in the child).
    : > "$LOG_FILE"
    adb_device logcat -v brief ReactNativeJS:V ReactNative:V AndroidRuntime:V ActivityManager:I AndroidJUnitRunner:V \
        TestRunner:V Maestro:V '*:S' > "$LOG_FILE" 2> "$LOG_FILE.err" &
    LOG_READER_PID=$!
}
# The wait takes the end of the reader here, so that bash does not print its job notice ("Terminated") later into
# the output of another command (it ended up as the last line of the smoke run's log).
log_reader_stop() {
    [ -n "$LOG_READER_PID" ] || return 0
    kill "$LOG_READER_PID" 2> /dev/null || true
    wait "$LOG_READER_PID" 2> /dev/null || true
    LOG_READER_PID=
}

# log_dump <file> <start time, not used> <end marker>: waits until the reader's file has the end marker (a file
# event) or the reader ends (a process event: failure), then copies the file.
log_dump() {
    python3 -I "$HERE/lib/assert-log.py" wait "$LOG_FILE" 0 "$3" "$LOG_READER_PID" > /dev/null 2> "$1.err" || return 1
    cp "$LOG_FILE" "$1"
}

# log_wait_start <file>: a reader of the live device log into <file> (the app's lines, React Native's errors, the
# crash and the end of the app's process); sets LOG_WAIT_PID. It replays the buffers from their start, so the step
# reads only the lines after its own marker (log_wait_line counts from that line). It returns when the reader has
# the runner's marker `wait <nonce>` (the event that the reader is attached), or 1 when the reader ended first.
LOG_WAIT_PID=
LOG_WAIT_AFTER=0
log_wait_start() {
    # The file exists before log_wait_attached opens it (the redirect of a background job runs in the child).
    : > "$1"
    adb_device logcat -v brief ReactNativeJS:V ReactNative:V AndroidRuntime:V ActivityManager:I '*:S' > "$1" 2> "$1.err" &
    LOG_WAIT_PID=$!
    log_wait_attached "$1"
}

# log_wait_line <file> <regex> [<stop regex>]: returns when a line of the reader after the marker matches
# (lib/assert-log.py wait); 1 when the reader ended first, 2 when a line matched the stop regex first, 4 when the
# hang guard ended the wait, 5 when the log file is missing.
log_wait_line() {
    python3 -I "$HERE/lib/assert-log.py" wait "$1" "$LOG_WAIT_AFTER" "$2" "$LOG_WAIT_PID" ${3:+"$3"} "--guard=$HANG_GUARD" \
        > /dev/null 2> "$1.wait-err"
}

# app_ended_pattern: the reader's line for the end of the app's process (ActivityManager), or a Java crash.
app_ended_pattern() {
    echo "$APP_END_PATTERN"
}

log_wait_stop() {
    [ -n "$LOG_WAIT_PID" ] || return 0
    kill "$LOG_WAIT_PID" 2> /dev/null || true
    wait "$LOG_WAIT_PID" 2> /dev/null || true
    LOG_WAIT_PID=
}

# log_wait_attached <file>: writes the marker `wait <nonce>`, waits until the reader has it, and keeps its line
# number in LOG_WAIT_AFTER.
log_wait_attached() {
    local marker
    marker="e2e-runner wait $(od -An -N4 -tx1 /dev/urandom | tr -d ' \n')"
    runner_log "${marker#e2e-runner }" > /dev/null || { echo "cannot write the marker $marker" > "$1.wait-err"; return 1; }
    LOG_WAIT_AFTER=$(python3 -I "$HERE/lib/assert-log.py" wait "$1" 0 "$marker" "$LOG_WAIT_PID" "--guard=$HANG_GUARD" \
        2> "$1.wait-err")
}

# app_launch: starts the app with no link and does not wait (its URL file stays). It starts the launcher activity by its
# component, as run-dev.sh and trust-check.sh do, and not with monkey: on an AVD with hw.keyboard=no, monkey exits -5
# ("SYS_KEYS has no physical keys") and starts nothing. am can print `Error: ...` (or an exception) and exit 0, so
# its output is read too; a failed start returns 1, with the output on stderr.
app_launch() {
    local out code=0
    out=$(adb_device shell am start -n "$APP_ID/.MainActivity" 2>&1) || code=$?
    out=$(tr -d '\r' <<< "$out")
    # `[Ee]xception` with no left boundary: also `java.lang.SecurityException` and older am's `Security exception:`.
    if [ "$code" != 0 ] || grep -qE '(^|[^A-Za-z])Error|[Ee]xception' <<< "$out"; then
        echo "app_launch: am start -n $APP_ID/.MainActivity failed (exit $code): $(tr '\n' ' ' <<< "$out" | head -c 400)" >&2
        return 1
    fi
}

# Android reads the whole buffer each time; no start time.
marker_time() { :; }

# runner_log <text>: writes one line `e2e-runner <text>` into the device log (tag ReactNativeJS; the device's shell
# gets the text quoted).
runner_log() {
    adb_device shell log -t ReactNativeJS -p i "'e2e-runner $1'"
}

# The process id of the running app on the device, or nothing.
app_pid() {
    adb_device shell pidof "$APP_ID" | tr -d '\r'
}

appearance() {
    local night=no
    [ "$1" = dark ] && night=yes
    adb_device shell cmd uimode night "$night" > /dev/null
}

# Ends the app's process (as the system does; no clean exit of the app).
app_stop() {
    adb_device shell am force-stop "$APP_ID"
}

# Maestro's setOrientation needs the automatic rotation off.
orientation_prepare() { adb_device shell settings put system accelerometer_rotation 0; }
orientation_restore() { adb_device shell settings put system accelerometer_rotation 1 || true; }
