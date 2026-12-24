#!/bin/bash
# android-launch-test.sh — the checks of app_launch of lib/android.sh. No device: a stand-in adb records its arguments
# and gives the output and exit that the test sets. app_launch starts the launcher activity with `am start -n` and an
# explicit component, not with monkey (monkey exits -5 and starts nothing on an AVD with hw.keyboard=no), and a start
# that fails is a failure of app_launch, with the output of am on stderr: am prints `Error: ...` and can exit 0.
#
# Usage: bash e2e-native/lib/android-launch-test.sh
set -uo pipefail

LIB="$(cd "$(dirname "$0")" && pwd)"
WORK=$(mktemp -d "${TMPDIR:-/tmp}/ferrobase-android-launch-test.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
PASSED=0
FAILED=0

check() { # check <name> <0 when good>
    if [ "$2" = 0 ]; then
        PASSED=$((PASSED + 1))
        echo "  ok   $1"
    else
        FAILED=$((FAILED + 1))
        echo "  FAIL $1"
    fi
}

# The stand-in adb: appends its arguments (one line) to $ADB_CALLS, prints $ADB_OUT (with the \r of adb shell) and
# exits $ADB_EXIT.
cat > "$WORK/adb" << 'SH'
#!/bin/bash
printf '%s\n' "$*" >> "$ADB_CALLS"
[ -z "$ADB_OUT" ] || printf '%s\r\n' "$ADB_OUT"
exit "$ADB_EXIT"
SH
chmod 0700 "$WORK/adb"
export ADB_CALLS="$WORK/calls"

# launch <adb output> <adb exit>: runs app_launch under set -euo pipefail, as the runners do; prints its exit. Its
# stderr goes to $WORK/err.
launch() {
    : > "$ADB_CALLS"
    (
        set -euo pipefail
        HERE=$WORK
        APP_ID=org.ferrobase.e2e.fixture
        # shellcheck source=SCRIPTDIR/android.sh
        source "$LIB/android.sh" || exit 9
        ADB=$WORK/adb
        DEVICE=emulator-5556
        status=0
        ADB_OUT="$1" ADB_EXIT="$2" app_launch 2> "$WORK/err" || status=$?
        echo "$status"
    )
}

echo "== a start that works"
status=$(launch 'Starting: Intent { act=android.intent.action.MAIN cat=[android.intent.category.LAUNCHER] cmp=org.ferrobase.e2e.fixture/.MainActivity }' 0)
check "app_launch exits 0 (got $status)" "$([ "$status" = 0 ] && echo 0)"
calls=$(cat "$ADB_CALLS")
check "the command is am start of the launcher activity on the run's device (got: $calls)" \
    "$([ "$calls" = '-s emulator-5556 shell am start -n org.ferrobase.e2e.fixture/.MainActivity' ] && echo 0)"
check "no monkey (got: $calls)" "$(! grep -q monkey "$ADB_CALLS" && echo 0)"
check "nothing on stderr (got: $(cat "$WORK/err"))" "$([ ! -s "$WORK/err" ] && echo 0)"

echo "== am prints Error and exits 0"
status=$(launch 'Error: Activity class {org.ferrobase.e2e.fixture/org.ferrobase.e2e.fixture.MainActivity} does not exist.' 0)
check "app_launch fails (got $status)" "$([ "$status" != 0 ] && echo 0)"
check "stderr has am's error (got: $(cat "$WORK/err"))" \
    "$(grep -q 'am start.*Error: Activity class .* does not exist' "$WORK/err" && echo 0)"

echo "== am prints an exception and exits 0"
status=$(launch 'Exception occurred while executing '"'"'start-activity'"'"':' 0)
check "app_launch fails (got $status)" "$([ "$status" != 0 ] && echo 0)"
check "stderr has am's output (got: $(cat "$WORK/err"))" "$(grep -q 'am start.*Exception occurred' "$WORK/err" && echo 0)"

echo "== am prints a Java exception by its class name and exits 0"
status=$(launch 'java.lang.SecurityException: Permission Denial: starting Intent { cmp=org.ferrobase.e2e.fixture/.MainActivity }' 0)
check "app_launch fails (got $status)" "$([ "$status" != 0 ] && echo 0)"
check "stderr has am's output (got: $(cat "$WORK/err"))" "$(grep -q 'am start.*java.lang.SecurityException' "$WORK/err" && echo 0)"

echo "== am prints a lower-case exception line and exits 0"
status=$(launch 'Security exception: Permission Denial: starting Intent { cmp=org.ferrobase.e2e.fixture/.MainActivity }' 0)
check "app_launch fails (got $status)" "$([ "$status" != 0 ] && echo 0)"
check "stderr has am's output (got: $(cat "$WORK/err"))" "$(grep -q 'am start.*Security exception' "$WORK/err" && echo 0)"

echo "== adb fails"
status=$(launch 'error: device '"'"'emulator-5556'"'"' not found' 1)
check "app_launch fails (got $status)" "$([ "$status" != 0 ] && echo 0)"
check "stderr names the exit and the output (got: $(cat "$WORK/err"))" \
    "$(grep -q 'am start.*exit 1.*not found' "$WORK/err" && echo 0)"

if [ "$FAILED" = 0 ]; then
    echo "android-launch-test: $PASSED checks ok"
else
    echo "android-launch-test: $PASSED checks ok, $FAILED failed"
    exit 1
fi
