#!/bin/bash
# second-client-test.sh — the checks of second_client (lib/second-client.sh): the password reaches
# lib/second-client.mjs in its environment, never in its argument list (which every local user can read). No device,
# no server: a stand-in node records what it gets, and the real node runs against port 0 of the loopback address,
# where nothing listens, so the sign-in fails at once.
#
# The protocol number: a fake server (fake-server.mjs below, on a port of the loopback address that the OS gives, with
# HANG_GUARD seconds as its bound) records the `hello` frame of second-client.mjs, which must carry the
# PROTOCOL_VERSION of client/src/protocol.ts — of the real tree, and of a copy of the tree with another number. Copies
# with no such line, two lines or a bad value make second-client.mjs exit 2 and name the file on stderr. The fake server
# itself: a stand-in client (standin.mjs below) that never ends, or that sends a frame the fake server does not read,
# makes it exit 3 or 4, and no stand-in process is left after it.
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
# it with an error frame (the client then ends with exit 1) and writes {"hello":<frame or null>,"exit":<n>,"stdout":
# <the client's output>} to the out file. The WebSocket handshake and frames by hand (RFC 6455): no package. Exit 3: no
# end of the client in HANG_GUARD seconds; 4: a first frame that it does not read (not final, not text, not masked, or
# a 64-bit length); 5: an uncaught error. On each of them, and on SIGINT and SIGTERM, it kills the client first.
cat > "$WORK/fake-server.mjs" << 'EOF'
import { spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import { writeFileSync } from 'node:fs'
import { createServer } from 'node:http'

const [client, out] = process.argv.slice(2)
let child = null
let stopping = false
// stop <exit> <message>: on each failure path. Kills the client (SIGKILL) and exits after its end, so no client
// process is left (not even a zombie that `kill -0` still finds).
const stop = (code, message) => {
    console.error(`fake-server.mjs: ${message}`)
    if (stopping) return
    stopping = true
    if (child === null || child.exitCode !== null || child.signalCode !== null) process.exit(code)
    child.once('exit', () => process.exit(code))
    child.kill('SIGKILL')
}
const guard = setTimeout(() => stop(3, 'no end of the client in HANG_GUARD seconds'), Number(process.env.HANG_GUARD) * 1000)
process.on('SIGINT', () => stop(130, 'SIGINT'))
process.on('SIGTERM', () => stop(143, 'SIGTERM'))
process.on('uncaughtException', (error) => stop(5, `uncaught: ${error.stack ?? error}`))
process.on('unhandledRejection', (error) => stop(5, `unhandled rejection: ${error?.stack ?? error}`))

// A server frame (not masked) of one text or close payload; up to 65535 bytes.
const frame = (opcode, payload) => {
    if (payload.length < 126) return Buffer.concat([Buffer.from([0x80 | opcode, payload.length]), payload])
    if (payload.length > 0xffff) throw new Error(`an answer of ${payload.length} bytes is too long for this fake server`)
    const head = Buffer.from([0x80 | opcode, 126, 0, 0])
    head.writeUInt16BE(payload.length, 2)
    return Buffer.concat([head, payload])
}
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
        if (hello !== null || stopping || buffer.length < 2) return
        if ((buffer[0] & 0x80) === 0) return stop(4, 'the first frame is not a final frame (FIN is 0)')
        if ((buffer[0] & 0x0f) !== 0x1) return stop(4, `the first frame is not a text frame (opcode ${buffer[0] & 0x0f})`)
        if ((buffer[1] & 0x80) === 0) return stop(4, 'the first frame is not masked')
        let length = buffer[1] & 0x7f
        if (length === 127) return stop(4, 'the first frame has a 64-bit length, which this fake server does not read')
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
        // FAKE_ANSWER_PAD=<n>: a message of n bytes, for the 16-bit length of a long frame.
        const message = process.env.FAKE_ANSWER_PAD ? 'x'.repeat(Number(process.env.FAKE_ANSWER_PAD)) : 'the fake server'
        const answer = Buffer.from(JSON.stringify({ t: 'error', code: 'fake', message }))
        // The error frame, then a close frame (code 1000) and the end of the socket: the client does not wait for a
        // closing handshake.
        socket.end(Buffer.concat([frame(0x1, answer), frame(0x8, Buffer.from([0x03, 0xe8]))]))
    })
    socket.on('error', () => {})
})
server.listen(0, '127.0.0.1', () => {
    if (stopping) return
    const { port } = server.address()
    child = spawn(process.execPath, [client, `ws://127.0.0.1:${port}/ws`, 'U1', 'a@b.test', 'title x'], {
        env: { ...process.env, SECOND_CLIENT_PASSWORD: 'pw' },
        stdio: ['ignore', 'pipe', 'inherit'],
    })
    // FAKE_CHILD_PID=<file>: the client's pid, known at once after the spawn (it does not wait for the client's start).
    if (process.env.FAKE_CHILD_PID) writeFileSync(process.env.FAKE_CHILD_PID, String(child.pid))
    let stdout = ''
    child.stdout.on('data', (chunk) => {
        stdout += chunk
    })
    // 'close', not 'exit': the client's stdout is read to its end.
    child.on('close', (code) => {
        if (stopping) return
        clearTimeout(guard)
        writeFileSync(out, JSON.stringify({ hello, exit: code, stdout }))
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

# client_end: prints "<exit> <t of the client's output line> <length of its message>" of the last run of fake-server.mjs.
client_end() {
    "$REAL_NODE" -e 'const r = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")); let line = {}; try { line = JSON.parse(String(r.stdout).trim()) } catch {} console.log(r.exit, line.t, String(line.message ?? "").length)' \
        "$WORK/fake.out" 2> /dev/null
}

# standin.mjs <ws url> ...: a client that by $STANDIN_MODE: `slow` blocks in its start-up (the fifo $STANDIN_FIFO, which
# no one opens to write); `hang` never connects and never ends; each other mode opens the socket and sends one raw frame
# (mask 0), then keeps the socket open.
cat > "$WORK/standin.mjs" << 'EOF'
import { randomBytes } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { request } from 'node:http'

const mode = process.env.STANDIN_MODE
// `slow`: a stand-in that never gets past its start-up; the open of a fifo with no writer blocks it.
if (mode === 'slow') readFileSync(process.env.STANDIN_FIFO)
const frames = {
    binary: [0x82, 0x82, 0, 0, 0, 0, 0x7b, 0x7d],
    nofin: [0x01, 0x82, 0, 0, 0, 0, 0x7b, 0x7d],
    unmasked: [0x81, 0x02, 0x7b, 0x7d],
    len127: [0x81, 0xff, 0, 0, 0, 0, 0, 1, 0, 0],
}
if (mode === 'hang') {
    setInterval(() => {}, 1 << 30)
} else {
    const url = new URL(process.argv[2])
    const req = request({
        host: url.hostname,
        port: url.port,
        path: url.pathname,
        headers: { Connection: 'Upgrade', Upgrade: 'websocket', 'Sec-WebSocket-Version': '13', 'Sec-WebSocket-Key': randomBytes(16).toString('base64') },
    })
    req.on('upgrade', (res, socket) => {
        socket.on('error', () => {})
        socket.write(Buffer.from(frames[mode]))
    })
    req.end()
}
EOF

# run_standin <name> <mode> <guard> <expected exit> <expected stderr text>: runs fake-server.mjs with standin.mjs as the
# client and HANG_GUARD=<guard>; then no stand-in process may be left (its pid from fake-server, `kill -0`). Only the
# modes that test the guard give a short one; the others end by themselves.
run_standin() {
    local dir="$WORK/standin-$2" status pid
    mkdir -p "$dir"
    STANDIN_FIFO="$WORK/never.fifo" STANDIN_MODE="$2" FAKE_CHILD_PID="$dir/pid" HANG_GUARD="$3" "$REAL_NODE" \
        "$WORK/fake-server.mjs" "$WORK/standin.mjs" "$dir/out" 2> "$dir/err"
    status=$?
    pid=$(cat "$dir/pid" 2> /dev/null)
    check "$1: fake-server exits $4 (got $status)" "$([ "$status" = "$4" ] && echo 0)"
    check "$1: stderr says \"$5\" (got: $(tr '\n' ' ' < "$dir/err" | cut -c1-200))" "$(grep -qF "$5" "$dir/err" && echo 0)"
    check "$1: fake-server recorded the client's pid (got: $pid)" "$([ -n "$pid" ] && echo 0)"
    if [ -n "$pid" ] && kill -0 "$pid" 2> /dev/null; then
        check "$1: no stand-in process is left (pid $pid still runs)" 1
        # Only a process that is the stand-in: the OS can give a free pid to another process.
        if ps -o command= -p "$pid" | grep -qF "$WORK/standin.mjs"; then
            kill -9 "$pid" 2> /dev/null
        fi
    else
        check "$1: no stand-in process is left" 0
    fi
}

if [ -n "$REAL_NODE" ]; then
    want=$(sed -n 's/^export const PROTOCOL_VERSION = \([1-9][0-9]*\)$/\1/p' "$HERE/../../client/src/protocol.ts")
    check "client/src/protocol.ts has one PROTOCOL_VERSION line (got: $want)" \
        "$([ "$(printf '%s\n' "$want" | grep -c .)" = 1 ] && echo 0)"
    got=$(hello_protocol "$HERE/second-client.mjs")
    check "hello.protocol is $want, the PROTOCOL_VERSION of client/src/protocol.ts (got: $got)" "$([ "$got" = "$want" ] && echo 0)"
    end=$(client_end)
    check "after the error frame the client prints it and exits 1 (got: $end)" "$([ "$end" = "1 error 15" ] && echo 0)"

    # An answer of 300 bytes: the frame needs the 16-bit length of RFC 6455.
    got=$(FAKE_ANSWER_PAD=300 hello_protocol "$HERE/second-client.mjs")
    end=$(client_end)
    check "an error frame of 126+ bytes reaches the client whole (got: $got, $end)" \
        "$([ "$got" = "$want" ] && [ "$end" = "1 error 300" ] && echo 0)"

    copy_tree "$WORK/other"
    sed 's/^export const PROTOCOL_VERSION = .*$/export const PROTOCOL_VERSION = 4242/' "$HERE/../../client/src/protocol.ts" \
        > "$WORK/other/client/src/protocol.ts"
    got=$(hello_protocol "$WORK/other/e2e-native/lib/second-client.mjs")
    check "with PROTOCOL_VERSION = 4242 in the copy, hello.protocol is 4242 (got: $got)" "$([ "$got" = 4242 ] && echo 0)"
fi

echo "== fake-server.mjs stops its client on each exit, and fails loudly on a frame it does not read"
if [ -n "$REAL_NODE" ]; then
    mkfifo -m 0600 "$WORK/never.fifo"
    run_standin "a client that never ends" hang 2 3 "no end of the client in HANG_GUARD seconds"
    run_standin "a client that never ends its start-up" slow 2 3 "no end of the client in HANG_GUARD seconds"
    run_standin "a binary frame" binary "${HANG_GUARD:-120}" 4 "not a text frame"
    run_standin "a frame with no FIN" nofin "${HANG_GUARD:-120}" 4 "not a final frame"
    run_standin "an unmasked frame" unmasked "${HANG_GUARD:-120}" 4 "not masked"
    run_standin "a 64-bit length" len127 "${HANG_GUARD:-120}" 4 "64-bit length"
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
