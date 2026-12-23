#!/bin/bash
# fixture-test.sh — the checks of the restore of the fixture (lib/fixture.sh). No device: a scratch git repository.
#
# Usage: bash e2e-native/lib/fixture-test.sh
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
WORK=$(mktemp -d "${TMPDIR:-/tmp}/ferrobase-fixture-test.XXXXXX")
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

# shellcheck source=SCRIPTDIR/fixture.sh
source "$HERE/fixture.sh" || { echo "  FAIL lib/fixture.sh does not load"; exit 1; }

REPO="$WORK/repo"
FIX="$REPO/e2e-native/fixture"
mkdir -p "$FIX/app" "$FIX/lib" "$FIX/packages/notes"
git -C "$REPO" init -q
git -C "$REPO" config user.email t@example.invalid
git -C "$REPO" config user.name t
git -C "$REPO" config commit.gpgsign false
for file in "${FIXTURE_EDITED_FILES[@]}"; do
    echo "original $file" > "$FIX/$file"
done
echo "untouched" > "$FIX/app/index.tsx"
git -C "$REPO" add -A
git -C "$REPO" commit -qm base

# A run that was killed with kill -9: the runner marked and edited the files and added a route, and an unrelated file has
# a change of the user.
for file in "${FIXTURE_EDITED_FILES[@]}"; do
    fixture_mark "$FIX" "$file"
    echo "broken $file" > "$FIX/$file"
done
fixture_mark "$FIX" app/extra.tsx
echo "route" > "$FIX/app/extra.tsx"
fixture_mark "$FIX" native-lab/notes.md
mkdir -p "$FIX/native-lab"
echo "notes" > "$FIX/native-lab/notes.md"
fixture_mark "$FIX" lib/fresh-value.ts
echo "fresh" > "$FIX/lib/fresh-value.ts"
echo "own change" > "$FIX/app/index.tsx"

fixture_reset "$FIX" > /dev/null 2>&1
check "a reset of marked files is no error" "$?"
RESTORED=0
for file in "${FIXTURE_EDITED_FILES[@]}"; do
    [ "$(cat "$FIX/$file")" = "original $file" ] || RESTORED=1
done
check "each marked file is as in git" "$RESTORED"
check "the added route is gone" "$([ ! -e "$FIX/app/extra.tsx" ] && echo 0 || echo 1)"
check "the added files of the flow unused are gone, with the directory native-lab" \
    "$([ ! -e "$FIX/native-lab" ] && [ ! -e "$FIX/lib/fresh-value.ts" ] && echo 0 || echo 1)"
check "a directory with other files stays" "$([ -f "$FIX/lib/dev-helper.ts" ] && echo 0 || echo 1)"
check "a file that the runner does not edit keeps its change" "$([ "$(cat "$FIX/app/index.tsx")" = "own change" ] && echo 0 || echo 1)"
check "the markers are gone after the reset" "$([ -z "$(ls "$(fixture_markers "$FIX")" 2> /dev/null)" ] && echo 0 || echo 1)"

fixture_reset "$FIX" > /dev/null 2>&1
check "a second restore of a clean fixture is no error" "$?"

# The edit of a developer: a file that the runner edits, changed, with no marker. The reset refuses, says which file, and
# leaves the edit.
echo "developer edit" > "$FIX/app/dev.tsx"
MESSAGE=$(fixture_reset "$FIX" 2>&1 > /dev/null)
STATUS=$?
check "an edit with no marker makes the reset fail" "$([ "$STATUS" != 0 ] && echo 0 || echo 1)"
check "the message names the file" "$([[ "$MESSAGE" == *"app/dev.tsx"* ]] && echo 0 || echo 1)"
check "the edit of the developer is kept" "$([ "$(cat "$FIX/app/dev.tsx")" = "developer edit" ] && echo 0 || echo 1)"
git -C "$FIX" checkout -- app/dev.tsx

# A route that no marker names is not removed: the reset refuses.
echo "mine" > "$FIX/app/extra.tsx"
if fixture_reset "$FIX" > /dev/null 2>&1; then status=1; else status=0; fi
check "a route with no marker makes the reset fail" "$status"
check "and the file stays" "$([ -e "$FIX/app/extra.tsx" ] && echo 0 || echo 1)"
rm -f "$FIX/app/extra.tsx"

# Review 27, item 2: the runner records the hash of its edit. A run that was killed leaves the marker; when the developer
# changed the file after that, the reset refuses, names the file, and keeps the edit.
fixture_mark "$FIX" lib/dev-helper.ts
echo "runner edit" > "$FIX/lib/dev-helper.ts"
fixture_record "$FIX" lib/dev-helper.ts
echo "developer edit after the kill" > "$FIX/lib/dev-helper.ts"
MESSAGE=$(fixture_reset "$FIX" 2>&1 > /dev/null)
STATUS=$?
check "a file changed after the kill makes the reset fail" "$([ "$STATUS" != 0 ] && echo 0 || echo 1)"
check "the message names the file and the change after the kill" "$([[ "$MESSAGE" == *"lib/dev-helper.ts"* && "$MESSAGE" == *"changed after"* ]] && echo 0 || echo 1)"
check "the edit after the kill is kept" "$([ "$(cat "$FIX/lib/dev-helper.ts")" = "developer edit after the kill" ] && echo 0 || echo 1)"
check "the marker of the refused file is gone" "$([ -z "$(ls "$(fixture_markers "$FIX")" 2> /dev/null)" ] && echo 0 || echo 1)"
git -C "$FIX" checkout -- lib/dev-helper.ts

# A file that still has the text of the runner's edit is restored.
fixture_mark "$FIX" lib/dev-helper.ts
echo "runner edit" > "$FIX/lib/dev-helper.ts"
fixture_record "$FIX" lib/dev-helper.ts
if fixture_reset "$FIX" > /dev/null 2>&1 && [ "$(cat "$FIX/lib/dev-helper.ts")" = "original lib/dev-helper.ts" ]; then status=0; else status=1; fi
check "a recorded edit that nobody changed is restored" "$status"

# The runner marks, edits, restores, and unmarks: the next reset has nothing to do.
fixture_mark "$FIX" app/dev.tsx
echo "edit" > "$FIX/app/dev.tsx"
git -C "$FIX" checkout -- app/dev.tsx
fixture_unmark "$FIX" app/dev.tsx
fixture_reset "$FIX" > /dev/null 2>&1
check "a run that ended well leaves a clean reset" "$?"

# The port of the dev server of run-dev.sh (lib/dev-port.sh): from the ready line that wait_event matched, never a guess.
# shellcheck source=SCRIPTDIR/dev-port.sh
source "$HERE/dev-port.sh" || { echo "  FAIL lib/dev-port.sh does not load"; exit 1; }
check "the port of a ready line" \
    "$([ "$(dev_ready_port '{"event":"ready","url":"http://127.0.0.1:53017","native":[]}')" = 53017 ] && echo 0 || echo 1)"
check "the port of a ready line with a slash" \
    "$([ "$(dev_ready_port '{"event":"ready","url":"http://127.0.0.1:53017/"}')" = 53017 ] && echo 0 || echo 1)"
for line in '{"event":"building"}' '{"event":"ready"}' 'not json' ''; do
    if dev_ready_port "$line" > /dev/null; then status=1; else status=0; fi
    check "no port from the line '$line'" "$status"
done
for url in 'http://127.0.0.1:0/' 'http://127.0.0.1:65536/' 'http://127.0.0.1:08081/' 'http://127.0.0.1/' \
    'http://10.0.0.2:8081/' 'http://127.0.0.1:80a/'; do
    if dev_ready_port "{\"event\":\"ready\",\"url\":\"$url\"}" > /dev/null; then status=1; else status=0; fi
    check "no port from the ready URL $url" "$status"
done
# The TLS port of trust-check.sh (`--tls-port 0`): from the `tlsUrl` of the same ready line.
check "the TLS port of a ready line" \
    "$([ "$(dev_ready_tls_port '{"event":"ready","url":"http://127.0.0.1:53017","tlsUrl":"https://127.0.0.1:53018"}')" = 53018 ] && echo 0 || echo 1)"
for line in '{"event":"ready","url":"http://127.0.0.1:53017"}' '{"event":"building","tlsUrl":"https://127.0.0.1:53018"}' \
    'not json' ''; do
    if dev_ready_tls_port "$line" > /dev/null; then status=1; else status=0; fi
    check "no TLS port from the line '$line'" "$status"
done
for url in 'https://127.0.0.1:0' 'https://127.0.0.1:65536' 'https://127.0.0.1:08443' 'https://127.0.0.1' \
    'http://127.0.0.1:8443' 'https://192.168.1.2:8443' 'https://127.0.0.1:84a'; do
    if dev_ready_tls_port "{\"event\":\"ready\",\"tlsUrl\":\"$url\"}" > /dev/null; then status=1; else status=0; fi
    check "no TLS port from the ready tlsUrl $url" "$status"
done

# The adb reverses of a run (dev_reverse, unreverse): each port is recorded before its reverse, and unreverse removes
# each one, on the device of the run only (adb_device). A stand-in adb_device records the calls.
ADB_CALLS="$WORK/adb-calls"
ADB_FAILS=
adb_device() {
    printf '%s\n' "$*" >> "$ADB_CALLS"
    [ "$*" != "$ADB_FAILS" ]
}
: > "$ADB_CALLS"
dev_reverse 53017 && dev_reverse 53018
check "dev_reverse reverses each port to the same port" \
    "$([ "$(cat "$ADB_CALLS")" = "$(printf '%s\n' 'reverse tcp:53017 tcp:53017' 'reverse tcp:53018 tcp:53018')" ] && echo 0 || echo 1)"
ADB_FAILS='reverse tcp:53019 tcp:53019'
if dev_reverse 53019; then status=1; else status=0; fi
check "a failed reverse is a failure of dev_reverse" "$status"
check "a failed reverse is still recorded (adb can have made it)" \
    "$([ "${REVERSED_PORTS[*]}" = '53017 53018 53019' ] && echo 0 || echo 1)"
: > "$ADB_CALLS"
unreverse
check "unreverse removes each reverse of the run" \
    "$([ "$(cat "$ADB_CALLS")" = "$(printf '%s\n' 'reverse --remove tcp:53017' 'reverse --remove tcp:53018' 'reverse --remove tcp:53019')" ] && echo 0 || echo 1)"
: > "$ADB_CALLS"
unreverse
check "a second unreverse removes nothing" "$([ ! -s "$ADB_CALLS" ] && echo 0 || echo 1)"
unset -f adb_device

PREFS=$(android_dev_host_prefs localhost:53017)
check "the preferences set debug_http_host" "$([[ "$PREFS" == *'<string name="debug_http_host">localhost:53017</string>'* ]] && echo 0 || echo 1)"
if android_dev_host_prefs "localhost:1'</string>" > /dev/null; then status=1; else status=0; fi
check "no preferences for a host with markup or quotes" "$status"

if [ "$FAILED" != 0 ]; then
    echo "fixture-test: $PASSED checks ok, $FAILED failed"
    exit 1
fi
echo "fixture-test: $PASSED checks ok"
