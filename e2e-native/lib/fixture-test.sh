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

# shellcheck source=fixture.sh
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

# A run that was killed with kill -9: files edited, a route added, an unrelated file with a change of the user.
for file in "${FIXTURE_EDITED_FILES[@]}"; do
    echo "broken $file" > "$FIX/$file"
done
echo "route" > "$FIX/app/extra.tsx"
echo "own change" > "$FIX/app/index.tsx"

fixture_reset "$FIX" > /dev/null 2>&1
RESTORED=0
for file in "${FIXTURE_EDITED_FILES[@]}"; do
    [ "$(cat "$FIX/$file")" = "original $file" ] || RESTORED=1
done
check "each edited file is as in git" "$RESTORED"
check "the added route is gone" "$([ ! -e "$FIX/app/extra.tsx" ] && echo 0 || echo 1)"
check "a file that the runner does not edit keeps its change" "$([ "$(cat "$FIX/app/index.tsx")" = "own change" ] && echo 0 || echo 1)"

fixture_reset "$FIX" > /dev/null 2>&1
check "a second restore of a clean fixture is no error" "$?"

if [ "$FAILED" != 0 ]; then
    echo "fixture-test: $PASSED checks ok, $FAILED failed"
    exit 1
fi
echo "fixture-test: $PASSED checks ok"
