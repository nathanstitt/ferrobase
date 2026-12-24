#!/bin/bash
# second-client-test.sh — the checks of second_client (lib/second-client.sh): the password reaches
# lib/second-client.mjs in its environment, never in its argument list (which every local user can read). No device,
# no server: a stand-in node records what it gets, and the real node runs against port 0 of the loopback address,
# where nothing listens, so the sign-in fails at once.
#
# Usage: bash e2e-native/lib/second-client-test.sh (needs node on PATH)
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
WORK=$(mktemp -d "${TMPDIR:-/tmp}/ferrobase-second-client-test.XXXXXX")
PASSED=0
FAILED=0
trap 'rm -rf "$WORK"' EXIT

check() { # check <name> <0 when good>
    if [ "$2" = 0 ]; then
        PASSED=$((PASSED + 1))
        echo "  ok   $1"
    else
        FAILED=$((FAILED + 1))
        echo "  FAIL $1"
    fi
}

# shellcheck source=lib/second-client.sh
source "$HERE/second-client.sh"

PASSWORD='pw x'
REAL_NODE=$(command -v node)

echo "== a stand-in node gets the arguments and the environment"
mkdir "$WORK/bin"
cat > "$WORK/bin/node" << 'EOF'
#!/bin/bash
for arg in "$@"; do
    printf '%s\n' "$arg"
done > "$STANDIN_OUT/argv"
printf '%s\n' "${SECOND_CLIENT_PASSWORD-unset}" > "$STANDIN_OUT/env"
EOF
chmod 0700 "$WORK/bin/node"
unset SECOND_CLIENT_PASSWORD
(
    export STANDIN_OUT="$WORK"
    PATH="$WORK/bin:$PATH"
    second_client 'ws://h/ws' U1 a@b.test "$PASSWORD" 'title x'
)
check "the stand-in node ran" "$([ -f "$WORK/argv" ] && [ -f "$WORK/env" ] && echo 0)"
printf '%s\n' "$HERE/second-client.mjs" 'ws://h/ws' U1 a@b.test 'title x' > "$WORK/argv.want"
check "argv is [mjs, url, user id, email, title] (got: $(tr '\n' '|' < "$WORK/argv" 2> /dev/null))" \
    "$(cmp -s "$WORK/argv" "$WORK/argv.want" && echo 0)"
check "the password is in no argument" "$([ -f "$WORK/argv" ] && ! grep -qF "$PASSWORD" "$WORK/argv" && echo 0)"
check "SECOND_CLIENT_PASSWORD is the password (got: $(cat "$WORK/env" 2> /dev/null))" \
    "$([ "$(cat "$WORK/env" 2> /dev/null)" = "$PASSWORD" ] && echo 0)"
check "the caller's shell does not get SECOND_CLIENT_PASSWORD" "$([ -z "${SECOND_CLIENT_PASSWORD+set}" ] && echo 0)"

echo "== the real node runs the real second-client.mjs"
check "node is on PATH" "$([ -n "$REAL_NODE" ] && echo 0)"
if [ -n "$REAL_NODE" ]; then
    second_client 'ws://127.0.0.1:0/ws' U1 a@b.test "$PASSWORD" 'title x' > "$WORK/real.out" 2>&1
    status=$?
    check "second-client.mjs accepts the arguments (exit $status, not 2 = usage)" "$([ "$status" != 2 ] && echo 0)"
    check "the output has no usage line" "$(! grep -q 'usage:' "$WORK/real.out" && echo 0)"
fi

echo "== run-dev.sh runs the client only through second_client"
direct=$(grep -nE '^[^#]*node[^#]*second-client\.mjs' "$HERE/../run-dev.sh")
check "no direct node call of second-client.mjs in run-dev.sh${direct:+ (found: $direct)}" "$([ -z "$direct" ] && echo 0)"
calls=$(grep -cE '^[^#]*\bsecond_client ' "$HERE/../run-dev.sh")
check "run-dev.sh calls second_client (got $calls calls)" "$([ "$calls" -gt 0 ] && echo 0)"

if [ "$FAILED" = 0 ]; then
    echo "second-client-test: $PASSED checks ok"
else
    echo "second-client-test: $PASSED checks ok, $FAILED failed"
    exit 1
fi
