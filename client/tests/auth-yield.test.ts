// G175: on web a sign-in does not wait behind a held refresh or sign-out of any tab. It aborts the held request of its
// own `Auth`, and asks each other `Auth` of the origin to give way through the BroadcastChannel `YIELD_CHANNEL`. Two
// `createAuth` objects with one `plainStorage` are two tabs of one browser: Node has `navigator.locks` and
// `BroadcastChannel` between two objects of one thread. Each wait is on an event of the fake `fetch`, of a channel or of
// a lock. The 2 s steal is driven by fake timers.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { type Auth, createAuth, REFRESH_LOCK, SIGN_IN_STEAL_MS, YIELD_CHANNEL } from '../src/auth/index.ts'
import { cookieLock } from '../src/auth/refresh.ts'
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
        session: { id: session, kind: 'user' as const, mfa: false, provedAt: 0, package: null, reason: null },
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
 * `events` (of this tab) and in `log` (of the tabs that share it). A request rejects at its abort, as `fetch` does,
 * unless its route is `deaf`.
 */
function tabFetch(routes: Record<string, Route>, log: string[]) {
    const events: string[] = []
    const waiters = new Set<() => void>()
    const record = (event: string) => {
        events.push(event)
        log.push(event)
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
function tab(routes: Record<string, Route>, plainStorage: ReturnType<typeof memoryStorage>, log: string[] = []) {
    const fake = tabFetch(routes, log)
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
        vi.restoreAllMocks()
    })

    it('a sign-in whose work throws synchronously rejects with that error', async () => {
        const failure = new Error('the work failed')
        let settled: unknown = 'pending'
        void cookieLock({ onWaiting: () => {} })
            .signIn(() => {
                throw failure
            })
            .catch((error: unknown) => {
                settled = error
            })
        // Not a wait on the lock: Node keeps the lock held when a callback throws synchronously, so that would hang here.
        await new Promise((done) => setImmediate(done))
        expect(settled).toBe(failure)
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
        await signedIn(a.auth)
        await signedIn(b.auth)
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

    it('a yield that comes late aborts no request that started after its post: that sign-out is sent and confirmed', async () => {
        const plainStorage = memoryStorage()
        // R4 of B waits until B has the yield: the yield comes while the request is in flight.
        const release = deferred<void>()
        const b = tab(
            {
                [SIGN_IN]: () => json(answer('A', 's1')),
                [REFRESH]: () => json(answer('A', 's1')),
                [SIGN_OUT]: () => release.promise.then(() => new Response(null, { status: 204 })),
            },
            plainStorage
        )
        await b.auth.signIn('a', 'pw')
        b.fake.events.length = 0
        const c = tab({ [SIGN_IN]: () => json(answer('A', 's2')) }, plainStorage)
        // The probe is made after B: Node gives it the message after B.
        const seenByB = nextYield()
        const entering = c.auth.signIn('a', 'pw')
        // The yield is posted; it comes to B in a later task. The sign-out starts before that, 1 ms after the post: in
        // the same ms, the yield aborts it (the fail-safe of equal times).
        const now = Date.now.bind(Date)
        vi.spyOn(Date, 'now').mockImplementation(() => now() + 1)
        const left = await b.auth.signOut()
        await seenByB
        release.resolve()
        await entering
        expect(await left.server).toEqual({ serverEnded: true, error: null })
        expect(b.fake.sent()).toEqual([REFRESH, SIGN_OUT])
        expect(c.auth.state).toBe('signedIn')
    })

    it('a yield whose time is after the clock of the tab that gets it aborts no request that started after that clock', async () => {
        const plainStorage = memoryStorage()
        const release = deferred<void>()
        const b = tab(
            {
                [SIGN_IN]: () => json(answer('A', 's1')),
                [REFRESH]: () => json(answer('A', 's1')),
                [SIGN_OUT]: () => release.promise.then(() => new Response(null, { status: 204 })),
            },
            plainStorage
        )
        await signedIn(b.auth)
        b.fake.events.length = 0
        // The sign-out starts 1 min ahead of the clock that B reads when the yield comes (the clock of B stepped back).
        const now = Date.now()
        const ahead = vi.spyOn(Date, 'now').mockReturnValue(now + 60_000)
        const left = await b.auth.signOut()
        ahead.mockRestore()
        await b.fake.until(`sent ${SIGN_OUT}`)
        // The probe is made after B: Node gives it the message after B.
        const seenByB = nextYield()
        const sender = new BroadcastChannel(YIELD_CHANNEL)
        sender.postMessage({ t: 'yield', at: now + HOUR })
        await seenByB
        sender.close()
        release.resolve()
        expect(await left.server).toEqual({ serverEnded: true, error: null })
        expect(b.fake.events).not.toContain(`aborted ${SIGN_OUT}`)
    })

    it("a sign-out does not abort a sign-out: one behind another tab's held sign-out is sent and confirmed", async () => {
        const plainStorage = memoryStorage()
        const release = deferred<Response>()
        const a = tab({ [SIGN_IN]: () => json(answer('A', 's1')), [SIGN_OUT_ALL]: () => release.promise }, plainStorage)
        const b = tab(
            { [SIGN_IN]: () => json(answer('A', 's2')), [REFRESH]: () => json(answer('A', 's2')), [SIGN_OUT]: () => new Response(null, { status: 204 }) },
            plainStorage
        )
        await signedIn(a.auth)
        await signedIn(b.auth)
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

    it('without a document a sign-in never sets signInWaiting', async () => {
        const holder = await rawHolder()
        const { auth } = tab({ [SIGN_IN]: () => json(answer('A', 's1')) }, memoryStorage())
        const seen = waitingValues(auth)
        await auth.signIn('a', 'pw')
        expect(auth.state).toBe('signedIn')
        expect(seen).toEqual([])
        holder.end()
    })
})

/**
 * A holder of REFRESH_LOCK that does not give way: a frozen tab, or one with no channel. `taken` is the outcome of its
 * lock request: an AbortError after a steal. `end` releases it.
 */
async function rawHolder(): Promise<{ taken: Promise<unknown>; end: () => void }> {
    let end = () => {}
    let granted = () => {}
    const holds = new Promise<void>((resolve) => {
        granted = resolve
    })
    const taken = outcomeOf(
        navigator.locks.request(
            REFRESH_LOCK,
            () =>
                new Promise<void>((resolve) => {
                    end = resolve
                    heldEnds.add(resolve)
                    granted()
                })
        )
    )
    await holds
    return { taken, end: () => end() }
}

/** The values of `auth.signInWaiting` that a listener reads, each one time when it changes. */
function waitingValues(auth: Auth): boolean[] {
    const seen: boolean[] = []
    let last = auth.signInWaiting
    auth.subscribe(() => {
        const waiting: boolean = auth.signInWaiting
        if (waiting === last) return
        last = waiting
        seen.push(waiting)
    })
    return seen
}

/** A route that answers each request when the test releases it, and counts the requests in flight. */
function gate(body: () => unknown) {
    const arrived: (() => void)[] = []
    const waiters: ((release: () => void) => void)[] = []
    let inFlight = 0
    let most = 0
    const route: Route = () =>
        new Promise<Response>((resolve) => {
            inFlight += 1
            most = Math.max(most, inFlight)
            const release = () => {
                inFlight -= 1
                resolve(json(body()))
            }
            const waiter = waiters.shift()
            if (waiter === undefined) arrived.push(release)
            else waiter(release)
        })
    return {
        route,
        most: () => most,
        /** The release of the next request, when it has come. */
        next: () =>
            new Promise<() => void>((resolve) => {
                const release = arrived.shift()
                if (release === undefined) waiters.push(resolve)
                else resolve(release)
            }),
    }
}

/**
 * Signs `auth` in, and resolves when each channel of the other tabs has the yield of that sign-in. Else the yield can
 * come to a tab after the sign-in ended, and make a request that the tab starts later give way.
 */
async function signedIn(auth: Auth): Promise<void> {
    // The probe is made after the other tabs: Node gives it the message after them.
    const delivered = nextYield()
    await auth.signIn('a', 'pw')
    await delivered
}

/** Resolves when a channel of YIELD_CHANNEL that is made now gets a yield. */
function nextYield(): Promise<void> {
    const probe = new BroadcastChannel(YIELD_CHANNEL)
    return new Promise((resolve) => {
        probe.onmessage = () => {
            probe.close()
            resolve()
        }
    })
}

/**
 * Resolves when each channel of YIELD_CHANNEL that exists now has each message that was posted before this call. Node
 * gives the messages in the order of their posts, and the probe is made last.
 */
function channelDrained(): Promise<void> {
    const probe = new BroadcastChannel(YIELD_CHANNEL)
    const sender = new BroadcastChannel(YIELD_CHANNEL)
    return new Promise((resolve) => {
        probe.onmessage = (event: MessageEvent) => {
            if ((event.data as { t?: unknown }).t !== 'probe') return
            probe.close()
            sender.close()
            resolve()
        }
        sender.postMessage({ t: 'probe' })
    })
}

describe('web: a sign-out gives way to a sign-out-all (G186)', () => {
    beforeEach(() => {
        vi.stubGlobal('document', {})
    })

    afterEach(() => {
        vi.unstubAllGlobals()
        vi.restoreAllMocks()
    })

    const noContent = () => new Response(null, { status: 204 })

    /** The routes of a tab with the session `session`, and `routes`. */
    const sessionRoutes = (session: string, routes: Record<string, Route>) => ({
        [SIGN_IN]: () => json(answer('A', session)),
        [REFRESH]: () => json(answer('A', session)),
        ...routes,
    })

    it('other tab: a sign-out-all aborts the held sign-out of another tab, and then ends each session', async () => {
        const log: string[] = []
        const plainStorage = memoryStorage()
        const a = tab(sessionRoutes('s1', { [SIGN_OUT]: () => 'held' }), plainStorage, log)
        const b = tab(sessionRoutes('s2', { [SIGN_OUT_ALL]: noContent }), plainStorage, log)
        await signedIn(a.auth)
        await signedIn(b.auth)
        const one = await a.auth.signOut()
        await a.fake.until(`sent ${SIGN_OUT}`)
        log.length = 0
        const all = await b.auth.signOutAll()
        await channelDrained()
        expect(a.fake.events).toContain(`aborted ${SIGN_OUT}`)
        expect(await all.server).toEqual({ serverEnded: true, error: null })
        expect(log).toEqual([`aborted ${SIGN_OUT}`, `sent ${REFRESH}`, `sent ${SIGN_OUT_ALL}`])
        expect(await one.server).toEqual({ serverEnded: false, error: expect.objectContaining({ code: 'aborted' }) })
    })

    it('same tab: a sign-out-all aborts its own held sign-out, and then sends its request', async () => {
        const a = tab(sessionRoutes('s1', { [SIGN_OUT]: () => 'held', [SIGN_OUT_ALL]: noContent }), memoryStorage())
        await signedIn(a.auth)
        const one = await a.auth.signOut()
        await a.fake.until(`sent ${SIGN_OUT}`)
        a.fake.events.length = 0
        const all = await a.auth.signOutAll()
        expect(a.fake.events).toContain(`aborted ${SIGN_OUT}`)
        expect(await all.server).toEqual({ serverEnded: true, error: null })
        expect(a.fake.events).toEqual([`aborted ${SIGN_OUT}`, `sent ${REFRESH}`, `sent ${SIGN_OUT_ALL}`])
        expect(await one.server).toEqual({ serverEnded: false, error: expect.objectContaining({ code: 'aborted' }) })
    })

    it('a queued sign-out of a third tab gives way too, and sends nothing', async () => {
        const plainStorage = memoryStorage()
        // C is made before A: Node then gives C the message before A releases the lock (see the queued sign-out test).
        const c = tab(sessionRoutes('s3', { [SIGN_OUT]: noContent }), plainStorage)
        const a = tab(sessionRoutes('s1', { [SIGN_OUT]: () => 'held' }), plainStorage)
        const b = tab(sessionRoutes('s2', { [SIGN_OUT_ALL]: noContent }), plainStorage)
        await signedIn(c.auth)
        await signedIn(a.auth)
        await signedIn(b.auth)
        const first = await a.auth.signOut()
        await a.fake.until(`sent ${SIGN_OUT}`)
        c.fake.events.length = 0
        // Its server call asks for the lock at once, behind the R4 of A.
        const queued = await c.auth.signOut()
        const all = await b.auth.signOutAll()
        await channelDrained()
        expect(a.fake.events).toContain(`aborted ${SIGN_OUT}`)
        expect(await all.server).toEqual({ serverEnded: true, error: null })
        expect((await first.server).error?.code).toBe('aborted')
        expect((await queued.server).error?.code).toBe('aborted')
        expect(c.fake.sent()).toEqual([])
    })

    it.each([
        ['refresh', REFRESH],
        ['sign-out-all', SIGN_OUT_ALL],
    ])('a sign-out-all aborts no held %s of another tab', async (_name, path) => {
        const plainStorage = memoryStorage()
        const release = deferred<void>()
        const held = () => release.promise.then(() => (path === REFRESH ? json(answer('A', 's1')) : noContent()))
        // The token of A is near its end, so that `accessToken` sends R3.
        const a = tab({ [SIGN_IN]: () => json(answer('A', 's1', Date.now() + 1000)), [REFRESH]: () => json(answer('A', 's1')), [path]: held }, plainStorage)
        const b = tab(sessionRoutes('s2', { [SIGN_OUT_ALL]: noContent }), plainStorage)
        await signedIn(a.auth)
        await signedIn(b.auth)
        const running: Promise<unknown> = path === REFRESH ? a.auth.accessToken() : (await a.auth.signOutAll()).server
        await a.fake.until(`sent ${path}`)
        const all = await b.auth.signOutAll()
        await channelDrained()
        expect(a.fake.events).not.toContain(`aborted ${path}`)
        release.resolve()
        await running
        expect(await all.server).toEqual({ serverEnded: true, error: null })
        expect(a.fake.events).not.toContain(`aborted ${path}`)
    })

    it('a message of a sign-out-all that comes late aborts no sign-out that started after its post', async () => {
        const plainStorage = memoryStorage()
        const b = tab(sessionRoutes('s1', { [SIGN_OUT]: noContent }), plainStorage)
        const c = tab(sessionRoutes('s2', { [SIGN_OUT_ALL]: noContent }), plainStorage)
        await signedIn(b.auth)
        await signedIn(c.auth)
        b.fake.events.length = 0
        // The message is posted in this call; it comes to B in a later task. The sign-out of B starts before that, 1 ms
        // after the post.
        const everywhere = c.auth.signOutAll()
        const now = Date.now.bind(Date)
        vi.spyOn(Date, 'now').mockImplementation(() => now() + 1)
        const left = await b.auth.signOut()
        await channelDrained()
        expect(await left.server).toEqual({ serverEnded: true, error: null })
        expect(await (await everywhere).server).toEqual({ serverEnded: true, error: null })
        expect(b.fake.events).not.toContain(`aborted ${SIGN_OUT}`)
    })

    // Limit B: the server can have the aborted R4 already. Its session is then ended, so R3 and R5 of the sign-out-all
    // fail, and the other sessions stay. The result says so.
    it('a sign-out-all after a sign-out that the server already ran reports that the sessions did not end', async () => {
        const plainStorage = memoryStorage()
        const late = deferred<Response>()
        const refused = (code: string) => json({ error: { code, message: 'no session' } }, 401)
        let ran = false
        const a = tab(sessionRoutes('s1', { [SIGN_OUT]: () => ({ deaf: late.promise }) }), plainStorage)
        const b = tab(
            {
                [SIGN_IN]: () => json(answer('A', 's1')),
                [REFRESH]: () => (ran ? refused('invalid_refresh') : json(answer('A', 's1'))),
                [SIGN_OUT_ALL]: () => refused('session_ended'),
            },
            plainStorage
        )
        await signedIn(a.auth)
        await signedIn(b.auth)
        await a.auth.signOut()
        await a.fake.until(`sent ${SIGN_OUT}`)
        ran = true
        const all = await b.auth.signOutAll()
        await channelDrained()
        late.resolve(noContent())
        expect(await all.server).toEqual({ serverEnded: false, error: expect.objectContaining({ code: 'session_ended' }) })
    })
})

describe('web: the steal and the wait state (G175)', () => {
    beforeEach(() => {
        vi.stubGlobal('document', {})
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    })

    afterEach(() => {
        vi.useRealTimers()
        vi.unstubAllGlobals()
    })

    it('a sign-in steals the lock of a holder that does not give way, after SIGN_IN_STEAL_MS', async () => {
        const holder = await rawHolder()
        const { auth, fake } = tab({ [SIGN_IN]: () => json(answer('A', 's1')) }, memoryStorage())
        const entering = auth.signIn('a', 'pw')
        await vi.advanceTimersByTimeAsync(SIGN_IN_STEAL_MS - 1)
        expect(fake.sent()).toEqual([])
        expect(auth.signInWaiting).toBe(true)
        await vi.advanceTimersByTimeAsync(1)
        await entering
        expect(auth.state).toBe('signedIn')
        expect(auth.signInWaiting).toBe(false)
        expect((await holder.taken) as Error).toMatchObject({ name: 'AbortError' })
    })

    it('signInWaiting is reported through subscribe, typed boolean', async () => {
        const holder = await rawHolder()
        const { auth } = tab({ [SIGN_IN]: () => json(answer('A', 's1')) }, memoryStorage())
        const seen = waitingValues(auth)
        const entering = auth.signIn('a', 'pw')
        await vi.advanceTimersByTimeAsync(SIGN_IN_STEAL_MS)
        await entering
        expect(seen).toEqual([true, false])
        await holder.taken
    })

    it('after a steal, a sign-out queued before the sign-in sends nothing', async () => {
        const plainStorage = memoryStorage()
        const b = tab({ [SIGN_IN]: () => json(answer('A', 's1')), [REFRESH]: () => json(answer('A', 's1')), [SIGN_OUT]: () => new Response(null, { status: 204 }) }, plainStorage)
        await b.auth.signIn('a', 'pw')
        b.fake.events.length = 0
        const holder = await rawHolder()
        const left = await b.auth.signOut()
        // The probe is made after B: Node gives the message to B first, as a browser does (see the queued sign-out test).
        const seenByB = nextYield()
        const c = tab({ [SIGN_IN]: () => json(answer('A', 's2')) }, plainStorage)
        const entering = c.auth.signIn('a', 'pw')
        await seenByB
        await vi.advanceTimersByTimeAsync(SIGN_IN_STEAL_MS)
        await entering
        expect((await left.server).error?.code).toBe('aborted')
        expect(b.fake.sent()).toEqual([])
        expect(c.auth.state).toBe('signedIn')
        await holder.taken
    })

    it('a steal that races the grant of the queued request: the lock stays held while the sign-in request runs', async () => {
        const holder = await rawHolder()
        // The holder releases in the same ms as the steal timer, and before it: the timer of the release is made first.
        setTimeout(() => holder.end(), SIGN_IN_STEAL_MS)
        // Chromium runs the callback of a grant in a later task. Node runs it at the grant: here each callback runs in a
        // later task, so that the steal can come after the grant of the queued request and before its callback.
        const locks = navigator.locks
        const request = locks.request.bind(locks) as (...args: unknown[]) => Promise<unknown>
        vi.spyOn(locks, 'request').mockImplementation(((...args: unknown[]) => {
            const callback = args[args.length - 1] as (lock: Lock | null) => unknown
            const later = (lock: Lock | null) => new Promise((ran) => setImmediate(ran)).then(() => callback(lock))
            return request(...args.slice(0, -1), later)
        }) as typeof locks.request)
        const release = deferred<Response>()
        const { auth, fake } = tab({ [SIGN_IN]: () => release.promise }, memoryStorage())
        const entering = outcomeOf(auth.signIn('a', 'pw'))
        await vi.advanceTimersByTimeAsync(SIGN_IN_STEAL_MS)
        await Promise.race([fake.until(`sent ${SIGN_IN}`), entering])
        expect(fake.sent()).toEqual([SIGN_IN])
        expect((await locks.query()).held?.map((lock) => lock.name)).toEqual([REFRESH_LOCK])
        release.resolve(json(answer('A', 's1')))
        expect(await entering).toBeNull()
        vi.mocked(locks.request).mockRestore()
        expect(auth.state).toBe('signedIn')
    })

    it('two sign-ins at once: each ends signed in, one after the other', async () => {
        const plainStorage = memoryStorage()
        const signIns = gate(() => answer('A', 's1'))
        const a = tab({ [SIGN_IN]: signIns.route }, plainStorage)
        const b = tab({ [SIGN_IN]: signIns.route }, plainStorage)
        const both = Promise.all([a.auth.signIn('a', 'pw'), b.auth.signIn('a', 'pw')])
        ;(await signIns.next())()
        ;(await signIns.next())()
        await both
        expect([a.auth.state, b.auth.state]).toEqual(['signedIn', 'signedIn'])
        expect([...a.fake.sent(), ...b.fake.sent()]).toEqual([SIGN_IN, SIGN_IN])
        expect(signIns.most()).toBe(1)
    })

    it('signInWaiting stays false when the lock is free', async () => {
        const { auth } = tab({ [SIGN_IN]: () => json(answer('A', 's1')) }, memoryStorage())
        const seen = waitingValues(auth)
        // Node grants a free lock in the call of the request; Chromium grants it in a later task, after a timer that is
        // due (200 of 200 in the review). Each grant here comes in a later task, as in Chromium.
        const locks = navigator.locks
        const request = locks.request.bind(locks) as (...args: unknown[]) => Promise<unknown>
        vi.spyOn(locks, 'request').mockImplementation(((...args: unknown[]) =>
            new Promise((granted) => setImmediate(granted)).then(() => request(...args))) as typeof locks.request)
        const entering = auth.signIn('a', 'pw')
        // A due timer fires before the grant: the wait state must not come from a timer.
        vi.advanceTimersByTime(1)
        await entering
        vi.mocked(locks.request).mockRestore()
        await vi.advanceTimersByTimeAsync(SIGN_IN_STEAL_MS)
        expect(auth.state).toBe('signedIn')
        expect(seen).toEqual([])
    })

    // Review Focus 4: a tab of a real client that is frozen. It never gets the yield, and its fetch does not stop at the
    // abort. Its lock is stolen; its answer comes after the new sign-in.
    it.each([
        ['the session answer of s1', () => json(answer('A', 's1'))],
        ['a failure of the network', () => Promise.reject(new TypeError('fetch failed (the test lost it)'))],
    ])('a client holder whose lock is stolen stops, and its late answer changes no tab: %s', async (_name, late) => {
        const plainStorage = memoryStorage()
        const Real = globalThis.BroadcastChannel
        // The channel of A hears nothing, as a frozen page.
        vi.stubGlobal(
            'BroadcastChannel',
            class {
                onmessage: unknown = null
                postMessage(): void {}
                close(): void {}
            }
        )
        const release = deferred<void>()
        const lateAnswer = release.promise.then(late)
        lateAnswer.catch(() => undefined)
        const a = tab({ [SIGN_IN]: () => json(answer('A', 's1', Date.now() + 1000)), [REFRESH]: () => ({ deaf: lateAnswer }) }, plainStorage)
        vi.stubGlobal('BroadcastChannel', Real)
        await a.auth.signIn('a', 'pw')
        const call = outcomeOf(a.auth.accessToken())
        await a.fake.until(`sent ${REFRESH}`)
        const c = tab({ [SIGN_IN]: () => json(answer('A', 's2')) }, plainStorage)
        const entering = c.auth.signIn('a', 'pw')
        await vi.advanceTimersByTimeAsync(SIGN_IN_STEAL_MS)
        await entering
        const error = await call
        expect(error).toBeInstanceOf(TypeError)
        expect(error).not.toBeInstanceOf(FerrobaseError)
        release.resolve()
        await lateAnswer.catch(() => undefined)
        // Each step that a late answer could start (a second R3, the writes of `accept`) has its turn.
        await vi.advanceTimersByTimeAsync(SIGN_IN_STEAL_MS)
        expect(a.fake.count(REFRESH)).toBe(1)
        expect([c.auth.state, c.auth.session?.id]).toEqual(['signedIn', 's2'])
        expect([...c.storage.values.values()]).toEqual(['fb_rt_s2'])
        // The holder stays signed in as the same user (limit A).
        expect([a.auth.state, a.auth.user?.id]).toEqual(['signedIn', 'A'])
    })
})

// Each path that signs a user in, with the route of its own request (null: it sends none), the routes that it needs,
// what it does first, and its call.
interface SignInPath {
    name: string
    path: string | null
    routes: Record<string, Route>
    /** The answer of its sign-in, for a path that needs a pending step first. */
    pendingFirst?: 'mfa_verify' | 'mfa_enrol'
    before?: (auth: Auth) => Promise<unknown>
    run: (auth: Auth) => Promise<unknown>
}

const s2 = () => json(answer('A', 's2'))
const RETURN_TO = 'http://localhost/oauth'

const SIGN_IN_PATHS: SignInPath[] = [
    { name: 'acceptInvite', path: '/api/auth/invite/accept', routes: { '/api/auth/invite/accept': s2 }, run: (auth) => auth.acceptInvite('t', 'A', 'pw') },
    {
        name: 'setup',
        path: '/api/auth/setup',
        routes: { '/api/auth/setup': s2 },
        run: (auth) => auth.setup({ token: 't', id: 'A', email: 'a@example.test', name: 'A', password: 'pw' }),
    },
    { name: 'verifyMfa', path: '/api/auth/mfa/verify', routes: { '/api/auth/mfa/verify': s2 }, pendingFirst: 'mfa_verify', run: (auth) => auth.verifyMfa({ code: '000000' }) },
    {
        name: 'confirmMfaEnrol',
        path: '/api/auth/mfa/enrol/confirm',
        routes: { '/api/auth/mfa/enrol/confirm': () => json({ ...answer('A', 's2'), recoveryCodes: ['r1'] }) },
        pendingFirst: 'mfa_enrol',
        run: (auth) => auth.confirmMfaEnrol('000000'),
    },
    { name: 'verifyOtp', path: '/api/auth/otp/verify', routes: { '/api/auth/otp/verify': s2 }, run: (auth) => auth.verifyOtp('o', '000000') },
    {
        name: 'finishProvider',
        path: '/api/auth/oauth/exchange',
        routes: { '/api/auth/oauth/start': () => json({ url: 'https://idp.test/go', returnTo: RETURN_TO }), '/api/auth/oauth/exchange': s2 },
        before: (auth) => auth.startProvider('idp', 'sign_in', { open: async () => {} }),
        run: (auth) => auth.finishProvider(`${RETURN_TO}#code=c1`),
    },
    { name: 'adoptSession', path: null, routes: {}, run: (auth) => auth.adoptSession(answer('A', 's2')) },
]

describe('web: every sign-in path gives way (G175)', () => {
    beforeEach(() => {
        vi.stubGlobal('document', {})
    })

    afterEach(() => {
        vi.unstubAllGlobals()
    })

    const signedInRoutes = { [SIGN_IN]: () => json(answer('A', 's1')), [REFRESH]: () => json(answer('A', 's1')), [SIGN_OUT_ALL]: (): 'held' => 'held' }
    const held = [`sent ${REFRESH}`, `sent ${SIGN_OUT_ALL}`, `aborted ${SIGN_OUT_ALL}`]

    // A path with a pending step: the held sign-out-all is of another tab, as a sign-out of the same Auth ends its step.
    it.each(SIGN_IN_PATHS)('every sign-in path gives way the same: $name', async (path) => {
        const log: string[] = []
        const plainStorage = memoryStorage()
        const pending = path.pendingFirst
        const signer = tab(
            { ...signedInRoutes, ...(pending === undefined ? {} : { [SIGN_IN]: () => json({ pending: { token: 'p', purpose: pending, expiresAt: Date.now() + HOUR } }) }), ...path.routes },
            plainStorage,
            log
        )
        const holder = pending === undefined ? signer : tab(signedInRoutes, plainStorage, log)
        if (holder !== signer) await signedIn(holder.auth)
        await signedIn(signer.auth)
        await path.before?.(signer.auth)
        log.length = 0
        const left = await holder.auth.signOutAll()
        await holder.fake.until(`sent ${SIGN_OUT_ALL}`)
        await path.run(signer.auth)
        expect(log).toEqual([...held, ...(path.path === null ? [] : [`sent ${path.path}`])])
        expect(signer.auth.state).toBe('signedIn')
        expect(signer.auth.session?.id).toBe('s2')
        expect((await left.server).error?.code).toBe('aborted')
    })
})
