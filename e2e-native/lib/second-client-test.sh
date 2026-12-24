#!/bin/bash
# second-client-test.sh — the checks of second_client (lib/second-client.sh): the password reaches
# lib/second-client.mjs in its environment, never in its argument list (which every local user can read). No device,
# no server: a stand-in node records what it gets, and the real node runs against port 0 of the loopback address,
# where nothing listens, so the sign-in fails at once.
#
# The protocol number: a fake server (fake-server.mjs below, on a port of the loopback address that the OS gives, with
# HANG_GUARD seconds as its bound) records the `hello` frame of second-client.mjs, which must carry the
# PROTOCOL_VERSION of client/src/protocol.ts — of the real tree, and of a copy of the tree with another number. Copies
# with no such line, two lines or a bad value make second-client.mjs exit 2 and name the file on stderr.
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

echo "== the hello frame carries the PROTOCOL_VERSION of client/src/protocol.ts"
# fake-server.mjs <second-client.mjs> <out file>: answers the sign-in, records the first frame of the socket, answers
# it with an error frame (the client then ends with exit 1) and writes {"hello":<frame or null>,"exit":<n>} to the out
# file. The WebSocket handshake and frames by hand (RFC 6455): no package.
cat > "$WORK/fake-server.mjs" << 'EOF'
import { spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import { writeFileSync } from 'node:fs'
import { createServer } from 'node:http'

const [client, out] = process.argv.slice(2)
const guard = setTimeout(() => {
    console.error('fake-server.mjs: no end of the client in HANG_GUARD seconds')
    process.exit(3)
}, Number(process.env.HANG_GUARD) * 1000)
let hello = null

const server = createServer((req, res) => {
    req.resume()
    req.on('end', () => {
        const ok = req.method === 'POST' && req.url === '/api/auth/sign-in'
        res.writeHead(ok ? 200 : 404, { 'content-type': 'application/json' })
        res.end(JSON.stringify(ok ? { accessToken: 'token-1' } : {}))
    })
})
server.on('upgrade', (req, socket) => {
    const accept = createHash('sha1').update(`${req.headers['sec-websocket-key']}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest('base64')
    socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`)
    let buffer = Buffer.alloc(0)
    socket.on('data', (chunk) => {
        buffer = Buffer.concat([buffer, chunk])
        if (hello !== null || buffer.length < 2) return
        let length = buffer[1] & 0x7f
        let at = 2
        if (length === 126) {
            if (buffer.length < 4) return
            length = buffer.readUInt16BE(2)
            at = 4
        }
        if (buffer.length < at + 4 + length) return
        const mask = buffer.subarray(at, at + 4)
        const payload = Buffer.from(buffer.subarray(at + 4, at + 4 + length))
        for (let i = 0; i < payload.length; i += 1) payload[i] ^= mask[i % 4]
        hello = JSON.parse(payload.toString('utf8'))
        const answer = Buffer.from(JSON.stringify({ t: 'error', code: 'fake', message: 'the fake server' }))
        // The error frame, then a close frame (code 1000) and the end of the socket: the client does not wait for a
        // closing handshake.
        socket.end(Buffer.concat([Buffer.from([0x81, answer.length]), answer, Buffer.from([0x88, 0x02, 0x03, 0xe8])]))
    })
    socket.on('error', () => {})
})
server.listen(0, '127.0.0.1', () => {
    const { port } = server.address()
    const child = spawn(process.execPath, [client, `ws://127.0.0.1:${port}/ws`, 'U1', 'a@b.test', 'title x'], {
        env: { ...process.env, SECOND_CLIENT_PASSWORD: 'pw' },
        stdio: ['ignore', 'ignore', 'inherit'],
    })
    child.on('exit', (code) => {
        clearTimeout(guard)
        writeFileSync(out, JSON.stringify({ hello, exit: code }))
        server.closeAllConnections()
        server.close()
    })
})
EOF

# copy_tree <dir>: the two files of the tree that second-client.mjs uses, at their places.
copy_tree() {
    mkdir -p "$1/e2e-native/lib" "$1/client/src"
    cp "$HERE/second-client.mjs" "$1/e2e-native/lib/"
    cp "$HERE/../../client/src/protocol.ts" "$1/client/src/"
}

# hello_protocol <second-client.mjs>: prints the protocol of its hello frame, or a note when there is none.
hello_protocol() {
    rm -f "$WORK/fake.out"
    HANG_GUARD="${HANG_GUARD:-120}" "$REAL_NODE" "$WORK/fake-server.mjs" "$1" "$WORK/fake.out" || return
    "$REAL_NODE" -e 'const r = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")); console.log(r.hello === null ? "no hello" : r.hello.t === "hello" ? r.hello.protocol : "first frame " + r.hello.t)' "$WORK/fake.out"
}

if [ -n "$REAL_NODE" ]; then
    want=$(sed -n 's/^export const PROTOCOL_VERSION = \([1-9][0-9]*\)$/\1/p' "$HERE/../../client/src/protocol.ts")
    check "client/src/protocol.ts has one PROTOCOL_VERSION line (got: $want)" \
        "$([ "$(printf '%s\n' "$want" | grep -c .)" = 1 ] && echo 0)"
    got=$(hello_protocol "$HERE/second-client.mjs")
    check "hello.protocol is $want, the PROTOCOL_VERSION of client/src/protocol.ts (got: $got)" "$([ "$got" = "$want" ] && echo 0)"

    copy_tree "$WORK/other"
    sed 's/^export const PROTOCOL_VERSION = .*$/export const PROTOCOL_VERSION = 4242/' "$HERE/../../client/src/protocol.ts" \
        > "$WORK/other/client/src/protocol.ts"
    got=$(hello_protocol "$WORK/other/e2e-native/lib/second-client.mjs")
    check "with PROTOCOL_VERSION = 4242 in the copy, hello.protocol is 4242 (got: $got)" "$([ "$got" = 4242 ] && echo 0)"
fi

echo "== no good PROTOCOL_VERSION line: exit 2 and the file named on stderr"
# bad_protocol <name> <sed script for protocol.ts>
bad_protocol() {
    local tree="$WORK/bad-$1" status
    copy_tree "$tree"
    sed "$2" "$HERE/../../client/src/protocol.ts" > "$tree/client/src/protocol.ts"
    SECOND_CLIENT_PASSWORD=pw "$REAL_NODE" "$tree/e2e-native/lib/second-client.mjs" 'ws://127.0.0.1:0/ws' U1 a@b.test t \
        > "$tree/out" 2> "$tree/err"
    status=$?
    check "$1: exit 2 (got $status)" "$([ "$status" = 2 ] && echo 0)"
    check "$1: stderr names client/src/protocol.ts (got: $(tr '\n' ' ' < "$tree/err"))" \
        "$(grep -qF "/bad-$1/client/src/protocol.ts" "$tree/err" && echo 0)"
    check "$1: nothing on stdout" "$([ ! -s "$tree/out" ] && echo 0)"
}
if [ -n "$REAL_NODE" ]; then
    bad_protocol "no line" '/^export const PROTOCOL_VERSION = /d'
    bad_protocol "two lines" 's/^export const PROTOCOL_VERSION = .*$/&\
&/'
    bad_protocol "zero" 's/^export const PROTOCOL_VERSION = .*$/export const PROTOCOL_VERSION = 0/'
    bad_protocol "not an integer" 's/^export const PROTOCOL_VERSION = .*$/export const PROTOCOL_VERSION = 8.5/'
    bad_protocol "a name" 's/^export const PROTOCOL_VERSION = .*$/export const PROTOCOL_VERSION = OTHER/'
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
