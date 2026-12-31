// A `fetch` between `createAuth({ fetch })` and the real server, for the refresh tests (G114): it can lose an answer,
// hold one, or hold a request and deliver it after the client aborted it, and it records each R3 with its client time.
// With `browser`, it also has one cookie jar, which the tabs of that browser share.
//
// It forwards with a `fetch` that it takes before a test fakes the timers, and it never gives the client's signal to a
// request that it holds, so a held answer does not depend on the client's clock.

const realFetch = globalThis.fetch

export const REFRESH = '/api/auth/refresh'

/** One R3 as the client sent it. */
export interface R3 {
    /** The client's time (`Date.now()`) of the send. */
    at: number
    /** The refresh token of the body, or null. */
    token: string | null
    /** The status of the answer that the client got; null while it has none, `lost` when it got none. */
    status: number | 'lost' | null
}

export interface Held {
    /** Resolves when the request is here: `delayNext` when the server answered, the others when the client sent it. */
    held: Promise<void>
    /** Lets the request (or its answer) go on; no effect after the client aborted it. */
    release(): void
    /** After the abort: sends the request to the server now, with the headers of the send. The client gets no answer. */
    deliver(): Promise<Response>
}

type Plan = { kind: 'drop' } | { kind: 'offline' } | { kind: 'delay' | 'hold'; arrived(): void; released: Promise<void>; sent(deliver: () => Promise<Response>): void }

export interface RefreshProxy {
    fetch: typeof fetch
    /** Each R3, in the order of the sends. */
    r3: R3[]
    /**
     * Resolves when the client sent its R3 number `count` (from 1). A test waits for this before it reads `r3` or moves
     * the clock: the client sends after work that the clock does not drive, and it starts its timeout at the send.
     */
    sent(count: number): Promise<void>
    /** Resolves when the client has the answer of its R3 number `count`, or knows that it gets none. */
    settled(count: number): Promise<void>
    /**
     * Fails each request that the proxy still holds. A test that failed leaves none: with the fake timers gone, nothing
     * would abort it, and it would keep the Web Lock of the refresh from the tests after it.
     */
    end(): void
    /** The most R3 that the client waited for at one time. */
    maxInFlight(): number
    /** The cookie of the jar (`name=value`), or null. */
    cookie(): string | null
    setCookie(cookie: string | null): void
    /** The next `count` requests of `path` reach the server, and their answers are lost. */
    dropNext(path: string, count?: number): void
    /** The next `count` requests of `path` do not reach the server: the network is down. */
    offlineNext(path: string, count?: number): void
    /** The next request of `path` goes to the server at once; its answer waits for `release`. */
    delayNext(path: string): Held
    /** The next request of `path` waits here for `release`; after an abort, for `deliver`. */
    holdNext(path: string): Held
}

/** Rejects as `fetch` does at the abort of `signal`. React Native's signal has no `reason` to give. */
function aborted(signal: AbortSignal | null | undefined): Promise<never> {
    return new Promise((_resolve, reject) => {
        if (!signal) return
        const abort = () => reject(new DOMException('This operation was aborted', 'AbortError'))
        if (signal.aborted) abort()
        signal.addEventListener('abort', abort, { once: true })
    })
}

const lost = () => new TypeError('fetch failed (the test lost it)')

export function refreshProxy(options: { browser?: string } = {}): RefreshProxy {
    let jar: string | null = null
    let inFlight = 0
    let most = 0
    const r3: R3[] = []
    const plans = new Map<string, Plan[]>()
    const plan = (path: string, next: Plan) => plans.set(path, [...(plans.get(path) ?? []), next])
    let end = () => {}
    const ended = new Promise<never>((_resolve, reject) => {
        end = () => reject(lost())
    })
    ended.catch(() => undefined)
    // Each wait for an R3 event: run again at each change of `r3`.
    const waiters = new Set<() => void>()
    const changed = () => {
        for (const waiter of [...waiters]) waiter()
    }
    const when = (done: () => boolean) =>
        new Promise<void>((resolve) => {
            const check = () => {
                if (!done()) return
                waiters.delete(check)
                resolve()
            }
            waiters.add(check)
            check()
        })

    const forward = async (input: string | URL | Request, init: RequestInit | undefined): Promise<Response> => {
        const url = new URL(typeof input === 'string' ? input : input instanceof URL ? input.href : input.url)
        const withCookie = options.browser !== undefined && init?.credentials !== 'omit'
        const headers = new Headers(init?.headers)
        if (options.browser !== undefined) headers.set('origin', options.browser)
        if (withCookie && jar !== null) headers.set('cookie', jar)
        const signal = init?.signal
        const send = (abortable: boolean) => realFetch(input, { ...init, headers, signal: abortable ? signal : undefined })
        // A browser takes the cookie when the answer comes to it: a lost answer leaves the jar as it was.
        const receive = (response: Response) => {
            const set = response.headers.getSetCookie().find((each) => each.startsWith('__Host-fb_refresh='))
            if (withCookie && set !== undefined) jar = /max-age=0/i.test(set) ? null : set.slice(0, set.indexOf(';'))
            return response
        }
        const next = plans.get(url.pathname)?.shift()
        if (next === undefined) return receive(await send(true))
        if (next.kind === 'offline') throw lost()
        if (next.kind === 'drop') {
            await send(true)
            throw lost()
        }
        if (next.kind === 'delay') {
            const response = await send(false)
            next.arrived()
            await Promise.race([next.released, aborted(signal), ended])
            return receive(response)
        }
        next.sent(() => send(false))
        next.arrived()
        await Promise.race([next.released, aborted(signal), ended])
        return receive(await send(true))
    }

    const proxied = async (input: string | URL | Request, init?: RequestInit): Promise<Response> => {
        const path = new URL(typeof input === 'string' ? input : input instanceof URL ? input.href : input.url).pathname
        if (path !== REFRESH) return forward(input, init)
        const body = JSON.parse(String(init?.body ?? '{}')) as { refreshToken?: string }
        const entry: R3 = { at: Date.now(), token: body.refreshToken ?? null, status: null }
        r3.push(entry)
        inFlight += 1
        most = Math.max(most, inFlight)
        changed()
        try {
            const response = await forward(input, init)
            entry.status = response.status
            return response
        } catch (error) {
            entry.status = 'lost'
            throw error
        } finally {
            inFlight -= 1
            changed()
        }
    }

    const held = (path: string, kind: 'delay' | 'hold'): Held => {
        let arrived = () => {}
        const here = new Promise<void>((resolve) => {
            arrived = resolve
        })
        let release = () => {}
        const released = new Promise<void>((resolve) => {
            release = resolve
        })
        let deliver: (() => Promise<Response>) | null = null
        plan(path, {
            kind,
            arrived: () => arrived(),
            released,
            sent: (send) => {
                deliver = send
            },
        })
        return {
            held: here,
            release: () => release(),
            deliver: () => (deliver === null ? Promise.reject(new Error('no held request')) : deliver()),
        }
    }

    return {
        fetch: proxied as typeof fetch,
        r3,
        sent: (count) => when(() => r3.length >= count),
        settled: (count) => when(() => (r3[count - 1]?.status ?? null) !== null),
        end: () => end(),
        maxInFlight: () => most,
        cookie: () => jar,
        setCookie: (cookie) => {
            jar = cookie
        },
        dropNext(path, count = 1) {
            for (let i = 0; i < count; i += 1) plan(path, { kind: 'drop' })
        },
        offlineNext(path, count = 1) {
            for (let i = 0; i < count; i += 1) plan(path, { kind: 'offline' })
        },
        delayNext: (path) => held(path, 'delay'),
        holdNext: (path) => held(path, 'hold'),
    }
}
