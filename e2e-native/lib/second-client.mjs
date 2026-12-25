// second-client.mjs <ws url> <user id> <email> <title>, with the password in the variable SECOND_CLIENT_PASSWORD (not in
// the argument list, which `ps` shows) — a second client of the dev server for the flow
// server of e2e-native/run-dev.sh: it signs in (`POST /api/auth/sign-in`, a native client sends no Origin), connects, inserts one note into `notes/notes`, prints the server's answer (one JSON line)
// and ends. Exit 0: the server stored the note; 1: the server refused it or the socket ended first; 2: usage, or no
// good protocol version (below).
// A plain WebSocket and the wire frames of the protocol (client/src/protocol.ts): no import of the client, which is
// TypeScript for the bundlers. The protocol number of `hello` is the client's: when it starts, the script reads the
// line `export const PROTOCOL_VERSION = <n>` of ../../client/src/protocol.ts (relative to this file), so it cannot
// fall behind the client and the server. It reads the text and does not import the file (the node of the runner may
// not strip types). No such line, more than one, or a value that is not a positive integer: exit 2, and stderr names
// the file.
import { randomBytes } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'

const ALPHABET = '0123456789ABCDEFGHJKMNPQRSTVWXYZ'
const PROTOCOL = readProtocol(fileURLToPath(new URL('../../client/src/protocol.ts', import.meta.url)))

// The value of the one `export const PROTOCOL_VERSION = <n>` line of <path>; exit 2 when there is no such value.
function readProtocol(path) {
    const fail = (why) => {
        console.error(`second-client.mjs: ${why}: ${path}`)
        process.exit(2)
    }
    let text = ''
    try {
        text = readFileSync(path, 'utf8')
    } catch (error) {
        fail(`cannot read the protocol version (${error.code ?? error.message})`)
    }
    const values = Array.from(text.matchAll(/^export const PROTOCOL_VERSION = (.*)$/gm), (match) => match[1])
    if (values.length !== 1) {
        fail(`expected one line "export const PROTOCOL_VERSION = <n>", found ${values.length}`)
    }
    const value = Number(values[0])
    if (!/^[1-9][0-9]*$/.test(values[0]) || !Number.isSafeInteger(value)) {
        fail(`PROTOCOL_VERSION is not a positive integer (${JSON.stringify(values[0])})`)
    }
    return value
}

// A ULID: 10 characters of the time, 16 of random.
function ulid() {
    let time = ''
    let now = Date.now()
    for (let i = 0; i < 10; i += 1) {
        time = ALPHABET[now % 32] + time
        now = Math.floor(now / 32)
    }
    const random = Array.from(randomBytes(16), (byte) => ALPHABET[byte % 32]).join('')
    return time + random
}

const [url, userId, email, title] = process.argv.slice(2)
const password = process.env.SECOND_CLIENT_PASSWORD
if (!url || !userId || !email || !password || !title) {
    console.error('usage: SECOND_CLIENT_PASSWORD=<password> second-client.mjs <ws url> <user id> <email> <title>')
    process.exit(2)
}

const signIn = await fetch(`${url.replace(/^ws/, 'http').replace(/\/ws$/, '')}/api/auth/sign-in`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ name: email, password }),
})
const signed = await signIn.json()
if (!signIn.ok || typeof signed.accessToken !== 'string') {
    console.log(JSON.stringify({ t: 'sign-in-failed', status: signIn.status, body: signed }))
    process.exit(1)
}

const socket = new WebSocket(url)
let finished = false
const done = (code, line) => {
    finished = true
    console.log(JSON.stringify(line))
    process.exitCode = code
    socket.close()
}
socket.addEventListener('open', () => socket.send(JSON.stringify({ t: 'hello', protocol: PROTOCOL, token: signed.accessToken })))
socket.addEventListener('message', (event) => {
    const frame = JSON.parse(String(event.data))
    if (frame.t === 'ready') {
        const row = { id: ulid(), title, private: false, owner: userId }
        socket.send(JSON.stringify({ t: 'write', id: 'w1', key: randomBytes(16).toString('hex'), ops: [{ op: 'insert', collection: 'notes/notes', row }] }))
    } else if (frame.t === 'writeResult' && frame.id === 'w1') {
        done(frame.ok === true ? 0 : 1, frame)
    } else if (frame.t === 'error') {
        done(1, frame)
    }
})
socket.addEventListener('close', () => {
    if (!finished) {
        console.log(JSON.stringify({ t: 'closed' }))
        process.exitCode = 1
    }
})
socket.addEventListener('error', () => {
    if (finished) return
    console.log(JSON.stringify({ t: 'socket-error' }))
    process.exitCode = 1
})
