import { createConnection, createServer, type Server, type Socket } from 'node:net'

/**
 * A TCP proxy on 127.0.0.1 between the browser and the server, which a test can cut. It is a test
 * tool: it forwards bytes and reads them only for `holdSockets` (the head of a new connection), so HTTP
 * and WebSocket traffic both go through.
 */
export interface Proxy {
    /** The port that the proxy listens on. */
    port: number
    /** Destroys every open pair of sockets: the browser sees each connection close. */
    cut(): void
    /** New connections wait: the proxy accepts them, but connects them to the server only at `release`. */
    hold(): void
    /**
     * New WebSocket connections wait until `release`; other new connections go through (a reload still loads the
     * page). The proxy reads the head of each new connection up to the empty line and looks for an
     * `Upgrade: websocket` header.
     */
    holdSockets(): void
    /**
     * The bytes that the browser sends on each open connection of the proxy wait until `release`; the bytes of the
     * server still go to the browser. So a `write` frame does not reach the server, and the changes of other users
     * still reach the page.
     */
    holdUplink(): void
    /** Ends every hold: the waiting connections, the later ones, and the held bytes of the browser go through to the server. */
    release(): void
    /**
     * The bytes that the server sends on the open connections stay in the proxy: the browser gets nothing
     * more, and its frames still reach the server. A `cut` then drops them, so a test can cut after the
     * server sent an answer and before the browser got it. New connections are not frozen.
     */
    freezeReplies(): void
    /**
     * Resolves when the browsers have sent `count` WebSocket pong frames through the proxy since it started (a browser
     * answers each ping of the server with a pong by itself; Playwright does not show control frames).
     */
    untilPongs(count: number): Promise<void>
    /** The count of the pong frames that the browsers have sent through the proxy so far. */
    pongs(): number
    /** Destroys every socket and stops listening. */
    close(): Promise<void>
}

/** The WebSocket opcode of a pong (RFC 6455, section 5.5.3). */
const PONG = 0xa

/**
 * Reads the bytes that a browser sends on a connection: the head of its request, then (on a WebSocket only) the head of
 * each frame (RFC 6455, section 5.2), whose opcode goes to `onFrame`. It skips the payloads.
 */
function frameReader(onFrame: (opcode: number) => void): (chunk: Buffer) => void {
    let buffer = Buffer.alloc(0)
    let state: 'head' | 'frames' | 'off' = 'head'
    let skip = 0
    return (chunk) => {
        if (state === 'off') return
        buffer = Buffer.concat([buffer, chunk])
        if (state === 'head') {
            const end = buffer.indexOf(HEAD_END)
            if (end === -1) return
            if (!isWebSocketHead(buffer.subarray(0, end))) {
                state = 'off'
                buffer = Buffer.alloc(0)
                return
            }
            state = 'frames'
            buffer = buffer.subarray(end + HEAD_END.length)
        }
        for (;;) {
            const skipped = Math.min(skip, buffer.length)
            buffer = buffer.subarray(skipped)
            skip -= skipped
            if (skip > 0 || buffer.length < 2) return
            const [first = 0, second = 0] = buffer
            let length = second & 0x7f
            let at = 2
            if (length === 126) {
                if (buffer.length < 4) return
                length = buffer.readUInt16BE(2)
                at = 4
            } else if (length === 127) {
                if (buffer.length < 10) return
                length = Number(buffer.readBigUInt64BE(2))
                at = 10
            }
            // A frame of the browser is masked: a key of 4 bytes.
            if ((second & 0x80) !== 0) at += 4
            if (buffer.length < at) return
            onFrame(first & 0x0f)
            buffer = buffer.subarray(at)
            skip = length
        }
    }
}

/** The end of the head of an HTTP request. */
const HEAD_END = Buffer.from('\r\n\r\n')

/** True when the head of a request asks for a WebSocket. */
function isWebSocketHead(head: Buffer): boolean {
    return /^upgrade:\s*websocket\s*$/im.test(head.toString('latin1'))
}

/** Starts a proxy to the server on 127.0.0.1:`targetPort`, on a free port. */
export function startProxy(targetPort: number): Promise<Proxy> {
    const open = new Set<Socket>()
    // The connections that wait for `release`, with the bytes that the proxy already read of each.
    const waiting: { client: Socket; head: Buffer }[] = []
    // The server side of each open pair, with its browser side.
    const pairs = new Map<Socket, Socket>()
    // The browser sides whose bytes wait (`holdUplink`), with their server sides.
    const heldUplinks = new Map<Socket, Socket>()
    let holding = false
    let holdingSockets = false
    let pongs = 0
    const pongWaiters: { count: number; resolve: () => void }[] = []

    function onFrame(opcode: number) {
        if (opcode !== PONG) {
            return
        }
        pongs += 1
        for (const waiter of [...pongWaiters]) {
            if (pongs >= waiter.count) {
                pongWaiters.splice(pongWaiters.indexOf(waiter), 1)
                waiter.resolve()
            }
        }
    }

    function track(socket: Socket) {
        open.add(socket)
        socket.on('close', () => open.delete(socket))
        // A reset from either side is the end of the pair, not a failure of the test tool.
        socket.on('error', () => socket.destroy())
    }

    function connect(client: Socket, head: Buffer) {
        if (client.destroyed) {
            return
        }
        const upstream = createConnection({ host: '127.0.0.1', port: targetPort })
        track(upstream)
        pairs.set(upstream, client)
        // When one side ends, the other side ends too.
        client.on('close', () => upstream.destroy())
        upstream.on('close', () => {
            pairs.delete(upstream)
            heldUplinks.delete(client)
            client.destroy()
        })
        const read = frameReader(onFrame)
        if (head.length > 0) {
            upstream.write(head)
            read(head)
        }
        client.on('data', read)
        client.pipe(upstream)
        upstream.pipe(client)
    }

    // Reads the head of a new connection, then connects it, or keeps it waiting when it is a WebSocket.
    function sortByHead(client: Socket) {
        const chunks: Buffer[] = []
        const onData = (chunk: Buffer) => {
            chunks.push(chunk)
            const head = Buffer.concat(chunks)
            if (head.indexOf(HEAD_END) === -1) {
                return
            }
            client.off('data', onData)
            client.pause()
            if (holdingSockets && isWebSocketHead(head)) {
                waiting.push({ client, head })
            } else {
                connect(client, head)
            }
        }
        client.on('data', onData)
    }

    const server: Server = createServer((client) => {
        track(client)
        if (holding) {
            // A socket with no `data` listener does not read: the browser's bytes wait in the buffer.
            waiting.push({ client, head: Buffer.alloc(0) })
        } else if (holdingSockets) {
            sortByHead(client)
        } else {
            connect(client, Buffer.alloc(0))
        }
    })

    return new Promise((resolve, reject) => {
        server.once('error', reject)
        server.listen(0, '127.0.0.1', () => {
            const address = server.address()
            if (address === null || typeof address === 'string') {
                reject(new Error('the proxy has no TCP address'))
                return
            }
            resolve({
                port: address.port,
                cut() {
                    for (const socket of open) {
                        socket.destroy()
                    }
                    waiting.length = 0
                    heldUplinks.clear()
                },
                hold() {
                    holding = true
                },
                holdSockets() {
                    holdingSockets = true
                },
                holdUplink() {
                    for (const [upstream, client] of pairs) {
                        // The proxy stops reading the browser: its bytes wait in the socket, unread.
                        client.unpipe(upstream)
                        client.pause()
                        heldUplinks.set(client, upstream)
                    }
                },
                release() {
                    holding = false
                    holdingSockets = false
                    for (const { client, head } of waiting.splice(0)) {
                        connect(client, head)
                    }
                    for (const [client, upstream] of heldUplinks) {
                        client.pipe(upstream)
                    }
                    heldUplinks.clear()
                },
                freezeReplies() {
                    for (const [upstream, client] of pairs) {
                        // The proxy stops reading the server: its bytes wait in the socket, unread.
                        upstream.unpipe(client)
                        upstream.pause()
                    }
                },
                pongs: () => pongs,
                untilPongs(count) {
                    if (pongs >= count) {
                        return Promise.resolve()
                    }
                    return new Promise<void>((resolve) => pongWaiters.push({ count, resolve }))
                },
                close() {
                    for (const socket of open) {
                        socket.destroy()
                    }
                    waiting.length = 0
                    heldUplinks.clear()
                    return new Promise<void>((done, fail) => server.close((error) => (error ? fail(error) : done())))
                },
            })
        })
    })
}
