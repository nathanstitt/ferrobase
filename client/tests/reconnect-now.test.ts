// `connection.reconnectNow()` (G178): the end of the back-off wait, and with it the refresh wait of an `Auth`. The
// sockets and the clock are fakes; no server runs.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createAuth, RENEW_NOW_GAP_MS } from '../src/auth/index.ts'
import { type Connection, type ConnectOptions, connect, RECONNECT_NOW_GAP_MS } from '../src/index.ts'
import { type FakeSocket, fakeSockets, fakeToken, ready } from './fake-socket.ts'

const URL = 'ws://server.test/sync'

const connections: Connection[] = []

beforeEach(() => {
    vi.useFakeTimers()
})

afterEach(() => {
    for (const connection of connections.splice(0)) connection.close()
    vi.useRealTimers()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
})

const advance = (ms: number) => vi.advanceTimersByTimeAsync(ms)

/** A connection on fake sockets, with the middle of each back-off wait. `until(n)` resolves at its socket number `n`. */
function client(options: Partial<ConnectOptions> = {}) {
    const { sockets, factory } = fakeSockets()
    const waiters = new Set<() => void>()
    const until = (count: number) =>
        new Promise<void>((resolve) => {
            const check = () => {
                if (sockets.length < count) return
                waiters.delete(check)
                resolve()
            }
            waiters.add(check)
            check()
        })
    const connection = connect({
        url: URL,
        auth: () => fakeToken('alice'),
        reconnectDelaysMs: [10_000],
        random: () => 0.5,
        ...options,
        webSocketFactory: (url) => {
            const socket = factory(url)
            for (const waiter of [...waiters]) waiter()
            return socket
        },
    })
    connections.push(connection)
    const socket = (n: number): FakeSocket => {
        const found = sockets[n - 1]
        if (found === undefined) throw new Error(`there is no socket number ${n}`)
        return found
    }
    return { connection, sockets, socket, until }
}

function open(socket: FakeSocket): void {
    socket.fireOpen()
    socket.receive(ready())
}

describe('reconnectNow', () => {
    it('ends the back-off wait and connects at once', async () => {
        const { connection, sockets, socket, until } = client()
        open(socket(1))
        socket(1).fireClose(1006)
        await advance(RECONNECT_NOW_GAP_MS)
        expect(sockets).toHaveLength(1)
        connection.reconnectNow()
        expect(sockets).toHaveLength(2)
        await until(2)
        expect(connection.status()).toBe('connecting')
    })

    it('within the gap connects at the end of the gap', async () => {
        const { connection, sockets, socket } = client()
        socket(1).fireClose(1006)
        connection.reconnectNow()
        await advance(RECONNECT_NOW_GAP_MS - 1)
        expect(sockets).toHaveLength(1)
        await advance(1)
        expect(sockets).toHaveLength(2)
    })

    it('in a loop makes at most one attempt in each gap and keeps the attempt count', async () => {
        const { connection, sockets, socket } = client({ reconnectDelaysMs: [5_000, 10_000] })
        const loop = () => {
            for (let i = 0; i < 50; i += 1) connection.reconnectNow()
        }
        socket(1).fireClose(1006)
        loop()
        await advance(RECONNECT_NOW_GAP_MS)
        expect(sockets).toHaveLength(2)
        socket(2).fireClose(1006)
        // The wait of the second failed attempt: the count did not start again.
        await advance(7_999)
        expect(sockets).toHaveLength(2)
        await advance(2_001)
        expect(sockets).toHaveLength(3)
        socket(3).fireClose(1006)
        loop()
        await advance(RECONNECT_NOW_GAP_MS - 1)
        expect(sockets).toHaveLength(3)
        await advance(1)
        expect(sockets).toHaveLength(4)
    })

    it('does not make an earlier attempt of the back-off later', async () => {
        const { connection, sockets, socket } = client({ reconnectDelaysMs: [250] })
        socket(1).fireClose(1006)
        connection.reconnectNow()
        await advance(250)
        expect(sockets).toHaveLength(2)
    })

    it('does nothing while connecting, while open and after close()', async () => {
        const { connection, sockets, socket } = client()
        await advance(RECONNECT_NOW_GAP_MS)
        connection.reconnectNow()
        expect(sockets).toHaveLength(1)
        open(socket(1))
        connection.reconnectNow()
        expect(sockets).toHaveLength(1)
        socket(1).fireClose(1006)
        connection.close()
        connection.reconnectNow()
        await advance(60_000)
        expect(sockets).toHaveLength(1)
    })

    it.each(['http://server.test/sync', 'server.test/sync', '/sync', ''])('connect() throws at the call for the url %j, and makes no socket', (url) => {
        const factory = vi.fn(fakeSockets().factory)
        const call = () => connect({ url, auth: () => fakeToken('alice'), webSocketFactory: factory })
        expect(call).toThrow(TypeError)
        expect(call).toThrow('ws://')
        expect(factory).not.toHaveBeenCalled()
    })

    it.each(['SyntaxError', 'SecurityError'])('a %s of the default factory stops the connection for good, with no retry timer', async (name) => {
        let made = 0
        vi.stubGlobal(
            'WebSocket',
            class {
                constructor() {
                    made += 1
                    throw new DOMException('refused', name)
                }
            }
        )
        const reported: unknown[] = []
        const connection = connect({ url: 'WSS://server.test/sync', auth: () => fakeToken('alice'), onProtocolError: (error) => reported.push(error) })
        connections.push(connection)
        await advance(0)
        expect(reported).toEqual([expect.objectContaining({ code: 'invalid_url', message: expect.stringContaining('refused') })])
        expect([connection.status(), vi.getTimerCount()]).toEqual(['closed', 0])
        connection.reconnectNow()
        await advance(60_000)
        expect(made).toBe(1)
    })

    it.each([
        ['an Error', new Error('the socket factory failed')],
        ['a SyntaxError', new DOMException('the socket factory failed', 'SyntaxError')],
    ])('a custom socket factory that throws %s one time is a failed attempt: a reconnect is armed, and reconnectNow connects', async (_, failure) => {
        const { sockets, factory } = fakeSockets()
        let made = 0
        const reported: unknown[] = []
        const connection = connect({
            url: URL,
            auth: () => fakeToken('alice'),
            reconnectDelaysMs: [10_000],
            random: () => 0.5,
            onProtocolError: (error) => reported.push(error),
            webSocketFactory: (url) => {
                made += 1
                if (made === 2) throw failure
                return factory(url)
            },
        })
        connections.push(connection)
        const [first] = sockets
        if (first === undefined) throw new Error('the connection made no socket')
        open(first)
        first.fireClose(1006)
        await advance(RECONNECT_NOW_GAP_MS)
        expect(() => connection.reconnectNow()).not.toThrow()
        expect([made, sockets.length, connection.status()]).toEqual([2, 1, 'closed'])
        // The connection reports in a later turn, outside the call of the app.
        await advance(0)
        expect(reported).toEqual([expect.objectContaining({ code: 'offline' })])
        await advance(RECONNECT_NOW_GAP_MS)
        connection.reconnectNow()
        expect(sockets).toHaveLength(2)
        expect(connection.status()).toBe('connecting')
    })

    it('does nothing after 4005', async () => {
        const { connection, sockets, socket } = client({ onStale: () => {} })
        open(socket(1))
        socket(1).fireClose(4005)
        await advance(RECONNECT_NOW_GAP_MS)
        connection.reconnectNow()
        await advance(60_000)
        expect(sockets).toHaveLength(1)
        expect(connection.status()).toBe('stale')
    })
})

describe('the events of a page', () => {
    type Listener = () => void

    /** `add` and `remove` of one target; `listeners` holds what is on it now. */
    function target() {
        const listeners = new Map<string, Listener>()
        return {
            listeners,
            add: (type: string, listener: Listener) => {
                listeners.set(type, listener)
            },
            remove: (type: string, listener: Listener) => {
                if (listeners.get(type) === listener) listeners.delete(type)
            },
        }
    }

    function page() {
        const window = target()
        const document = target()
        const visibility = { visibilityState: 'visible' }
        vi.stubGlobal('addEventListener', window.add)
        vi.stubGlobal('removeEventListener', window.remove)
        vi.stubGlobal('document', Object.assign(visibility, { addEventListener: document.add, removeEventListener: document.remove }))
        const types = () => new Set([...window.listeners.keys(), ...document.listeners.keys()])
        const fire = (type: 'online' | 'visibilitychange') => (type === 'online' ? window : document).listeners.get(type)?.()
        return { types, fire, visibility }
    }

    it('online and a return to visible call reconnectNow, and close() removes the listeners', async () => {
        const events = page()
        const { connection, sockets, socket } = client()
        expect(events.types()).toEqual(new Set(['online', 'visibilitychange']))
        socket(1).fireClose(1006)
        await advance(RECONNECT_NOW_GAP_MS)
        events.fire('online')
        expect(sockets).toHaveLength(2)
        socket(2).fireClose(1006)
        await advance(RECONNECT_NOW_GAP_MS)
        events.visibility.visibilityState = 'hidden'
        events.fire('visibilitychange')
        expect(sockets).toHaveLength(2)
        events.visibility.visibilityState = 'visible'
        events.fire('visibilitychange')
        expect(sockets).toHaveLength(3)
        connection.close()
        expect(events.types()).toEqual(new Set())
    })

    it('the online listener of an Auth in its wait reports a throw of reconnectNow, and does not throw', async () => {
        const events = page()
        const fetcher: typeof fetch = async () => {
            throw new TypeError('fetch failed')
        }
        const storage = memoryStore()
        const auth = createAuth({ url: 'http://server.test', storage, plainStorage: storage, fetch: fetcher })
        // A failed cycle: the refresh wait starts.
        await expect(auth.accessToken()).rejects.toBeInstanceOf(TypeError)
        // A wrapper of a connection in plain JS, whose `reconnectNow` fails.
        const failure = new Error('the wrapper cannot connect')
        auth.attach({
            reconnectNow: () => {
                throw failure
            },
        } as unknown as Connection)
        const reported: unknown[] = []
        vi.stubGlobal('reportError', (error: unknown) => reported.push(error))
        expect(() => events.fire('online')).not.toThrow()
        await advance(0)
        expect(reported).toEqual([failure])
    })

    it.each([
        ['signOut()', async (connection: Connection) => connection.signOut()],
        ['a close 4005', async (_connection: Connection, socket: FakeSocket) => socket.fireClose(4005)],
    ])('%s removes the listeners', async (_name, stop) => {
        const events = page()
        const { connection, socket } = client({ onStale: () => {} })
        open(socket(1))
        expect(events.types()).toEqual(new Set(['online', 'visibilitychange']))
        await stop(connection, socket(1))
        expect(events.types()).toEqual(new Set())
    })
})

/** A key store in memory, for both stores of an `Auth`. */
function memoryStore() {
    const values = new Map<string, string>()
    return {
        get: async (key: string) => values.get(key) ?? null,
        set: async (key: string, value: string | null) => {
            if (value === null) values.delete(key)
            else values.set(key, value)
        },
    }
}

describe('with an Auth in its refresh wait', () => {
    /** An `Auth` whose first two R3 fail, a connection of it after that failed cycle, and the count of R3. */
    async function waiting() {
        // A refresh wait of 6 s: longer than the gap, so that only an ended wait sends at its end.
        vi.spyOn(Math, 'random').mockReturnValue(0.999_999)
        let requests = 0
        const fetcher: typeof fetch = async () => {
            requests += 1
            if (requests <= 2) throw new TypeError('fetch failed')
            const answer = { accessToken: fakeToken('alice'), expiresAt: Date.now() + 900_000, user: { id: 'alice' }, session: { id: 'session' } }
            return new Response(JSON.stringify(answer), { headers: { 'content-type': 'application/json' } })
        }
        const storage = memoryStore()
        const auth = createAuth({ url: 'http://server.test', storage, plainStorage: storage, fetch: fetcher })
        const made = client({ auth })
        await advance(RENEW_NOW_GAP_MS)
        expect(requests).toBe(2)
        expect(made.sockets).toHaveLength(0)
        return { ...made, auth, requests: () => requests }
    }

    async function helloToken(socket: FakeSocket): Promise<unknown> {
        socket.fireOpen()
        return (await socket.sentFrame((frame) => frame.t === 'hello')).token
    }

    it('reconnectNow sends R3 now, and the socket says hello with the new token', async () => {
        const { connection, socket, until, requests } = await waiting()
        connection.reconnectNow()
        await advance(0)
        expect(requests()).toBe(3)
        await until(1)
        expect(await helloToken(socket(1))).toBe(fakeToken('alice'))
    })

    it('renewNow does not throw when the attached connection cannot make its socket: the connection reports that, and the Auth renews', async () => {
        const answer = { accessToken: fakeToken('alice'), expiresAt: Date.now() + 900_000, user: { id: 'alice' }, session: { id: 'session' } }
        const fetcher: typeof fetch = async () => new Response(JSON.stringify(answer), { headers: { 'content-type': 'application/json' } })
        const storage = memoryStore()
        const auth = createAuth({ url: 'http://server.test', storage, plainStorage: storage, fetch: fetcher })
        const failure = new Error('the socket factory failed')
        const { sockets, factory } = fakeSockets()
        const connection = connect({
            url: URL,
            auth,
            reconnectDelaysMs: [10_000],
            random: () => 0.5,
            webSocketFactory: (url) => {
                if (sockets.length > 0) throw failure
                return factory(url)
            },
        })
        connections.push(connection)
        await advance(0)
        const [first] = sockets
        if (first === undefined) throw new Error('the connection made no socket')
        open(first)
        first.fireClose(1006)
        await advance(RECONNECT_NOW_GAP_MS)
        const reported: unknown[] = []
        vi.stubGlobal('reportError', (error: unknown) => reported.push(error))
        // The access token is live: the attempt makes its socket in the call.
        let call: Promise<string | null> | null = null
        expect(() => {
            call = auth.renewNow()
        }).not.toThrow()
        await expect(call).resolves.toBe(fakeToken('alice'))
        await advance(0)
        expect(reported).toEqual([expect.objectContaining({ code: 'offline', message: expect.stringContaining(failure.message) })])
    })

    it('renewNow sends no R3 when signed out or with a pending step', async () => {
        const sent: string[] = []
        const pending = { pending: { token: 'p', purpose: 'mfa_verify', expiresAt: Date.now() + 900_000 } }
        const fetcher: typeof fetch = async (input) => {
            const path = new globalThis.URL(typeof input === 'string' ? input : input instanceof globalThis.URL ? input.href : input.url).pathname
            sent.push(path)
            return new Response(path === '/api/auth/sign-in' ? JSON.stringify(pending) : '{}', { headers: { 'content-type': 'application/json' } })
        }
        const storage = memoryStore()
        const auth = createAuth({ url: 'http://server.test', storage, plainStorage: storage, fetch: fetcher })
        await auth.signIn('alice', 'pw')
        expect(auth.state).toBe('pending')
        await expect(auth.renewNow()).resolves.toBeNull()
        await (await auth.signOut()).server
        expect(auth.state).toBe('signedOut')
        await expect(auth.renewNow()).resolves.toBeNull()
        expect(sent.filter((path) => path === '/api/auth/refresh')).toEqual([])
    })

    it('renewNow of the Auth connects the attached connection now', async () => {
        const { auth, sockets, socket, requests } = await waiting()
        await expect(auth.renewNow()).resolves.toBe(fakeToken('alice'))
        await advance(0)
        expect(requests()).toBe(3)
        expect(sockets).toHaveLength(1)
        expect(await helloToken(socket(1))).toBe(fakeToken('alice'))
    })
})
