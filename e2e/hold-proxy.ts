import { createServer, type IncomingHttpHeaders, type IncomingMessage, request as httpRequest, type ServerResponse } from 'node:http'
import { createConnection, type Socket } from 'node:net'

/** One request that a `HoldProxy` holds. Each promise resolves at most one time. */
export interface HeldRequest {
    /**
     * The request is in the proxy. For `delayNext`: the server answered it, and the answer is in the proxy. It rejects
     * when `delayNext` got no answer of the server.
     */
    arrived: Promise<void>
    /** The browser closed the request before it got the answer. */
    aborted: Promise<void>
    /**
     * `holdNext`: the request goes to the server, and its answer to the browser. `delayNext`: the answer goes to the
     * browser. After an abort the write goes to a closed socket, and the browser gets nothing.
     */
    release(): void
    /** For `holdNext`: sends the request to the server after the browser closed it. Resolves to the status. */
    deliverAfterAbort(): Promise<number>
    /** Destroys the socket of the browser. */
    fail(): void
}

/**
 * An HTTP proxy on 127.0.0.1 between the browser and the server, which holds one request or one answer. Each request
 * goes to the server on its own socket. A WebSocket upgrade goes through with no change.
 *
 * The proxy buffers each whole answer of the server before it gives it to the browser, also an answer that no test
 * holds: an answer that the server streams with no end never reaches the browser.
 */
export interface HoldProxy {
    port: number
    url: string
    /** The next request of `method` and `path` waits in the proxy and does not reach the server. */
    holdNext(method: string, path: string): HeldRequest
    /**
     * The next request of `method` and `path` goes to the server at once. The whole answer (status, headers, body)
     * waits in the proxy.
     */
    delayNext(method: string, path: string): HeldRequest
    /** Resolves at the next arrival of a request of `method` and `path`: call it before the action that sends it. */
    seen(method: string, path: string): Promise<void>
    /** The methods of the requests for `path` that reached the proxy, in order, also those with no answer. */
    arrivals(path: string): string[]
    /** The statuses that the proxy gave to the browser for `path`, in order. */
    answers(path: string): number[]
    close(): Promise<void>
}

interface Answer {
    status: number
    headers: IncomingHttpHeaders
    body: Buffer
}

interface Hold {
    method: string
    path: string
    /** True for `delayNext`. */
    delayed: boolean
    released: Promise<void>
    arrive(): void
    /** `delayNext` got no answer of the server. */
    lose(cause: unknown): void
    abort(): void
    /** The arrival of the request: how to send it to the server, and how to close the socket of the browser. */
    take(send: () => Promise<Answer>, fail: () => void): void
}

function deferred(): { promise: Promise<void>; resolve: () => void; reject: (error: Error) => void } {
    let resolve: () => void = () => undefined
    let reject: (error: Error) => void = () => undefined
    const promise = new Promise<void>((done, fail) => {
        resolve = done
        reject = fail
    })
    return { promise, resolve, reject }
}

/** Starts a proxy to the server on 127.0.0.1:`targetPort`, on a free port. */
export function startHoldProxy(targetPort: number): Promise<HoldProxy> {
    const sockets = new Set<Socket>()
    const holds: Hold[] = []
    const waiters: { method: string; path: string; resolve: () => void }[] = []
    const given = new Map<string, number[]>()
    const reached = new Map<string, string[]>()

    function track(socket: Socket) {
        sockets.add(socket)
        socket.on('close', () => sockets.delete(socket))
        // A reset from either side is the end of the connection, not a failure of the test tool.
        socket.on('error', () => socket.destroy())
    }

    // Sends a request with its whole body to the server, on a socket of its own.
    function send(request: IncomingMessage, body: Buffer): Promise<Answer> {
        const { connection: _, ...headers } = request.headers
        return new Promise((resolve, reject) => {
            const upstream = httpRequest(
                { host: '127.0.0.1', port: targetPort, method: request.method, path: request.url, headers, agent: false },
                (response) => {
                    const chunks: Buffer[] = []
                    response.on('data', (chunk: Buffer) => chunks.push(chunk))
                    response.on('error', reject)
                    response.on('end', () => {
                        // The hop headers are of the socket to the server.
                        const { connection, 'keep-alive': keepAlive, 'transfer-encoding': encoding, ...kept } = response.headers
                        resolve({ status: response.statusCode ?? 0, headers: kept, body: Buffer.concat(chunks) })
                    })
                }
            )
            upstream.on('socket', track)
            upstream.on('error', reject)
            upstream.end(body)
        })
    }

    function give(response: ServerResponse, path: string, answer: Answer) {
        if (response.destroyed) return
        given.set(path, [...(given.get(path) ?? []), answer.status])
        response.writeHead(answer.status, answer.headers)
        response.end(answer.body)
    }

    async function serve(request: IncomingMessage, response: ServerResponse) {
        const method = request.method ?? ''
        const path = new URL(request.url ?? '/', 'http://proxy').pathname
        const at = holds.findIndex((hold) => hold.method === method && hold.path === path)
        const hold = at === -1 ? undefined : holds.splice(at, 1)[0]
        reached.set(path, [...(reached.get(path) ?? []), method])
        for (const waiter of [...waiters]) {
            if (waiter.method === method && waiter.path === path) {
                waiters.splice(waiters.indexOf(waiter), 1)
                waiter.resolve()
            }
        }
        // `fail` closes the socket too: that close is of the proxy, not of the browser.
        let failed = false
        response.on('close', () => {
            if (!response.writableEnded && !failed) hold?.abort()
        })
        const chunks: Buffer[] = []
        for await (const chunk of request) chunks.push(chunk as Buffer)
        const body = Buffer.concat(chunks)
        const forward = () => send(request, body)
        if (hold === undefined) {
            give(response, path, await forward())
            return
        }
        const answer = hold.delayed
            ? await forward().catch((cause: unknown) => {
                  hold.lose(cause)
                  throw cause
              })
            : undefined
        hold.take(forward, () => {
            failed = true
            request.socket.destroy()
        })
        hold.arrive()
        await hold.released
        give(response, path, answer ?? (await forward()))
    }

    function hold(method: string, path: string, delayed: boolean): HeldRequest {
        const arrived = deferred()
        const aborted = deferred()
        const released = deferred()
        // A test that does not wait for `arrived` gets no unhandled rejection; one that waits gets the error.
        arrived.promise.catch(() => undefined)
        let taken: { send: () => Promise<Answer>; fail: () => void } | undefined
        const inProxy = () => {
            if (taken === undefined) throw new Error(`no ${method} ${path} is in the proxy`)
            return taken
        }
        holds.push({
            method,
            path,
            delayed,
            released: released.promise,
            arrive: arrived.resolve,
            lose: (cause) => arrived.reject(new Error(`delayNext ${method} ${path}: the server gave no answer`, { cause })),
            abort: aborted.resolve,
            take(send, fail) {
                taken = { send, fail }
            },
        })
        return {
            arrived: arrived.promise,
            aborted: aborted.promise,
            release: released.resolve,
            async deliverAfterAbort() {
                if (delayed) throw new Error('deliverAfterAbort is for a request of holdNext')
                return (await inProxy().send()).status
            },
            fail: () => inProxy().fail(),
        }
    }

    const server = createServer((request, response) => {
        // A request or an answer that cannot go on: the browser sees its connection close.
        serve(request, response).catch(() => response.destroy())
    })
    server.on('connection', track)
    server.on('upgrade', (request: IncomingMessage, client: Socket, head: Buffer) => {
        const upstream = createConnection({ host: '127.0.0.1', port: targetPort })
        track(upstream)
        client.on('close', () => upstream.destroy())
        upstream.on('close', () => client.destroy())
        const lines = [`${request.method} ${request.url} HTTP/1.1`]
        for (let index = 0; index < request.rawHeaders.length; index += 2) {
            lines.push(`${request.rawHeaders[index]}: ${request.rawHeaders[index + 1]}`)
        }
        upstream.write(`${lines.join('\r\n')}\r\n\r\n`)
        upstream.write(head)
        client.pipe(upstream)
        upstream.pipe(client)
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
                url: `http://127.0.0.1:${address.port}`,
                holdNext: (method, path) => hold(method, path, false),
                delayNext: (method, path) => hold(method, path, true),
                seen: (method, path) => new Promise<void>((done) => waiters.push({ method, path, resolve: done })),
                arrivals: (path) => [...(reached.get(path) ?? [])],
                answers: (path) => [...(given.get(path) ?? [])],
                close() {
                    return new Promise<void>((done, fail) => {
                        server.close((error) => (error ? fail(error) : done()))
                        for (const socket of sockets) socket.destroy()
                    })
                },
            })
        })
    })
}
