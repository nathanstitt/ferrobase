import { createConnection, createServer, type Server, type Socket } from 'node:net'

/**
 * A TCP proxy on 127.0.0.1 between the browser and the server, which a test can cut. It is a test
 * tool: it forwards bytes and does not read them, so HTTP and WebSocket traffic both go through.
 */
export interface Proxy {
    /** The port that the proxy listens on. */
    port: number
    /** Destroys every open pair of sockets: the browser sees each connection close. */
    cut(): void
    /** New connections wait: the proxy accepts them, but connects them to the server only at `release`. */
    hold(): void
    /** The waiting connections, and the later ones, go through to the server. */
    release(): void
    /**
     * The bytes that the server sends on the open connections stay in the proxy: the browser gets nothing
     * more, and its frames still reach the server. A `cut` then drops them, so a test can cut after the
     * server sent an answer and before the browser got it. New connections are not frozen.
     */
    freezeReplies(): void
    /** Destroys every socket and stops listening. */
    close(): Promise<void>
}

/** Starts a proxy to the server on 127.0.0.1:`targetPort`, on a free port. */
export function startProxy(targetPort: number): Promise<Proxy> {
    const open = new Set<Socket>()
    const waiting: Socket[] = []
    // The server side of each open pair, with its browser side.
    const pairs = new Map<Socket, Socket>()
    let holding = false

    function track(socket: Socket) {
        open.add(socket)
        socket.on('close', () => open.delete(socket))
        // A reset from either side is the end of the pair, not a failure of the test tool.
        socket.on('error', () => socket.destroy())
    }

    function connect(client: Socket) {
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
            client.destroy()
        })
        client.pipe(upstream)
        upstream.pipe(client)
    }

    const server: Server = createServer((client) => {
        track(client)
        if (holding) {
            // A socket with no `data` listener does not read: the browser's bytes wait in the buffer.
            waiting.push(client)
        } else {
            connect(client)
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
                },
                hold() {
                    holding = true
                },
                release() {
                    holding = false
                    for (const client of waiting.splice(0)) {
                        connect(client)
                    }
                },
                freezeReplies() {
                    for (const [upstream, client] of pairs) {
                        // The proxy stops reading the server: its bytes wait in the socket, unread.
                        upstream.unpipe(client)
                        upstream.pause()
                    }
                },
                close() {
                    for (const socket of open) {
                        socket.destroy()
                    }
                    waiting.length = 0
                    return new Promise<void>((done, fail) => server.close((error) => (error ? fail(error) : done())))
                },
            })
        })
    })
}
