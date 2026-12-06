#!/bin/bash
# run.sh <ios|android> [flow ...] — proves the bundle of `ferrobase build-native` in the fixture's release binary on
# the iOS simulator or the Android emulator, with Maestro flows and the app's log. A local command, not CI.
#
# Usage (macOS):
#   JAVA_HOME=<JDK 17> e2e-native/run.sh ios
#   JAVA_HOME=<JDK 17> ANDROID_HOME=<Android SDK> e2e-native/run.sh android
#   e2e-native/run.sh ios smoke gesture        only these flows (names below)
# Flows: smoke native-views gesture styled assets depfix location deep-link q6 (q6 = the 13 uniwind steps).
# Needs: Maestro (on PATH or in ~/.maestro/bin), python3, cargo (the caller's CARGO_HOME), the fixture's
# node_modules (`pnpm install --frozen-lockfile` in e2e-native/fixture), and the release binary of
# e2e-native/build-binaries.sh <platform>. Device: lib/ios.sh and lib/android.sh (environment variables there).
#
# What it does:
#  1. Builds target/release/ferrobase when a source of crates/ or the Hermes compiler is newer than it.
#  2. Runs `ferrobase fingerprint` and `ferrobase build-native` for the fixture with PATH=/usr/bin:/bin and no other
#     environment than TMPDIR and FERROBASE_PUBLIC_E2E_NONCE (it stops when node, bun, deno, npm, npx or pnpm is on
#     that PATH): no Node in the build. The nonce is new for each run; the build inlines it into the bundle's code,
#     and the app logs it in its start line: so the checks prove that the running app executes THIS run's bundle.
#  3. Stale check of the binary: the binary and its record (bin/<binary>.record, written by build-binaries.sh,
#     lib/record.sh) must exist, and the record must equal the one of this run's build: the fingerprint (the native
#     side) and, on Android, the path and SHA-256 of each drawable-*/ and raw/ file (resources of the APK). Also the
#     binary's own runtime version must be the fingerprint. Else it stops and names `e2e-native/build-binaries.sh
#     <platform>`. A change of JavaScript only needs no new binary: step 4 puts the new bundle in.
#  4. Puts bundle.hbc (and on iOS the assets) into a copy of the binary, with an embedded manifest whose id is the new
#     bundle id. Each step of the copy is checked, and the copy is compared with the build output: the bundle byte for
#     byte, the iOS assets by hash, the manifest id by value. The manifest id alone does not prove the bundle (the
#     runner writes it); the nonce of the start line does.
#  5. Starts the device from the command line with no window when none runs (and shuts it down at the end), installs
#     the copy clean, reads the app log as a stream, and runs the flows.
# Each flow ends with a mark (maestro/mark.yaml): the app writes `[fixture] mark <n>` after every line of the step and
# before it shows `mark:<n>`. After the flow, the runner writes its own end marker into the device log and waits for
# the mark line; the wait ends with a failure when the stream reaches the end marker first, when the app's process
# ends, or when the log tool ends, so a missing line never makes the run wait for ever. The step's checks read only
# the lines of the step. The script holds the number of checks of each step and of a whole run; another number is a
# failed check. Results: e2e-native/out/run-<platform>/ (result.txt, the steps' log lines, Maestro's logs). The last
# line is `<platform>: <n> checks ok, <m> failed`; the exit is non-zero when a check failed or a step did not run.
set -euo pipefail

PLATFORM="${1:-}"
case "$PLATFORM" in
    ios | android) shift ;;
    *) echo "usage: e2e-native/run.sh <ios|android> [flow ...]" >&2; exit 2 ;;
esac

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/.." && pwd)"
FIXTURE="$HERE/fixture"
RUN="$HERE/out/run-$PLATFORM"
FB="$REPO/target/release/ferrobase"
APP_ID=org.ferrobase.e2e.fixture
ASSERT=(python3 -I "$HERE/lib/assert-log.py")
# A line of these is a failed check in every step: a component with no view config, a JS error that was not
# caught, a crash.
ERRORS='View config (not found|getter)|both static and native view config are missing|Failed to find native component|Unhandled JS|FATAL'
# The build warnings that the fixture has on purpose or from a dependency; any other warning is a failed check.
EXPECTED_WARNINGS='eval node_modules/react-native-worklets/src/memory/valueUnpacker.native.ts
env_not_public lib/app-log.ts'
STARTED_AT=$(date +%s)

fail_setup() {
    echo "error: $*" >&2
    echo "$PLATFORM: setup failed, no flow ran" >&2
    exit 1
}

# shellcheck source=lib/ios.sh
source "$HERE/lib/$PLATFORM.sh"
# shellcheck source=lib/record.sh
source "$HERE/lib/record.sh"

# The number of log checks of each step that the checker evaluates (the error line check, the step's own checks, and
# for a step that starts the app the two start line checks; asset-scale is three); the Maestro flow is one more
# check. Then the number of steps and checks of a whole run of all flows.
expected_checks() {
    case "$1" in
        smoke | native-views | gesture | deep-link | q6-dark | q6-portrait) echo 4 ;;
        styled | depfix | location-ios | location-android | q6-system-light | q6-ocean-system-dark | q6-ocean-system-light \
            | q6-system | q6-hold | q6-disabled) echo 3 ;;
        assets | q6-system-dark) echo 9 ;;
        q6-open) echo 41 ;;
        q6-ocean) echo 7 ;;
        q6-sunset | q6-landscape) echo 6 ;;
        *) echo 0 ;;
    esac
}
ALL_FLOWS=(smoke native-views gesture styled assets depfix location deep-link q6)
EXPECTED_STEPS_ALL=21
# 5 checks before the device (bytecode, native.json, warnings, binary record, the copy), 150 of the 21 steps, 3 of
# the whole log, 1 that steps ran.
EXPECTED_CHECKS_ALL=159

rm -rf "$RUN"
mkdir -p "$RUN/steps"
RESULT="$RUN/result.txt"
: > "$RESULT"

record() { # record <ok|FAIL> <text>
    local line
    if [ "$1" = ok ]; then line="  ok   runner: $2"; else line="  FAIL runner: $2"; fi
    echo "$line" | tee -a "$RESULT"
}

echo "== tools"
[ "$(uname -s)" = Darwin ] || fail_setup "run.sh runs on macOS only"
MAESTRO=$(command -v maestro || true)
[ -n "$MAESTRO" ] || MAESTRO="$HOME/.maestro/bin/maestro"
[ -x "$MAESTRO" ] || fail_setup "Maestro not found (on PATH or in ~/.maestro/bin)"
[ -n "${JAVA_HOME:-}" ] || fail_setup "set JAVA_HOME to a JDK 17 (Maestro)"
JAVA_RELEASE=$(sed -n 's/^JAVA_VERSION="\(.*\)"$/\1/p' "$JAVA_HOME/release" 2> /dev/null || true)
case "$JAVA_RELEASE" in
    17 | 17.*) ;;
    *) fail_setup "JAVA_HOME ($JAVA_HOME) is not a JDK 17 (its release file says '${JAVA_RELEASE:-nothing}')" ;;
esac
export JAVA_HOME
platform_tools
for tool in node bun deno npm npx pnpm; do
    if found=$(env -i PATH=/usr/bin:/bin /bin/sh -c "command -v $tool"); then
        fail_setup "$tool is on the build PATH /usr/bin:/bin ($found): the build must run with no Node"
    fi
done
[ -d "$FIXTURE/node_modules" ] || fail_setup "no $FIXTURE/node_modules: run 'pnpm install --frozen-lockfile' there"
PATCHED=$(find "$FIXTURE/node_modules" -name '*.vxrn.original' -print -quit)
[ -z "$PATCHED" ] || fail_setup "$FIXTURE/node_modules is patched ($PATCHED): run 'rm -rf node_modules && pnpm install --frozen-lockfile' there"

echo "== ferrobase (release)"
if [ ! -x "$FB" ] || [ -n "$(find "$REPO/crates" -path '*/tests' -prune -o -type f -newer "$FB" -print -quit)" ] \
    || { [ -f "$REPO/target/hermesc/hermesc" ] && [ "$REPO/target/hermesc/hermesc" -nt "$FB" ]; } \
    || [ "$REPO/Cargo.lock" -nt "$FB" ] || [ "$REPO/Cargo.toml" -nt "$FB" ]; then
    (cd "$REPO" && cargo build --release -p ferrobase) || fail_setup "cargo build --release -p ferrobase failed"
else
    echo "target/release/ferrobase is newer than its sources"
fi

echo "== fingerprint and build-native (PATH=/usr/bin:/bin, no Node)"
NONCE=$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')
[ ${#NONCE} = 16 ] || fail_setup "no nonce from /dev/urandom"
BUILD_ENV=(env -i PATH=/usr/bin:/bin TMPDIR="${TMPDIR:-/tmp}" FERROBASE_PUBLIC_E2E_NONCE="$NONCE")
RV=$("${BUILD_ENV[@]}" "$FB" fingerprint --app "$FIXTURE" --platform "$PLATFORM" 2> "$RUN/fingerprint.err") \
    || fail_setup "ferrobase fingerprint failed: $(cat "$RUN/fingerprint.err")"
"${BUILD_ENV[@]}" "$FB" build-native --app "$FIXTURE" --platform "$PLATFORM" --out "$RUN/bundle" \
    --fingerprint "$RV" --json > "$RUN/build.json" 2> "$RUN/build.err" \
    || fail_setup "ferrobase build-native failed: $(grep -E '^error' "$RUN/build.err" | head -5)"
BUILD_FACTS=$(python3 -I - "$RUN/build.json" "$RUN/bundle/native.json" <<'PY'
import json, sys
result, manifest = (json.load(open(path)) for path in sys.argv[1:])
print(result['bundleId'], result['bytecodeVersion'], manifest['bundleId'], manifest.get('fingerprint'))
for warning in result['warnings']:
    print('warning', warning['code'], warning.get('file', '-'))
PY
)
read -r BUNDLE_ID BYTECODE MANIFEST_ID MANIFEST_RV <<< "$(head -1 <<< "$BUILD_FACTS")"
WARNINGS=$(grep '^warning ' <<< "$BUILD_FACTS" | cut -d' ' -f2- | sort || true)
echo "fingerprint $RV, bundle id $BUNDLE_ID, bytecode $BYTECODE, nonce $NONCE"
[ "$BYTECODE" = 99 ] && record ok "build-native: bytecode 99" || record FAIL "build-native: bytecode $BYTECODE (want 99)"
[ "$MANIFEST_ID" = "$BUNDLE_ID" ] && [ "$MANIFEST_RV" = "$RV" ] \
    && record ok "native.json: bundle id $MANIFEST_ID and fingerprint $MANIFEST_RV" \
    || record FAIL "native.json: bundle id $MANIFEST_ID / fingerprint $MANIFEST_RV (want $BUNDLE_ID / $RV)"
[ "$WARNINGS" = "$(sort <<< "$EXPECTED_WARNINGS")" ] \
    && record ok "build-native: only the expected warnings ($(tr '\n' ';' <<< "$WARNINGS"))" \
    || record FAIL "build-native warnings: '$(tr '\n' ';' <<< "$WARNINGS")' (want '$(tr '\n' ';' <<< "$EXPECTED_WARNINGS")'; see $RUN/build.err)"

echo "== the release binary"
BINARY_RV=$(binary_runtime_version) || fail_setup "cannot read the runtime version of $BINARY"
[ -n "$BINARY_RV" ] || fail_setup "no release binary of the fixture for $PLATFORM: run e2e-native/build-binaries.sh $PLATFORM"
[ -f "$RECORD" ] || fail_setup "the release binary has no record $RECORD: run e2e-native/build-binaries.sh $PLATFORM"
binary_record "$PLATFORM" "$RV" "$RUN/bundle" > "$RUN/binary.record" || fail_setup "cannot compute the binary record of this build"
if ! cmp -s "$RECORD" "$RUN/binary.record"; then
    diff "$RECORD" "$RUN/binary.record" > "$RUN/binary.record.diff" || true
    fail_setup "the release binary is stale: its record differs from this build ($(grep -c '^[<>]' "$RUN/binary.record.diff") lines, \
first: $(grep -m1 '^[<>]' "$RUN/binary.record.diff"); see $RUN/binary.record.diff); run e2e-native/build-binaries.sh $PLATFORM"
fi
[ "$BINARY_RV" = "$RV" ] \
    || fail_setup "the release binary is stale: its runtime version is $BINARY_RV, the fingerprint of the sources is $RV; run e2e-native/build-binaries.sh $PLATFORM"
record ok "the binary record equals this build's (fingerprint $RV$([ "$PLATFORM" = android ] && echo ", $(grep -c '^asset ' "$RUN/binary.record") assets"))"
# prepare_binary checks each of its steps itself: in a `||` or `!` context, `set -e` does not act inside a function.
if ! prepare_binary "$RUN/bundle" "$BUNDLE_ID" > "$RUN/prepare.log" 2>&1; then
    fail_setup "the copy of the binary failed: $(tail -3 "$RUN/prepare.log" | tr '\n' ' ') (see $RUN/prepare.log)"
fi
record ok "the copy holds this run's bundle.hbc (byte for byte), its assets and the bundle id $BUNDLE_ID"

echo "== device"
STREAM_PID=
cleanup() {
    [ -z "$STREAM_PID" ] || kill "$STREAM_PID" 2> /dev/null || true
    if [ -n "${DEVICE:-}" ]; then
        appearance light 2> /dev/null || true
        orientation_restore 2> /dev/null || true
        device_stop
    fi
}
trap cleanup EXIT
device_start
echo "device $DEVICE (started by this run: $STARTED_DEVICE)"
appearance light
orientation_prepare
install_clean
STREAM="$RUN/stream.txt"
stream_start "$STREAM"
# The stream is ready when it shows a line that the runner wrote into the device log after it started the stream
# (written again after each write while the stream does not show it: iOS `log stream` has no backlog).
runner_log_argv "ready $NONCE"
WRITES=$("${ASSERT[@]}" ready "$STREAM" "$STREAM_PID" "e2e-runner ready $NONCE" -- "${RUNNER_ARGV[@]}") \
    || fail_setup "the log stream did not show the runner's line (see $STREAM.err)"
echo "the log stream is ready (runner lines written: $WRITES)"

lines_now() { wc -l < "$STREAM" | tr -d ' '; }
START_LINE="^\\[fixture\\] start updateId=$BUNDLE_ID embedded=true runtimeVersion=$RV hbc=99 nonce=$NONCE\$"
MARK=0
LAUNCHES=0
STEPS_RUN=0

# wait_mark <step> <from line>: waits for the app's mark line of the step; prints the last line of the step.
wait_mark() {
    local name="$1" from="$2" after_flow pid status found until
    after_flow=$(lines_now)
    pid=$(app_pid || true)
    runner_log "end $name $NONCE" > /dev/null || record FAIL "$name: cannot write the runner's end marker to the device log" >&2
    until="e2e-runner end $name $NONCE"
    [ -z "$APP_END_PATTERN" ] || until="$until|$APP_END_PATTERN"
    local options=(--until "$until" --until-after "$after_flow")
    [ -z "$pid" ] || options+=(--app-pid "$pid")
    status=0
    found=$("${ASSERT[@]}" wait "$STREAM" "$from" "\\[fixture\\] mark $MARK\\s*\$" "$STREAM_PID" "${options[@]}" 2> "$RUN/wait.err") \
        || status=$?
    case "$status" in
        0) ;;
        4) record FAIL "$name: the stream reached the runner's end marker or the app's end before the mark line $MARK: $(sed -n "${found}p" "$STREAM" | cut -c1-160)" >&2 ;;
        5) record FAIL "$name: the app's process ended before the mark line $MARK" >&2 ;;
        1) record FAIL "$name: the log stream ended before the mark line $MARK" >&2 ;;
        *) record FAIL "$name: the wait for the mark line failed (exit $status): $(cat "$RUN/wait.err")" >&2 ;;
    esac
    if [ "$status" != 0 ]; then
        echo "  last lines of the step:" >&2
        sed -n "$((from + 1)),${found:-$(lines_now)}p" "$STREAM" | tail -15 | cut -c1-200 | sed 's/^/    /' >&2
    fi
    echo "${found:-$(lines_now)}"
}

# step <name> <flow> <launches: 0|1> [NAME=value ...] -- <check ...>
# SCHEME=<light|dark> also sets the device's appearance, after the step's first line is taken: the lines that the
# change makes belong to the step.
step() {
    local name="$1" flow="$2" launches="$3" from to found status scheme=
    shift 3
    local envs=()
    while [ "$1" != -- ]; do
        case "$1" in SCHEME=*) scheme=${1#SCHEME=} ;; esac
        envs+=(-e "$1")
        shift
    done
    shift
    STEPS_RUN=$((STEPS_RUN + 1))
    echo "== $name"
    local file="$HERE/maestro/$flow.yaml"
    if [ ! -f "$file" ]; then
        record FAIL "$name: the flow file $file is missing"
        return 0
    fi
    if [ "$launches" = 1 ]; then
        MARK=0
        LAUNCHES=$((LAUNCHES + 1))
        set -- "$@" "count:1:^\\[fixture\\] start " "line:$START_LINE"
    fi
    MARK=$((MARK + 1))
    from=$(lines_now)
    [ -z "$scheme" ] || appearance "$scheme"
    local began
    began=$(date +%s)
    if (cd "$RUN" && "$MAESTRO" --device "$DEVICE" test -e APP_ID="$APP_ID" -e MARK="$MARK" ${envs[@]+"${envs[@]}"} "$file") \
        > "$RUN/maestro-$name.log" 2>&1; then
        record ok "$name: Maestro flow $flow ($(($(date +%s) - began)) s)"
        to=$(wait_mark "$name" "$from")
    else
        status=$?
        record FAIL "$name: Maestro flow $flow, exit $status: $(grep -E 'FAILED|Assertion is false|not found' "$RUN/maestro-$name.log" | head -2 | tr '\n' ' ')"
        to=$(lines_now)
    fi
    "${ASSERT[@]}" slice "$STREAM" "$from" "$to" "$RUN/steps/$name.log"
    check_lines "$name" "$RUN/steps/$name.log" "noline:$ERRORS" "$@"
    local got want
    got=$(grep -c '^  \(ok\|FAIL\)' "$RUN/check.out" || true)
    want=$(expected_checks "$name")
    [ "$got" = "$want" ] || record FAIL "$name: the checker evaluated $got log checks, want $want"
}

# check_lines <name> <messages file> <check ...>: runs the checker; an exit other than "all evaluated" (0: all pass,
# 3: one failed) is a failed check.
check_lines() {
    local status=0
    "${ASSERT[@]}" check "$@" > "$RUN/check.out" 2> "$RUN/check.err" || status=$?
    tee -a "$RESULT" < "$RUN/check.out"
    case "$status" in
        0 | 3) ;;
        *) record FAIL "$1: the log checker exited $status, so its checks were not all evaluated: $(tail -1 "$RUN/check.err")" ;;
    esac
}

q6_steps() {
    local plat_width=48
    [ "$PLATFORM" = android ] && plat_width=56
    step q6-open q6-open 1 -- \
        'line:^Q6 boot id=[0-9]+$' 'line:^Q6 theme light adaptive=true boot=' \
        'style:root:light:backgroundColor="#ffffff"' 'style:root:light:paddingTop=64' 'style:root:light:gap=12' \
        'style:title:light:fontSize=24' 'style:title:light:fontWeight=700' 'style:title:light:color="#111827"' \
        'style:sub:light:color="#6a7282"' 'style:sub:light:fontStyle="italic"' \
        'style:card:light:borderColor="#2563eb"' 'style:card:light:borderWidth=2' 'style:card:light:backgroundColor="#ffffff"' 'style:card:light:borderRadius=16' \
        'style:boxA:light:opacity=0.75' 'style:boxA:light:backgroundColor="#fb2c36"' \
        'style:boxB:light:transform=[{"rotateZ":"45deg"}]' 'style:boxC:light:transform=[{"scaleX":1.1},{"scaleY":1.1}]' 'style:boxC:light:borderRadius=99999' \
        'style:badge:light:position="absolute"' 'style:badgeText:light:textTransform="uppercase"' \
        'style:body:light:textDecorationLine="underline"' 'style:body:light:textAlign="center"' 'style:body:light:lineHeight=24' \
        'style:border:light:borderStyle="dashed"' 'style:themeRow:light:flexWrap="wrap"' \
        'style:bp:light:width=80' 'style:bp:light:backgroundColor="#f6339a"' \
        "style:plat:light:width=$plat_width" 'style:calc:light:width=38' \
        'layout:boxA:w=64:h=64' 'layout:boxB:w=48:h=48' 'layout:boxC:w=40:h=40' 'layout:bp:w=80:h=32' \
        "layout:plat:w=$plat_width:h=24" 'layout:calc:w=38:h=24' \
        'layout:press:w=160:h=48' 'layout:disabled:w=128:h=48'
    local boot
    boot=$(grep -o '^Q6 boot id=[0-9]*' "$RUN/steps/q6-open.log" | head -1 | sed 's/.*=//' || true)
    [ -n "$boot" ] || boot=none
    echo "  boot id $boot"

    step q6-system-dark q6-system 0 SCHEME=dark EXPECT=dark -- "line:^Q6 theme dark adaptive=true boot=$boot " 'noline:^Q6 boot' \
        'style:root:dark:backgroundColor="#0b1120"' 'style:card:dark:backgroundColor="#1d293d"' 'style:card:dark:borderColor="#60a5fa"' \
        'style:sub:dark:color="#99a1af"' 'style:body:dark:color="#f9fafb"' 'style:themeBtn:dark:backgroundColor="#364153"'
    step q6-system-light q6-system 0 SCHEME=light EXPECT=light -- "line:^Q6 theme light adaptive=true boot=$boot " 'noline:^Q6 boot'
    step q6-ocean q6-theme 0 THEME=ocean EXPECT=ocean -- "line:^Q6 theme ocean adaptive=false boot=$boot " 'noline:^Q6 boot' \
        'style:root:ocean:backgroundColor="#cffafe"' 'style:card:ocean:borderColor="#0891b2"' 'style:title:ocean:color="#164e63"' 'style:card:ocean:backgroundColor="#ffffff"'
    # uniwind: a named theme is not adaptive, so a change of the system setting changes nothing.
    step q6-ocean-system-dark q6-system 0 SCHEME=dark EXPECT=ocean -- 'noline:^Q6 theme ' 'noline:^Q6 boot'
    step q6-ocean-system-light q6-system 0 SCHEME=light EXPECT=ocean -- 'noline:^Q6 theme ' 'noline:^Q6 boot'
    step q6-sunset q6-theme 0 THEME=sunset EXPECT=sunset -- "line:^Q6 theme sunset adaptive=false boot=$boot " 'noline:^Q6 boot' \
        'style:root:sunset:backgroundColor="#ffedd5"' 'style:card:sunset:borderColor="#ea580c"' 'style:title:sunset:color="#7c2d12"'
    step q6-dark q6-theme 0 THEME=dark EXPECT=dark -- "line:^Q6 theme dark adaptive=false boot=$boot " 'style:root:dark:backgroundColor="#0b1120"' 'noline:^Q6 boot'
    step q6-system q6-theme 0 THEME=system EXPECT=light -- "line:^Q6 theme light adaptive=true boot=$boot " 'noline:^Q6 boot'
    step q6-hold q6-hold 0 -- 'order:^Q6 press in|^Q6 layout press w=224 h=48|^Q6 press out|^Q6 layout press w=160 h=48' 'noline:^Q6 boot'
    step q6-disabled q6-tap-disabled 0 -- 'noline:^Q6 press' 'noline:^Q6 boot'
    step q6-landscape q6-orientation 0 ORIENTATION=LANDSCAPE_LEFT MD=yes -- \
        'line:^Q6 window w=(7[7-9][0-9]|[89][0-9][0-9]|1[0-9]{3}) ' 'last-layout:bp:w=256' \
        'style:bp:light:width=256' 'style:bp:light:backgroundColor="#7f22fe"' 'noline:^Q6 boot'
    step q6-portrait q6-orientation 0 ORIENTATION=PORTRAIT MD=no -- 'last-layout:bp:w=80' 'style:bp:light:width=80' 'noline:^Q6 boot'
}

assets_step() {
    local checks=('noline:^\[fixture-assets\] error' "asset-scale:$PLATFORM")
    if [ "$PLATFORM" = ios ]; then
        checks+=('line:^\[fixture-assets\] resolve marker uri=.*/assets/marker\.bmp scale=1 '
            'line:^\[fixture-assets\] load marker w=16 h=16 uri=.*/assets/marker\.bmp$')
    else
        checks+=('line:^\[fixture-assets\] resolve marker uri=assets_marker scale=1 '
            'line:^\[fixture-assets\] load marker w=16 h=16 uri=android\.resource://org\.ferrobase\.e2e\.fixture/raw/assets_marker$')
    fi
    step assets assets 1 -- "${checks[@]}"
}

run_flow() {
    case "$1" in
        smoke) step smoke smoke 1 -- 'line:^\[fixture\] env FIXTURE_NOT_SET=undefined$' ;;
        native-views) step native-views native-views 1 -- 'noline:^\[fixture-native-views\] err' ;;
        gesture) step gesture gesture 1 -- 'noline:^\[fixture-gesture\] err' ;;
        styled) step styled styled 1 -- ;;
        assets) assets_step ;;
        depfix) step depfix depfix 1 -- ;;
        location) step "location-$PLATFORM" "location-$PLATFORM" 1 -- ;;
        deep-link) step deep-link deep-link 1 -- 'noline:^\[fixture-gesture\] err' ;;
        q6) q6_steps ;;
        *) record FAIL "unknown flow '$1' (smoke native-views gesture styled assets depfix location deep-link q6)" ;;
    esac
}

FLOWS=("$@")
[ ${#FLOWS[@]} -gt 0 ] || FLOWS=("${ALL_FLOWS[@]}")
for flow in "${FLOWS[@]}"; do
    run_flow "$flow"
done

echo "== the whole log"
"${ASSERT[@]}" slice "$STREAM" 0 "$(lines_now)" "$RUN/steps/all.log"
check_lines all "$RUN/steps/all.log" "noline:$ERRORS" "count:$LAUNCHES:^\\[fixture\\] start " \
    "every:^\\[fixture\\] start ::$START_LINE"
[ "$STEPS_RUN" -gt 0 ] && record ok "$STEPS_RUN steps ran" || record FAIL "no step ran"
if [ "${FLOWS[*]}" = "${ALL_FLOWS[*]}" ]; then
    CHECKS=$(grep -c '^  \(ok\|FAIL\)' "$RESULT" || true)
    [ "$STEPS_RUN" = "$EXPECTED_STEPS_ALL" ] && [ "$CHECKS" = "$EXPECTED_CHECKS_ALL" ] \
        && record ok "a whole run: $STEPS_RUN steps and $CHECKS checks" \
        || record FAIL "a whole run: $STEPS_RUN steps and $CHECKS checks, want $EXPECTED_STEPS_ALL steps and $EXPECTED_CHECKS_ALL checks"
fi

OK=$(grep -c '^  ok' "$RESULT" || true)
FAILED=$(grep -c '^  FAIL' "$RESULT" || true)
echo "run time: $(($(date +%s) - STARTED_AT)) s; results in $RUN"
echo "$PLATFORM: $OK checks ok, $FAILED failed" | tee -a "$RESULT"
[ "$FAILED" = 0 ] && [ "$STEPS_RUN" -gt 0 ]
