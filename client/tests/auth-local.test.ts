// `@ferrobase/client/auth` with a fake `fetch` and fake sockets (the review of Task 16): the order of a sign-out and a
// refresh in flight, a change of the user under an open connection, the origin of `auth.fetch`, the close of each
// connection at a sign-out, and the local sign-out mark. Each wait is on an event.

import { afterEach, describe, expect, it, vi } from 'vitest'
import { ACCESS_TOKEN_MARGIN_MS, type Auth, createAuth } from '../src/auth/index.ts'
import { authLinkOf } from '../src/auth/link.ts'
import { deletedTagsKeyOf, inKeyOrder, keyOrdered, keysOf } from '../src/auth/storage.ts'
import { type Connection, connect } from '../src/connection.ts'
import { FerrobaseError, memoryQueue } from '../src/index.ts'
import { INFLIGHT_WRITES_KEY } from '../src/generation.ts'
import { webSessionKeys } from '../src/testing.ts'
import { memoryStorage } from './auth-server.ts'
import { FakeSocket, fakeToken, READY_TIME, ready, tagOf } from './fake-socket.ts'
import { insert, untilEntries, writeFrames } from './queue-kit.ts'

const URL = 'https://srv.test'
const WS_URL = 'wss://srv.test/ws'
const HOUR = 3_600_000

/** A fake access token: a JWT shape whose payload names the user and the session. */
function jwt(user: string, session: string): string {
    const part = (value: object) => Buffer.from(JSON.stringify(value)).toString('base64url')
    return `${part({ alg: 'EdDSA' })}.${part({ sub: user, sid: session })}.c2ln`
}

/** A session answer of the server for `user`, in the session `session`. */
function answer(user: string, session: string, expiresAt = Date.now() + HOUR) {
    return {
        accessToken: jwt(user, session),
        expiresAt,
        refreshToken: `fb_rt_${session}`,
        user: { id: user, name: user, email: `${user}@example.test`, username: null, role: 'member', superuser: false, emailVerified: false },
        userTag: tagOf(user),
        session: { id: session, kind: 'user', mfa: false, provedAt: 0, package: null, reason: null },
    }
}

const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

/** A promise and its resolve function. */
function deferred<T>() {
    let resolve: (value: T) => void = () => {}
    const promise = new Promise<T>((done) => {
        resolve = done
    })
    return { promise, resolve }
}

type Route = (path: string, init: RequestInit | undefined) => Response | Promise<Response>

/** A `fetch` that answers each path with `routes` and records each request: the path and its bearer. */
function fakeFetch(routes: Record<string, Route>) {
    const seen: { url: string; bearer: string | null }[] = []
    const fetcher = (async (input: string | URL | Request, init?: RequestInit) => {
        const url = typeof input === 'string' ? input : input instanceof globalThis.URL ? input.href : input.url
        seen.push({ url, bearer: new Headers(init?.headers).get('authorization') })
        const path = new globalThis.URL(url).pathname
        const route = routes[path]
        if (route === undefined) return json({})
        return route(path, init)
    }) as typeof fetch
    return { fetcher, seen, count: (path: string) => seen.filter((request) => new globalThis.URL(request.url).pathname === path).length }
}

/** Fake sockets with a wait for the next one (the token of an `Auth` comes after an await). */
function sockets() {
    const made: FakeSocket[] = []
    const waiters: { count: number; resolve: (socket: FakeSocket) => void }[] = []
    return {
        made,
        factory: () => {
            const socket = new FakeSocket()
            made.push(socket)
            for (const waiter of [...waiters]) {
                if (made.length >= waiter.count) {
                    waiters.splice(waiters.indexOf(waiter), 1)
                    waiter.resolve(socket)
                }
            }
            return socket as unknown as WebSocket
        },
        until(count: number): Promise<FakeSocket> {
            const found = made[count - 1]
            if (found !== undefined) return Promise.resolve(found)
            return new Promise((resolve) => waiters.push({ count, resolve }))
        },
    }
}

/** Opens `socket` and gives the `ready` of `user`. */
async function readyAs(socket: FakeSocket, user: string): Promise<void> {
    socket.fireOpen()
    await socket.sentFrame((frame) => frame.t === 'hello')
    socket.receive({ ...ready(), user: { id: user, role: 'member' }, userTag: tagOf(user) })
}

const connections: Connection[] = []
afterEach(() => {
    for (const connection of connections.splice(0)) connection.close()
})

// The codes that the connections of `opened` reported (the stop of a connection of the user before is `other_user`).
const reported: string[] = []
afterEach(() => {
    reported.length = 0
})

function opened(auth: Auth, extra: { queue?: ReturnType<typeof memoryQueue>; onStale?: () => void } = {}) {
    const fake = sockets()
    const connection = connect({ url: WS_URL, auth, webSocketFactory: fake.factory, onProtocolError: (error) => reported.push(error.code), ...extra })
    connections.push(connection)
    return { connection, fake }
}

describe('a sign-out and a refresh in flight', () => {
    it('a refresh that answers after the sign-out does not sign the user in again', async () => {
        const held = deferred<Response>()
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(answer('A', 's1', Date.now() + 1000)),
            '/api/auth/refresh': () => held.promise,
            '/api/auth/sign-out': () => {
                throw new TypeError('network down')
            },
        })
        const storage = memoryStorage()
        const plainStorage = memoryStorage()
        const auth = createAuth({ url: URL, storage, plainStorage, fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        // The token is near its end: this starts a refresh.
        const token = auth.accessToken()
        // The sign-out waits for the refresh lock (Node has `navigator.locks`), which the refresh holds until it answers.
        const signingOut = auth.signOut()
        held.resolve(json(answer('A', 's1')))
        await (await signingOut).storage
        expect(await token).toBeNull()
        expect(auth.state).toBe('signedOut')
        expect(auth.user).toBeNull()
        expect(auth.lastUserId).toBeNull()
        expect([...storage.values.values()]).toEqual([])
        expect([...plainStorage.values.keys()].filter((key) => key.startsWith('ferrobase.user.'))).toEqual([])
    })
})

describe('a change of the user under an open connection', () => {
    it('a sign-in of another user stops each connection of the Auth before a write goes out', async () => {
        let next = answer('A', 'sA')
        const fake = fakeFetch({ '/api/auth/sign-in': () => json(next) })
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        const plain = opened(auth)
        const queued = opened(auth, { queue: memoryQueue() })
        await readyAs(await plain.fake.until(1), 'A')
        const socket = await queued.fake.until(1)
        await readyAs(socket, 'A')
        expect(plain.connection.status()).toBe('open')
        next = answer('B', 'sB')
        await auth.signIn('b', 'pw')
        expect(plain.connection.status()).toBe('closed')
        expect(queued.connection.status()).toBe('closed')
        queued.connection.write(insert('n1', 'B')).catch(() => {})
        expect(writeFrames(socket)).toEqual([])
        expect(new Set(reported)).toEqual(new Set(['other_user']))
    })

    it('a sign-in of the same user keeps the connection open (positive control)', async () => {
        const fake = fakeFetch({ '/api/auth/sign-in': () => json(answer('A', 'sA')) })
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        const { connection, fake: made } = opened(auth)
        await readyAs(await made.until(1), 'A')
        await auth.signIn('a', 'pw')
        expect(connection.status()).toBe('open')
    })

    it('a token frame answer of another session is not taken: a refresh gives the token', async () => {
        let next = answer('A', 's1')
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(next),
            '/api/auth/refresh': () => json(answer('A', 's2')),
        })
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        const { fake: made } = opened(auth)
        const socket = await made.until(1)
        await readyAs(socket, 'A')
        // A new session of the same user, whose token is near its end; the socket still has the session s1.
        next = answer('A', 's2', Date.now() + 1000)
        await auth.signIn('a', 'pw')
        const call = auth.fetch('/api/x')
        const frame = await socket.sentFrame((sent) => sent.t === 'token')
        socket.receive({ t: 'token', id: frame.id, token: jwt('A', 's1'), expiresAt: Date.now() + HOUR })
        await call
        const sent = fake.seen.filter((request) => request.url.endsWith('/api/x'))
        expect(sent.map((request) => request.bearer)).toEqual([`Bearer ${jwt('A', 's2')}`])
        expect(fake.count('/api/auth/refresh')).toBe(1)
    })

    it('a token frame answer of the same session is taken with no refresh (positive control)', async () => {
        let next = answer('A', 's1')
        const fake = fakeFetch({ '/api/auth/sign-in': () => json(next) })
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        const { fake: made } = opened(auth)
        const socket = await made.until(1)
        await readyAs(socket, 'A')
        // The same session, whose token is now near its end.
        next = answer('A', 's1', Date.now() + 1000)
        await auth.signIn('a', 'pw')
        const call = auth.fetch('/api/x')
        const frame = await socket.sentFrame((sent) => sent.t === 'token')
        const renewed = `${jwt('A', 's1')}2`
        socket.receive({ t: 'token', id: frame.id, token: renewed, expiresAt: Date.now() + HOUR })
        await call
        expect(fake.seen.filter((request) => request.url.endsWith('/api/x')).map((request) => request.bearer)).toEqual([`Bearer ${renewed}`])
        expect(fake.count('/api/auth/refresh')).toBe(0)
    })
})

describe('the origin of auth.fetch', () => {
    async function signedIn(url: string) {
        const fake = fakeFetch({ '/api/auth/sign-in': () => json(answer('A', 's1')) })
        const auth = createAuth({ url, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        return { auth, fake }
    }

    const refusal = (error: unknown) => error instanceof FerrobaseError && error.code === 'not_allowed'

    it('a request to another origin is refused and sends no bearer', async () => {
        const { auth, fake } = await signedIn(URL)
        await expect(auth.fetch('https://evil.test/x')).rejects.toSatisfy(refusal)
        await expect(auth.fetch('http://srv.test/x')).rejects.toSatisfy(refusal)
        expect(fake.seen.filter((request) => request.bearer !== null)).toEqual([])
        // Positive control: the server's own origin gets the bearer.
        await auth.fetch('/api/x')
        await auth.fetch(`${URL}/api/y`)
        expect(fake.seen.filter((request) => request.bearer !== null).map((request) => request.url)).toEqual([`${URL}/api/x`, `${URL}/api/y`])
    })

    it('plain http is refused unless the server is on loopback', async () => {
        const remote = await signedIn('http://srv.test')
        await expect(remote.auth.fetch('/api/x')).rejects.toSatisfy(refusal)
        expect(remote.fake.seen.filter((request) => request.bearer !== null)).toEqual([])
        const local = await signedIn('http://127.0.0.1:4000')
        await local.auth.fetch('/api/x')
        expect(local.fake.seen.filter((request) => request.bearer !== null).map((request) => request.url)).toEqual(['http://127.0.0.1:4000/api/x'])
    })
})

describe('a sign-out and the connections', () => {
    it('a sign-out closes each connection of the Auth, with a queue or without', async () => {
        const fake = fakeFetch({ '/api/auth/sign-in': () => json(answer('A', 'sA')) })
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        const plain = opened(auth)
        const queued = opened(auth, { queue: memoryQueue() })
        await readyAs(await plain.fake.until(1), 'A')
        const write = queued.connection.write(insert('n1', 'A'))
        write.catch(() => {})
        const queue = queued.connection.queue
        if (queue === undefined) throw new Error('a connection with a queue has a queue')
        await untilEntries(queue, 1)
        expect(plain.connection.status()).toBe('open')
        await auth.signOut()
        expect(plain.connection.status()).toBe('closed')
        expect(queued.connection.status()).toBe('closed')
        // The queue signed out too (ruling R-d): its write with no answer was deleted.
        await expect(write).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'signed_out')
    })
})

describe('a sign-out that never waits for the network (review of Task 17)', () => {
    it('ends locally at once while R4 and a refresh hang; R4 reports in its own promise, and a late refresh is dropped', async () => {
        const [refresh, r4] = [deferred<Response>(), deferred<Response>()]
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(answer('A', 's1', Date.now() + 1000)),
            // Two requests wait for it: the refresh of `accessToken()`, and the one that asks whose the cookie is.
            '/api/auth/refresh': () => refresh.promise.then((response) => response.clone()),
            '/api/auth/sign-out': () => r4.promise,
        })
        const storage = memoryStorage()
        const auth = createAuth({ url: URL, storage, plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        // The token is near its end: a refresh starts, and hangs.
        const token = auth.accessToken()
        const result = await auth.signOut()
        expect(auth.state).toBe('signedOut')
        expect(auth.lastUserId).toBeNull()
        // The stores are written after the local sign-out, also while R4 and the refresh hang (review of Task 18).
        expect(await result.storage).toEqual({ stored: true, error: null, markInMemoryOnly: false })
        expect([...storage.values.values()]).toEqual([])
        // The answers come later: R4 goes after the refresh tells that the cookie is still of A, and its answer goes to
        // `result.server`; the token of the other refresh is dropped.
        expect(fake.count('/api/auth/sign-out')).toBe(0)
        r4.resolve(json({}))
        refresh.resolve(json(answer('A', 's1')))
        expect(await result.server).toEqual({ serverEnded: true, error: null })
        expect(fake.count('/api/auth/sign-out')).toBe(1)
        expect(await token).toBeNull()
        expect(auth.state).toBe('signedOut')
        expect(auth.user).toBeNull()
    })

    it('R4 has a network timeout: requestTimeoutMs aborts the request, and the result says offline', async () => {
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(answer('A', 's1')),
            // Answers only when the request is aborted.
            '/api/auth/sign-out': (_path, init) =>
                new Promise((_resolve, reject) => init?.signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')))),
        })
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher, requestTimeoutMs: 0 })
        await auth.signIn('a', 'pw')
        const result = await auth.signOut()
        const server = await result.server
        expect(server.serverEnded).toBe(false)
        expect(server.error?.code).toBe('offline')
    })

    it('while the sign-out runs, no token is given, a new connect is refused, and a listener added late runs too', async () => {
        const fake = fakeFetch({ '/api/auth/sign-in': () => json(answer('A', 'sA')) })
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        const held = deferred<void>()
        const started = deferred<void>()
        auth.onSignOut(() => {
            started.resolve()
            return held.promise
        })
        const signingOut = auth.signOut()
        await started.promise
        expect(await auth.accessToken()).toBeNull()
        expect(() => connect({ url: WS_URL, auth, queue: memoryQueue(), webSocketFactory: sockets().factory })).toThrow(
            expect.objectContaining({ code: 'signed_out' })
        )
        expect(() => connect({ url: WS_URL, auth, webSocketFactory: sockets().factory })).toThrow(expect.objectContaining({ code: 'signed_out' }))
        let late = false
        auth.onSignOut(() => {
            late = true
        })
        held.resolve()
        await signingOut
        expect(late).toBe(true)
        expect(auth.state).toBe('signedOut')
    })
})

describe('a change of the user and the calls of the user before (review of Task 17)', () => {
    it('a write that an app listener makes for B on the connection of A is refused with closed', async () => {
        let next = answer('A', 'sA')
        const fake = fakeFetch({ '/api/auth/sign-in': () => json(next) })
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        const holder: { connection: Connection | null; write: Promise<void> | null } = { connection: null, write: null }
        // The app's listener is registered first, so it runs before the connection's own watch of the user.
        auth.subscribe(() => {
            if (auth.user?.id === 'B' && holder.write === null && holder.connection !== null) {
                holder.write = holder.connection.write(insert('forB', 'B'))
                holder.write.catch(() => {})
            }
        })
        const { connection, fake: made } = opened(auth, { queue: memoryQueue() })
        holder.connection = connection
        // The queue has loaded and the socket is ready: a write then goes to the queue at once.
        await readyAs(await made.until(1), 'A')
        next = answer('B', 'sB')
        await auth.signIn('b', 'pw')
        if (holder.write === null) throw new Error('the listener made no write')
        await expect(holder.write).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'closed')
        expect(connection.queue?.status().entries).toBe(0)
        expect(new Set(reported)).toEqual(new Set(['other_user']))
    })

    it('a call that started as A gets no token of B: the token frame answer after signIn(B) gives null', async () => {
        let next = answer('A', 'sA')
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(next),
            '/api/auth/refresh': () => json(answer(auth.user?.id ?? '?', `s${auth.user?.id ?? '?'}2`)),
        })
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        const { fake: made } = opened(auth)
        const socket = await made.until(1)
        await readyAs(socket, 'A')
        // The same session, whose token is now near its end: the call asks with the token frame.
        next = answer('A', 'sA', Date.now() + 1000)
        await auth.signIn('a', 'pw')
        const asked = auth.accessToken()
        const frame = await socket.sentFrame((sent) => sent.t === 'token')
        next = answer('B', 'sB')
        await auth.signIn('b', 'pw')
        socket.receive({ t: 'token', id: frame.id, token: jwt('A', 'sA'), expiresAt: Date.now() + HOUR })
        expect(await asked).toBeNull()
        expect(new Set(reported)).toEqual(new Set(['other_user']))
    })
})

// G45, G131: the refresh cookie of a browser is shared by its tabs. When another tab signs in as B, the next refresh of
// this tab gives B's session: a call that began as A must not go out with B's token.
describe('a refresh that gives another user (G45)', () => {
    const changed = (error: unknown) => error instanceof FerrobaseError && error.code === 'user_changed'
    const API = '/api/x'

    /** An Auth signed in as A, whose refresh answers with `refreshed()`; `/api/x` answers `token_expired` to `expired`. */
    async function signedInAsA(options: { tokenEndsSoon: boolean; refreshed: () => Promise<Response> | Response; expired?: string }) {
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(answer('A', 'sA', options.tokenEndsSoon ? Date.now() + 1000 : Date.now() + HOUR)),
            '/api/auth/refresh': () => options.refreshed(),
            [API]: (_path, init) =>
                new Headers(init?.headers).get('authorization') === `Bearer ${options.expired}`
                    ? json({ error: { code: 'token_expired', message: 'expired' } }, 401)
                    : json({ ok: true }),
            '/api/auth/sessions': (_path, init) =>
                new Headers(init?.headers).get('authorization') === `Bearer ${options.expired}`
                    ? json({ error: { code: 'token_expired', message: 'expired' } }, 401)
                    : json({ sessions: [] }),
        })
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        const bearersOf = (path: string) => fake.seen.filter((request) => new globalThis.URL(request.url).pathname === path).map((request) => request.bearer)
        return { auth, bearersOf }
    }

    it('a fetch that waits for a refresh which gives B ends with user_changed and sends nothing', async () => {
        const held = deferred<Response>()
        const { auth, bearersOf } = await signedInAsA({ tokenEndsSoon: true, refreshed: () => held.promise })
        const call = auth.fetch(API, { method: 'POST', body: 'the body of A' })
        held.resolve(json(answer('B', 'sB')))
        await expect(call).rejects.toSatisfy(changed)
        expect(bearersOf(API)).toEqual([])
        expect(auth.user).toBeNull()
    })

    it('a fetch whose 401 renewal gives B ends with user_changed: the body never goes out with the token of B', async () => {
        const { auth, bearersOf } = await signedInAsA({ tokenEndsSoon: false, refreshed: () => json(answer('B', 'sB')), expired: jwt('A', 'sA') })
        await expect(auth.fetch(API, { method: 'POST', body: 'the body of A' })).rejects.toSatisfy(changed)
        expect(bearersOf(API)).toEqual([`Bearer ${jwt('A', 'sA')}`])
    })

    it('a bearer route whose 401 renewal gives B ends with user_changed', async () => {
        const { auth, bearersOf } = await signedInAsA({ tokenEndsSoon: false, refreshed: () => json(answer('B', 'sB')), expired: jwt('A', 'sA') })
        await expect(auth.listSessions()).rejects.toSatisfy(changed)
        expect(bearersOf('/api/auth/sessions')).toEqual([`Bearer ${jwt('A', 'sA')}`])
    })

    it('a call that waits for a refresh which gives B at an offline cold start of A ends with user_changed', async () => {
        const plainStorage = memoryStorage()
        await plainStorage.set(keysOf(URL).user, 'A')
        const fake = fakeFetch({ '/api/auth/refresh': () => json(answer('B', 'sB')) })
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage, fetch: fake.fetcher })
        await expect(auth.fetch(API, { method: 'POST', body: 'the body of A' })).rejects.toSatisfy(changed)
        expect(fake.count(API)).toBe(0)
    })

    it('a fetch whose first send is on the network while another call switches to B: its 401 retry ends with user_changed', async () => {
        const firstAnswer = deferred<Response>()
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(answer('A', 'sA')),
            '/api/auth/refresh': () => json(answer('B', 'sB')),
            [API]: (_path, init) => {
                if (init?.body === 'first') return firstAnswer.promise
                const bearer = new Headers(init?.headers).get('authorization')
                return bearer === `Bearer ${jwt('A', 'sA')}` ? json({ error: { code: 'token_expired', message: 'expired' } }, 401) : json({ ok: true })
            },
        })
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        const first = auth.fetch(API, { method: 'POST', body: 'first' })
        // The second call's 401 renewal gives B while the first request waits for its answer.
        await expect(auth.fetch(API, { method: 'POST', body: 'second' })).rejects.toSatisfy(changed)
        expect(auth.user).toBeNull()
        firstAnswer.resolve(json({ error: { code: 'token_expired', message: 'expired' } }, 401))
        await expect(first).rejects.toSatisfy(changed)
        const bearers = fake.seen.filter((request) => new globalThis.URL(request.url).pathname === API).map((request) => request.bearer)
        expect(bearers).toEqual([`Bearer ${jwt('A', 'sA')}`, `Bearer ${jwt('A', 'sA')}`])
    })

    it('a refresh that gives B ends the impersonation of A: no connection gets its token', async () => {
        const impersonated = { ...answer('X', 'sX'), accessToken: 'IMPERSONATION-OF-X' }
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(answer('A', 'sA')),
            '/api/auth/impersonate': () => json(impersonated),
            '/api/auth/refresh': () => json(answer('B', 'sB')),
            [API]: () => json({ error: { code: 'token_expired', message: 'expired' } }, 401),
        })
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        await auth.impersonate('X')
        expect(auth.impersonating?.id).toBe('X')
        await expect(auth.fetch(API)).rejects.toSatisfy(changed)
        expect(auth.user).toBeNull()
        expect(auth.impersonating).toBeNull()
        const link = authLinkOf(auth)
        if (link === undefined) throw new Error('the auth has no link')
        expect(await link.tokenFor('connect')).toBeNull()
    })

    it('a fetch whose 401 renewal finds the session ended rejects with signed_out, not with the old 401 answer', async () => {
        const { auth, bearersOf } = await signedInAsA({
            tokenEndsSoon: false,
            refreshed: () => json({ error: { code: 'session_ended', message: 'ended' } }, 401),
            expired: jwt('A', 'sA'),
        })
        await expect(auth.fetch(API, { method: 'POST', body: 'the body of A' })).rejects.toSatisfy(
            (error: unknown) => error instanceof FerrobaseError && error.code === 'signed_out'
        )
        expect(bearersOf(API)).toEqual([`Bearer ${jwt('A', 'sA')}`])
    })

    it('a fetch whose 401 renewal is overtaken by a sign-out rejects with signed_out', async () => {
        const held = deferred<Response>()
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(answer('A', 'sA')),
            '/api/auth/refresh': () => held.promise,
            '/api/auth/sign-out': () => json({}),
            [API]: () => json({ error: { code: 'token_expired', message: 'expired' } }, 401),
        })
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        const call = auth.fetch(API, { method: 'POST', body: 'the body of A' })
        await new Promise<void>((resolve) => setImmediate(resolve))
        const signingOut = auth.signOut()
        held.resolve(json(answer('A', 'sA2')))
        await signingOut
        await expect(call).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'signed_out')
        expect(fake.count(API)).toBe(1)
    })

    it('positive control: a refresh of the same user lets the waiting fetch go on with the new token', async () => {
        const held = deferred<Response>()
        const { auth, bearersOf } = await signedInAsA({ tokenEndsSoon: true, refreshed: () => held.promise })
        const call = auth.fetch(API, { method: 'POST', body: 'the body of A' })
        held.resolve(json(answer('A', 'sA2')))
        expect((await call).status).toBe(200)
        expect(bearersOf(API)).toEqual([`Bearer ${jwt('A', 'sA2')}`])
    })

    it('positive control: a 401 renewal of the same user sends the request again with the new token', async () => {
        const { auth, bearersOf } = await signedInAsA({ tokenEndsSoon: false, refreshed: () => json(answer('A', 'sA2')), expired: jwt('A', 'sA') })
        expect((await auth.fetch(API, { method: 'POST', body: 'the body of A' })).status).toBe(200)
        expect(bearersOf(API)).toEqual([`Bearer ${jwt('A', 'sA')}`, `Bearer ${jwt('A', 'sA2')}`])
        expect(await auth.listSessions()).toEqual([])
    })
})

// G131: a refresh that returns another user is never used for a request of the user before.
describe('a refresh that returns another user (G131)', () => {
    const userChanged = (error: unknown) => error instanceof FerrobaseError && error.code === 'user_changed'
    const API = '/api/x'

    function ofBRefresh(expiresAt: number) {
        return fakeFetch({
            '/api/auth/sign-in': () => json(answer('A', 'sA', expiresAt)),
            '/api/auth/refresh': () => json(answer('B', 'sB')),
        })
    }

    it('a_sign_out_after_a_refresh_that_returns_another_user_sends_no_sign_out', async () => {
        // `signOutAll` with a token near its end: its own refresh is the one that finds B.
        const first = ofBRefresh(Date.now() + 1000)
        const everywhere = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: first.fetcher })
        await everywhere.signIn('a', 'pw')
        const all = await everywhere.signOutAll()
        const server = await all.server
        expect(server.serverEnded).toBe(false)
        expect(server.error?.code).toBe('user_changed')
        expect(first.count('/api/auth/sign-out-all')).toBe(0)
        // A second sign-out asks the server nothing: the cookie is of B.
        expect((await (await everywhere.signOutAll()).server).error?.code).toBe('user_changed')
        expect(first.count('/api/auth/refresh')).toBe(1)
        expect(first.count('/api/auth/sign-out-all')).toBe(0)

        // Another call's refresh found B: a later sign-out sends no request, and leaves the shared stores to B.
        const second = ofBRefresh(Date.now() + 1000)
        const plainStorage = memoryStorage()
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage, fetch: second.fetcher })
        await auth.signIn('a', 'pw')
        let listened = 0
        auth.onSignOut(() => {
            listened += 1
        })
        await expect(auth.fetch(API)).rejects.toSatisfy(userChanged)
        expect(auth.state).toBe('signedOut')
        const before = second.seen.length
        for (const signOut of [() => auth.signOut(), () => auth.signOutAll()]) {
            const result = await signOut()
            const ended = await result.server
            expect(ended.serverEnded).toBe(false)
            expect(ended.error?.code).toBe('user_changed')
            await result.storage
        }
        expect(second.seen.length).toBe(before)
        expect(listened).toBe(2)
        expect(auth.lastUserId).toBeNull()
        expect(await plainStorage.get(keysOf(URL).user)).toBe('A')
        expect([...plainStorage.values.keys()]).toEqual([keysOf(URL).user])
    })

    it('a_pending_write_after_a_refresh_to_another_user_fails_with_user_changed', async () => {
        const held = deferred<Response>()
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(answer('A', 'sA', Date.now() + 1000)),
            '/api/auth/refresh': () => held.promise,
        })
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        const { connection, fake: made } = opened(auth, { queue: memoryQueue() })
        const queue = connection.queue
        if (queue === undefined) throw new Error('a connection with a queue has a queue')
        const write = connection.write(insert('n1', 'A'))
        write.catch(() => {})
        await untilEntries(queue, 1)
        const post = auth.fetch(API, { method: 'POST', body: 'the body of A' })
        const read = auth.listSessions()
        held.resolve(json(answer('B', 'sB')))
        await expect(post).rejects.toSatisfy(userChanged)
        await expect(read).rejects.toSatisfy(userChanged)
        await expect(write).rejects.toSatisfy(userChanged)
        expect(fake.count(API)).toBe(0)
        expect(fake.count('/api/auth/sessions')).toBe(0)
        expect(made.made.flatMap((socket) => socket.sent)).toEqual([])
        expect(connection.status()).toBe('closed')
        expect(new Set(reported)).toEqual(new Set(['user_changed']))
        expect(auth.state).toBe('signedOut')
        expect(auth.user).toBeNull()
        // The unsent write of A stays in its store.
        expect(queue.status().entries).toBe(1)
    })

    /** A signed in with a live token; then another tab signs in as B: the cookie and the shared `lastUserId` are B's. */
    async function cookieOfB() {
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(answer('A', 'sA')),
            '/api/auth/refresh': () => json(answer('B', 'sB')),
        })
        const plainStorage = memoryStorage()
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage, fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        await plainStorage.set(keysOf(URL).user, 'B')
        return { fake, plainStorage, auth }
    }

    it('a_sign_out_when_the_cookie_is_of_another_user_sends_no_sign_out', async () => {
        const { fake, auth } = await cookieOfB()
        const result = await auth.signOut()
        const ended = await result.server
        expect(ended.error?.code).toBe('user_changed')
        expect(ended.serverEnded).toBe(false)
        expect(fake.count('/api/auth/sign-out')).toBe(0)
        expect(auth.state).toBe('signedOut')
    })

    /** Routes that answer the refresh with `refreshed`, and keep the bearer and `credentials` of R4 and R5. */
    function recorded(refreshed: () => Response | Promise<Response>, expiresAt = Date.now() + HOUR) {
        const sent: { path: string; bearer: string | null; credentials: string | undefined }[] = []
        const record: Route = (path, init) => {
            sent.push({ path, bearer: new Headers(init?.headers).get('authorization'), credentials: init?.credentials })
            return json({})
        }
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(answer('A', 'sA', expiresAt)),
            '/api/auth/refresh': refreshed,
            '/api/auth/sign-out': record,
            '/api/auth/sign-out-all': record,
        })
        return { fake, sent }
    }

    async function signedInWith(fetcher: typeof fetch, plainStorage = memoryStorage()) {
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage, fetch: fetcher })
        await auth.signIn('a', 'pw')
        return auth
    }

    it('a_sign_out_everywhere_with_a_live_token_and_the_cookie_of_another_user_ends_the_sessions_of_the_user', async () => {
        const { fake, sent } = recorded(() => json(answer('B', 'sB')))
        const auth = await signedInWith(fake.fetcher)
        const result = await auth.signOutAll()
        expect(await result.server).toEqual({ serverEnded: true, error: null })
        expect(sent).toEqual([{ path: '/api/auth/sign-out-all', bearer: `Bearer ${jwt('A', 'sA')}`, credentials: 'omit' }])
    })

    it('a_sign_out_everywhere_with_no_live_bearer_and_the_cookie_of_another_user_sends_nothing', async () => {
        const { fake, sent } = recorded(() => json(answer('B', 'sB')), Date.now() + 1000)
        const auth = await signedInWith(fake.fetcher)
        const ended = await (await auth.signOutAll()).server
        expect(ended.serverEnded).toBe(false)
        expect(ended.error?.code).toBe('user_changed')
        expect(ended.error?.message).toContain("no credential of that user's session")
        expect(sent).toEqual([])
    })

    it('the_sign_out_after_a_check_of_the_same_user_goes_with_the_new_bearer_and_no_cookie', async () => {
        for (const [signOut, path] of [
            [(auth: Auth) => auth.signOut(), '/api/auth/sign-out'],
            [(auth: Auth) => auth.signOutAll(), '/api/auth/sign-out-all'],
        ] as const) {
            const { fake, sent } = recorded(() => json(answer('A', 'sA2')))
            const auth = await signedInWith(fake.fetcher)
            await (await signOut(auth)).server
            expect(sent).toEqual([{ path, bearer: `Bearer ${jwt('A', 'sA2')}`, credentials: 'omit' }])
        }
    })

    it('a_check_that_fails_sends_the_bearer_with_no_cookie_and_nothing_with_no_bearer', async () => {
        const down = () => {
            throw new TypeError('network down')
        }
        const { fake, sent } = recorded(down)
        const auth = await signedInWith(fake.fetcher)
        await (await auth.signOut()).server
        expect(sent).toEqual([{ path: '/api/auth/sign-out', bearer: `Bearer ${jwt('A', 'sA')}`, credentials: 'omit' }])

        const bare = recorded(down)
        const plainStorage = memoryStorage()
        await plainStorage.set(keysOf(URL).user, 'A')
        const cold = createAuth({ url: URL, storage: memoryStorage(), plainStorage, fetch: bare.fake.fetcher })
        const ended = await (await cold.signOut()).server
        expect(ended.serverEnded).toBe(false)
        expect(bare.sent).toEqual([])
    })

    it('a_check_that_finds_the_session_ended_with_no_bearer_reports_that_the_server_ended_nothing', async () => {
        const { fake, sent } = recorded(() => json({ error: { code: 'invalid_refresh', message: 'gone' } }, 401))
        const plainStorage = memoryStorage()
        await plainStorage.set(keysOf(URL).user, 'A')
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage, fetch: fake.fetcher })
        const ended = await (await auth.signOut()).server
        expect([ended.serverEnded, ended.error?.code]).toEqual([false, 'invalid_refresh'])
        expect(sent).toEqual([])
    })

    it('a_sign_out_keeps_the_last_user_of_another_tab_while_it_checks_the_cookie', async () => {
        const held = deferred<Response>()
        const { fake } = recorded(() => held.promise)
        const plainStorage = memoryStorage()
        const auth = await signedInWith(fake.fetcher, plainStorage)
        await plainStorage.set(keysOf(URL).user, 'B')
        const result = await auth.signOut()
        await result.storage
        expect(await plainStorage.get(keysOf(URL).user)).toBe('B')
        held.resolve(json(answer('B', 'sB')))
        await result.server
        expect([...plainStorage.values]).toEqual([[keysOf(URL).user, 'B']])
    })

    it('a_sign_out_everywhere_with_no_known_user_and_no_live_bearer_sends_nothing', async () => {
        const { fake, sent } = recorded(() => json(answer('B', 'sB')))
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher })
        const ended = await (await auth.signOutAll()).server
        expect([ended.serverEnded, ended.error?.code]).toEqual([false, 'signed_out'])
        expect(ended.error?.message).toContain('nothing was sent, and no session was ended')
        expect(sent).toEqual([])
        expect(fake.seen).toEqual([])
    })

    it('a_sign_out_everywhere_with_no_known_user_goes_through_the_stored_refresh_token', async () => {
        // A native app or a script: the token in `storage` is of this client only.
        const { fake, sent } = recorded(() => json(answer('A', 'sA2')))
        const storage = memoryStorage()
        await storage.set(keysOf(URL).refresh, 'fb_rt_sA')
        const auth = createAuth({ url: URL, storage, plainStorage: memoryStorage(), fetch: fake.fetcher })
        const result = await auth.signOutAll()
        expect(await result.server).toEqual({ serverEnded: true, error: null })
        expect(sent).toEqual([{ path: '/api/auth/sign-out-all', bearer: `Bearer ${jwt('A', 'sA2')}`, credentials: 'omit' }])
    })

    it('a_cold_start_with_the_cookie_of_another_user_gives_signed_out', async () => {
        const { fake } = recorded(() => json(answer('B', 'sB')))
        const plainStorage = memoryStorage()
        await plainStorage.set(keysOf(URL).user, 'A')
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage, fetch: fake.fetcher })
        await auth.start()
        expect([auth.state, auth.user, auth.lastUserId]).toEqual(['signedOut', null, 'A'])
    })

    it('a_sign_out_that_finds_another_user_leaves_no_signed_out_mark', async () => {
        for (const signOut of [(auth: Auth) => auth.signOut(), (auth: Auth) => auth.signOutAll()]) {
            const { fake, plainStorage, auth } = await cookieOfB()
            const result = await signOut(auth)
            await result.server
            await result.storage
            expect([...plainStorage.values]).toEqual([[keysOf(URL).user, 'B']])
            // The tab of B starts and refreshes as before.
            const tabOfB = createAuth({ url: URL, storage: memoryStorage(), plainStorage, fetch: fake.fetcher })
            await tabOfB.start()
            expect(tabOfB.user?.id).toBe('B')
        }
    })
})

describe('the start with nothing to refresh', () => {
    it('makes no request when there is no stored token and no last user: the state is signedOut', async () => {
        // A first visit of a browser: R3 would answer 401, which the browser reports as a console error.
        const fake = fakeFetch({
            '/api/auth/refresh': () => json({ ...answer('A', 's1'), refreshToken: undefined }),
        })
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.start()
        expect(auth.state).toBe('signedOut')
        expect(fake.count('/api/auth/refresh')).toBe(0)
        // Positive controls: a stored refresh token (native), or the id of a last user (web, the cookie), refreshes.
        const storage = memoryStorage()
        await storage.set(keysOf(URL).refresh, 'fb_rt_x.1.y')
        const native = createAuth({ url: URL, storage, plainStorage: memoryStorage(), fetch: fake.fetcher })
        await native.start()
        expect(native.state).toBe('signedIn')
        const plainStorage = memoryStorage()
        await plainStorage.set(keysOf(URL).user, 'A')
        const web = createAuth({ url: URL, storage: memoryStorage(), plainStorage, fetch: fake.fetcher })
        await web.start()
        expect(web.state).toBe('signedIn')
        expect(fake.count('/api/auth/refresh')).toBe(2)
    })
})

describe('the local sign-out mark', () => {
    it('after a sign-out whose R4 failed, start() does not sign in with the cookie until a new sign-in', async () => {
        // The server still knows the session: each refresh would answer (a cookie that R4 did not end).
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json({ ...answer('A', 's1'), refreshToken: undefined }),
            '/api/auth/refresh': () => json({ ...answer('A', 's1'), refreshToken: undefined }),
            '/api/auth/sign-out': () => {
                throw new TypeError('network down')
            },
        })
        const plainStorage = memoryStorage()
        const first = createAuth({ url: URL, storage: memoryStorage(), plainStorage, fetch: fake.fetcher })
        await first.signIn('a', 'pw')
        const result = await first.signOut()
        expect((await result.server).serverEnded).toBe(false)
        expect((await result.storage).stored).toBe(true)
        // A reload: a new Auth on the same plain storage. The one refresh before it is of the sign-out.
        expect(fake.count('/api/auth/refresh')).toBe(1)
        const reloaded = createAuth({ url: URL, storage: memoryStorage(), plainStorage, fetch: fake.fetcher })
        await reloaded.start()
        expect(reloaded.state).toBe('signedOut')
        expect(fake.count('/api/auth/refresh')).toBe(1)
        // Positive control: after a new sign-in the next start refreshes.
        await reloaded.signIn('a', 'pw')
        const again = createAuth({ url: URL, storage: memoryStorage(), plainStorage, fetch: fake.fetcher })
        await again.start()
        expect(again.state).toBe('signedIn')
        expect(fake.count('/api/auth/refresh')).toBe(2)
    })
})

/** A store whose reads and writes can fail, and whose next write can be held until the test lets it go. */
function controlledStorage() {
    const inner = memoryStorage()
    const control = {
        failGet: false,
        failSet: false,
        hold: null as ReturnType<typeof deferred<void>> | null,
        writing: deferred<void>(),
        // The held write fails when its hold ends.
        failHeld: false,
        // A write of a value never settles.
        hang: false,
        // Resolves when the held write wrote its value.
        landed: deferred<void>(),
    }
    return {
        control,
        values: inner.values,
        async get(key: string) {
            if (control.failGet) throw new Error('E_CRYPTO_FAILED')
            return inner.get(key)
        },
        async set(key: string, value: string | null) {
            if (control.failSet) throw new Error('E_CRYPTO_FAILED')
            if (control.hang && value !== null) {
                control.writing.resolve()
                return new Promise<void>(() => undefined)
            }
            const hold = control.hold
            if (hold !== null && value !== null) {
                control.hold = null
                control.writing.resolve()
                await hold.promise
                if (control.failHeld) throw new Error('E_SET_LATE')
                await inner.set(key, value)
                control.landed.resolve()
                return
            }
            return inner.set(key, value)
        },
    }
}

describe('the sign-out and the key store (review of Task 18)', () => {
    it('N1: a key store whose read fails does not stop the sign-out; the server result says storage', async () => {
        const fake = fakeFetch({ '/api/auth/sign-in': () => json(answer('A', 's1')) })
        const storage = controlledStorage()
        const auth = createAuth({ url: URL, storage, plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        storage.control.failGet = true
        const result = await auth.signOut()
        expect([auth.state, auth.user, await auth.accessToken()]).toEqual(['signedOut', null, null])
        expect((await result.server).error?.code).toBe('storage')
    })

    it('N1: a key store whose writes fail: signOut resolves, the state is signedOut, the result names the failure, and the mark stays in memory', async () => {
        const fake = fakeFetch({ '/api/auth/sign-in': () => json(answer('A', 's1')), '/api/auth/refresh': () => json(answer('A', 's1')) })
        const storage = controlledStorage()
        const plainStorage = controlledStorage()
        const auth = createAuth({ url: URL, storage, plainStorage, fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        storage.control.failSet = true
        plainStorage.control.failSet = true
        const result = await auth.signOut()
        expect([auth.state, auth.user, auth.lastUserId]).toEqual(['signedOut', null, null])
        const local = await result.storage
        expect([local.stored, local.error?.code, local.markInMemoryOnly]).toEqual([false, 'storage', true])
        // The mark in memory keeps a later refresh from signing in again with the token that the store still holds. The one
        // refresh before it is of the sign-out.
        await result.server
        expect(fake.count('/api/auth/refresh')).toBe(1)
        await auth.start()
        expect(auth.state).toBe('signedOut')
        expect(fake.count('/api/auth/refresh')).toBe(1)
    })

    it('N2: a refresh whose key store write is held when the sign-out comes does not sign the user in again, and takes back its write', async () => {
        let refreshes = 0
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(answer('A', 's1', Date.now() + 1_000)),
            '/api/auth/refresh': () => {
                refreshes += 1
                return json({ ...answer('A', 's1'), refreshToken: `fb_rt_s1_${refreshes}` })
            },
        })
        const storage = controlledStorage()
        const auth = createAuth({ url: URL, storage, plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        const states: string[] = []
        auth.subscribe(() => states.push(auth.state))
        const hold = deferred<void>()
        storage.control.hold = hold
        // The token in memory is near its end: the call refreshes, and the write of the new refresh token is held.
        const token = auth.accessToken()
        await storage.control.writing.promise
        const result = await auth.signOut()
        hold.resolve()
        expect(await token).toBeNull()
        await result.storage
        expect(states).toEqual(['signingOut', 'signedOut'])
        expect([auth.state, auth.user]).toEqual(['signedOut', null])
        expect(storage.values.get(keysOf(URL).refresh)).toBeUndefined()
    })

    it('N3: a sign-in answer that comes after a later sign-out is dropped', async () => {
        const held = deferred<Response>()
        const fake = fakeFetch({ '/api/auth/sign-in': () => held.promise })
        const storage = controlledStorage()
        const auth = createAuth({ url: URL, storage, plainStorage: memoryStorage(), fetch: fake.fetcher })
        const signIn = auth.signIn('a', 'pw')
        await (await auth.signOut()).storage
        held.resolve(json(answer('A', 's1')))
        await expect(signIn).rejects.toSatisfy((error: unknown) => error instanceof FerrobaseError && error.code === 'signed_out')
        expect([auth.state, auth.user]).toEqual(['signedOut', null])
        expect(storage.values.get(keysOf(URL).refresh)).toBeUndefined()
        // Positive control: a sign-in with no sign-out after it signs in.
        const fresh = createAuth({
            url: URL,
            storage: controlledStorage(),
            plainStorage: memoryStorage(),
            fetch: fakeFetch({ '/api/auth/sign-in': () => json(answer('A', 's2')) }).fetcher,
        })
        await fresh.signIn('a', 'pw')
        expect(fresh.state).toBe('signedIn')
    })
})

/** A store like the Android key store: a held read fails when a write of its key came while it ran. */
function heldReadStorage() {
    const inner = memoryStorage()
    const control = { hold: null as ReturnType<typeof deferred<void>> | null }
    return {
        control,
        async get(key: string) {
            const before = await inner.get(key)
            if (control.hold !== null) await control.hold.promise
            if ((await inner.get(key)) !== before) throw new Error('Empty key extracted!')
            return before
        },
        set: inner.set,
    }
}

describe('a sign-in during the read of a sign-out (G141)', () => {
    const signOuts = [
        [(auth: Auth) => auth.signOut(), '/api/auth/sign-out'],
        [(auth: Auth) => auth.signOutAll(), '/api/auth/sign-out-all'],
    ] as const

    it('a store that does not order its calls: a sign-in during the read of a sign-out writes after the read', async () => {
        for (const [signOut, path] of signOuts) {
            let sessions = 0
            const refreshBodies: unknown[] = []
            const fake = fakeFetch({
                '/api/auth/sign-in': () => {
                    sessions += 1
                    return json(answer('A', `s${sessions}`))
                },
                '/api/auth/refresh': (_path, init) => {
                    refreshBodies.push(JSON.parse(String(init?.body)))
                    return json(answer('A', 's1'))
                },
            })
            const storage = heldReadStorage()
            const auth = createAuth({ url: URL, storage, plainStorage: memoryStorage(), fetch: fake.fetcher })
            await auth.signIn('a', 'pw')
            // A held listener: the sign-in comes while the sign-out runs, and after its read started.
            const listening = deferred<void>()
            auth.onSignOut(() => listening.promise)
            const hold = deferred<void>()
            storage.control.hold = hold
            const signingOut = signOut(auth)
            const signIn = auth.signIn('a', 'pw').catch(() => null)
            // The sign-in gets to its write of the new refresh token.
            for (let turn = 0; turn < 5; turn += 1) await new Promise<void>((resolve) => setImmediate(resolve))
            hold.resolve()
            await signIn
            listening.resolve()
            const result = await signingOut
            expect(await result.server).toEqual({ serverEnded: true, error: null })
            expect(refreshBodies).toEqual([{ refreshToken: 'fb_rt_s1' }])
            expect(fake.count(path)).toBe(1)
        }
    })
})

describe('the stores of the auth module (review of Task 19)', () => {
    afterEach(() => {
        vi.useRealTimers()
    })

    it('Q3: a store write that never settles fails with storage after storageTimeoutMs, and the writes after it run', async () => {
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
        const fake = fakeFetch({ '/api/auth/sign-in': (_path, init) => json(answer(String(JSON.parse(String(init?.body)).name), 's1')) })
        const storage = controlledStorage()
        const auth = createAuth({ url: URL, storage, plainStorage: memoryStorage(), fetch: fake.fetcher, storageTimeoutMs: 1_000 })
        storage.control.hang = true
        let outcome = 'pending'
        void auth.signIn('A', 'pw').then(
            () => {
                outcome = 'signed in'
            },
            (error: unknown) => {
                outcome = error instanceof FerrobaseError ? `rejected ${error.code}` : `rejected ${String(error)}`
            }
        )
        await storage.control.writing.promise
        // The product's timeout: the clock moves past it.
        await vi.advanceTimersByTimeAsync(1_000)
        expect(outcome).toBe('rejected storage')
        expect(auth.state).not.toBe('signedIn')
        // The chain of writes is free: a sign-out writes its stores, and a new sign-in signs in.
        storage.control.hang = false
        const local = await (await auth.signOut()).storage
        expect(local.stored).toBe(true)
        await auth.signIn('B', 'pw')
        expect([auth.state, auth.user?.id]).toEqual(['signedIn', 'B'])
    })

    it('Q2: during a sign-out, accessToken() gives null and not the error of a store write that fails late', async () => {
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(answer('A', 's1', Date.now() + 1_000)),
            '/api/auth/refresh': () => json({ ...answer('A', 's1'), refreshToken: 'fb_rt_s1_2' }),
        })
        const storage = controlledStorage()
        const auth = createAuth({ url: URL, storage, plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        const hold = deferred<void>()
        storage.control.hold = hold
        storage.control.failHeld = true
        // The token in memory is near its end: the call refreshes, and the write of the new refresh token is held.
        const token = auth.accessToken()
        await storage.control.writing.promise
        const result = await auth.signOut()
        hold.resolve()
        await expect(token).resolves.toBeNull()
        expect((await result.storage).stored).toBe(true)
        // The positive control: with no sign-out, the late failure is the caller's error.
        const other = controlledStorage()
        const again = createAuth({ url: URL, storage: other, plainStorage: memoryStorage(), fetch: fake.fetcher })
        await again.signIn('a', 'pw')
        const held = deferred<void>()
        other.control.hold = held
        other.control.failHeld = true
        const failing = again.accessToken()
        await other.control.writing.promise
        held.resolve()
        await expect(failing).rejects.toThrow('E_SET_LATE')
    })
})

/** Runs the callbacks that are queued now and the ones that they queue, a bounded number of rounds. */
async function settle(): Promise<void> {
    for (let round = 0; round < 20; round += 1) await Promise.resolve()
}

describe('a store write that lands late (review of Task 20)', () => {
    afterEach(() => {
        vi.useRealTimers()
    })

    /** A signed-in client whose next write of a refresh token is held, past its time limit. */
    async function heldRefresh() {
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(answer('A', 's1', Date.now() + 1_000)),
            '/api/auth/refresh': () => json({ ...answer('A', 's1'), refreshToken: 'fb_rt_s1_2' }),
        })
        const storage = controlledStorage()
        const auth = createAuth({ url: URL, storage, plainStorage: memoryStorage(), fetch: fake.fetcher, storageTimeoutMs: 1_000 })
        await auth.signIn('a', 'pw')
        const hold = deferred<void>()
        storage.control.hold = hold
        // The token in memory is near its end: the call refreshes, and the write of the new refresh token is held.
        const token = auth.accessToken().catch(() => null)
        await storage.control.writing.promise
        await vi.advanceTimersByTimeAsync(1_000)
        await token
        return { auth, storage, hold }
    }

    it('Q6: a refresh token whose write lands after its time limit and after the sign-out is removed again', async () => {
        const { auth, storage, hold } = await heldRefresh()
        const local = await (await auth.signOut()).storage
        expect(local.stored).toBe(true)
        expect([...storage.values.values()]).not.toContain('fb_rt_s1_2')
        hold.resolve()
        await storage.control.landed.promise
        await settle()
        expect([...storage.values.values()]).not.toContain('fb_rt_s1_2')
    })

    it('Q6, the positive control: with no later write, the late write stays', async () => {
        const { storage, hold } = await heldRefresh()
        hold.resolve()
        await storage.control.landed.promise
        await settle()
        expect([...storage.values.values()]).toContain('fb_rt_s1_2')
    })
})

// Task 6 fix round 1: the client judges the end of an access token on the server clock. The offset is the end of the
// `iat` second of the token (a second of the server clock) minus the local time when the token came. The browser clock here is one year
// ahead of the server, or one year behind it.
describe('access tokens on the server clock', () => {
    const YEAR = 365 * 24 * HOUR

    afterEach(() => {
        vi.useRealTimers()
    })

    /** A JWT shape with `iat` (seconds of the server clock). */
    function jwtAt(user: string, session: string, iatMs: number): string {
        const part = (value: object) => Buffer.from(JSON.stringify(value)).toString('base64url')
        return `${part({ alg: 'EdDSA' })}.${part({ sub: user, sid: session, iat: Math.floor(iatMs / 1000) })}.c2ln`
    }

    /** A session answer of a server whose clock is at `serverNow`, for a token of `lifeMs`. */
    function answerAt(serverNow: number, lifeMs: number) {
        return { ...answer('A', 'sA', serverNow + lifeMs), accessToken: jwtAt('A', 'sA', serverNow) }
    }

    async function signedIn(serverNow: () => number, lifeMs: () => number) {
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(answerAt(serverNow(), lifeMs())),
            '/api/auth/refresh': () => json(answerAt(serverNow(), lifeMs())),
        })
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        return { auth, fake }
    }

    for (const [name, skew] of [
        ['ahead', YEAR],
        ['behind', -YEAR],
    ] as const) {
        it(`with the browser clock a year ${name}, a fresh token is live: no renewal for each call`, async () => {
            const { auth, fake } = await signedIn(
                () => Date.now() - skew,
                () => HOUR
            )
            const token = await auth.accessToken()
            expect(await auth.accessToken()).toBe(token)
            expect(await auth.accessToken()).toBe(token)
            expect(fake.count('/api/auth/refresh')).toBe(0)
        })
    }

    it('with the browser clock a year behind, a token that ends within the margin on the server clock is renewed', async () => {
        let life = 30_000
        const { auth, fake } = await signedIn(
            () => Date.now() + YEAR,
            () => life
        )
        life = HOUR
        await auth.accessToken()
        expect(fake.count('/api/auth/refresh')).toBe(1)
        await auth.accessToken()
        expect(fake.count('/api/auth/refresh')).toBe(1)
    })

    // The server cuts `iat` and `exp` to whole seconds, so `expiresAt - iat * 1000` is the whole life of the token. The
    // server issued it later in that second (up to 999 ms): the client must judge it on the latest time of the second, or
    // a token that lives exactly the margin is live while no local millisecond has passed (CI, test-e2e PR 142).
    for (const ms of [0, 999]) {
        it(`a token that lives the margin, issued at ms ${ms} of its second, is renewed with no local time passing`, async () => {
            const at = Date.UTC(2026, 0, 1) + ms
            vi.useFakeTimers({ toFake: ['Date'], now: at })
            const issued = () => {
                const iat = Math.floor(Date.now() / 1000)
                return { ...answer('A', 'sA', iat * 1000 + ACCESS_TOKEN_MARGIN_MS), accessToken: jwtAt('A', 'sA', iat * 1000) }
            }
            const fake = fakeFetch({ '/api/auth/sign-in': () => json(issued()), '/api/auth/refresh': () => json(issued()) })
            const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher })
            await auth.signIn('a', 'pw')
            await auth.accessToken()
            await auth.accessToken()
            expect(Date.now()).toBe(at)
            expect(fake.count('/api/auth/refresh')).toBe(2)
        })
    }

    it('with the browser clock a year ahead, the impersonation token is kept', async () => {
        const serverNow = () => Date.now() - YEAR
        const impersonation = jwtAt('X', 'sX', serverNow())
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(answerAt(serverNow(), HOUR)),
            '/api/auth/impersonate': () => json({ ...answer('X', 'sX', serverNow() + HOUR), accessToken: impersonation }),
        })
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        await auth.impersonate('X')
        const link = authLinkOf(auth)
        if (link === undefined) throw new Error('the auth has no link')
        expect(await link.tokenFor('connect')).toBe(impersonation)
        expect(auth.impersonating?.id).toBe('X')
    })
})

// `webSessionKeys` of `@ferrobase/client/testing` names the keys that the start of a web client reads (a browser test puts
// a session cookie into a context with no form, and the user id under `user`). The URL may end with a slash, as for
// `createAuth`.
describe('webSessionKeys', () => {
    const start = async (values: Record<string, string>) => {
        const plainStorage = memoryStorage()
        for (const [key, value] of Object.entries(values)) await plainStorage.set(key, value)
        const fake = fakeFetch({ '/api/auth/refresh': () => json(answer('A', 'sA')) })
        const auth = createAuth({ url: URL, plainStorage, fetch: fake.fetcher })
        await auth.start()
        return { auth, refreshes: fake.count('/api/auth/refresh') }
    }

    it('with no user key the start makes no refresh: the control', async () => {
        expect((await start({})).refreshes).toBe(0)
    })

    it('with the user key the start refreshes and signs in', async () => {
        const { auth, refreshes } = await start({ [webSessionKeys(`${URL}/`).user]: 'A' })
        expect(refreshes).toBe(1)
        expect(auth.state).toBe('signedIn')
    })

    it('with the sign-out mark too the start makes no refresh', async () => {
        const keys = webSessionKeys(URL)
        const { auth, refreshes } = await start({ [keys.user]: 'A', [keys.signedOut]: '1' })
        expect(refreshes).toBe(0)
        expect(auth.state).toBe('signedOut')
    })
})

// G147: after an account delete, no id of the user stays in browser storage.
describe('an account delete and the browser storage (G147)', () => {
    const userChanged = (error: unknown) => error instanceof FerrobaseError && error.code === 'user_changed'
    // The writes of a memory store are microtasks: one turn of the event loop ends them all.
    const written = () => new Promise<void>((resolve) => setImmediate(resolve))

    /** A server whose sign-in and refresh give `next`, and the stores that the tabs of one browser share. */
    function browser() {
        // `deleting` runs while the request of a delete has no answer.
        const server = { next: answer('u1', 's1'), deleting: async () => {} }
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(server.next),
            '/api/auth/refresh': () => json(server.next),
            '/api/auth/me': async () => {
                await server.deleting()
                return json({ reassigned: {}, packages: {}, dryRun: false })
            },
            '/api/auth/sign-out': () => json({}),
        })
        const storage = memoryStorage()
        const plainStorage = memoryStorage()
        const tab = () => createAuth({ url: URL, storage, plainStorage, fetch: fake.fetcher })
        const stored = () => [storage, plainStorage].flatMap((store) => [...store.values].flat())
        return { server, fake, tab, plainStorage, stored }
    }

    const holding = (texts: string[], id: string) => texts.filter((text) => text.includes(id))

    /** The `sessionStorage` of one tab. */
    function stubSession(): Map<string, string> {
        const session = new Map<string, string>()
        vi.stubGlobal('sessionStorage', {
            getItem: (key: string) => session.get(key) ?? null,
            setItem: (key: string, value: string) => session.set(key, value),
            removeItem: (key: string) => session.delete(key),
        })
        return session
    }

    /** The names of the IndexedDB databases of the origin: the two calls that a delete of the queues makes. */
    function stubDatabases(names: string[], failure: Error | null = null): Set<string> {
        const databases = new Set(names)
        vi.stubGlobal('indexedDB', {
            databases: async () => {
                if (failure !== null) throw failure
                return [...databases].map((name) => ({ name, version: 1 }))
            },
            deleteDatabase(name: string) {
                const request: { onsuccess?: () => void; onerror?: () => void } = {}
                queueMicrotask(() => {
                    databases.delete(name)
                    request.onsuccess?.()
                })
                return request
            },
        })
        return databases
    }

    /** The kept writes of each user, by the tag of that user. */
    const inflight = (...users: string[]) => JSON.stringify(users.map((user) => ({ url: WS_URL, tag: tagOf(user), writes: [{ key: 'k', ops: [], sentUnder: 1 }] })))

    afterEach(() => {
        vi.unstubAllGlobals()
    })

    it('deleteAccount leaves no id of the user in storage', async () => {
        const { tab, stored } = browser()
        const session = stubSession()
        const kept = [`ferrobase-queue-v1:${WS_URL}:u2`, 'ferrobase-queue-v1:wss://elsewhere.test/ws:u1', 'the-app-u1']
        const databases = stubDatabases([`ferrobase-queue-v1:${WS_URL}:u1`, `ferrobase-queue-v0:${WS_URL}:u1`, ...kept])
        const auth = tab()
        await auth.signIn('a', 'pw')
        expect(holding(stored(), 'u1')).toEqual(['u1'])
        session.set(INFLIGHT_WRITES_KEY, inflight('u1'))
        await auth.deleteAccount()
        await written()
        expect(holding(stored(), 'u1')).toEqual([])
        expect([...session.values()]).toEqual([])
        // A database of another server, and one that is not a queue, are not of this account.
        expect(databases).toEqual(new Set(kept))
    })

    it('a failed delete of the queue databases is reported, and the account delete resolves', async () => {
        const failure = new Error('no databases')
        const report = vi.fn()
        vi.stubGlobal('reportError', report)
        stubDatabases([], failure)
        const { tab } = browser()
        const auth = tab()
        await auth.signIn('a', 'pw')
        await auth.deleteAccount()
        await written()
        expect(report).toHaveBeenCalledWith(failure)
    })

    const deletedKey = deletedTagsKeyOf(URL)

    it('after a delete and one start of a tab, no key holds the user or its tag, and no mark stays', async () => {
        const { tab, plainStorage, stored } = browser()
        const session = stubSession()
        const auth = tab()
        await auth.signIn('a', 'pw')
        session.set(INFLIGHT_WRITES_KEY, inflight('u1'))
        await auth.deleteAccount()
        await written()
        await tab().start()
        expect(new Set(plainStorage.values.keys())).toEqual(new Set([webSessionKeys(URL).signedOut]))
        expect(new Set(session.keys())).toEqual(new Set())
        expect(holding(stored(), 'u1')).toEqual([])
        expect(holding(stored(), tagOf('u1'))).toEqual([])
    })

    it('a delete removes the writes that the user kept before a sign-out and a new sign-in', async () => {
        const { tab } = browser()
        const session = stubSession()
        const auth = tab()
        await auth.signIn('a', 'pw')
        session.set(INFLIGHT_WRITES_KEY, inflight('u1', 'v'))
        await auth.signOut()
        expect(session.get(INFLIGHT_WRITES_KEY)).toBe(inflight('u1', 'v'))
        await auth.signIn('a', 'pw')
        await auth.deleteAccount()
        expect(session.get(INFLIGHT_WRITES_KEY)).toBe(inflight('v'))
    })

    it('an open tab drops the writes of the account at the storage event of the mark, and no other', async () => {
        const listeners: ((event: { key: string | null; newValue: string | null }) => void)[] = []
        vi.stubGlobal('addEventListener', (type: string, listener: (typeof listeners)[number]) => {
            if (type === 'storage') listeners.push(listener)
        })
        const { tab, plainStorage } = browser()
        // The open tab first: its listener is the first one.
        tab()
        const auth = tab()
        await auth.signIn('a', 'pw')
        const set = plainStorage.set.bind(plainStorage)
        const events: { key: string; newValue: string | null }[] = []
        plainStorage.set = async (key, value) => {
            if (key === deletedKey) events.push({ key, newValue: value })
            await set(key, value)
        }
        await auth.deleteAccount()
        await written()
        const session = stubSession()
        session.set(INFLIGHT_WRITES_KEY, inflight('u1', 'v'))
        for (const event of events) listeners[0]?.(event)
        expect(session.get(INFLIGHT_WRITES_KEY)).toBe(inflight('v'))
        expect(await plainStorage.get(deletedKey)).not.toBeNull()
    })

    it('another tab of the deleted user drops its kept writes when the mark ends it', async () => {
        const { server, tab } = browser()
        server.next = answer('u1', 's1', Date.now() + 1000)
        const [first, second] = [tab(), tab()]
        await second.signIn('a', 'pw')
        server.next = answer('u1', 's2')
        await first.signIn('a', 'pw')
        await first.deleteAccount()
        await written()
        const session = stubSession()
        session.set(INFLIGHT_WRITES_KEY, inflight('u1'))
        expect(await second.accessToken()).toBeNull()
        expect([...session.values()]).toEqual([])
    })

    it('a reloaded tab of the deleted user drops its kept writes at the start, and no other', async () => {
        const { tab } = browser()
        const first = tab()
        await first.signIn('a', 'pw')
        await first.deleteAccount()
        await written()
        const session = stubSession()
        session.set(INFLIGHT_WRITES_KEY, inflight('u1', 'v', 'w'))
        await tab().start()
        expect([...session.values()]).toEqual([inflight('v', 'w')])
    })

    it('the end of the session of one user keeps the writes of it when another account was deleted', async () => {
        const { server, tab } = browser()
        server.next = answer('v', 's1', Date.now() + 1000)
        const live = tab()
        await live.signIn('v', 'pw')
        server.next = answer('u1', 's2')
        const other = tab()
        await other.signIn('a', 'pw')
        await other.deleteAccount()
        await written()
        const session = stubSession()
        session.set(INFLIGHT_WRITES_KEY, inflight('v'))
        expect(await live.accessToken()).toBeNull()
        expect([...session.values()]).toEqual([inflight('v')])
    })

    it('two deletes before the next start of a tab leave no kept write of either user', async () => {
        const { server, tab, plainStorage } = browser()
        for (const user of ['u1', 'u2']) {
            server.next = answer(user, `s-${user}`)
            const auth = tab()
            await auth.signIn(user, 'pw')
            await auth.deleteAccount()
            await written()
        }
        const session = stubSession()
        session.set(INFLIGHT_WRITES_KEY, inflight('u1', 'u2'))
        await tab().start()
        expect([...session.values()]).toEqual([])
        expect(await plainStorage.get(deletedKey)).toBeNull()
    })

    it('a start that cannot remove the kept writes keeps the mark for a later start', async () => {
        const { tab, plainStorage } = browser()
        const session = stubSession()
        const auth = tab()
        await auth.signIn('a', 'pw')
        await auth.deleteAccount()
        await written()
        // An entry of another user stays, so the removal writes the item.
        const kept = inflight('u1', 'v')
        session.set(INFLIGHT_WRITES_KEY, kept)
        const failure = new Error('quota')
        const report = vi.fn()
        vi.stubGlobal('reportError', report)
        vi.stubGlobal('sessionStorage', {
            getItem: (key: string) => session.get(key) ?? null,
            setItem: () => {
                throw failure
            },
            removeItem: (key: string) => session.delete(key),
        })
        await tab().start()
        expect(report).toHaveBeenCalledWith(failure)
        expect(session.get(INFLIGHT_WRITES_KEY)).toBe(kept)
        expect(await plainStorage.get(deletedKey)).toBe(JSON.stringify([tagOf('u1')]))
    })

    // A plain switch of the account: the writes go out when that user signs in again in this tab.
    it('a tab that gets user_changed keeps the kept writes of the user it had', async () => {
        const { server, tab } = browser()
        server.next = answer('u1', 's1', Date.now() + 1000)
        const one = tab()
        await one.signIn('a', 'pw')
        server.next = answer('u2', 's2')
        await tab().signIn('b', 'pw')
        const session = stubSession()
        session.set(INFLIGHT_WRITES_KEY, inflight('u1'))
        await expect(one.fetch('/api/x')).rejects.toSatisfy(userChanged)
        expect([...session.values()]).toEqual([inflight('u1')])
    })

    // A sign-out that knows no user writes `1`: it is not a delete, and drops nothing.
    it('a 1 mark, of a sign-out with no known user, keeps the kept writes', async () => {
        const { server, tab, plainStorage } = browser()
        server.next = answer('u1', 's1', Date.now() + 1000)
        const live = tab()
        await live.signIn('a', 'pw')
        await plainStorage.set(webSessionKeys(URL).signedOut, '1')
        const session = stubSession()
        session.set(INFLIGHT_WRITES_KEY, inflight('u1'))
        expect(await live.accessToken()).toBeNull()
        expect([...session.values()]).toEqual([inflight('u1')])
        await plainStorage.set(webSessionKeys(URL).user, null)
        await tab().start()
        expect([...session.values()]).toEqual([inflight('u1')])
    })

    it.each(['1', ':deleted'])('a sign-out that finds the cookie of another user takes back a %s that stayed', async (mark) => {
        const { server, tab, plainStorage } = browser()
        const auth = tab()
        await auth.signIn('a', 'pw')
        const key = webSessionKeys(URL).signedOut
        // Another tab left it, and the cookie is of another user now.
        await plainStorage.set(key, mark)
        server.next = answer('u2', 's2')
        const result = await auth.signOut()
        expect((await result.server).error?.code).toBe('user_changed')
        expect(await plainStorage.get(key)).toBeNull()
    })

    it('a sign-in names its user in the store before it takes the mark back', async () => {
        const { tab, plainStorage } = browser()
        const writes: string[] = []
        const set = plainStorage.set.bind(plainStorage)
        plainStorage.set = async (key, value) => {
            writes.push(`${key.split('.')[1]}=${value}`)
            await set(key, value)
        }
        await tab().signIn('a', 'pw')
        expect(writes.slice(0, 2)).toEqual(['user=u1', 'signedOut=null'])
    })

    it('a sign-in of another user between the two steps of the delete mark keeps that user able to refresh', async () => {
        const { tab, plainStorage } = browser()
        const keys = webSessionKeys(URL)
        const auth = tab()
        await auth.signIn('a', 'pw')
        const set = plainStorage.set.bind(plainStorage)
        plainStorage.set = async (key, value) => {
            // The whole sign-in of u2 in another tab lands after the delete read the user, before its `1`.
            if (key === keys.signedOut && value === ':deleted') {
                await set(keys.user, 'u2')
                await set(keys.signedOut, null)
            }
            await set(key, value)
        }
        await auth.deleteAccount()
        await written()
        expect(await plainStorage.get(keys.signedOut)).toBeNull()
        expect(await plainStorage.get(keys.user)).toBe('u2')
    })

    it('the second read of the delete mark leaves the mark of a sign-out of another user', async () => {
        const { tab, plainStorage } = browser()
        const keys = webSessionKeys(URL)
        const auth = tab()
        await auth.signIn('a', 'pw')
        const set = plainStorage.set.bind(plainStorage)
        plainStorage.set = async (key, value) => {
            await set(key, value)
            // u2 signed in, and its sign-out wrote its mark, before the delete read the user again.
            if (key === keys.signedOut && value === ':deleted') {
                await set(keys.user, 'u2')
                await set(keys.signedOut, 'u2')
            }
        }
        await auth.deleteAccount()
        await written()
        expect(await plainStorage.get(keys.signedOut)).toBe('u2')
    })

    it('a queue database with a server that is no URL is reported, and the others are deleted', async () => {
        const report = vi.fn()
        vi.stubGlobal('reportError', report)
        const bad = 'ferrobase-queue-v1:http://[:u1'
        const databases = stubDatabases([bad, `ferrobase-queue-v1:${WS_URL}:u1`])
        const { tab } = browser()
        const auth = tab()
        await auth.signIn('a', 'pw')
        await auth.deleteAccount()
        await written()
        expect(databases).toEqual(new Set([bad]))
        expect(report).toHaveBeenCalledTimes(1)
    })

    it('a session that ends before the delete answers still removes the kept writes of the user', async () => {
        try {
            const { server, tab } = browser()
            const auth = tab()
            await auth.signIn('a', 'pw')
            const session = stubSession()
            session.set(INFLIGHT_WRITES_KEY, inflight('u1', 'other'))
            // The server ends the sessions at a delete: the close of a socket can come before the answer.
            server.deleting = async () => {
                await authLinkOf(auth)?.sessionEnded(null)
            }
            await auth.deleteAccount()
            expect([...session.values()]).toEqual([inflight('other')])
        } finally {
            vi.unstubAllGlobals()
        }
    })

    it('a delete at a cold start removes the kept writes, though the session ends before the answer', async () => {
        try {
            const { server, tab, plainStorage } = browser()
            await tab().signIn('a', 'pw')
            const session = stubSession()
            session.set(INFLIGHT_WRITES_KEY, inflight('u1', 'other'))
            // No session answer came to this tab yet: the refresh of the delete brings the first one.
            const auth = tab()
            server.deleting = async () => {
                await authLinkOf(auth)?.sessionEnded(null)
            }
            await auth.deleteAccount()
            await written()
            expect([...session.values()]).toEqual([inflight('other')])
            expect(await plainStorage.get(deletedKey)).toBe(JSON.stringify([tagOf('u1')]))
        } finally {
            vi.unstubAllGlobals()
        }
    })

    it('a sign-in of another user while a delete has no answer keeps the writes, queues and session of that user', async () => {
        try {
            const { server, tab, plainStorage, stored } = browser()
            const auth = tab()
            await auth.signIn('a', 'pw')
            const session = stubSession()
            session.set(INFLIGHT_WRITES_KEY, inflight('u1', 'u2'))
            const databases = stubDatabases([`ferrobase-queue-v1:${WS_URL}:u1`, `ferrobase-queue-v1:${WS_URL}:u2`])
            server.deleting = async () => {
                server.next = answer('u2', 's2')
                await auth.signIn('b', 'pw')
            }
            await auth.deleteAccount()
            await written()
            expect([...session.values()]).toEqual([inflight('u2')])
            expect(databases).toEqual(new Set([`ferrobase-queue-v1:${WS_URL}:u2`]))
            expect([auth.state, auth.user?.id, auth.lastUserId]).toEqual(['signedIn', 'u2', 'u2'])
            expect(await plainStorage.get(deletedKey)).toBe(JSON.stringify([tagOf('u1')]))
            expect(holding(stored(), 'u1')).toEqual([])
            const later = tab()
            await later.start()
            expect(later.user?.id).toBe('u2')
        } finally {
            vi.unstubAllGlobals()
        }
    })

    // The delete starts after each number of microtasks of the sign-in of u2: one of them lets that sign-in end between
    // the read of u1's token and the step before the request. Each request must delete only what its bearer names.
    it('a delete takes the user and tag of the token that it sends, wherever the sign-in of another user stands', async () => {
        const wrong: number[] = []
        try {
            for (let ticks = 0; ticks < 200; ticks += 1) {
                const { server, fake, tab } = browser()
                const auth = tab()
                await auth.signIn('a', 'pw')
                const session = stubSession()
                session.set(INFLIGHT_WRITES_KEY, inflight('u1', 'u2'))
                server.next = answer('u2', 's2')
                const signing = auth.signIn('b', 'pw')
                for (let tick = 0; tick < ticks; tick += 1) await null
                await Promise.allSettled([auth.deleteAccount(), signing])
                await written()
                const bearer = fake.seen.find((request) => request.url.endsWith('/api/auth/me'))?.bearer
                const left = bearer === undefined ? inflight('u1', 'u2') : inflight(bearer === `Bearer ${answer('u1', 's1').accessToken}` ? 'u2' : 'u1')
                if ([...session.values()].join() !== left) wrong.push(ticks)
                vi.unstubAllGlobals()
            }
        } finally {
            vi.unstubAllGlobals()
        }
        expect(wrong).toEqual([])
    })

    it('a delete that answers while the sign-in of another user writes its stores does not drop that sign-in', async () => {
        try {
            const { server, tab, plainStorage } = browser()
            const auth = tab()
            await auth.signIn('a', 'pw')
            const session = stubSession()
            session.set(INFLIGHT_WRITES_KEY, inflight('u1', 'u2'))
            const set = plainStorage.set
            let release = () => {}
            let signing: Promise<unknown> = Promise.resolve()
            server.deleting = async () => {
                server.next = answer('u2', 's2')
                await new Promise<void>((reached) => {
                    plainStorage.set = async (key, value) => {
                        if (value === 'u2') {
                            plainStorage.set = set
                            await new Promise<void>((resolve) => {
                                release = resolve
                                reached()
                            })
                        }
                        return set(key, value)
                    }
                    signing = auth.signIn('b', 'pw')
                    signing.catch(() => undefined)
                })
                // The answer of the delete comes first; the write of the sign-in ends after it.
                setImmediate(() => release())
            }
            await auth.deleteAccount()
            await expect(signing).resolves.toBeDefined()
            expect([auth.state, auth.user?.id]).toEqual(['signedIn', 'u2'])
            expect([...session.values()]).toEqual([inflight('u2')])
        } finally {
            vi.unstubAllGlobals()
        }
    })

    it('a sign-out while a delete has no answer still removes the kept writes of the deleted user', async () => {
        try {
            const { server, tab, plainStorage, stored } = browser()
            const auth = tab()
            await auth.signIn('a', 'pw')
            const session = stubSession()
            session.set(INFLIGHT_WRITES_KEY, inflight('u1', 'other'))
            server.deleting = async () => {
                const result = await auth.signOut()
                await result.storage
            }
            await auth.deleteAccount()
            await written()
            expect([...session.values()]).toEqual([inflight('other')])
            expect(await plainStorage.get(deletedKey)).toBe(JSON.stringify([tagOf('u1')]))
            expect(holding(stored(), 'u1')).toEqual([])
            expect(auth.state).toBe('signedOut')
        } finally {
            vi.unstubAllGlobals()
        }
    })

    it('deleteAccount removes the writes of the user that the page kept in sessionStorage, and no other', async () => {
        const session = new Map<string, string>()
        vi.stubGlobal('sessionStorage', {
            getItem: (key: string) => session.get(key) ?? null,
            setItem: (key: string, value: string) => session.set(key, value),
            removeItem: (key: string) => session.delete(key),
        })
        try {
            const { tab } = browser()
            const auth = tab()
            await auth.signIn('a', 'pw')
            session.set(INFLIGHT_WRITES_KEY, inflight('other'))
            await auth.deleteAccount()
            expect([...session.values()]).toEqual([inflight('other')])
            await auth.signIn('a', 'pw')
            session.set(INFLIGHT_WRITES_KEY, inflight('u1', 'other'))
            await auth.deleteAccount()
            expect([...session.values()]).toEqual([inflight('other')])
            await auth.signIn('a', 'pw')
            session.set(INFLIGHT_WRITES_KEY, inflight('u1'))
            await auth.deleteAccount()
            expect([...session.values()]).toEqual([])
        } finally {
            vi.unstubAllGlobals()
        }
    })

    it('a delete still tells other tabs: the next refresh of a tab of the user ends it, with no request', async () => {
        const { server, fake, tab } = browser()
        server.next = answer('u1', 's1', Date.now() + 1000)
        const [first, second] = [tab(), tab()]
        await first.signIn('a', 'pw')
        await second.signIn('a', 'pw')
        server.next = answer('u1', 's1')
        await first.signIn('a', 'pw')
        await first.deleteAccount()
        await written()
        expect(await second.accessToken()).toBeNull()
        expect(second.state).toBe('signedOut')
        expect(fake.count('/api/auth/refresh')).toBe(0)
    })

    it('after a delete, another user signs in: a new start refreshes, and a tab of the deleted user gets user_changed', async () => {
        const { server, fake, tab, stored } = browser()
        const first = tab()
        await first.signIn('a', 'pw')
        server.next = answer('u1', 's2', Date.now() + 1000)
        const second = tab()
        await second.signIn('a', 'pw')
        await first.deleteAccount()
        server.next = answer('u2', 's3')
        await first.signIn('b', 'pw')
        await expect(second.fetch('/api/x')).rejects.toSatisfy(userChanged)
        const later = tab()
        await later.start()
        expect(later.user?.id).toBe('u2')
        expect(fake.count('/api/auth/refresh')).toBe(2)
        expect(holding(stored(), 'u1')).toEqual([])
    })

    it('a delete in a tab leaves the stores of another user, who signed in since, able to refresh', async () => {
        const { server, tab, stored } = browser()
        const first = tab()
        await first.signIn('a', 'pw')
        server.next = answer('u2', 's2')
        await tab().signIn('b', 'pw')
        await first.deleteAccount()
        await written()
        expect(holding(stored(), 'u1')).toEqual([])
        const later = tab()
        await later.start()
        expect(later.user?.id).toBe('u2')
    })

    it('a later sign-out in another tab of the deleted user writes no id', async () => {
        const { tab, stored } = browser()
        const [first, second] = [tab(), tab()]
        await first.signIn('a', 'pw')
        await second.signIn('a', 'pw')
        await first.deleteAccount()
        await written()
        const result = await second.signOut()
        await result.storage
        await result.server
        expect(holding(stored(), 'u1')).toEqual([])
    })
})

/**
 * A store with the order of the Android key store forced: a read ends one turn of the event loop after it starts, and
 * fails when its value changed in that time. `failGet` fails each read.
 */
function lateReadStorage() {
    const inner = memoryStorage()
    const control = { failGet: false }
    return {
        control,
        values: inner.values,
        async get(key: string) {
            if (control.failGet) throw new Error('E_CRYPTO_FAILED')
            const before = await inner.get(key)
            await new Promise<void>((resolve) => setImmediate(resolve))
            if ((await inner.get(key)) !== before) throw new Error('Empty key extracted!')
            return before
        },
        set: inner.set,
    }
}

describe('the kept writes of a connection with no queue', () => {
    afterEach(() => {
        vi.unstubAllGlobals()
    })

    /** A tab whose `sessionStorage` is the map that the test reads. */
    function tabOf(user: string) {
        const session = new Map<string, string>()
        vi.stubGlobal('sessionStorage', {
            getItem: (key: string) => session.get(key) ?? null,
            setItem: (key: string, value: string) => session.set(key, value),
            removeItem: (key: string) => session.delete(key),
        })
        const server = { next: answer(user, `s-${user}`) }
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(server.next),
            '/api/auth/me': () => json({ reassigned: {}, packages: {}, dryRun: false }),
        })
        const plainStorage = memoryStorage()
        const auth = createAuth({ url: URL, storage: memoryStorage(), plainStorage, fetch: fake.fetcher })
        return { auth, server, session, plainStorage }
    }

    const keysIn = (session: Map<string, string>, user: string) =>
        (JSON.parse(session.get(INFLIGHT_WRITES_KEY) ?? '[]') as { tag: string; writes: { key: string }[] }[])
            .filter((entry) => entry.tag === tagOf(user))
            .flatMap((entry) => entry.writes.map((write) => write.key))

    it('a write that 4005 cuts on a token-function connection is kept with the tag of its ready, and a delete of the account removes it', async () => {
        const { auth, session } = tabOf('u1')
        const sockets_ = sockets()
        const connection = connect({ url: WS_URL, auth: () => fakeToken('u1'), webSocketFactory: sockets_.factory, onStale: () => {} })
        connections.push(connection)
        const socket = await sockets_.until(1)
        await readyAs(socket, 'u1')
        const result = connection.write(insert('n')).catch(() => {})
        const frame = await socket.sentFrame((sent) => sent.t === 'write')
        socket.fireClose(4005)
        await result
        expect(JSON.parse(session.get(INFLIGHT_WRITES_KEY) ?? '[]')).toEqual([
            { url: WS_URL, tag: tagOf('u1'), writes: [{ key: frame.key, ops: frame.ops, sentUnder: READY_TIME }] },
        ])
        await auth.signIn('a', 'pw')
        await auth.deleteAccount()
        expect([...session.keys()]).toEqual([])
    })

    it('a sign-in of another user keeps the adopted write that has no answer', async () => {
        const { auth, server, session } = tabOf('u1')
        session.set(INFLIGHT_WRITES_KEY, JSON.stringify([{ url: WS_URL, tag: tagOf('u1'), writes: [{ key: 'k', ops: insert('n'), sentUnder: READY_TIME }] }]))
        await auth.signIn('a', 'pw')
        const { connection, fake } = opened(auth)
        const socket = await fake.until(1)
        await readyAs(socket, 'u1')
        await socket.sentFrame((frame) => frame.t === 'write' && frame.key === 'k')
        server.next = answer('u2', 's2')
        await auth.signIn('b', 'pw')
        expect(connection.status()).toBe('closed')
        expect(keysIn(session, 'u1')).toEqual(['k'])
    })
})

describe('a sign-out and the read of its refresh token (G141)', () => {
    // `signedIn`: the life of the access token in memory, or null for an auth object that only has the stored token (an
    // entry that is not the current one).
    async function native(signedIn: number | null) {
        const bodies: [string, unknown][] = []
        const record = (answered: () => unknown) => (path: string, init: RequestInit | undefined) => {
            bodies.push([path, JSON.parse(String(init?.body))])
            return json(answered())
        }
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(answer('A', 's1', Date.now() + (signedIn ?? HOUR))),
            '/api/auth/refresh': record(() => answer('A', 's1')),
            '/api/auth/sign-out': record(() => ({})),
            '/api/auth/sign-out-all': record(() => ({})),
        })
        const storage = lateReadStorage()
        if (signedIn === null) await storage.set(keysOf(URL).refresh, 'fb_rt_s1')
        const auth = createAuth({ url: URL, storage, plainStorage: memoryStorage(), fetch: fake.fetcher })
        if (signedIn !== null) await auth.signIn('a', 'pw')
        return { auth, storage, fake, bodies }
    }

    const signOut = (auth: Auth) => auth.signOut()
    const signOutAll = (auth: Auth) => auth.signOutAll()
    const one: [string, unknown][] = [['/api/auth/sign-out', { refreshToken: 'fb_rt_s1' }]]
    const all: [string, unknown][] = [
        ['/api/auth/refresh', { refreshToken: 'fb_rt_s1' }],
        ['/api/auth/sign-out-all', { apiTokens: false }],
    ]
    // With a known user, a sign-out first asks with a refresh whose session the stored token is.
    const checked: [string, unknown][] = [['/api/auth/refresh', { refreshToken: 'fb_rt_s1' }], ...one]
    const cases: [string, number | null, typeof signOut, [string, unknown][]][] = [
        ['signOut with a live token', HOUR, signOut, checked],
        ['signOut with an expired token', 1_000, signOut, checked],
        ['signOutAll with no token', null, signOutAll, all],
        ['signOutAll with an expired token', 1_000, signOutAll, all],
    ]
    // An entry that is not current has only the stored token, of a user that it does not know.
    const notCurrent: (typeof cases)[number] = ['signOut of an entry that is not current', null, signOut, []]

    it.each(cases)('%s: the server call goes out, and the token is deleted', async (_name, signedIn, call, sent) => {
        const { auth, storage, bodies } = await native(signedIn)
        const result = await call(auth)
        expect(await result.server).toEqual({ serverEnded: true, error: null })
        expect(bodies).toEqual(sent)
        expect((await result.storage).stored).toBe(true)
        expect([...storage.values.keys()]).toEqual([])
    })

    it('signOut of an entry that is not current: no R4 goes with a token of a user that it does not know, and the token is deleted', async () => {
        const { auth, storage, bodies } = await native(null)
        const result = await auth.signOut()
        const server = await result.server
        expect([server.serverEnded, server.error?.code]).toEqual([false, 'signed_out'])
        expect(bodies).toEqual([])
        expect((await result.storage).stored).toBe(true)
        expect([...storage.values.keys()]).toEqual([])
    })

    it.each([...cases, notCurrent])('%s, the read fails: nothing is sent, the server result says storage, the token is deleted', async (_name, signedIn, call) => {
        const { auth, storage, fake } = await native(signedIn)
        storage.control.failGet = true
        const sentBefore = fake.seen.length
        const result = await call(auth)
        const server = await result.server
        expect([server.serverEnded, server.error?.code]).toEqual([false, 'storage'])
        expect(fake.seen.length).toBe(sentBefore)
        expect((await result.storage).stored).toBe(true)
        expect([...storage.values.keys()]).toEqual([])
    })

    it('signOutAll with a read that never ends: storage, nothing is sent, and the delete waits for the read', async () => {
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
        try {
            const inner = memoryStorage()
            await inner.set(keysOf(URL).refresh, 'fb_rt_s1')
            const events: string[] = []
            const storage = {
                get: () => {
                    events.push('read starts')
                    return new Promise<string | null>(() => undefined)
                },
                set: (key: string, value: string | null) => {
                    events.push(`set ${value}`)
                    return inner.set(key, value)
                },
            }
            const fake = fakeFetch({})
            const auth = createAuth({ url: URL, storage, plainStorage: memoryStorage(), fetch: fake.fetcher, storageTimeoutMs: 1_000 })
            const result = await auth.signOutAll()
            await vi.advanceTimersByTimeAsync(999)
            expect(events).toEqual(['read starts'])
            await vi.advanceTimersByTimeAsync(1)
            expect((await result.server).error?.code).toBe('storage')
            expect(fake.seen).toEqual([])
            expect((await result.storage).stored).toBe(true)
            expect(events).toEqual(['read starts', 'set null'])
            expect([...inner.values.keys()]).toEqual([])
        } finally {
            vi.useRealTimers()
        }
    })

    it('a read that never ends: the server result says storage, and the token is then deleted', async () => {
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
        try {
            const inner = memoryStorage()
            await inner.set(keysOf(URL).refresh, 'fb_rt_s1')
            const storage = { get: () => new Promise<string | null>(() => undefined), set: inner.set }
            const fake = fakeFetch({})
            const auth = createAuth({ url: URL, storage, plainStorage: memoryStorage(), fetch: fake.fetcher, storageTimeoutMs: 1_000 })
            const result = await auth.signOut()
            // The product's timeout.
            await vi.advanceTimersByTimeAsync(1_000)
            expect((await result.server).error?.code).toBe('storage')
            expect(fake.seen).toEqual([])
            expect((await result.storage).stored).toBe(true)
            expect([...inner.values.keys()]).toEqual([])
        } finally {
            vi.useRealTimers()
        }
    })
})

/**
 * A store that records when each call starts and ends. A read or a write ends when its gate (`gates`, in the order of
 * the calls) resolves; a call with no gate never ends.
 */
function gatedStorage(gates: (Promise<void> | null)[]) {
    const events: string[] = []
    let calls = 0
    const call = async (name: string) => {
        const gate = gates[calls]
        calls += 1
        events.push(`${name} starts`)
        if (gate === null || gate === undefined) await new Promise<never>(() => undefined)
        await gate
        events.push(`${name} ends`)
    }
    return {
        events,
        get: async (key: string) => {
            await call(`get ${key}`)
            return null
        },
        set: (key: string, value: string | null) => call(`set ${key} ${value}`),
    }
}

/** How `call` ended: `pending` while it did not. */
function outcomeOf(call: Promise<unknown>) {
    const outcome = { now: 'pending' }
    call.then(
        () => {
            outcome.now = 'done'
        },
        (error: unknown) => {
            outcome.now = error instanceof FerrobaseError ? error.code : String(error)
        }
    )
    return outcome
}

describe('the order of the calls of one key (G141)', () => {
    afterEach(() => {
        vi.useRealTimers()
    })

    const ordered = (gates: (Promise<void> | null)[]) => {
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
        const store = gatedStorage(gates)
        return { events: store.events, storage: keyOrdered(store, inKeyOrder(1_000)) }
    }

    it('a call of an idle key starts at once, also while a call of another key runs', () => {
        const { events, storage } = ordered([null, null])
        void storage.get('a')
        void storage.set('b', 'x')
        expect(events).toEqual(['get a starts', 'set b x starts'])
    })

    it('behind a call that hangs, the later calls still run one at a time, in order', async () => {
        const second = deferred<void>()
        const third = deferred<void>()
        const { events, storage } = ordered([null, second.promise, third.promise, Promise.resolve()])
        void storage.get('a')
        await vi.advanceTimersByTimeAsync(500)
        const read = outcomeOf(storage.get('a'))
        const write = outcomeOf(storage.set('a', 'x'))
        const last = outcomeOf(storage.get('a'))
        // The hung call is passed by 1000 ms after its start.
        await vi.advanceTimersByTimeAsync(500)
        expect(events).toEqual(['get a starts', 'get a starts'])
        second.resolve()
        await vi.advanceTimersByTimeAsync(0)
        expect(events.slice(2)).toEqual(['get a ends', 'set a x starts'])
        third.resolve()
        await vi.advanceTimersByTimeAsync(0)
        expect(events.slice(4)).toEqual(['set a x ends', 'get a starts', 'get a ends'])
        expect([read.now, write.now, last.now]).toEqual(['done', 'done', 'done'])
    })

    it('a queued call does not fail because it waited: the time limit of the call before it counts from its start', async () => {
        const second = deferred<void>()
        const { events, storage } = ordered([null, second.promise, Promise.resolve(), Promise.resolve()])
        void storage.get('a')
        await vi.advanceTimersByTimeAsync(500)
        const read = outcomeOf(storage.get('a'))
        const write = outcomeOf(storage.set('a', 'x'))
        const last = outcomeOf(storage.get('a'))
        // More than one time limit after each queued call was asked, while the call after the hung one still runs.
        await vi.advanceTimersByTimeAsync(1_000)
        expect(events).toEqual(['get a starts', 'get a starts'])
        expect([read.now, write.now, last.now]).toEqual(['pending', 'pending', 'pending'])
        second.resolve()
        await vi.advanceTimersByTimeAsync(0)
        expect(events.slice(2)).toEqual(['get a ends', 'set a x starts', 'set a x ends', 'get a starts', 'get a ends'])
        expect([read.now, write.now, last.now]).toEqual(['done', 'done', 'done'])
    })

    it('each of two hung calls is passed by one time limit after its own start', async () => {
        const { events, storage } = ordered([null, null, Promise.resolve(), Promise.resolve()])
        void storage.get('a')
        void storage.set('a', 'hung')
        const write = outcomeOf(storage.set('a', 'x'))
        const read = outcomeOf(storage.get('a'))
        await vi.advanceTimersByTimeAsync(1_999)
        expect(events).toEqual(['get a starts', 'set a hung starts'])
        expect([write.now, read.now]).toEqual(['pending', 'pending'])
        await vi.advanceTimersByTimeAsync(1)
        expect(events.slice(2)).toEqual(['set a x starts', 'set a x ends', 'get a starts', 'get a ends'])
        expect([write.now, read.now]).toEqual(['done', 'done'])
    })
})

describe('a sign-out behind slow or hung calls of the key store (G141)', () => {
    afterEach(() => {
        vi.useRealTimers()
    })

    /** A store whose reads take `readMs`, or never end while `hang`. `most` is the most reads that ran at one time. */
    function slowReads(readMs: number) {
        const inner = memoryStorage()
        const reads = { hang: false, started: 0, running: 0, most: 0 }
        return {
            reads,
            values: inner.values,
            async get(key: string) {
                if (key !== keysOf(URL).refresh) return inner.get(key)
                reads.started += 1
                if (reads.hang) return new Promise<string | null>(() => undefined)
                reads.running += 1
                reads.most = Math.max(reads.most, reads.running)
                await new Promise<void>((resolve) => setTimeout(resolve, readMs))
                reads.running -= 1
                return inner.get(key)
            },
            set: inner.set,
        }
    }

    it('healthy reads slower than half the time limit: each sign-out gets its read', async () => {
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
        const bodies: unknown[] = []
        const fake = fakeFetch({
            '/api/auth/sign-out': (_path, init) => {
                bodies.push(JSON.parse(String(init?.body)))
                return json({})
            },
        })
        const storage = slowReads(600)
        await storage.set(keysOf(URL).refresh, 'fb_rt_s1')
        const auth = createAuth({ url: URL, storage, plainStorage: memoryStorage(), fetch: fake.fetcher, storageTimeoutMs: 1_000 })
        // The third read waits for two reads: longer than the time limit of one call. A read that timed out gives
        // `storage`; a read that came gives the token of a user that this entry does not know, so nothing is sent.
        const results = await Promise.all([auth.signOut(), auth.signOut(), auth.signOut()])
        await vi.advanceTimersByTimeAsync(1_800)
        for (const result of results) {
            const server = await result.server
            expect([server.serverEnded, server.error?.code]).toEqual([false, 'signed_out'])
            expect((await result.storage).stored).toBe(true)
        }
        expect(storage.reads.started).toBe(3)
        expect(bodies).toEqual([])
        expect(storage.reads.most).toBe(1)
        expect([...storage.values.keys()]).toEqual([])
    })

    it('three hung reads, then a sign-in: it succeeds after three time limits, one read at a time', async () => {
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
        let sessions = 0
        const fake = fakeFetch({
            '/api/auth/sign-in': () => {
                sessions += 1
                return json(answer('A', `s${sessions}`))
            },
        })
        const storage = slowReads(0)
        const auth = createAuth({ url: URL, storage, plainStorage: memoryStorage(), fetch: fake.fetcher, storageTimeoutMs: 1_000 })
        await auth.signIn('a', 'pw')
        storage.reads.hang = true
        // Each sign-out reads the refresh token.
        await Promise.all([auth.signOut(), auth.signOut(), auth.signOut()])
        const signIn = outcomeOf(auth.signIn('a', 'pw'))
        for (const started of [1, 2, 3]) {
            expect(storage.reads.started).toBe(started)
            await vi.advanceTimersByTimeAsync(999)
            expect([storage.reads.started, signIn.now]).toEqual([started, 'pending'])
            await vi.advanceTimersByTimeAsync(1)
        }
        expect(signIn.now).toBe('done')
        expect(storage.values.get(keysOf(URL).refresh)).toBe('fb_rt_s2')
    })
})

/**
 * A store that does not order its calls, and records when each starts and ends. The first write of `lateValue` is held
 * until `late` resolves; a read is held while `read` is set.
 */
function recordingStorage(lateValue: string) {
    const inner = memoryStorage()
    const events: string[] = []
    const late = deferred<void>()
    const writing = deferred<void>()
    const control = { read: null as { started: () => void; end: Promise<void> } | null }
    let held = false
    return {
        events,
        late,
        writing,
        control,
        async get(key: string) {
            const hold = control.read
            control.read = null
            const value = await inner.get(key)
            if (hold !== null) {
                events.push('read starts')
                hold.started()
                await hold.end
                events.push('read ends')
            }
            return value
        },
        async set(key: string, value: string | null) {
            if (value === lateValue && !held) {
                held = true
                writing.resolve()
                await late.promise
            }
            events.push(`set ${value}`)
            await inner.set(key, value)
        },
    }
}

describe('the repair of a late write (G141)', () => {
    afterEach(() => {
        vi.useRealTimers()
    })

    it('a repair that lands late is repaired again: a removal that reported stored is never undone', async () => {
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
        let sessions = 0
        const fake = fakeFetch({
            '/api/auth/sign-in': () => {
                sessions += 1
                return json(answer('A', `s${sessions}`))
            },
        })
        const inner = memoryStorage()
        // While `hold`, a write of the refresh token lands only when the test calls it.
        const control = { hold: false, held: [] as (() => Promise<void>)[] }
        const storage = {
            get: inner.get,
            set(key: string, value: string | null): Promise<void> {
                if (!control.hold || key !== keysOf(URL).refresh) return inner.set(key, value)
                control.hold = false
                const gate = deferred<void>()
                const landed = gate.promise.then(() => inner.set(key, value))
                control.held.push(() => {
                    gate.resolve()
                    return landed
                })
                return landed
            },
        }
        const land = async (index: number) => {
            await control.held[index]?.()
            await vi.advanceTimersByTimeAsync(0)
        }
        const auth = createAuth({ url: URL, storage, plainStorage: memoryStorage(), fetch: fake.fetcher, storageTimeoutMs: 1_000 })
        // The first write of a token hangs; the second one, of a later sign-in, is kept.
        control.hold = true
        const first = outcomeOf(auth.signIn('a', 'pw'))
        await vi.advanceTimersByTimeAsync(1_000)
        expect(first.now).toBe('storage')
        await auth.signIn('a', 'pw')
        // The first write lands; its repair hangs.
        control.hold = true
        await land(0)
        expect(control.held.length).toBe(2)
        const result = await auth.signOut()
        await vi.advanceTimersByTimeAsync(1_000)
        expect((await result.storage).stored).toBe(true)
        expect([...inner.values.keys()]).toEqual([])
        await land(1)
        expect([...inner.values.keys()]).toEqual([])
    })

    it('a sign-out during the write of a new token reads it after that write, and sends R3 with it', async () => {
        const bodies: unknown[] = []
        const refreshes: unknown[] = []
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(answer('A', 's1', Date.now() + 1_000)),
            '/api/auth/refresh': (_path, init) => {
                refreshes.push(JSON.parse(String(init?.body)))
                return json({ ...answer('A', 's1'), refreshToken: 'fb_rt_s1_2' })
            },
            '/api/auth/sign-out': (_path, init) => {
                bodies.push(JSON.parse(String(init?.body)))
                return json({})
            },
        })
        const storage = recordingStorage('fb_rt_s1_2')
        const auth = createAuth({ url: URL, storage, plainStorage: memoryStorage(), fetch: fake.fetcher })
        await auth.signIn('a', 'pw')
        const refreshed = auth.accessToken()
        await storage.writing.promise
        const result = await auth.signOut()
        storage.late.resolve()
        await refreshed
        expect((await result.server).serverEnded).toBe(true)
        // The R3 of the sign-out has the token that it read. R4 has the token that this process kept in memory at the
        // call: R4 ends a session with a refresh token of any generation of it.
        expect(refreshes).toEqual([{ refreshToken: 'fb_rt_s1' }, { refreshToken: 'fb_rt_s1_2' }])
        expect(bodies).toEqual([{ refreshToken: 'fb_rt_s1' }])
        expect((await result.storage).stored).toBe(true)
        expect(await storage.get(keysOf(URL).refresh)).toBeNull()
    })

    it.each([0, -1, 1.5, Number.NaN, Number.POSITIVE_INFINITY, 2 ** 31])('createAuth refuses a storageTimeoutMs of %s', (storageTimeoutMs) => {
        expect(() => createAuth({ url: URL, storageTimeoutMs })).toThrow(TypeError)
        expect(() => createAuth({ url: URL, storageTimeoutMs })).toThrow('storageTimeoutMs')
    })

    it('createAuth takes the ends of the range of storageTimeoutMs', () => {
        for (const storageTimeoutMs of [1, 2 ** 31 - 1]) {
            expect(() => createAuth({ url: URL, plainStorage: memoryStorage(), storageTimeoutMs })).not.toThrow()
        }
    })

    it('a read while a late write can still land does not take the value from the store (G153)', async () => {
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
        const sent: unknown[] = []
        const fake = fakeFetch({
            '/api/auth/sign-in': () => json(answer('A', 's1', Date.now() + 1_000)),
            '/api/auth/refresh': (_path, init) => {
                sent.push(JSON.parse(String(init?.body)))
                return json({ ...answer('A', 's1'), refreshToken: `fb_rt_s1_${sent.length + 1}` })
            },
        })
        const storage = recordingStorage('fb_rt_s1_2')
        const auth = createAuth({ url: URL, storage, plainStorage: memoryStorage(), fetch: fake.fetcher, storageTimeoutMs: 1_000 })
        await auth.signIn('a', 'pw')
        const first = auth.accessToken().catch(() => null)
        await storage.writing.promise
        await vi.advanceTimersByTimeAsync(1_000)
        await first
        // A later write of the key, then a read while the late write can still land.
        await auth.signIn('a', 'pw')
        let reads = 0
        storage.control.read = { started: () => (reads += 1), end: Promise.resolve() }
        await auth.accessToken()
        expect(reads).toBe(0)
        expect(sent.at(-1)).toEqual({ refreshToken: 'fb_rt_s1' })
        storage.events.length = 0
        storage.late.resolve()
        await settle()
        expect(storage.events).toEqual(['set fb_rt_s1_2', 'set fb_rt_s1_3'])
    })
})
