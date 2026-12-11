// second-client.mjs <ws url> <user id> <title> — a second client of the dev server for the flow server of
// e2e-native/run-dev.sh: it connects, inserts one note into `notes/notes`, prints the server's answer (one JSON line)
// and ends. Exit 0: the server stored the note; 1: the server refused it or the socket ended first.
// A plain WebSocket and the wire frames of the protocol (client/src/protocol.ts): no import of the client, which is
// TypeScript for the bundlers.
import { randomBytes } from 'node:crypto'

const ALPHABET = '0123456789ABCDEFGHJKMNPQRSTVWXYZ'
const PROTOCOL = 6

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

const [url, userId, title] = process.argv.slice(2)
if (!url || !userId || !title) {
    console.error('usage: second-client.mjs <ws url> <user id> <title>')
    process.exit(2)
}

const socket = new WebSocket(url)
let finished = false
const done = (code, line) => {
    finished = true
    console.log(JSON.stringify(line))
    process.exitCode = code
    socket.close()
}
socket.addEventListener('open', () => socket.send(JSON.stringify({ t: 'hello', protocol: PROTOCOL, userId })))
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
