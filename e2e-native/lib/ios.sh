# The iOS simulator half of e2e-native/run.sh (sourced; bash). Port of spike/scripts/ios-try.sh and the iOS parts of
# check-native.sh and q6-device.sh.
#
# Device: FERROBASE_E2E_IOS_DEVICE (a name or a UDID), default "iPhone 17 Pro Max" of the newest iOS runtime.

IOS_BINARY="$HERE/bin/Fixture-release.app"
IOS_DEVICE_NAME="${FERROBASE_E2E_IOS_DEVICE:-iPhone 17 Pro Max}"

platform_tools() {
    command -v xcrun > /dev/null || fail_setup "xcrun not found: install Xcode"
}

# The binary's runtime version (Info.plist OneUpdatesRuntimeVersion), or nothing when the binary is missing.
binary_runtime_version() {
    [ -f "$IOS_BINARY/Info.plist" ] || return 0
    plutil -extract OneUpdatesRuntimeVersion raw "$IOS_BINARY/Info.plist"
}

# The assets are files beside the bundle, so the copy gets them from the build: no asset makes the binary stale.
binary_stale_assets() { :; }

# prepare_binary <build-native out dir> <bundle id>: a copy of the release app with the new bundle, its assets and
# an embedded manifest whose id is the bundle id. The copy also allows landscape (the iPhone build of One's
# prebuild is portrait only), for the breakpoint step.
prepare_binary() {
    local bundle="$1" id="$2"
    INSTALL_APP="$RUN/Fixture.app"
    rm -rf "$INSTALL_APP"
    cp -R "$IOS_BINARY" "$INSTALL_APP"
    cp "$bundle/bundle.hbc" "$INSTALL_APP/main.jsbundle"
    rm -rf "$INSTALL_APP/assets"
    [ ! -d "$bundle/assets" ] || cp -R "$bundle/assets" "$INSTALL_APP/"
    python3 -I - "$INSTALL_APP/one-updates-embedded.json" "$id" <<'PY'
import json, sys
path, bundle_id = sys.argv[1:]
manifest = json.load(open(path))
manifest['id'] = bundle_id
open(path, 'w').write(json.dumps(manifest, separators=(',', ':')))
PY
    plutil -replace UISupportedInterfaceOrientations -json \
        '["UIInterfaceOrientationPortrait","UIInterfaceOrientationLandscapeLeft","UIInterfaceOrientationLandscapeRight"]' \
        "$INSTALL_APP/Info.plist"
    codesign --force --sign - --timestamp=none "$INSTALL_APP" > /dev/null
    codesign --verify "$INSTALL_APP"
}

# Finds the simulator, and boots it with no window when it is not booted (simctl boot does not open Simulator.app).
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
    if [ "${found#* }" = Booted ]; then
        STARTED_DEVICE=0
    else
        echo "boot simulator $IOS_DEVICE_NAME ($DEVICE), no window"
        xcrun simctl boot "$DEVICE"
        STARTED_DEVICE=1
    fi
    # bootstatus waits until the device has booted (an event of simctl, no poll here).
    xcrun simctl bootstatus "$DEVICE" > /dev/null
}

device_stop() {
    [ "${STARTED_DEVICE:-0}" = 1 ] || return 0
    xcrun simctl shutdown "$DEVICE" || true
}

install_clean() {
    xcrun simctl terminate "$DEVICE" "$APP_ID" > /dev/null 2>&1 || true
    xcrun simctl uninstall "$DEVICE" "$APP_ID" > /dev/null 2>&1 || true
    xcrun simctl install "$DEVICE" "$INSTALL_APP"
}

# The app's log lines: console.error is os_log with subsystem com.facebook.react.log. The process name is the
# binary's name, Fixture (as the spike app's: do not run that app at the same time).
stream_start() {
    xcrun simctl spawn "$DEVICE" log stream --style compact --level info --predicate 'process == "Fixture"' > "$1" 2> "$1.err" &
    STREAM_PID=$!
}

# `log stream` reads only new lines: wait for its first line ("Filtering the log data ..."), which it writes when
# it reads the log, before the first flow starts the app.
stream_ready() {
    python3 -I "$HERE/lib/assert-log.py" ready "$1" "$STREAM_PID" || fail_setup "the log stream did not start (see $1.err)"
}

appearance() {
    xcrun simctl ui "$DEVICE" appearance "$1"
}

orientation_prepare() { :; }
orientation_restore() { :; }
