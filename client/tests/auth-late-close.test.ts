// A close of a socket of an OLD session must not end the CURRENT one (G163): a close event that comes after the app
// closed the connection, after an impersonation ended, or for a session that is not the current one. The tests run
// against the real server; a socket factory holds the close event of a chosen socket until the test releases it (the
// close frame itself goes through). Each wait is on an event.

import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'
import { type Auth, createAuth } from '../src/auth/index.ts'
import { authLinkOf } from '../src/auth/link.ts'
import { sessionOfToken } from '../src/auth/token-claims.ts'
import { type Connection, connect } from '../src/connection.ts'
import type { FerrobaseError } from '../src/index.ts'
import { type AuthServer, countingSockets, memoryStorage, PASSWORD, recordingFetch, startAuthServer } from './auth-server.ts'
import { FakeSocket, ready } from './fake-socket.ts'
import { untilEvent } from './helpers.ts'

let server: AuthServer
let rootId: string
let targetId: string
const connections: Connection[] = []
// The end of a session on the server is a report of the connection that it belongs to; the tests check the state.
const onProtocolError = (_error: FerrobaseError) => {}

beforeAll(async () => {
    server = await startAuthServer()
    rootId = await server.createUser('root')
    const set = await server.cli(['set-superuser', '--user', rootId, '--on'])
    if (!set.ok) throw new Error(`set-superuser: ${set.error.code}`)
    targetId = await server.createUser('tina')
    await server.createUser('alice')
})

afterAll(async () => {
    await server?.stop()
})

afterEach(() => {
    for (const connection of connections.splice(0)) connection.close()
})

/** A real socket whose close event the test can keep from the connection. */
interface HeldSocket {
    /** Keeps the close event from the connection until `release`. */
    hold(): void
    release(): void
    /** The close code, when the close event of the real socket came (after the connection got it, when not held). */
    closed: Promise<number>
}

function heldSockets() {
    const sockets: HeldSocket[] = []
    const factory = (url: string): WebSocket => {
        const socket = new WebSocket(url)
        const add = socket.addEventListener.bind(socket) as (type: string, listener: (event: Event) => void) => void
        const listeners: ((event: Event) => void)[] = []
        let holding = false
        let kept: Event | null = null
        const deliver = (event: Event) => {
            for (const listener of listeners) listener(event)
        }
        socket.addEventListener = ((type: string, listener: (event: Event) => void) => {
            if (type === 'close') listeners.push(listener)
            else add(type, listener)
        }) as WebSocket['addEventListener']
        const closed = new Promise<number>((resolve) => {
            add('close', (event) => {
                if (holding) kept = event
                else deliver(event)
                resolve((event as Event & { code: number }).code)
            })
        })
        sockets.push({
            closed,
            hold() {
                holding = true
            },
            release() {
                if (kept === null) throw new Error('no close event is held')
                holding = false
                deliver(kept)
            },
        })
        return socket
    }
    return { sockets, factory, last: () => sockets.at(-1) as HeldSocket }
}

/** Counts the `ready` frames of `connection`; call it right after `connect`. */
function readies(connection: Connection): (count: number) => Promise<void> {
    let seen = 0
    const listeners = new Set<() => void>()
    connection.onReady?.(() => {
        seen += 1
        for (const listener of [...listeners]) listener()
    })
    return (count) =>
        untilEvent(
            (listener) => {
                listeners.add(listener)
                return () => listeners.delete(listener)
            },
            () => seen >= count
        )
}

/** Resolves when `connection` holds a `ready` of the user `id`. */
function untilUser(connection: Connection, id: string): Promise<void> {
    return untilEvent(
        (listener) => {
            const stop = connection.onReady?.(listener)
            return () => stop?.()
        },
        () => connection.user?.id === id
    )
}

async function signedIn(name: string, options: Partial<Parameters<typeof createAuth>[0]> = {}): Promise<Auth> {
    const auth = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage(), ...options })
    await auth.signIn(`${name}@example.test`, PASSWORD)
    return auth
}

/** The new session is the client's, and the server takes its bearer. */
async function expectLive(auth: Auth): Promise<void> {
    expect(auth.state).toBe('signedIn')
    const response = await auth.fetch('/api/auth/sessions')
    expect(response.status).toBe(200)
}

describe('a late close of a socket of an old session', () => {
    for (const everywhere of [false, true]) {
        const name = everywhere ? 'signOutAll' : 'signOut'
        it(`${name}, then signIn: the close of the old socket leaves the new session`, async () => {
            const auth = await signedIn('alice')
            const held = heldSockets()
            // Added before `connect`, so it runs before the connection closes: the server's 4003 is then the code of the
            // close event of the socket, which is held.
            let code: number | undefined
            const stopListening = auth.onSignOut(async () => {
                code = await held.last().closed
            })
            const connection = connect({ url: server.wsUrl, auth, webSocketFactory: held.factory, onProtocolError })
            connections.push(connection)
            await readies(connection)(1)
            held.last().hold()
            const result = everywhere ? await auth.signOutAll() : await auth.signOut()
            expect((await result.server).serverEnded).toBe(true)
            stopListening()
            expect(code).toBe(4003)
            await auth.signIn('alice@example.test', PASSWORD)
            held.last().release()
            await expectLive(auth)
        })
    }

    // The session is the current one, so only the close by the app keeps it: the app asked for no more news of it.
    it('a close event that comes after close() signs nobody out, also with the current session', async () => {
        const auth = await signedIn('alice')
        const held = heldSockets()
        const connection = connect({ url: server.wsUrl, auth, webSocketFactory: held.factory, onProtocolError })
        connections.push(connection)
        await readies(connection)(1)
        const socket = held.last()
        socket.hold()
        await auth.endSession(auth.session?.id as string)
        expect(await socket.closed).toBe(4003)
        connection.close()
        socket.release()
        expect(auth.state).toBe('signedIn')
        expect(connection.status()).toBe('closed')
    })

    /** A superuser whose connection is the impersonation of the target, with the close of its socket held. */
    async function impersonating() {
        const auth = await signedIn('root')
        const held = heldSockets()
        const connection = connect({ url: server.wsUrl, auth, webSocketFactory: held.factory, onProtocolError })
        connections.push(connection)
        await untilUser(connection, rootId)
        await auth.impersonate(targetId)
        await untilUser(connection, targetId)
        const socket = held.last()
        socket.hold()
        const ended = await server.cli(['end-sessions', '--user', targetId])
        expect(ended.ok).toBe(true)
        expect(await socket.closed).toBe(4003)
        return { auth, connection, socket }
    }

    it('4003 of the impersonation socket after the drop and before the reconnect keeps the superuser signed in', async () => {
        const { auth, connection, socket } = await impersonating()
        // `stopImpersonation` drops the impersonation at once; its identity change is a later microtask.
        const stopped = auth.stopImpersonation().catch(() => {})
        socket.release()
        expect(auth.state).toBe('signedIn')
        await stopped
        await untilUser(connection, rootId)
        expect(connection.auth?.kind).toBe('user')
        await expectLive(auth)
    })

    it('4003 of the impersonation socket after the reconnect keeps the superuser signed in', async () => {
        const { auth, connection, socket } = await impersonating()
        await auth.stopImpersonation().catch(() => {})
        await untilUser(connection, rootId)
        socket.release()
        await expectLive(auth)
        expect(connection.status()).toBe('open')
    })

    // The real server gives 4002 only as the answer to a `hello`, so it cannot give one at the times that these tests
    // need: the sockets are fake, the auth object and its sessions are real.
    async function refusedThenImpersonating() {
        const recorded = recordingFetch()
        const auth = await signedIn('root', { fetch: recorded.fetch })
        const sockets: FakeSocket[] = []
        const waiters: (() => void)[] = []
        const factory = () => {
            const socket = new FakeSocket()
            sockets.push(socket)
            for (const resolve of waiters.splice(0)) resolve()
            return socket as unknown as WebSocket
        }
        const socketAt = async (index: number): Promise<FakeSocket> => {
            while (sockets.length <= index) await new Promise<void>((resolve) => waiters.push(resolve))
            return sockets[index] as FakeSocket
        }
        /** Opens the socket and gives its `hello`: the session of its token. */
        const hello = async (index: number) => {
            const socket = await socketAt(index)
            socket.fireOpen()
            const frame = await socket.sentFrame((each) => each.t === 'hello')
            return { socket, sid: sessionOfToken(frame.token as string) }
        }
        /** `hello`, then a `ready` of `user`. */
        const answer = async (index: number, user: string) => {
            const opened = await hello(index)
            opened.socket.receive({ ...ready(), user: { id: user, role: 'member' } })
            return opened
        }
        const connection = connect({ url: 'wss://late.test/sync', auth, webSocketFactory: factory, onProtocolError })
        connections.push(connection)
        const own = await answer(0, rootId)
        // The first 4002: the connection asks for a new token. Its refresh is held, so it has no socket when the
        // impersonation starts.
        const release = recorded.hold('/api/auth/refresh')
        own.socket.fireClose(4002)
        await auth.impersonate(targetId)
        // No `ready` on this socket: a `ready` would end the sequence of refusals.
        const acting = await hello(1)
        return { auth, connection, release, answer, acting }
    }

    it('a second 4002 in sequence of the impersonation socket, after the drop, keeps the superuser signed in', async () => {
        const { auth, connection, release, answer, acting } = await refusedThenImpersonating()
        const stopped = auth.stopImpersonation()
        acting.socket.fireClose(4002)
        expect(auth.state).toBe('signedIn')
        release()
        await stopped
        const back = await answer(2, rootId)
        expect(back.sid).toBe(auth.session?.id)
        expect(connection.status()).toBe('open')
        await expectLive(auth)
    })

    it('a 4002 of the live impersonation socket, after a refusal of the own socket, ends the impersonation only', async () => {
        const { auth, connection, release, answer, acting } = await refusedThenImpersonating()
        // The refusal of the token of another session is not "the one before" of this one.
        acting.socket.fireClose(4002)
        expect(auth.state).toBe('signedIn')
        release()
        const back = await answer(2, rootId)
        expect(back.sid).toBe(auth.session?.id)
        expect(auth.impersonating).toBeNull()
        expect(connection.status()).toBe('open')
        await expectLive(auth)
    })
})

describe('the end of an earlier session of the same user', () => {
    it('an open connection connects again with the new session', async () => {
        const auth = await signedIn('alice')
        const sockets = countingSockets()
        const connection = connect({ url: server.wsUrl, auth, webSocketFactory: sockets.factory, random: () => 0, onProtocolError })
        connections.push(connection)
        const untilReady = readies(connection)
        await untilReady(1)
        const earlier = auth.session?.id as string
        await auth.signIn('alice@example.test', PASSWORD)
        expect(auth.session?.id).not.toBe(earlier)
        await auth.endSession(earlier)
        await sockets.untilClose(4003)
        expect(auth.state).toBe('signedIn')
        await untilReady(2)
        expect(sockets.opens()).toBe(2)
        await expectLive(auth)
    })

    it('an end of the earlier session while the new one is stored keeps the new refresh token', async () => {
        const storage = memoryStorage()
        let onWrite: (() => void) | null = null
        const auth = await signedIn('alice', {
            storage: {
                get: storage.get,
                async set(key, value) {
                    if (value !== null) onWrite?.()
                    await storage.set(key, value)
                },
            },
        })
        const earlier = auth.session?.id as string
        let ended: Promise<void> | undefined
        onWrite = () => {
            onWrite = null
            // The earlier session is still the current one here: the new one is not stored yet.
            ended = authLinkOf(auth)?.sessionEnded(earlier)
        }
        await auth.signIn('alice@example.test', PASSWORD)
        await ended
        expect(storage.values.size).toBe(1)
        await expectLive(auth)
    })

    it('an end of the current session while its refresh stores the new token leaves it signed out, with no token', async () => {
        const storage = memoryStorage()
        let onWrite: (() => void) | null = null
        const auth = await signedIn('alice', {
            storage: {
                get: storage.get,
                async set(key, value) {
                    if (value !== null) onWrite?.()
                    await storage.set(key, value)
                },
            },
        })
        const current = auth.session?.id as string
        let ended: Promise<void> | undefined
        onWrite = () => {
            onWrite = null
            // The server answered the refresh, then ended the session: the close comes before the store has the token.
            ended = authLinkOf(auth)?.sessionEnded(current)
        }
        const given = await authLinkOf(auth)?.tokenFor('refused')
        await ended
        expect(auth.state).toBe('signedOut')
        expect(given).toBeNull()
        expect(await auth.accessToken()).toBeNull()
        expect(storage.values.size).toBe(0)
    })
})
