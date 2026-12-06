# The iOS simulator half of e2e-native/run.sh (sourced; bash). Port of spike/scripts/ios-try.sh and the iOS parts of
# check-native.sh and q6-device.sh.
#
# Device: FERROBASE_E2E_IOS_DEVICE (a name or a UDID), default "iPhone 17 Pro Max" of the newest iOS runtime.

BINARY="$HERE/bin/Fixture-release.app"
RECORD="$BINARY.record"
IOS_DEVICE_NAME="${FERROBASE_E2E_IOS_DEVICE:-iPhone 17 Pro Max}"
# iOS has no log line for the end of the app: the runner watches the app's process (app_pid).
APP_END_PATTERN=

platform_tools() {
    command -v xcrun > /dev/null || fail_setup "xcrun not found: install Xcode"
}

# The binary's runtime version (Info.plist OneUpdatesRuntimeVersion), or nothing when the binary is missing.
binary_runtime_version() {
    [ -f "$BINARY/Info.plist" ] || return 0
    plutil -extract OneUpdatesRuntimeVersion raw "$BINARY/Info.plist"
}

# The sorted `<path> <sha256>` list of the files below a directory.
tree_hashes() {
    (cd "$1" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 shasum -a 256)
}

# prepare_binary <build-native out dir> <bundle id>: a copy of the release app with the new bundle, its assets and an
# embedded manifest whose id is the bundle id. The copy also allows landscape (the iPhone build of One's prebuild is
# portrait only), for the breakpoint step. Each step is checked here (the caller runs this in a `||` list, where
# `set -e` does not act), and the result is compared with the build output: the bundle byte for byte, the assets by
# hash, the manifest id by value.
prepare_binary() {
    local bundle="$1" id="$2"
    INSTALL_APP="$RUN/Fixture.app"
    rm -rf "$INSTALL_APP" || return 1
    cp -R "$BINARY" "$INSTALL_APP" || return 1
    cp "$bundle/bundle.hbc" "$INSTALL_APP/main.jsbundle" || return 1
    rm -rf "$INSTALL_APP/assets" || return 1
    if [ -d "$bundle/assets" ]; then cp -R "$bundle/assets" "$INSTALL_APP/" || return 1; fi
    python3 -I - "$INSTALL_APP/one-updates-embedded.json" "$id" <<'PY' || return 1
import json, sys
path, bundle_id = sys.argv[1:]
manifest = json.load(open(path))
manifest['id'] = bundle_id
open(path, 'w').write(json.dumps(manifest, separators=(',', ':')))
PY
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
    got=$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["id"])' "$INSTALL_APP/one-updates-embedded.json") || return 1
    [ "$got" = "$id" ] || { echo "the embedded manifest id is $got, not $id" >&2; return 1; }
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

install_clean() {
    xcrun simctl terminate "$DEVICE" "$APP_ID" > /dev/null 2>&1 || true
    xcrun simctl uninstall "$DEVICE" "$APP_ID" > /dev/null 2>&1 || true
    xcrun simctl install "$DEVICE" "$INSTALL_APP"
}

# The app's log lines: console.error is os_log with subsystem com.facebook.react.log. The process name is the
# binary's name, Fixture (as the spike app's: do not run that app at the same time). The runner's own markers come
# from the simulator's `syslog` tool (runner_log).
stream_start() {
    xcrun simctl spawn "$DEVICE" log stream --style compact --level info \
        --predicate 'process == "Fixture" OR (process == "syslog" AND eventMessage BEGINSWITH "e2e-runner ")' \
        > "$1" 2> "$1.err" &
    STREAM_PID=$!
}

# runner_log_argv <text>: sets RUNNER_ARGV to the command that writes one line `e2e-runner <text>` into the device
# log, which the stream shows after the lines that the app wrote before it.
runner_log_argv() {
    RUNNER_ARGV=(xcrun simctl spawn "$DEVICE" syslog -s -l notice "e2e-runner $1")
}
runner_log() {
    runner_log_argv "$1"
    "${RUNNER_ARGV[@]}"
}

# The host process id of the running app (a simulator app is a process of the Mac), or nothing.
app_pid() {
    xcrun simctl spawn "$DEVICE" launchctl list | awk -v app="UIKitApplication:$APP_ID[" \
        'index($3, app) == 1 && $1 ~ /^[0-9]+$/ { print $1; exit }'
}

appearance() {
    xcrun simctl ui "$DEVICE" appearance "$1"
}

orientation_prepare() { :; }
orientation_restore() { :; }
