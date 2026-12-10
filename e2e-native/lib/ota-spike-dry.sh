# shellcheck shell=bash
# The dry run of e2e-native/ota-spike.sh (sourced by it when OTA_SPIKE_DRY names this file; bash). It replaces
# each function that calls a device, a native build, Maestro or run.sh, so that the runner's own logic runs on a
# host with no simulator and no emulator: the order of the steps, the windows of the device log and of the server
# log, the checker, the count of each step, "not reached", and the lines for the owner. The publish tool, the spike
# server (spike/scripts/update-server.py) and lib/assert-log.py are real. The test is lib/ota-spike-test.py.
# A dry run proves no fact: the app lines below are written by this file, not by an app.
#
# OTA_SPIKE_DRY_SCENARIO:
#   silent      the steps of ota-spike.sh as they are, with an app that writes no line (each fact must fail)
#   pass        each step is a stand-in that passes its number of checks
#   fail        as pass, but the app log of N2 has no fetch line (one check fails)
#   count       as pass, but N6 evaluates 3 checks, not 4
#   none        as pass, but N3 again evaluates no check
#   stopped     as pass, but the end marker of N3 throws is lost (the run stops)
#   no-device   the device does not run (a setup failure)
#   smoke-fail  as pass, but run.sh smoke fails
# A missing tool needs no stand-in: the test takes Maestro off PATH.

DRY_SCENARIO="${OTA_SPIKE_DRY_SCENARIO:-silent}"
DRY_LOG="$RUN/dry-device.log"
DRY_RV=5e9a21c0075632d98638

# dry_bundle <dir> <label>: a stand-in of a build-native output (bytecode 99): bundle.hbc, one asset, native.json.
dry_bundle() {
    python3 -I - "$1" "$2" "$PLATFORM" "$DRY_RV" <<'PY'
import hashlib, json, os, sys
out, label, platform, fingerprint = sys.argv[1:]
files = {'bundle.hbc': b'\xc6\x1f\xbc\x03\xc1\x03\x19\x1f' + (99).to_bytes(4, 'little') + f'launch {label}\n'.encode()}
files['assets/assets/marker.bmp' if platform == 'ios' else 'raw/assets_marker.bmp'] = b'BM marker'
entries = {}
for path, data in sorted(files.items()):
    os.makedirs(os.path.dirname(os.path.join(out, path)), exist_ok=True)
    with open(os.path.join(out, path), 'wb') as handle:
        handle.write(data)
    entries[path] = {'bytes': len(data), 'sha256': hashlib.sha256(data).hexdigest()}
native = {'bundleId': '0351b02325de91f4a17a', 'bytecodeVersion': 99, 'files': entries, 'fingerprint': fingerprint,
          'formatVersion': 1, 'launch': 'bundle.hbc', 'platform': platform}
with open(os.path.join(out, 'native.json'), 'w') as handle:
    json.dump(native, handle, indent=2)
PY
}

platform_tools() { :; }

build_binary() {
    echo "== build-binaries.sh $PLATFORM (dry: a stand-in bundle E and binary)"
    E_DIR="$RUN/dry-E"
    dry_bundle "$E_DIR" E
    local embedded
    embedded="{\"id\":\"$(update_id "$E_DIR")\",\"createdAt\":\"1970-01-01T00:00:00.000Z\",\"runtimeVersion\":\"$DRY_RV\"}"
    mkdir -p "$RUN/dry-bin"
    if [ "$PLATFORM" = ios ]; then
        BINARY="$RUN/dry-bin/Fixture-release.app"
        mkdir -p "$BINARY"
        printf '%s' "$embedded" > "$BINARY/one-updates-embedded.json"
    else
        # A zip with the embedded manifest: the real binary_embedded_id of lib/android.sh reads it.
        BINARY="$RUN/dry-bin/fixture-release.apk"
        python3 -I -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1], "w").writestr("assets/one-updates-embedded.json", sys.argv[2])' \
            "$BINARY" "$embedded"
    fi
    record ok setup "build-binaries.sh $PLATFORM (dry): $BINARY"
}

binary_runtime_version() { echo "$DRY_RV"; }

build_bundle() { dry_bundle "$3" "$1"; }

prepare_binary() { mkdir -p "$3"; }

device_start() {
    if [ "$DRY_SCENARIO" = no-device ]; then
        if [ "$PLATFORM" = ios ]; then fail_setup "no booted simulator '$IOS_DEVICE_NAME' (dry run)"; fi
        fail_setup "no booted emulator (dry run)"
    fi
    DEVICE="dry-$PLATFORM"
    STARTED_DEVICE=0
    : > "$DRY_LOG"
}

device_stop() { :; }
log_reader_start() { :; }
log_reader_stop() { :; }
install_clean() { :; }
app_pid() { echo 4242; }
app_stop() { :; }
app_launch() { :; }
log_wait_start() { :; }
log_wait_stop() { :; }
# No device log: a wait for a line of the device ends at once as "the reader ended".
log_wait_line() { echo "dry run: no device log" > "$1.wait-err"; return 1; }
app_ended_pattern() { echo 'dry run: no app process'; }
log_dump() { cp "$DRY_LOG" "$1"; }

runner_log() {
    # The scenario "stopped": the device log loses the end marker of N3 throws.
    [ "$DRY_SCENARIO" = stopped ] && [ "$1" = "end n3-throws $NONCE" ] && return 0
    echo "$(date '+%Y-%m-%d %H:%M:%S').000 Df syslog[1:1] e2e-runner $1" >> "$DRY_LOG"
}

smoke_command() {
    if [ "$DRY_SCENARIO" = smoke-fail ]; then
        echo "$PLATFORM: 9 checks ok, 1 failed"
        return 1
    fi
    echo "$PLATFORM: 8 checks ok, 0 failed"
}

# dry_app <message>: a line of the stand-in app in the device log.
dry_app() {
    echo "$(date '+%Y-%m-%d %H:%M:%S').000 E  Fixture[4242:1] $*" >> "$DRY_LOG"
}

# run_maestro <flow> [NAME=value ...]: the stand-in app of the two flows of the spike. It runs the update flow of
# fixture/lib/ota-spike.ts with a stand-in launcher that asks the real spike server: ota-spike-open takes the
# server from SERVER= (the start link), ota-spike-start uses the URL that the app wrote before. The launcher takes
# what the server names (no running id, no refused list: those are the device's facts).
DRY_URL=
DRY_NOFETCH=
run_maestro() {
    local flow="$1" value server=
    shift
    # The scenario "silent": an app that writes no line.
    [ "$DRY_SCENARIO" != silent ] || return 0
    for value in "$@"; do
        case "$value" in SERVER=*) server="${value#SERVER=}" ;; esac
    done
    case "$flow" in
        ota-spike-open)
            DRY_URL="$(python3 -I -c 'import sys, urllib.parse; print(urllib.parse.unquote(sys.argv[1]))' "$server")/hbc-$BYTECODE"
            dry_app "[fixture-ota] url $DRY_URL"
            ;;
        ota-spike-start) dry_app "[fixture-ota] url none" ;;
        *)
            step_record FAIL "dry run: no stand-in for the Maestro flow $flow"
            return 1
            ;;
    esac
    # The app runs on this Mac: the server's port, on 127.0.0.1 (also for the Android address 10.0.2.2).
    local base="http://127.0.0.1:${DRY_URL##*:}/$PLATFORM/$RV" status
    status=$(curl -s -o "$RUN/dry-answer" -w '%{http_code}' "$base/manifest.json")
    if [ "$status" != 200 ]; then
        dry_app "[fixture-ota] error code=E_UPDATES_REFUSED message=$(python3 -I -c '
import json, sys
print(json.dumps({"status": int(sys.argv[1]), "body": open(sys.argv[2], encoding="utf-8").read()}, separators=(",", ":")))
' "$status" "$RUN/dry-answer")"
        return 0
    fi
    local id launch
    read -r id launch <<< "$(python3 -I -c 'import json, sys; m = json.load(open(sys.argv[1])); print(m["id"], m["launchAsset"]["url"])' "$RUN/dry-answer")"
    dry_app "[fixture-ota] check available id=$id"
    curl -s -o /dev/null "$base/$launch"
    [ -n "$DRY_NOFETCH" ] || dry_app "[fixture-ota] fetch fetched id=$id"
    dry_app "[fixture-ota] reload"
}

# The stand-in of N1: no update for the pair; the launcher's refusal reaches the app.
dry_refusal_step() {
    unpublish
    open_app || return 0
    read_window "$FACT" || return 0
    local name
    name=$(slug "$FACT")
    step_checks "$RUN/steps/$name.log" 'count:1:^\[fixture-ota\] error code=E_UPDATES_REFUSED message=\{"status":426,"body":"' \
        'noline:^\[fixture-ota\] fetch' 'line:^\[fixture-ota\] url http://'
    step_checks "$RUN/steps/$name.server.log" "count:1: GET /hbc-$BYTECODE/$PLATFORM/$RV/manifest\\.json 426 " \
        'noline: GET [^ ]*/assets/'
}

# dry_update_step <bundle dir> <checks> [start]: the server names the bundle; the stand-in app takes it, after the
# start link (or, with `start`, a start with no link). The first <checks> of five checks run (app log, then server
# log).
dry_update_step() {
    local dir="$1" want="$2" id
    id=$(publish "$dir") || { step_record FAIL "the publish of $dir failed"; return 0; }
    if [ "${3:-}" = start ]; then start_app || return 0; else open_app || return 0; fi
    read_window "$FACT" || return 0
    local name all app=() server=() i=0 check
    name=$(slug "$FACT")
    all=('app:line:^\[fixture-ota\] url ' 'app:line:^\[fixture-ota\] fetch fetched id=' "app:line:^\\[fixture-ota\\] check available id=$id\$"
        "server:count:1: GET /hbc-$BYTECODE/$PLATFORM/$RV/manifest\\.json 200 "
        "server:line: GET /hbc-$BYTECODE/$PLATFORM/$RV/assets/[A-Za-z0-9_-]{43} 200 ")
    for check in "${all[@]}"; do
        [ "$i" -lt "$want" ] || break
        i=$((i + 1))
        case "$check" in app:*) app+=("${check#app:}") ;; server:*) server+=("${check#server:}") ;; esac
    done
    [ ${#app[@]} = 0 ] || step_checks "$RUN/steps/$name.log" "${app[@]}"
    [ ${#server[@]} = 0 ] || step_checks "$RUN/steps/$name.server.log" "${server[@]}"
}

if [ "$DRY_SCENARIO" != silent ]; then
    rollback_step() { dry_update_step "$B_DIR" 5; }
    two_fetches() { dry_update_step "$C_DIR" 5; }
    long_refusal() { dry_refusal_step; }
    n1_refusal() { dry_refusal_step; }
    n2_embedded() {
        [ "$DRY_SCENARIO" != fail ] || DRY_NOFETCH=1
        dry_update_step "$A_DIR" 5
        DRY_NOFETCH=
    }
    n3_throws() { dry_update_step "$T_DIR" 5; }
    n3_again() {
        [ "$DRY_SCENARIO" = none ] || dry_update_step "$T_DIR" 3
    }
    n3_killed() { dry_update_step "$H_DIR" 5; }
    n6_proof() {
        if [ "$DRY_SCENARIO" = count ]; then dry_update_step "$A_DIR" 3 start; else dry_update_step "$A_DIR" 4 start; fi
    }
fi
