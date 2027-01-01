// The refresh of `@ferrobase/client/auth` (plan Task 16, 1c spec section 25): one refresh at a time, the `token` frame
// while a socket is open, the body transport's storage of each rotated token, and `invalid_refresh` at the start. The
// server's access tokens live 60 s (the least), so each `accessToken()` must get a new one: 60 s is never 60 s more.

import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { type Auth, type CreateAuthOptions, createAuth, RENEW_NOW_GAP_MS } from '../src/auth/index.ts'
import { type Connection, connect, FerrobaseError } from '../src/index.ts'
import { type AuthServer, memoryStorage, PASSWORD, recordingFetch, startAuthServer } from './auth-server.ts'
import { untilEvent } from './helpers.ts'
import { REFRESH, type RefreshProxy, refreshProxy } from './refresh-proxy.ts'

let server: AuthServer
let alice: string
const connections: Connection[] = []

beforeAll(async () => {
    server = await startAuthServer({ set: ['auth.accessTokenSeconds=60'] })
    alice = await server.createUser('alice')
    await server.createUser('bob')
})

afterAll(async () => {
    await server?.stop()
})

afterEach(() => {
    for (const connection of connections.splice(0)) connection.close()
})

describe('refresh', () => {
    it('runs one refresh when 5 callers ask at once', async () => {
        const storage = memoryStorage()
        await createAuth({ url: server.url, storage, plainStorage: memoryStorage() }).signIn('alice@example.test', PASSWORD)
        const recorded = recordingFetch()
        const auth = createAuth({ url: server.url, storage, plainStorage: memoryStorage(), fetch: recorded.fetch })
        const tokens = await Promise.all(Array.from({ length: 5 }, () => auth.accessToken()))
        expect(recorded.count(REFRESH)).toBe(1)
        expect(new Set(tokens).size).toBe(1)
        expect(tokens[0]).toEqual(expect.any(String))
    })

    it('uses the token frame while a socket is open, and makes no refresh request', async () => {
        const recorded = recordingFetch()
        const auth = createAuth({ url: server.url, storage: memoryStorage(), plainStorage: memoryStorage(), fetch: recorded.fetch })
        await auth.signIn('alice@example.test', PASSWORD)
        const connection = connect({ url: server.wsUrl, auth })
        connections.push(connection)
        await untilEvent((listener) => connection.onReady?.(listener) ?? (() => {}), () => connection.status() === 'open')
        const before = recorded.count(REFRESH)
        const token = await auth.accessToken()
        expect(token).toEqual(expect.any(String))
        expect(recorded.count(REFRESH)).toBe(before)
        // The new token works: the server takes it as a bearer.
        const me = await fetch(`${server.url}/api/auth/me`, { headers: { authorization: `Bearer ${token}` } })
        expect(me.status).toBe(200)
        // Positive control: with no socket, the same call refreshes.
        connection.close()
        await auth.accessToken()
        expect(recorded.count(REFRESH)).toBe(before + 1)
    })

    it('the body transport stores the new refresh token at each rotation', async () => {
        const storage = memoryStorage()
        const auth = createAuth({ url: server.url, storage, plainStorage: memoryStorage() })
        await auth.signIn('alice@example.test', PASSWORD)
        await auth.accessToken()
        await auth.accessToken()
        const stored = storage.sets.filter((value): value is string => value !== null)
        expect(stored).toHaveLength(3)
        expect(new Set(stored).size).toBe(3)
        expect([...storage.values.values()]).toEqual([stored[2]])
    })

    it('invalid_refresh at start gives signedOut and keeps lastUserId', async () => {
        const storage = memoryStorage()
        const plainStorage = memoryStorage()
        await createAuth({ url: server.url, storage, plainStorage }).signIn('alice@example.test', PASSWORD)
        const [key] = [...storage.values.keys()]
        if (key === undefined) throw new Error('the sign-in stored no refresh token')
        await storage.set(key, 'fb_rt_01JEXAMPLE0000000000000001.0.not-a-secret')
        const auth = createAuth({ url: server.url, storage, plainStorage })
        await auth.start()
        expect([auth.state, auth.lastUserId]).toEqual(['signedOut', alice])
    })
})

// Taken before any test fakes the timers: the requests that a test makes itself, as another process would.
const realFetch = globalThis.fetch

// G114. The client's clock is faked, and each step moves it with the server's clock. The requests are real, so a step
// drives none of them: a test waits for the proxy's event (`held`, `sent`, `settled`) before it moves the clock under a
// request, and before it reads what became of one.
describe('a refresh that loses an answer (G114)', () => {
    beforeEach(() => {
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] })
    })

    const proxies: RefreshProxy[] = []
    function newProxy(options?: Parameters<typeof refreshProxy>[0]): RefreshProxy {
        const proxy = refreshProxy(options)
        proxies.push(proxy)
        return proxy
    }

    afterEach(() => {
        for (const proxy of proxies.splice(0)) proxy.end()
        vi.useRealTimers()
        vi.restoreAllMocks()
        vi.unstubAllGlobals()
    })

    async function step(ms: number): Promise<void> {
        await server.advanceClock(ms)
        await vi.advanceTimersByTimeAsync(ms)
    }

    interface Client {
        auth: Auth
        proxy: RefreshProxy
        storage: ReturnType<typeof memoryStorage>
        plainStorage: ReturnType<typeof memoryStorage>
    }

    /** A signed-in client whose access token is no longer valid for the margin, so the next call refreshes. */
    async function client(options: Partial<CreateAuthOptions> = {}, proxy = newProxy()): Promise<Client> {
        const storage = memoryStorage()
        const plainStorage = memoryStorage()
        const auth = createAuth({ url: server.url, storage, plainStorage, fetch: proxy.fetch, ...options })
        await auth.signIn('alice@example.test', PASSWORD)
        await step(1000)
        return { auth, proxy, storage, plainStorage }
    }

    /** The next access token, a second later: the one before it is then not live, so this asks with R3. */
    async function nextToken(auth: Auth): Promise<string | null> {
        await step(1000)
        return auth.accessToken()
    }

    function stored(storage: Client['storage']): [string, string] {
        const [entry] = [...storage.values.entries()]
        if (entry === undefined) throw new Error('no refresh token is stored')
        return entry
    }

    const outcomeOf = (call: Promise<unknown>) =>
        call.then(
            () => null,
            (error: unknown) => error
        )

    /** A network-class failure: the client keeps the session. */
    async function expectNetworkFailure(call: Promise<unknown>): Promise<void> {
        const error = await outcomeOf(call)
        expect(error).toBeInstanceOf(Error)
        expect(error).not.toBeInstanceOf(FerrobaseError)
    }

    /** R3 of another process with `refreshToken` or `cookie`; then that process uses its pair, which confirms it. */
    async function otherProcess(sent: { refreshToken?: string; cookie?: string }): Promise<{ refreshToken?: string; cookie?: string }> {
        const headers: Record<string, string> = { 'content-type': 'application/json' }
        if (sent.cookie !== undefined) Object.assign(headers, { origin: server.url, cookie: sent.cookie })
        const response = await realFetch(`${server.url}${REFRESH}`, {
            method: 'POST',
            headers,
            body: JSON.stringify(sent.refreshToken === undefined ? {} : { refreshToken: sent.refreshToken }),
        })
        expect(response.status).toBe(200)
        const answer = (await response.json()) as { accessToken: string; refreshToken?: string }
        const me = await realFetch(`${server.url}/api/auth/me`, { headers: { authorization: `Bearer ${answer.accessToken}` } })
        expect(me.status).toBe(200)
        const set = response.headers.getSetCookie().find((each) => each.startsWith('__Host-fb_refresh='))
        return { refreshToken: answer.refreshToken, cookie: set?.slice(0, set.indexOf(';')) }
    }

    it('control: the proxy gets answers while the timers are fake', async () => {
        const { auth, proxy } = await client()
        await auth.accessToken()
        await step(120_000)
        await auth.accessToken()
        expect(proxy.r3.map((each) => each.status)).toEqual([200, 200])
        expect(proxy.r3[1]!.at - proxy.r3[0]!.at).toBe(120_000)
    })

    it.each([10_000, 31_000])('stays signed in when the app stops after the rotation and starts %i ms later', async (later) => {
        const { storage, plainStorage } = await client()
        // The server rotates; the answer is never saved.
        const [, token] = stored(storage)
        await otherProcessWithNoUse(token)
        await step(later)
        const next = createAuth({ url: server.url, storage, plainStorage })
        await next.start()
        expect(next.state).toBe('signedIn')
        expect(await nextToken(next)).toEqual(expect.any(String))
    })

    /** R3 whose answer is dropped: nothing uses the new pair. */
    async function otherProcessWithNoUse(refreshToken: string): Promise<void> {
        const response = await realFetch(`${server.url}${REFRESH}`, {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ refreshToken }),
        })
        expect(response.status).toBe(200)
    }

    it('stays signed in after two stops 10 s apart and a third request at 20 s', async () => {
        const { storage, plainStorage } = await client()
        const [, token] = stored(storage)
        await otherProcessWithNoUse(token)
        await step(10_000)
        await otherProcessWithNoUse(token)
        await step(10_000)
        const next = createAuth({ url: server.url, storage, plainStorage })
        await next.start()
        expect(next.state).toBe('signedIn')
        expect(await nextToken(next)).toEqual(expect.any(String))
    })

    it('sends R3 again 25 s after an R3 with no answer, and stays signed in', async () => {
        const { auth, proxy } = await client()
        const first = proxy.delayNext(REFRESH)
        const call = auth.accessToken()
        await first.held
        await step(25_000)
        await proxy.sent(2)
        expect(proxy.r3).toHaveLength(2)
        expect(proxy.r3[1]!.at - proxy.r3[0]!.at).toBe(25_000)
        expect(await call).toEqual(expect.any(String))
        expect(auth.state).toBe('signedIn')
    })

    it('stays signed in for 5 refreshes whose answers come after 20 s', async () => {
        const { auth, proxy } = await client()
        for (let cycle = 0; cycle < 5; cycle += 1) {
            const answer = proxy.delayNext(REFRESH)
            const call = nextToken(auth)
            await answer.held
            await step(20_000)
            answer.release()
            expect(await call).toEqual(expect.any(String))
        }
        expect(auth.state).toBe('signedIn')
        expect(proxy.r3).toHaveLength(5)
    })

    it('stays signed in after two lost answers in a row', async () => {
        const { auth, proxy } = await client()
        proxy.dropNext(REFRESH, 2)
        await expectNetworkFailure(auth.accessToken())
        expect(auth.state).toBe('signedIn')
        await step(6000)
        expect(await auth.accessToken()).toEqual(expect.any(String))
        expect(proxy.r3.map((each) => each.status)).toEqual(['lost', 'lost', 200])
    })

    // The server permits 3 reissues for one token, so 8 uses of it when each answer is lost: the second request of the
    // 4th cycle is the last one, and a 9th would end the session.
    it('stays signed in when 7 answers in a row are lost, over 4 cycles', async () => {
        const { auth, proxy } = await client()
        for (const wait of [6000, 18_000, 54_000]) {
            proxy.dropNext(REFRESH, 2)
            await expectNetworkFailure(auth.accessToken())
            await step(wait)
        }
        proxy.dropNext(REFRESH)
        expect(await auth.accessToken()).toEqual(expect.any(String))
        expect(auth.state).toBe('signedIn')
        expect(await nextToken(auth)).toEqual(expect.any(String))
        expect(proxy.r3).toHaveLength(9)
    })

    // The other side of that bound: an 8th lost answer makes the next use the 9th, which the server takes as reuse.
    it('is signed out at the use after 8 lost answers in a row', async () => {
        const { auth, proxy } = await client()
        for (const wait of [6000, 18_000, 54_000, 72_000]) {
            proxy.dropNext(REFRESH, 2)
            await expectNetworkFailure(auth.accessToken())
            await step(wait)
        }
        expect(await auth.accessToken()).toBeNull()
        expect(auth.state).toBe('signedOut')
        expect(proxy.r3.map((each) => each.status)).toEqual([...Array<string>(8).fill('lost'), 401])
    })

    // A browser applies `Set-Cookie` of each answer that it gets, so a late R3 of the session before could write over the
    // cookie of the new sign-in. A sign-in aborts that R3 (G175): the browser drops the answer of an aborted request.
    it('web: a sign-in aborts the R3 of another tab, and the jar keeps the new cookie', async () => {
        vi.stubGlobal('document', {})
        const proxy = newProxy({ browser: server.url })
        const { auth: oldTab, plainStorage } = await client({}, proxy)
        const tab = createAuth({ url: server.url, storage: memoryStorage(), plainStorage, fetch: proxy.fetch })
        await tab.start()
        await step(1000)
        const late = proxy.delayNext(REFRESH)
        const call = outcomeOf(oldTab.accessToken())
        await late.held
        const entered = await tab.signIn('alice@example.test', PASSWORD)
        if (!('session' in entered)) throw new Error('the sign-in gave a pending step')
        const error = await call
        expect(error).toBeInstanceOf(TypeError)
        expect(error).not.toBeInstanceOf(FerrobaseError)
        expect(proxy.r3.at(-1)?.status).toBe('lost')
        const cookie = proxy.cookie()
        late.release()
        expect(proxy.cookie()).toBe(cookie)
        const response = await realFetch(`${server.url}${REFRESH}`, {
            method: 'POST',
            headers: { 'content-type': 'application/json', origin: server.url, cookie: cookie ?? '' },
            body: '{}',
        })
        expect(response.status).toBe(200)
        expect(((await response.json()) as { session: { id: string } }).session.id).toBe(entered.session.session.id)
    })

    it('stays signed in after four cycles with no network, and the next call works', async () => {
        const { auth, proxy } = await client()
        for (const wait of [6000, 18_000, 54_000, 72_000]) {
            proxy.offlineNext(REFRESH, 2)
            await expectNetworkFailure(auth.accessToken())
            await step(wait)
        }
        expect(auth.state).toBe('signedIn')
        expect(await auth.accessToken()).toEqual(expect.any(String))
        expect(proxy.r3).toHaveLength(9)
    })

    // The known fault: the client aborted a request, and it reaches the server after all.
    it.each([
        ['inside the window', 62_000, 200],
        ['after the window', 90_000, 200],
    ])('stays signed in when an aborted R3 arrives %s', async (_name, arrival, status) => {
        const { auth, proxy } = await client()
        const first = proxy.holdNext(REFRESH)
        const second = proxy.delayNext(REFRESH)
        const call = auth.accessToken()
        await first.held
        await step(25_000)
        await proxy.sent(2)
        expect(proxy.r3).toHaveLength(2)
        await second.held
        await step(20_000)
        second.release()
        expect(await call).toEqual(expect.any(String))
        await step(arrival - 45_000)
        expect((await first.deliver()).status).toBe(status)
        expect(await nextToken(auth)).toEqual(expect.any(String))
        expect(auth.state).toBe('signedIn')
    })

    it('sends the newer stored token one time after refresh_superseded', async () => {
        const { auth, proxy, storage } = await client()
        const [key, sent] = stored(storage)
        const request = proxy.holdNext(REFRESH)
        const call = auth.accessToken()
        await request.held
        const newer = (await otherProcess({ refreshToken: sent })).refreshToken!
        await storage.set(key, newer)
        request.release()
        expect(await call).toEqual(expect.any(String))
        expect(proxy.r3.map((each) => [each.token, each.status])).toEqual([
            [sent, 409],
            [newer, 200],
        ])
    })

    it('stays signed in after refresh_superseded with no newer stored token', async () => {
        const { auth, proxy, storage } = await client()
        const [key, sent] = stored(storage)
        const request = proxy.holdNext(REFRESH)
        const call = outcomeOf(auth.accessToken())
        await request.held
        const newer = (await otherProcess({ refreshToken: sent })).refreshToken!
        request.release()
        await expectNetworkFailure(call.then((error) => Promise.reject(error)))
        expect(auth.state).toBe('signedIn')
        expect(proxy.r3.map((each) => each.status)).toEqual([409])
        // The server answered: the next call is sent at once.
        await storage.set(key, newer)
        expect(await auth.accessToken()).toEqual(expect.any(String))
    })

    it('web: does not send again after refresh_superseded, and the next call sends the newer cookie', async () => {
        const proxy = newProxy({ browser: server.url })
        const { auth } = await client({}, proxy)
        const sent = proxy.cookie()!
        const request = proxy.holdNext(REFRESH)
        const call = outcomeOf(auth.accessToken())
        await request.held
        const newer = (await otherProcess({ cookie: sent })).cookie!
        request.release()
        await expectNetworkFailure(call.then((error) => Promise.reject(error)))
        expect(auth.state).toBe('signedIn')
        expect(proxy.r3.map((each) => each.status)).toEqual([409])
        expect(proxy.cookie()).toBe(sent)
        // The answer of the other tab lands.
        proxy.setCookie(newer)
        expect(await auth.accessToken()).toEqual(expect.any(String))
    })

    it.each([
        [undefined, 25_000],
        [10_000, 10_000],
    ])('aborts R3 and sends it one time more, one at a time (requestTimeoutMs %s)', async (requestTimeoutMs, limit) => {
        const { auth, proxy } = await client({ requestTimeoutMs })
        const first = proxy.delayNext(REFRESH)
        const second = proxy.delayNext(REFRESH)
        const call = outcomeOf(auth.accessToken())
        await first.held
        await step(limit - 1)
        expect(proxy.r3.map((each) => each.status)).toEqual([null])
        await step(1)
        await proxy.settled(1)
        await proxy.sent(2)
        expect(proxy.r3.map((each) => each.status)).toEqual(['lost', null])
        await second.held
        await step(limit)
        await expectNetworkFailure(call.then((error) => Promise.reject(error)))
        expect(proxy.r3).toHaveLength(2)
        expect(proxy.maxInFlight()).toBe(1)
    })

    it('aborts the R3 of a sign-out after 25 s', async () => {
        const { auth, proxy } = await client()
        const first = proxy.delayNext(REFRESH)
        const result = await auth.signOut()
        await first.held
        await step(25_000)
        await proxy.settled(1)
        expect(proxy.r3.map((each) => each.status)).toEqual(['lost'])
        await result.server
    })

    it('waits 5, 15, 45 and then 60 s between failed cycles, and starts again after a success', async () => {
        const { auth, proxy } = await client()
        const failedCycle = async () => {
            const before = proxy.r3.length
            proxy.offlineNext(REFRESH, 2)
            await expectNetworkFailure(auth.accessToken())
            expect(proxy.r3).toHaveLength(before + 2)
        }
        // Before 80 % of `delay` nothing is sent; at 120 % of it the next cycle goes.
        const waits = async (delay: number) => {
            const before = proxy.r3.length
            await step(delay * 0.8 - 1)
            await expectNetworkFailure(auth.accessToken())
            expect(proxy.r3).toHaveLength(before)
            await step(delay * 0.4 + 1)
        }
        for (const delay of [5000, 15_000, 45_000, 60_000, 60_000]) {
            await failedCycle()
            await waits(delay)
        }
        expect(await auth.accessToken()).toEqual(expect.any(String))
        await step(1000)
        await failedCycle()
        await waits(5000)
        await failedCycle()
    })

    it.each([
        [0, 4000],
        [0.999_999, 6000],
    ])('spreads the wait with jitter (random %s: %s ms)', async (random, wait) => {
        const { auth, proxy } = await client()
        vi.spyOn(Math, 'random').mockReturnValue(random)
        proxy.offlineNext(REFRESH, 2)
        await expectNetworkFailure(auth.accessToken())
        await step(wait - 1)
        await expectNetworkFailure(auth.accessToken())
        expect(proxy.r3).toHaveLength(2)
        await step(1)
        expect(await auth.accessToken()).toEqual(expect.any(String))
    })

    it('a sign-in ends the wait', async () => {
        const { auth, proxy } = await client()
        proxy.offlineNext(REFRESH, 2)
        await expectNetworkFailure(auth.accessToken())
        await auth.signIn('alice@example.test', PASSWORD)
        await step(1000)
        expect(await auth.accessToken()).toEqual(expect.any(String))
        expect(proxy.r3).toHaveLength(3)
    })

    it('a cycle of the session before that fails after a sign-in starts no wait', async () => {
        const { auth, proxy } = await client()
        const first = proxy.delayNext(REFRESH)
        const second = proxy.delayNext(REFRESH)
        const call = outcomeOf(auth.accessToken())
        await first.held
        await auth.signIn('alice@example.test', PASSWORD)
        await step(25_000)
        await second.held
        await step(25_000)
        await call
        expect(await nextToken(auth)).toEqual(expect.any(String))
        expect(proxy.r3).toHaveLength(3)
    })

    it('web: a hung R3 of a session that another tab replaced does not clear the new cookie', async () => {
        const proxy = newProxy({ browser: server.url })
        const { auth: oldTab, plainStorage } = await client({}, proxy)
        const tab = createAuth({ url: server.url, storage: memoryStorage(), plainStorage, fetch: proxy.fetch })
        await tab.start()
        await step(1000)
        const hung = proxy.holdNext(REFRESH)
        const sent = proxy.r3.length
        const call = outcomeOf(oldTab.accessToken())
        await hung.held
        expect(await (await tab.signOut()).server).toEqual({ serverEnded: true, error: null })
        await tab.signIn('alice@example.test', PASSWORD)
        const cookie = proxy.cookie()
        hung.release()
        await call
        expect(proxy.r3[sent]?.status).toBe(401)
        expect(proxy.cookie()).toBe(cookie)
        expect(await nextToken(tab)).toEqual(expect.any(String))
    })

    it('web: two tabs that need a token at once send one R3 at a time', async () => {
        const proxy = newProxy({ browser: server.url })
        const { auth: first, plainStorage } = await client({}, proxy)
        const second = createAuth({ url: server.url, storage: memoryStorage(), plainStorage, fetch: proxy.fetch })
        await second.start()
        await step(1000)
        const before = proxy.r3.length
        const tokens = await Promise.all([first.accessToken(), second.accessToken()])
        expect(tokens).toEqual([expect.any(String), expect.any(String)])
        expect(proxy.r3).toHaveLength(before + 2)
        expect(proxy.maxInFlight()).toBe(1)
        expect([first.state, second.state]).toEqual(['signedIn', 'signedIn'])
        expect(await nextToken(first)).toEqual(expect.any(String))
        expect(await nextToken(second)).toEqual(expect.any(String))
    })

    /** The status and error code of R3 of another process: a 401 shows that the session ended on the server. */
    async function refreshAnswer(sent: { refreshToken?: string; cookie?: string }): Promise<[number, string | undefined]> {
        const headers: Record<string, string> = { 'content-type': 'application/json' }
        if (sent.cookie !== undefined) Object.assign(headers, { origin: server.url, cookie: sent.cookie })
        const response = await realFetch(`${server.url}${REFRESH}`, {
            method: 'POST',
            headers,
            body: JSON.stringify(sent.refreshToken === undefined ? {} : { refreshToken: sent.refreshToken }),
        })
        const answer = (await response.json()) as { error?: { code?: string } }
        return [response.status, answer.error?.code]
    }

    /** A client that was not started, with no access token, whose stored refresh token another process superseded. */
    async function supersededClient(): Promise<{ auth: Auth; paths: string[]; newer: string }> {
        const { storage, plainStorage, proxy } = await client()
        const [, token] = stored(storage)
        const newer = (await otherProcess({ refreshToken: token })).refreshToken!
        const recorded = recordPaths(proxy.fetch)
        const auth = createAuth({ url: server.url, storage, plainStorage, fetch: recorded.fetch })
        return { auth, paths: recorded.paths, newer }
    }

    /**
     * A `fetch` that records the path of each request in `paths`, and the path and the body of each one in `sent`, in
     * order. Then it sends the request with `fetcher`.
     */
    function recordPaths(fetcher: typeof fetch): { fetch: typeof fetch; paths: string[]; sent: { path: string; body: string }[] } {
        const paths: string[] = []
        const sent: { path: string; body: string }[] = []
        const recording = ((input: string | URL | Request, init?: RequestInit) => {
            const path = new URL(typeof input === 'string' ? input : input instanceof URL ? input.href : input.url).pathname
            paths.push(path)
            sent.push({ path, body: typeof init?.body === 'string' ? init.body : '' })
            return fetcher(input, init)
        }) as typeof fetch
        return { fetch: recording, paths, sent }
    }

    const SIGN_OUT = '/api/auth/sign-out'

    /** A session of bob in a store of its own: his refresh token, and the newer one after another process used it. */
    async function bobSession(): Promise<{ storage: Client['storage']; token: string; newer: string }> {
        const storage = memoryStorage()
        await createAuth({ url: server.url, storage, plainStorage: memoryStorage() }).signIn('bob@example.test', PASSWORD)
        const [, token] = stored(storage)
        const newer = (await otherProcess({ refreshToken: token })).refreshToken!
        return { storage, token, newer }
    }

    /** The bodies of the R4 requests that `sent` holds. */
    const signOutBodies = (sent: { path: string; body: string }[]) => sent.filter((each) => each.path === SIGN_OUT).map((each) => each.body)

    it('a sign-out with a live bearer sends no stored token of another user in R4', async () => {
        const bob = await bobSession()
        const proxy = newProxy()
        const recorded = recordPaths(proxy.fetch)
        const { auth, storage } = await client({ fetch: recorded.fetch }, proxy)
        const [key, own] = stored(storage)
        // Another process of this browser wrote the superseded token of bob.
        await storage.set(key, bob.token)
        recorded.sent.length = 0
        expect(await (await auth.signOut()).server).toEqual({ serverEnded: true, error: null })
        expect(signOutBodies(recorded.sent)).toEqual([JSON.stringify({ refreshToken: own })])
        expect(await refreshAnswer({ refreshToken: own })).toEqual([401, 'invalid_refresh'])
        expect((await refreshAnswer({ refreshToken: bob.newer }))[0]).toBe(200)
    })

    it('a sign-out with no known user ends the session of the stored token, its only credential (G141)', async () => {
        const bob = await bobSession()
        const proxy = newProxy()
        const recorded = recordPaths(proxy.fetch)
        // Not started, with no last user: the stored token is the only credential of this client.
        const auth = createAuth({ url: server.url, storage: bob.storage, plainStorage: memoryStorage(), fetch: recorded.fetch })
        expect(await (await auth.signOut()).server).toEqual({ serverEnded: true, error: null })
        expect(signOutBodies(recorded.sent)).toEqual([JSON.stringify({ refreshToken: bob.token })])
        expect(await refreshAnswer({ refreshToken: bob.newer })).toEqual([401, 'invalid_refresh'])
    })

    it('a sign-out of a process that wrote no refresh token sends no R4 after refresh_superseded, and reports it', async () => {
        // Not started: the stored token is of another process, which can be of another user.
        const { auth, paths, newer } = await supersededClient()
        const outcome = await (await auth.signOut()).server
        expect([outcome.serverEnded, outcome.error?.code]).toEqual([false, 'refresh_superseded'])
        expect(paths).toEqual([REFRESH])
        expect((await refreshAnswer({ refreshToken: newer }))[0]).toBe(200)
    })

    it('signOutAll after refresh_superseded ends this session with its own token, and not the session of a stored token of another user', async () => {
        const { token: bobToken, newer: bobNewer } = await bobSession()
        const proxy = newProxy()
        const recorded = recordPaths(proxy.fetch)
        const { auth, storage } = await client({ fetch: recorded.fetch }, proxy)
        const [key, own] = stored(storage)
        // Another process of this browser wrote the superseded token of bob.
        await storage.set(key, bobToken)
        recorded.paths.length = 0
        const outcome = await (await auth.signOutAll({ apiTokens: true })).server
        expect([outcome.serverEnded, outcome.error?.code]).toEqual([false, 'refresh_superseded'])
        expect(outcome.error?.message).toContain('no API token was revoked')
        expect(recorded.paths).toEqual([REFRESH, SIGN_OUT])
        expect(await refreshAnswer({ refreshToken: own })).toEqual([401, 'invalid_refresh'])
        expect((await refreshAnswer({ refreshToken: bobNewer }))[0]).toBe(200)
    })

    it('a sign-out after a superseded R3 does not use the stored token of a later sign-in', async () => {
        const { auth, proxy, storage } = await client()
        const [, sent] = stored(storage)
        const request = proxy.holdNext(REFRESH)
        const result = await auth.signOutAll()
        await request.held
        await result.storage
        const newer = (await otherProcess({ refreshToken: sent })).refreshToken!
        await auth.signIn('alice@example.test', PASSWORD)
        request.release()
        expect((await result.server).error?.code).toBe('refresh_superseded')
        expect(proxy.r3.map((each) => each.status)).toEqual([409])
        expect(await refreshAnswer({ refreshToken: newer })).toEqual([401, 'invalid_refresh'])
        expect(await nextToken(auth)).toEqual(expect.any(String))
        expect(auth.state).toBe('signedIn')
    })

    /** A web tab that was not started, so it has no access token, and the newer cookie of another process. */
    async function supersededTab(): Promise<{ tab: Auth; proxy: RefreshProxy; newer: string }> {
        vi.stubGlobal('document', {})
        const proxy = newProxy({ browser: server.url })
        const { plainStorage } = await client({}, proxy)
        const tab = createAuth({ url: server.url, storage: memoryStorage(), plainStorage, fetch: proxy.fetch })
        const newer = (await otherProcess({ cookie: proxy.cookie()! })).cookie!
        return { tab, proxy, newer }
    }

    it('web: a sign-out whose R3 is superseded sends R3 one time more with the cookie, and ends the session', async () => {
        const { tab, proxy, newer } = await supersededTab()
        const answer = proxy.delayNext(REFRESH)
        const result = await tab.signOutAll()
        await answer.held
        proxy.setCookie(newer)
        answer.release()
        expect(await result.server).toEqual({ serverEnded: true, error: null })
        expect(proxy.r3.map((each) => each.status)).toEqual([409, 200])
        expect(await refreshAnswer({ cookie: newer })).toEqual([401, 'invalid_refresh'])
    })

    it('web: a sign-out whose two R3 are superseded sends no R4 with the cookie', async () => {
        const { tab, proxy, newer } = await supersededTab()
        const outcome = await (await tab.signOut()).server
        expect([outcome.serverEnded, outcome.error?.code]).toEqual([false, 'refresh_superseded'])
        expect(proxy.r3.map((each) => each.status)).toEqual([409, 409])
        expect((await refreshAnswer({ cookie: newer }))[0]).toBe(200)
    })

    /** A wait of 6 s after a first failed cycle: longer than `RENEW_NOW_GAP_MS`, so that only an ended wait renews at 5 s. */
    const longWait = () => vi.spyOn(Math, 'random').mockReturnValue(0.999_999)

    async function failedCycle({ auth, proxy }: Pick<Client, 'auth' | 'proxy'>): Promise<void> {
        proxy.offlineNext(REFRESH, 2)
        await expectNetworkFailure(auth.accessToken())
    }

    it('renewNow ends the wait after a failed cycle and renews', async () => {
        const each = await client()
        const { auth, proxy } = each
        await failedCycle(each)
        await step(6000)
        await failedCycle(each)
        await step(RENEW_NOW_GAP_MS)
        await expectNetworkFailure(auth.accessToken())
        expect(proxy.r3).toHaveLength(4)
        await expect(auth.renewNow()).resolves.toEqual(expect.any(String))
        expect(proxy.r3).toHaveLength(5)
    })

    it('renewNow sooner than RENEW_NOW_GAP_MS after a failed cycle renews at the end of the gap', async () => {
        longWait()
        const each = await client()
        const { auth, proxy } = each
        await failedCycle(each)
        const call = auth.renewNow()
        call.catch(() => undefined)
        await step(RENEW_NOW_GAP_MS - 1)
        expect(proxy.r3).toHaveLength(2)
        await step(1)
        await expect(call).resolves.toEqual(expect.any(String))
        expect(proxy.r3).toHaveLength(3)
    })

    it('a loop of renewNow sends at most one cycle in each gap and keeps the count of failed cycles', async () => {
        longWait()
        const each = await client()
        const { auth, proxy } = each
        proxy.offlineNext(REFRESH, 6)
        await expectNetworkFailure(auth.accessToken())
        const calls = Array.from({ length: 20 }, () => outcomeOf(auth.renewNow()))
        await step(RENEW_NOW_GAP_MS)
        const errors = await Promise.all(calls)
        expect(proxy.r3).toHaveLength(4)
        expect(errors[0]).toBeInstanceOf(TypeError)
        expect(new Set(errors).size).toBe(1)
        // The second wait of the back-off, not the first one again.
        await step(15_000 * 0.8 - 1)
        await expectNetworkFailure(auth.accessToken())
        expect(proxy.r3).toHaveLength(4)
    })

    /** The listeners that the next `createAuth` adds to the page, by their type. */
    function pageListeners(document?: { visibilityState: string }): Map<string, () => void> {
        const listeners = new Map<string, () => void>()
        const add = (type: string, listener: () => void) => {
            listeners.set(type, listener)
        }
        vi.stubGlobal('addEventListener', add)
        if (document !== undefined) vi.stubGlobal('document', Object.assign(document, { addEventListener: add }))
        return listeners
    }

    it('the online event ends the wait', async () => {
        longWait()
        const listeners = pageListeners()
        const each = await client()
        const { auth, proxy } = each
        await failedCycle(each)
        await step(RENEW_NOW_GAP_MS)
        const online = listeners.get('online')
        expect(online).toBeDefined()
        online?.()
        await proxy.sent(3)
        await expect(auth.accessToken()).resolves.toEqual(expect.any(String))
        expect(auth.state).toBe('signedIn')
        expect(proxy.r3).toHaveLength(3)
    })

    it('a return to visible ends the wait', async () => {
        longWait()
        const page = { visibilityState: 'hidden' }
        const listeners = pageListeners(page)
        const each = await client()
        const { auth, proxy } = each
        await failedCycle(each)
        await step(RENEW_NOW_GAP_MS)
        const visibility = listeners.get('visibilitychange')
        expect(visibility).toBeDefined()
        // Control: a page that goes away ends no wait.
        visibility?.()
        await expectNetworkFailure(auth.accessToken())
        expect(proxy.r3).toHaveLength(2)
        page.visibilityState = 'visible'
        visibility?.()
        await proxy.sent(3)
        await expect(auth.accessToken()).resolves.toEqual(expect.any(String))
        expect(proxy.r3).toHaveLength(3)
    })

    it('start() again after an offline start ends the wait', async () => {
        longWait()
        const { storage, plainStorage, proxy } = await client()
        const again = createAuth({ url: server.url, storage, plainStorage, fetch: proxy.fetch })
        proxy.offlineNext(REFRESH, 2)
        await again.start()
        expect(again.state).toBe('unknown')
        await step(RENEW_NOW_GAP_MS)
        await again.start()
        expect(again.state).toBe('signedIn')
        expect(proxy.r3).toHaveLength(3)
    })
})
