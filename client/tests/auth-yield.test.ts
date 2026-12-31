// G175: on web a sign-in does not wait behind a held refresh or sign-out of any tab. It aborts the held request of its
// own `Auth`, and asks each other `Auth` of the origin to give way through the BroadcastChannel `YIELD_CHANNEL`. Two
// `createAuth` objects with one `plainStorage` are two tabs of one browser: Node has `navigator.locks` and
// `BroadcastChannel` between two objects of one thread. Each wait is on an event of the fake `fetch`.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createAuth, YIELD_CHANNEL } from '../src/auth/index.ts'
import { FerrobaseError } from '../src/index.ts'
import { memoryStorage } from './auth-server.ts'
import { tagOf } from './fake-socket.ts'

const URL = 'https://srv.test'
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

/** An answer of a route: a response now or later, `held` (no answer), or `deaf` (an answer that ignores the abort). */
type Route = () => Response | Promise<Response> | 'held' | { deaf: Promise<Response> }

/** Rejects as `fetch` does at an abort. React Native's signal has no `reason` to give. */
const abortError = () => new DOMException('This operation was aborted', 'AbortError')

/**
 * The ends of the held requests of the test that runs. A test that failed leaves none: a held request would keep the Web
 * Lock of the refresh, which is of the whole process, from the tests after it.
 */
const heldEnds = new Set<() => void>()
afterEach(() => {
    for (const end of [...heldEnds]) end()
    heldEnds.clear()
})

/**
 * The `fetch` of one tab. It records `sent <path>` at each request, and `aborted <path>` at the abort of its signal, in
 * `events`. A request rejects at its abort, as `fetch` does, unless its route is `deaf`.
 */
function tabFetch(routes: Record<string, Route>) {
    const events: string[] = []
    const waiters = new Set<() => void>()
    const record = (event: string) => {
        events.push(event)
        for (const waiter of [...waiters]) waiter()
    }
    const fetcher = (async (input: string | URL | Request, init?: RequestInit) => {
        const url = typeof input === 'string' ? input : input instanceof globalThis.URL ? input.href : input.url
        const path = new globalThis.URL(url).pathname
        record(`sent ${path}`)
        const route = routes[path]
        const result = route === undefined ? json({}) : route()
        if (typeof result === 'object' && 'deaf' in result) return result.deaf
        const signal = init?.signal
        return new Promise<Response>((resolve, reject) => {
            const abort = () => {
                record(`aborted ${path}`)
                reject(abortError())
            }
            if (signal?.aborted) {
                abort()
                return
            }
            signal?.addEventListener('abort', abort, { once: true })
            const end = () => reject(new TypeError('fetch failed (the test ended)'))
            heldEnds.add(end)
            if (result !== 'held') Promise.resolve(result).then(resolve, reject).finally(() => heldEnds.delete(end))
        })
    }) as typeof fetch
    return {
        fetcher,
        events,
        sent: () => events.filter((event) => event.startsWith('sent ')).map((event) => event.slice('sent '.length)),
        count: (path: string) => events.filter((event) => event === `sent ${path}`).length,
        /** Resolves when `event` is in `events`. */
        until: (event: string) =>
            new Promise<void>((resolve) => {
                const check = () => {
                    if (!events.includes(event)) return
                    waiters.delete(check)
                    resolve()
                }
                waiters.add(check)
                check()
            }),
    }
}

/** One tab: an `Auth` of the shared `plainStorage`, and its fake `fetch`. */
function tab(routes: Record<string, Route>, plainStorage: ReturnType<typeof memoryStorage>) {
    const fake = tabFetch(routes)
    const storage = memoryStorage()
    const auth = createAuth({ url: URL, storage, plainStorage, fetch: fake.fetcher })
    return { auth, fake, storage }
}

/** The rejection of `call`, or null when it resolved. */
const outcomeOf = (call: Promise<unknown>) =>
    call.then(
        () => null,
        (error: unknown) => error
    )

/** A route whose first answer is `first`, and whose later answers are `later`. */
function firstThen(first: Route, later: Route): Route {
    let calls = 0
    return () => {
        calls += 1
        return calls === 1 ? first() : later()
    }
}

const SIGN_IN = '/api/auth/sign-in'
const REFRESH = '/api/auth/refresh'
const SIGN_OUT = '/api/auth/sign-out'
const SIGN_OUT_ALL = '/api/auth/sign-out-all'

describe('web: a sign-in gives way to no held request (G175)', () => {
    beforeEach(() => {
        vi.stubGlobal('document', {})
    })

    afterEach(() => {
        vi.unstubAllGlobals()
    })

    it('same tab: a sign-in aborts the held sign-out-all, and its request goes after the abort', async () => {
        let next = answer('A', 's1')
        const { auth, fake } = tab({ [SIGN_IN]: () => json(next), [REFRESH]: () => json(answer('A', 's1')), [SIGN_OUT_ALL]: () => 'held' }, memoryStorage())
        await auth.signIn('a', 'pw')
        fake.events.length = 0
        const result = await auth.signOutAll()
        await fake.until(`sent ${SIGN_OUT_ALL}`)
        next = answer('A', 's2')
        await auth.signIn('a', 'pw')
        // The R3 first: a sign-out of a known user tells whose the cookie is before R5.
        expect(fake.events).toEqual([`sent ${REFRESH}`, `sent ${SIGN_OUT_ALL}`, `aborted ${SIGN_OUT_ALL}`, `sent ${SIGN_IN}`])
        expect(auth.state).toBe('signedIn')
        expect(await result.server).toEqual({ serverEnded: false, error: expect.objectContaining({ code: 'aborted' }) })
    })

    it('other tab: a sign-in aborts the held refresh of another tab; that refresh rejects as the network does and starts no wait', async () => {
        const plainStorage = memoryStorage()
        const a = tab({ [SIGN_IN]: () => json(answer('A', 's1', Date.now() + 1000)), [REFRESH]: firstThen(() => 'held', () => json(answer('A', 's1'))) }, plainStorage)
        await a.auth.signIn('a', 'pw')
        const call = outcomeOf(a.auth.accessToken())
        await a.fake.until(`sent ${REFRESH}`)
        const b = tab({ [SIGN_IN]: () => json(answer('A', 's2')) }, plainStorage)
        await b.auth.signIn('a', 'pw')
        const error = await call
        expect(error).toBeInstanceOf(TypeError)
        expect(error).not.toBeInstanceOf(FerrobaseError)
        expect(a.fake.events).toContain(`aborted ${REFRESH}`)
        expect(a.auth.state).toBe('signedIn')
        expect(b.auth.state).toBe('signedIn')
        // No back-off wait: the next call sends R3 at once, with no step of the clock.
        const before = a.fake.count(REFRESH)
        expect(await a.auth.accessToken()).toEqual(expect.any(String))
        expect(a.fake.count(REFRESH)).toBe(before + 1)
    })

    it('each shared caller of a refresh that gave way gets the same TypeError', async () => {
        const plainStorage = memoryStorage()
        const a = tab({ [SIGN_IN]: () => json(answer('A', 's1', Date.now() + 1000)), [REFRESH]: () => 'held' }, plainStorage)
        await a.auth.signIn('a', 'pw')
        const calls = [0, 1, 2].map(() => outcomeOf(a.auth.accessToken()))
        await a.fake.until(`sent ${REFRESH}`)
        const b = tab({ [SIGN_IN]: () => json(answer('A', 's2')) }, plainStorage)
        await b.auth.signIn('a', 'pw')
        const [first, second, third] = await Promise.all(calls)
        expect(first).toBeInstanceOf(TypeError)
        expect(second).toBe(first)
        expect(third).toBe(first)
        expect(a.fake.count(REFRESH)).toBe(1)
    })

    it('a queued sign-out that saw a yield gives way and sends nothing', async () => {
        const plainStorage = memoryStorage()
        // B is made first. Node gives a message of the channel to its objects in the order in which they were made, and
        // runs the work of each handler before the next one: when A gets it first, the release of its lock grants the
        // lock to B before B has the message. Chromium gives B the message first (checked with three pages and a held
        // lock, 20 runs out of 20), as the message left before the release.
        const b = tab({ [SIGN_IN]: () => json(answer('A', 's2')), [SIGN_OUT_ALL]: () => new Response(null, { status: 204 }) }, plainStorage)
        const a = tab({ [SIGN_IN]: () => json(answer('A', 's1', Date.now() + 1000)), [REFRESH]: () => 'held' }, plainStorage)
        await a.auth.signIn('a', 'pw')
        await b.auth.signIn('a', 'pw')
        b.fake.events.length = 0
        const held = outcomeOf(a.auth.accessToken())
        await a.fake.until(`sent ${REFRESH}`)
        // The server call of this sign-out asks for the lock at once, behind the R3 of A.
        const left = await b.auth.signOutAll()
        const c = tab({ [SIGN_IN]: () => json(answer('A', 's3')) }, plainStorage)
        await c.auth.signIn('a', 'pw')
        expect((await left.server).error?.code).toBe('aborted')
        expect(b.fake.sent()).toEqual([])
        expect(c.auth.state).toBe('signedIn')
        expect(await held).toBeInstanceOf(TypeError)
    })

    it("a sign-out does not abort a sign-out: one behind another tab's held sign-out is sent and confirmed", async () => {
        const plainStorage = memoryStorage()
        const release = deferred<Response>()
        const a = tab({ [SIGN_IN]: () => json(answer('A', 's1')), [SIGN_OUT_ALL]: () => release.promise }, plainStorage)
        const b = tab(
            { [SIGN_IN]: () => json(answer('A', 's2')), [REFRESH]: () => json(answer('A', 's2')), [SIGN_OUT]: () => new Response(null, { status: 204 }) },
            plainStorage
        )
        await a.auth.signIn('a', 'pw')
        await b.auth.signIn('a', 'pw')
        const all = await a.auth.signOutAll()
        await a.fake.until(`sent ${SIGN_OUT_ALL}`)
        const one = await b.auth.signOut()
        expect(a.fake.events).not.toContain(`aborted ${SIGN_OUT_ALL}`)
        release.resolve(new Response(null, { status: 204 }))
        expect(await all.server).toEqual({ serverEnded: true, error: null })
        expect(await one.server).toEqual({ serverEnded: true, error: null })
        expect(a.fake.events).not.toContain(`aborted ${SIGN_OUT_ALL}`)
        const sent = b.fake.events.filter((event) => event === `sent ${REFRESH}` || event === `sent ${SIGN_OUT}`)
        expect(sent).toEqual([`sent ${REFRESH}`, `sent ${SIGN_OUT}`])
    })

    it.each([
        ['the session answer of s1', () => json({ ...answer('A', 's1'), refreshToken: 'fb_rt_late' })],
        ['401 invalid_refresh', () => json({ error: { code: 'invalid_refresh', message: 'no session' } }, 401)],
    ])('a late answer of an aborted refresh changes nothing: %s', async (_name, late) => {
        const held = deferred<Response>()
        let next = answer('A', 's1', Date.now() + 1000)
        const { auth, fake, storage } = tab({ [SIGN_IN]: () => json(next), [REFRESH]: () => ({ deaf: held.promise }) }, memoryStorage())
        await auth.signIn('a', 'pw')
        const states: string[] = []
        auth.subscribe(() => states.push(auth.state))
        const call = auth.accessToken()
        await fake.until(`sent ${REFRESH}`)
        next = answer('A', 's2')
        const entering = auth.signIn('a', 'pw')
        // The answer comes after the abort, as one that the network had already given.
        held.resolve(late())
        await entering
        // The call of the session before gets no token of the new one.
        expect(await call).toBeNull()
        expect(auth.state).toBe('signedIn')
        expect(auth.session?.id).toBe('s2')
        expect(states).not.toContain('signedOut')
        expect(storage.sets).not.toContain('fb_rt_late')
        expect([...storage.values.values()]).toEqual(['fb_rt_s2'])
    })
})

describe('without a document (React Native)', () => {
    afterEach(() => {
        vi.unstubAllGlobals()
    })

    it('a sign-in posts no yield and aborts nothing', async () => {
        // Each message that a channel of YIELD_CHANNEL posts, also of a channel that the client opens.
        const posted: unknown[] = []
        const Real = globalThis.BroadcastChannel
        class Recording extends Real {
            override postMessage(message: unknown): void {
                if (this.name === YIELD_CHANNEL) posted.push(message)
                super.postMessage(message)
            }
        }
        vi.stubGlobal('BroadcastChannel', Recording)
        const release = deferred<Response>()
        let next = answer('A', 's1', Date.now() + 1000)
        const { auth, fake } = tab({ [SIGN_IN]: () => json(next), [REFRESH]: () => release.promise }, memoryStorage())
        await auth.signIn('a', 'pw')
        const call = auth.accessToken()
        await fake.until(`sent ${REFRESH}`)
        next = answer('A', 's2')
        await auth.signIn('a', 'pw')
        expect(fake.events).not.toContain(`aborted ${REFRESH}`)
        expect(posted).toEqual([])
        release.resolve(json(answer('A', 's1')))
        // The sign-in came while the refresh ran: its answer is dropped.
        expect(await call).toBeNull()
        expect(auth.session?.id).toBe('s2')
    })
})
