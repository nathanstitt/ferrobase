#!/usr/bin/env bash
# The litmus suite (WebDAV) against the DAV package (DAV spec 23.3; plan dav-2 ruling 18).
#
# Usage: tools/dav-conformance/litmus.sh <ferrobase binary>
#
# The script seeds a copy of example/ in a private temporary directory, starts `serve` on port 0 and reads the port from
# the ready line, reads Ann's principal through PROPFIND, and runs litmus on her drive:
# `litmus -k http://127.0.0.1:<port>/dav/files/<id>/drive/ ann@example.test seed-password`. It prints the summary of each
# group, stops the server, and exits with 0 only when each of the five groups (basic, copymove, props, locks, http) ran
# with no failure and no warning.
#
# The environment variable LITMUS names the litmus program (default: `litmus` on the PATH). The example's node modules
# must be installed (`pnpm install` in example/): the build of the app reads them.
set -euo pipefail

if [ "$#" -ne 1 ]; then
    echo "usage: $0 <ferrobase binary>" >&2
    exit 2
fi

root=$(cd "$(dirname "$0")/../.." && pwd)
bin=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
litmus=${LITMUS:-litmus}
example="$root/example"
groups="basic copymove props locks http"
user=ann@example.test
password=seed-password
public_url=http://localhost

if [ ! -x "$bin" ]; then
    echo "error: $bin is not an executable file" >&2
    exit 2
fi
if ! command -v "$litmus" >/dev/null; then
    echo "error: no litmus program ($litmus); install it (apt-get install litmus) or set LITMUS" >&2
    exit 2
fi
if [ ! -d "$example/node_modules" ]; then
    echo "error: $example/node_modules is missing; run pnpm install in example/" >&2
    exit 2
fi

# mktemp -d makes each directory with mode 0700.
work=$(mktemp -d)
server_pid=
cleanup() {
    if [ -n "$server_pid" ]; then
        kill "$server_pid" 2>/dev/null || true
        wait "$server_pid" 2>/dev/null || true
    fi
    rm -rf "$work"
}
trap cleanup EXIT

app="$work/app"
data="$work/data"
run="$work/run"
mkdir -m 0700 "$app" "$data" "$run"

# The copy of the example: as the test harness makes it (crates/ferrobase/tests/common/mod.rs, example_copy), with no
# node_modules, dist or vite.config.ts, and a link to the example's node modules.
for entry in "$example"/* "$example"/.[!.]*; do
    [ -e "$entry" ] || continue
    case $(basename "$entry") in
        node_modules | dist | vite.config.ts) continue ;;
    esac
    cp -R "$entry" "$app/"
done
ln -s "$example/node_modules" "$app/node_modules"

if ! FERROBASE_HTTP_PUBLIC_URL=$public_url "$bin" seed --data "$data" --app "$app" --env test --json >"$work/seed.out" 2>"$work/seed.log"; then
    echo "error: the seed of the example copy failed:" >&2
    cat "$work/seed.log" >&2
    exit 1
fi

# The ready line is the first line of the standard output of `serve`. A FIFO gives it with no poll; the script keeps the
# FIFO open, so a later write of the server does not fail.
mkfifo -m 0600 "$work/stdout"
"$bin" serve --app "$app" --data "$data" --port 0 --public-url "$public_url" >"$work/stdout" 2>"$work/server.log" &
server_pid=$!
exec 3<"$work/stdout"
if ! IFS= read -r -t 300 ready <&3; then
    echo "error: no ready line from the server:" >&2
    cat "$work/server.log" >&2
    exit 1
fi
url=$(printf '%s' "$ready" | sed -n 's/.*"url":"\([^"]*\)".*/\1/p')
case $url in
    http://127.0.0.1:* | http://localhost:*) ;;
    *)
        echo "error: the ready line has no URL: $ready" >&2
        exit 1
        ;;
esac
port=${url##*:}
port=${port%%/*}
base="http://127.0.0.1:$port"

propfind='<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop><D:current-user-principal/></D:prop></D:propfind>'
principal=$(curl -sS -u "$user:$password" -X PROPFIND -H 'Depth: 0' -H 'Content-Type: application/xml' --data "$propfind" "$base/dav/")
id=$(printf '%s' "$principal" | sed -n 's|.*<D:current-user-principal><D:href>/dav/principals/\([^/<]*\)/</D:href>.*|\1|p')
if [ -z "$id" ]; then
    echo "error: no principal of $user in the PROPFIND answer: $principal" >&2
    exit 1
fi
target="$base/dav/files/$id/drive/"
echo "litmus on $target"

# litmus writes debug.log and child.log into its working directory.
status=0
(cd "$run" && TESTS=$groups "$litmus" -k "$target" "$user" "$password") >"$work/litmus.out" 2>&1 || status=$?
cat "$work/litmus.out"

echo
echo "summary:"
failed=0
for group in $groups; do
    line=$(grep -F "<- summary for \`$group'" "$work/litmus.out" || true)
    if [ -z "$line" ]; then
        echo "  $group: no summary"
        failed=1
        continue
    fi
    echo "  $line"
    case $line in
        *", 0 failed."*) ;;
        *) failed=1 ;;
    esac
done
if grep -E '^-> [0-9]+ warnings? (was|were) issued' "$work/litmus.out"; then
    echo "error: litmus issued a warning (each warning fails this check)" >&2
    failed=1
fi
if [ "$status" -ne 0 ] || [ "$failed" -ne 0 ]; then
    # neon writes each request header into debug.log, the Basic `Authorization` header too: no such line is printed.
    echo "error: litmus did not pass (exit $status); its debug.log (with no Authorization line) follows" >&2
    grep -iv 'authorization:' "$run/debug.log" | tail -n 200 >&2 || true
    exit 1
fi
echo "litmus passed: each group with no failure and no warning"
