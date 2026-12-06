# The Android emulator half of e2e-native/run.sh (sourced; bash). Port of spike/scripts/android-try.sh and the
# Android parts of check-native.sh and q6-device.sh.
#
# Device: the running emulator (FERROBASE_E2E_ANDROID_SERIAL, default the first `emulator-*` of `adb devices`), or
# else the AVD FERROBASE_E2E_AVD (default Medium_Phone), started with no window and stopped at the end.

ANDROID_BINARY="$HERE/bin/fixture-release.apk"
ANDROID_AVD="${FERROBASE_E2E_AVD:-Medium_Phone}"

platform_tools() {
    [ -n "${ANDROID_HOME:-}" ] || fail_setup "set ANDROID_HOME to the Android SDK"
    ADB="$ANDROID_HOME/platform-tools/adb"
    [ -x "$ADB" ] || fail_setup "no adb in $ANDROID_HOME/platform-tools"
    # The newest build-tools by version order (a text sort puts 9.0.0 after 36.0.0).
    BUILD_TOOLS="$ANDROID_HOME/build-tools/$(ls "$ANDROID_HOME/build-tools" | sort -V | tail -1)"
    [ -x "$BUILD_TOOLS/aapt2" ] && [ -x "$BUILD_TOOLS/zipalign" ] && [ -x "$BUILD_TOOLS/apksigner" ] \
        || fail_setup "no aapt2, zipalign or apksigner in $BUILD_TOOLS"
    KEYSTORE="$FIXTURE/android/app/debug.keystore"
    [ -f "$KEYSTORE" ] || fail_setup "no $KEYSTORE (One's prebuild writes it): run e2e-native/build-binaries.sh android"
}

adb_device() { "$ADB" -s "$DEVICE" "$@"; }

# The binary's resources (aapt2), once.
apk_resources() {
    [ -f "$RUN/apk-resources.txt" ] || "$BUILD_TOOLS/aapt2" dump resources "$ANDROID_BINARY" > "$RUN/apk-resources.txt"
}

# The binary's runtime version (the string resource one_updates_runtime_version), or nothing when it is missing.
binary_runtime_version() {
    [ -f "$ANDROID_BINARY" ] || return 0
    apk_resources
    grep -A1 "string/one_updates_runtime_version" "$RUN/apk-resources.txt" | sed -n 's/.*"\(.*\)".*/\1/p' | head -1
}

# The assets of the build are resources of the APK (drawable-<density>/ and raw/): they cannot go into a copy, so
# each one must be in the binary. Prints the first one that is missing.
binary_stale_assets() {
    local bundle="$1" asset kind
    apk_resources
    for asset in "$bundle"/drawable-*/* "$bundle"/raw/*; do
        [ -e "$asset" ] || continue
        kind=drawable
        [ "$(basename "$(dirname "$asset")")" = raw ] && kind=raw
        grep -q " $kind/$(basename "${asset%.*}")$" "$RUN/apk-resources.txt" || { echo "$kind/$(basename "$asset")"; return 0; }
    done
}

# prepare_binary <build-native out dir> <bundle id>: a copy of the release APK with the new bundle and an embedded
# manifest whose id is the bundle id, both stored (not compressed), aligned and signed with the debug keystore.
prepare_binary() {
    local bundle="$1" id="$2"
    local work="$RUN/apk"
    rm -rf "$work" && mkdir -p "$work/assets"
    cp "$bundle/bundle.hbc" "$work/assets/index.android.bundle"
    unzip -p "$ANDROID_BINARY" assets/one-updates-embedded.json > "$work/embedded.json"
    python3 -I - "$work/embedded.json" "$id" "$work/assets/one-updates-embedded.json" <<'PY'
import json, sys
source, bundle_id, target = sys.argv[1:]
manifest = json.load(open(source))
manifest['id'] = bundle_id
open(target, 'w').write(json.dumps(manifest, separators=(',', ':')))
PY
    cp "$ANDROID_BINARY" "$RUN/fixture.apk"
    (cd "$work" && zip -q -0 "$RUN/fixture.apk" assets/index.android.bundle assets/one-updates-embedded.json)
    INSTALL_APK="$RUN/fixture-aligned.apk"
    "$BUILD_TOOLS/zipalign" -f 4 "$RUN/fixture.apk" "$INSTALL_APK"
    "$BUILD_TOOLS/apksigner" sign --ks "$KEYSTORE" --ks-pass pass:android "$INSTALL_APK"
    unzip -p "$INSTALL_APK" assets/index.android.bundle | cmp - "$bundle/bundle.hbc"
}

device_start() {
    local serial="${FERROBASE_E2E_ANDROID_SERIAL:-}"
    if [ -z "$serial" ]; then
        serial=$("$ADB" devices | awk '$1 ~ /^emulator-/ && $2 == "device" { print $1; exit }')
    fi
    if [ -n "$serial" ]; then
        DEVICE="$serial"
        STARTED_DEVICE=0
        return 0
    fi
    "$ANDROID_HOME/emulator/emulator" -list-avds | grep -qx "$ANDROID_AVD" \
        || fail_setup "no AVD '$ANDROID_AVD' (set FERROBASE_E2E_AVD to one of 'emulator -list-avds')"
    # No emulator runs, so the console port is chosen here and the serial is emulator-<port>.
    local port="${FERROBASE_E2E_EMULATOR_PORT:-5554}"
    echo "start emulator $ANDROID_AVD on port $port, no window"
    "$ANDROID_HOME/emulator/emulator" -avd "$ANDROID_AVD" -port "$port" -no-window -no-audio -no-boot-anim \
        -no-snapshot-save > "$RUN/emulator.log" 2>&1 &
    EMULATOR_PID=$!
    STARTED_DEVICE=1
    DEVICE="emulator-$port"
    # The emulator writes `Boot completed in <n> ms` to its log when the guest has set sys.boot_completed: wait for
    # that line (a file event; the wait fails when the emulator ends first), then the property must be 1.
    python3 -I "$HERE/lib/assert-log.py" wait "$RUN/emulator.log" 0 '\| Boot completed in ' "$EMULATOR_PID" > /dev/null \
        || fail_setup "the emulator ended before its boot completed (see $RUN/emulator.log)"
    "$ADB" -s "$DEVICE" wait-for-device
    [ "$("$ADB" -s "$DEVICE" shell getprop sys.boot_completed | tr -d '\r')" = 1 ] \
        || fail_setup "the emulator logged the end of its boot, but sys.boot_completed is not 1"
}

device_stop() {
    [ "${STARTED_DEVICE:-0}" = 1 ] || return 0
    "$ADB" -s "$DEVICE" emu kill > /dev/null 2>&1 || true
    wait "$EMULATOR_PID" 2> /dev/null || true
}

install_clean() {
    adb_device uninstall "$APP_ID" > /dev/null 2>&1 || true
    adb_device install "$INSTALL_APK" > /dev/null
}

# The app's log lines: console.error is the logcat tag ReactNativeJS; React Native's own errors are ReactNative and
# a crash is AndroidRuntime.
stream_start() {
    adb_device logcat -c
    adb_device logcat -v brief ReactNativeJS:V ReactNative:V AndroidRuntime:V '*:S' > "$1" 2> "$1.err" &
    STREAM_PID=$!
}

# logcat reads the log buffer from its start (cleared above), so no app line is lost before it runs.
stream_ready() { :; }

appearance() {
    local night=no
    [ "$1" = dark ] && night=yes
    adb_device shell cmd uimode night "$night" > /dev/null
}

# Maestro's setOrientation needs the automatic rotation off.
orientation_prepare() { adb_device shell settings put system accelerometer_rotation 0; }
orientation_restore() { adb_device shell settings put system accelerometer_rotation 1 || true; }
