#!/bin/sh
# Starts the release binary on the example app with no program on PATH, on port
# $FERROBASE_E2E_PORT (default 4200), so that two checkouts can run their browser tests at the same time.
# PATH names one empty directory: the server needs no external program, so a JS runtime
# anywhere on the machine stays out of reach.
set -e
PORT="${FERROBASE_E2E_PORT:-4200}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# Each directory that this script makes goes at each exit, also when Playwright stops the script with SIGTERM
# (`gracefulShutdown` of playwright.config.ts; review 21, item 3). The trap is set before the first one is made.
EMPTY=
DATA=
TEST_HOME=
WEB_DIR=
trap 'rm -rf ${EMPTY:+"$EMPTY"} ${DATA:+"$DATA"} ${TEST_HOME:+"$TEST_HOME"} ${WEB_DIR:+"$WEB_DIR"}' EXIT
trap 'exit 143' TERM INT
EMPTY="$(mktemp -d)"
if [ -n "$(ls -A "$EMPTY")" ]; then
    echo "error: the PATH directory is not empty" >&2
    exit 1
fi
# FERROBASE_E2E_DATA (set by playwright.config.ts): the data directory has a path that the specs know, so that a spec
# can run `ferrobase auth --data` against this server (e2e/invite.spec.ts). It is made new at each start.
if [ -n "${FERROBASE_E2E_DATA:-}" ]; then
    rm -rf "$FERROBASE_E2E_DATA"
    mkdir -m 700 "$FERROBASE_E2E_DATA"
    DATA="$FERROBASE_E2E_DATA"
else
    DATA="$(mktemp -d)"
fi
# The ruling after Task 20: the server and the CLI of the tests never use the real home. HOME and XDG_RUNTIME_DIR are
# a directory of this run in /tmp (a short path, so that a control socket fits below it).
TEST_HOME="$(mktemp -d /tmp/fbhome.XXXXXX)"
mkdir -m 700 "$TEST_HOME/run"
# Makes one user with `ferrobase auth create-user` while no server runs (the direct path): the id, the email, the role,
# the name, and the password (on stdin).
make_user() {
    printf '%s\n' "$5" | env -i HOME="$TEST_HOME" XDG_RUNTIME_DIR="$TEST_HOME/run" PATH="$EMPTY" "$ROOT/target/release/ferrobase" auth create-user --data "$DATA" \
        --app "$ROOT/example" --public-url "http://127.0.0.1:$PORT" --id "$1" --email "$2" --role "$3" --name "$4" --password-stdin >/dev/null
}
# The users alice, bob and carol (an admin) of example/lib/users.ts, with the same ids, emails, roles, names and
# passwords. A user id is a ULID: each is the test id of the name (`testId` in test-id.ts).
make_user 0616C696365000000000000000 alice@example.test member Alice 'alice example password 1'
make_user 0626F620000000000000000000 bob@example.test member Bob 'bob example password 22'
make_user 06361726F6C000000000000000 carol@example.test admin Carol 'carol example password 333'
# FERROBASE_E2E_PREBUILT=1: build into a directory first and serve it with --prebuilt (playwright.prebuilt.config.ts).
if [ "${FERROBASE_E2E_PREBUILT:-}" = "1" ]; then
    WEB_DIR="$(mktemp -d)"
    WEB="$WEB_DIR/web"
    env -i HOME="$TEST_HOME" XDG_RUNTIME_DIR="$TEST_HOME/run" PATH="$EMPTY" "$ROOT/target/release/ferrobase" build --app "$ROOT/example" --out "$WEB" >/dev/null
    set -- --prebuilt "$WEB"
fi
# Not `exec`: when the server stops, its exit status goes to stderr, which Playwright prints. A server that the kernel
# kills at its start (a damaged binary) writes nothing itself, and "exited early" alone does not tell why.
status=0
# The invite link opens the example's invite page (e2e/invite.spec.ts). A mail template has the origin of the public
# URL (1c spec 15.2).
set -- --set "auth.urls.invite=http://127.0.0.1:$PORT/invite#token={token}" "$@"
# The settings of the package notes that its help reads (e2e/packages.spec.ts): the value of the help token
# `{{notes-host}}`, and the condition that hides the topic `Tips`.
env -i HOME="$TEST_HOME" XDG_RUNTIME_DIR="$TEST_HOME/run" PATH="$EMPTY" FERROBASE_PKG_NOTES_HOST=notes.e2e.test FERROBASE_PKG_NOTES_HIDE_TIPS=true "$ROOT/target/release/ferrobase" serve --app "$ROOT/example" --data "$DATA" --port "$PORT" --public-url "http://127.0.0.1:$PORT" "$@" || status=$?
echo "error: the server exited with status $status ($ROOT/target/release/ferrobase)" >&2
exit "$status"
