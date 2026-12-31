// What a revoke does to a connection with `auth` (plan Task 16, 1c spec section 9.3, ruling R-d, plan Correction 4):
// 4003 stops and signs out with no reconnect and keeps the queue, 4004 connects again with the new role, 4002 asks the
// token source one time more. The first tests run against the real server (`ferrobase auth end-sessions` and
// `set-role`); the queue tests use fake sockets, so that a write is in the store before the `ready` comes. Each wait is
// on an event.

import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'
import { type Auth, createAuth } from '../src/auth/index.ts'
import { type Connection, connect, sendStateOf } from '../src/connection.ts'
import { FerrobaseError, memoryQueue } from '../src/index.ts'
import { type AuthServer, countingSockets, memoryStorage, PASSWORD, startAuthServer } from './auth-server.ts'
import { FakeSocket, ready } from './fake-socket.ts'
import { untilEvent } from './helpers.ts'
import { handlers, insert, untilEntries, writeFrames } from './queue-kit.ts'

let server: AuthServer
let alice: string
let bob: string
const connections: Connection[] = []

beforeAll(async () => {
    // `editor` is the role that the set-role test gives.
    server = await startAuthServer({ set: ['auth.roles=editor,member'] })
    alice = await server.createUser('alice')
    bob = await server.createUser('bob')
})

afterAll(async () => {
    await server?.stop()
})

// The codes that the connections of a test reported. With no `onProtocolError`, a connection gives each one to
// `reportError`, which prints its stack from a test that passes; here each test takes its codes, and a code that no test
// took fails the test.
const reported: string[] = []
const onProtocolError = (error: FerrobaseError) => {
    reported.push(error.code)
}

/** The codes reported so far, which are then taken. */
function takeReported(): Set<string> {
    const codes = new Set(reported)
    reported.length = 0
    return codes
}

// One hook, in this order: a report that a close makes is checked here, for the test that made it, and does not go to
// the next test.
afterEach(() => {
    for (const connection of connections.splice(0)) connection.close()
    const left = [...reported]
    reported.length = 0
    expect(left, 'a connection reported a code that the test did not expect').toEqual([])
})

/** Counts the `ready` frames of `connection` from now on; call it right after `connect`. */
function readyCounter(connection: Connection): (count: number) => Promise<void> {
    let readies = 0
    const listeners = new Set<() => void>()
    connection.onReady?.(() => {
        readies += 1
        for (const listener of [...listeners]) listener()
    })
    return (count) =>
        untilEvent(
            (listener) => {
                listeners.add(listener)
                return () => listeners.delete(listener)
            },
            () => readies >= count
        )
}

function untilReadyCount(connection: Connection, count: number): Promise<void> {
    return readyCounters.get(connection)?.(count) ?? Promise.reject(new Error('no ready counter for this connection'))
}

const readyCounters = new WeakMap<Connection, (count: number) => Promise<void>>()

/** `connect`, with a counter of its `ready` frames for `untilReadyCount`. */
function connected(options: Parameters<typeof connect>[0]): Connection {
    const connection = connect({ onProtocolError, ...options })
    readyCounters.set(connection, readyCounter(connection))
    connections.push(connection)
    return connection
}

function untilState(auth: Auth, state: Auth['state']): Promise<void> {
    return untilEvent((listener) => auth.subscribe(listener), () => auth.state === state)
}

async function signedIn(name: string, storage = memoryStorage(), plainStorage = memoryStorage()): Promise<Auth> {
    const auth = createAuth({ url: server.url, storage, plainStorage })
    await auth.signIn(`${name}@example.test`, PASSWORD)
    return auth
}

describe('a revoke on the real server', () => {
    it('end-sessions: 4003, signedOut, no reconnect, no onSignOut, lastUserId kept', async () => {
        const storage = memoryStorage()
        const auth = await signedIn('alice', storage)
        let signOuts = 0
        auth.onSignOut(() => {
            signOuts += 1
        })
        const sockets = countingSockets()
        const connection = connected({ url: server.wsUrl, auth, webSocketFactory: sockets.factory })
        await untilReadyCount(connection, 1)
        expect(storage.values.size).toBe(1)
        const ended = await server.cli(['end-sessions', '--user', alice])
        expect(ended.ok).toBe(true)
        await sockets.untilClose(4003)
        await untilState(auth, 'signedOut')
        expect(storage.values.size).toBe(0)
        expect(sockets.opens()).toBe(1)
        expect(connection.status()).toBe('closed')
        // No reconnect waits: the connection holds no timer.
        expect(sendStateOf(connection).timers).toBe(0)
        expect(signOuts).toBe(0)
        expect(auth.lastUserId).toBe(alice)
        expect(takeReported()).toEqual(new Set(['session_ended']))
    })

    it('set-role: 4004, a new connection with the new role, and a new snapshot', async () => {
        const auth = await signedIn('bob')
        const sockets = countingSockets()
        const connection = connected({ url: server.wsUrl, auth, webSocketFactory: sockets.factory, random: () => 0 })
        let snapshots = 0
        const snapshotListeners = new Set<() => void>()
        connection.subscribe('notes/notes', { where: null }, {
            ...handlers,
            onSnapshot: () => {
                snapshots += 1
                for (const listener of [...snapshotListeners]) listener()
            },
        })
        const untilSnapshots = (count: number) =>
            untilEvent(
                (listener) => {
                    snapshotListeners.add(listener)
                    return () => snapshotListeners.delete(listener)
                },
                () => snapshots >= count
            )
        await untilReadyCount(connection, 1)
        expect(connection.user).toEqual({ id: bob, role: 'member' })
        // The `sub` goes out at the `ready`, and its snapshot comes later. When the role change closes the socket before
        // that snapshot, the sub of the new socket gives the only snapshot, and a wait for 2 never ends.
        await untilSnapshots(1)
        const changed = await server.cli(['set-role', '--user', bob, '--role', 'editor'])
        expect(changed.ok).toBe(true)
        await sockets.untilClose(4004)
        await untilReadyCount(connection, 2)
        expect(connection.user).toEqual({ id: bob, role: 'editor' })
        expect(sockets.opens()).toBe(2)
        expect(auth.state).toBe('signedIn')
        await untilSnapshots(2)
        expect(snapshots).toBe(2)
    })

    it('4002: one refused call of the token source and one reconnect', async () => {
        const token = await server.tokenFor(alice)
        const reasons: string[] = []
        const sockets = countingSockets()
        const connection = connected({
            url: server.wsUrl,
            webSocketFactory: sockets.factory,
            auth: async (reason) => {
                reasons.push(reason)
                return reason === 'connect' ? 'not-a-token' : token
            },
        })
        await untilReadyCount(connection, 1)
        expect(reasons).toEqual(['connect', 'refused'])
        expect(sockets.closes).toEqual([4002])
        expect(sockets.opens()).toBe(2)
        expect(connection.user?.id).toBe(alice)
    })

    it('a second 4002 in sequence stops the connection as signed out', async () => {
        const reasons: string[] = []
        const sockets = countingSockets()
        const reports: FerrobaseError[] = []
        const reportListeners = new Set<() => void>()
        const connection = connect({
            url: server.wsUrl,
            webSocketFactory: sockets.factory,
            onProtocolError: (error) => {
                reports.push(error)
                for (const listener of [...reportListeners]) listener()
            },
            auth: async (reason) => {
                reasons.push(reason)
                return 'not-a-token'
            },
        })
        connections.push(connection)
        await untilEvent(
            (listener) => {
                reportListeners.add(listener)
                return () => reportListeners.delete(listener)
            },
            () => reports.some((error) => error.code === 'signed_out')
        )
        expect(reasons).toEqual(['connect', 'refused'])
        expect(sockets.closes).toEqual([4002, 4002])
        expect(sockets.opens()).toBe(2)
        expect(connection.status()).toBe('closed')
        expect(sendStateOf(connection).timers).toBe(0)
    })
})

// G131: the tabs of one browser share one cookie jar.
describe('a sign-out everywhere after another tab signed in (real server)', () => {
    /** A browser: each request has the server's Origin, and the cookie goes and comes unless `credentials` is `omit`. */
    function browser() {
        let cookie: string | null = null
        const tabFetch = (async (input: string | URL | Request, init?: RequestInit) => {
            const headers = new Headers(init?.headers)
            headers.set('origin', server.url)
            const withCookie = init?.credentials !== 'omit'
            if (withCookie && cookie !== null) headers.set('cookie', cookie)
            const response = await fetch(input, { ...init, headers })
            const set = response.headers.getSetCookie().find((each) => each.startsWith('__Host-fb_refresh='))
            if (withCookie && set !== undefined) cookie = set.slice(0, set.indexOf(';'))
            return response
        }) as typeof fetch
        const plainStorage = memoryStorage()
        return { tab: () => createAuth({ url: server.url, storage: memoryStorage(), plainStorage, fetch: tabFetch }) }
    }

    it('a_sign_out_everywhere_of_a_signs_out_the_second_device_of_a_and_keeps_the_session_of_b', async () => {
        const carol = await server.createUser('carol')
        const dave = await server.createUser('dave')
        const shared = browser()
        const tabOfCarol = shared.tab()
        await tabOfCarol.signIn('carol@example.test', PASSWORD)
        const storage = memoryStorage()
        const device = await signedIn('carol', storage)
        const tabOfDave = shared.tab()
        await tabOfDave.signIn('dave@example.test', PASSWORD)

        const result = await tabOfCarol.signOutAll()
        expect(await result.server).toEqual({ serverEnded: true, error: null })

        const [refreshToken] = storage.values.values()
        const refused = await fetch(`${server.url}/api/auth/refresh`, {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ refreshToken }),
        })
        expect(refused.status).toBe(401)
        expect(device.user?.id).toBe(carol)
        // The cookie of the browser is still Dave's, and its session lives.
        const reload = shared.tab()
        await reload.start()
        expect([reload.state, reload.user?.id]).toEqual(['signedIn', dave])
        expect(await tabOfDave.listSessions()).not.toEqual([])
    })
})

describe('the queue and the user (plan Correction 4)', () => {
    const URL = 'wss://queue.test/sync'

    /** Fake sockets that tell the test when the connection makes one. */
    function socketsWithEvents() {
        const sockets: FakeSocket[] = []
        const waiters: { count: number; resolve: () => void }[] = []
        return {
            sockets,
            factory: () => {
                const socket = new FakeSocket()
                sockets.push(socket)
                for (const waiter of [...waiters]) {
                    if (sockets.length >= waiter.count) {
                        waiters.splice(waiters.indexOf(waiter), 1)
                        waiter.resolve()
                    }
                }
                return socket as unknown as WebSocket
            },
            untilSockets(count: number): Promise<FakeSocket> {
                const found = () => sockets[count - 1] as FakeSocket
                if (sockets.length >= count) return Promise.resolve(found())
                return new Promise((resolve) => waiters.push({ count, resolve: () => resolve(found()) }))
            },
        }
    }

    function readyOf(user: string): object {
        return { ...ready(), user: { id: user, role: 'member' } }
    }

    function queueOf(connection: Connection) {
        if (connection.queue === undefined) throw new Error('a connection with a queue has a queue')
        return connection.queue
    }

    it('a ready of another user stops the connection before a queued write goes out', async () => {
        const auth = await signedIn('alice')
        const storage = memoryQueue()
        const fake = socketsWithEvents()
        const connection = connect({ url: URL, auth, queue: storage, webSocketFactory: fake.factory, onProtocolError })
        connections.push(connection)
        const queue = connection.queue
        if (queue === undefined) throw new Error('a connection with a queue has a queue')
        connection.write(insert('n1', 'alice')).catch(() => {})
        await untilEntries(queue, 1)
        const socket = await fake.untilSockets(1)
        socket.fireOpen()
        await socket.sentFrame((frame) => frame.t === 'hello')
        socket.receive(readyOf(bob))
        expect(connection.status()).toBe('closed')
        expect(writeFrames(socket)).toEqual([])
        expect(takeReported()).toEqual(new Set(['other_user']))
        // The store kept the entry: the next connection of the user loads it.
        const again = connect({ url: URL, auth, queue: storage, webSocketFactory: fake.factory })
        connections.push(again)
        await untilEntries(queueOf(again), 1)
        // Positive control: a ready of the scope's user sends the write.
        const second = await fake.untilSockets(2)
        second.fireOpen()
        await second.sentFrame((frame) => frame.t === 'hello')
        second.receive(readyOf(alice))
        await second.sentFrame((frame) => frame.t === 'write')
    })

    it('connect right after createAuth waits for the read of lastUserId and loads the queue of that user', async () => {
        const plainStorage = memoryStorage()
        const storage = memoryQueue()
        const first = await signedIn('alice', memoryStorage(), plainStorage)
        const fake = socketsWithEvents()
        const connection = connect({ url: URL, auth: first, queue: storage, webSocketFactory: fake.factory })
        connections.push(connection)
        connection.write(insert('n1', 'alice')).catch(() => {})
        await untilEntries(queueOf(connection), 1)
        connection.close()
        // The offline cold start: the read of `lastUserId` has not ended when the app calls `connect`.
        const cold = createAuth({ url: server.url, storage: memoryStorage(), plainStorage })
        expect(cold.lastUserId).toBeNull()
        const next = connect({ url: URL, auth: cold, queue: storage, webSocketFactory: fake.factory })
        connections.push(next)
        await untilEntries(queueOf(next), 1)
        expect(cold.lastUserId).toBe(alice)
    })

    it('with a queue and no user after the read, the connection stops with signed_out and opens no socket', async () => {
        const auth = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage() })
        const fake = socketsWithEvents()
        const connection = connect({ url: URL, auth, queue: memoryQueue(), webSocketFactory: fake.factory, onProtocolError })
        connections.push(connection)
        await expect(connection.write(insert('n1', 'alice'))).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'signed_out')
        expect(connection.status()).toBe('closed')
        expect(fake.sockets).toHaveLength(0)
        expect(takeReported()).toEqual(new Set(['signed_out']))
    })

    it('with a queue and no user, connect after the read of lastUserId throws signed_out', async () => {
        const auth = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage() })
        // `start` waits for the read; the server has no session for this client (`signedOut`).
        await auth.start()
        expect(auth.state).toBe('signedOut')
        const made = (() => {
            try {
                return connect({ url: URL, auth, queue: memoryQueue(), webSocketFactory: socketsWithEvents().factory })
            } catch (error) {
                return error
            }
        })()
        expect(made).toBeInstanceOf(FerrobaseError)
        expect((made as FerrobaseError).code).toBe('signed_out')
    })

    it('a 4003 keeps the store: a new connect for the same lastUserId loads the same entries', async () => {
        const plainStorage = memoryStorage()
        const auth = await signedIn('alice', memoryStorage(), plainStorage)
        const storage = memoryQueue()
        const fake = socketsWithEvents()
        const connection = connect({ url: URL, auth, queue: storage, webSocketFactory: fake.factory, onProtocolError })
        connections.push(connection)
        const queue = connection.queue
        if (queue === undefined) throw new Error('a connection with a queue has a queue')
        connection.write(insert('n1', 'alice')).catch(() => {})
        connection.write(insert('n2', 'alice')).catch(() => {})
        await untilEntries(queue, 2)
        const socket = await fake.untilSockets(1)
        socket.fireOpen()
        await socket.sentFrame((frame) => frame.t === 'hello')
        socket.receive({ t: 'error', code: 'session_ended', message: 'the session ended' })
        socket.fireClose(4003)
        await untilState(auth, 'signedOut')
        expect(auth.lastUserId).toBe(alice)
        const after = createAuth({ url: server.url, storage: memoryStorage(), plainStorage })
        await untilEvent((listener) => after.subscribe(listener), () => after.lastUserId !== null)
        const next = connect({ url: URL, auth: after, queue: storage, webSocketFactory: fake.factory })
        connections.push(next)
        const nextQueue = next.queue
        if (nextQueue === undefined) throw new Error('a connection with a queue has a queue')
        await untilEntries(nextQueue, 2)
        expect(takeReported()).toEqual(new Set(['session_ended']))
    })

    it('a second 4002 in sequence gives signedOut and keeps the store', async () => {
        const storage = memoryStorage()
        const auth = await signedIn('alice', storage)
        const queueStorage = memoryQueue()
        const fake = socketsWithEvents()
        const connection = connect({ url: URL, auth, queue: queueStorage, webSocketFactory: fake.factory, onProtocolError })
        connections.push(connection)
        const queue = connection.queue
        if (queue === undefined) throw new Error('a connection with a queue has a queue')
        connection.write(insert('n1', 'alice')).catch(() => {})
        await untilEntries(queue, 1)
        for (const count of [1, 2]) {
            const socket = await fake.untilSockets(count)
            socket.fireOpen()
            await socket.sentFrame((frame) => frame.t === 'hello')
            socket.receive({ t: 'error', code: 'invalid_token', message: 'the token does not verify' })
            socket.fireClose(4002)
        }
        await untilState(auth, 'signedOut')
        expect(fake.sockets).toHaveLength(2)
        expect(storage.values.size).toBe(0)
        expect(auth.lastUserId).toBe(alice)
        expect(sendStateOf(connection).timers).toBe(0)
        // The store kept the entry: the next connection of the same user loads it.
        const next = connect({ url: URL, auth, queue: queueStorage, webSocketFactory: fake.factory })
        connections.push(next)
        await untilEntries(queueOf(next), 1)
        expect(takeReported()).toEqual(new Set(['signed_out']))
    })
})
