// One refresh at a time (1c spec section 25): in a process, the callers share the one that runs; on web, a refresh
// runs under the lock `ferrobase-refresh` of `navigator.locks` where the browser has it (fact B15), so that two tabs do
// not rotate the same cookie at once. The grace time of the server covers a browser with no locks. On web, the requests
// of a sign-in and of a sign-out run under the same lock (`cookieLock`), as they change the cookie.

import { FerrobaseError } from '../protocol.ts'

/** The name of the Web Lock of a refresh. */
export const REFRESH_LOCK = 'ferrobase-refresh'

/**
 * The name of the BroadcastChannel on which an `Auth` asks each other `Auth` of the origin to give way. A sign-in posts
 * `{ t: 'yield', at }` (G175): each refresh and sign-out gives way. A sign-out-all posts `{ t: 'yield-sign-out', at }`
 * (G186): only a plain sign-out gives way. `at` is the post time. A message carries no token and no user id.
 */
export const YIELD_CHANNEL = 'ferrobase-refresh-yield'

const locksOf = () => (globalThis as { navigator?: { locks?: LockManager } }).navigator?.locks

/** True on web: where a `document` exists, the refresh token is a cookie that each tab of the origin shares. */
export const onWeb = () => (globalThis as { document?: unknown }).document !== undefined

/** Runs `work` under the Web Lock `name` with `options` when `navigator.locks` exists, else at once. */
async function underLock<T>(name: string, options: LockOptions, work: () => Promise<T>): Promise<T> {
    const locks = locksOf()
    if (locks === undefined) {
        return work()
    }
    // The result goes through a list: the DOM libraries of TypeScript do not agree on the type of `request` for a
    // callback that gives a promise (`Promise<T>` in one, `Promise<Promise<T>>` in another).
    const results: T[] = []
    await locks.request(name, options, async () => {
        results.push(await work())
    })
    for (const value of results) {
        return value
    }
    throw new Error('the refresh lock ended with no result')
}

/** Runs `work` under the Web Lock `name` (the refresh lock by default) when `navigator.locks` exists, else at once. */
export function underRefreshLock<T>(work: () => Promise<T>, name: string = REFRESH_LOCK): Promise<T> {
    return underLock(name, {}, work)
}

/** What a yielding request is. It tells which requests give way to it, and to which it gives way. */
export type YieldKind = 'refresh' | 'signOut' | 'signOutAll'

/** The requests that change the refresh cookie, and the sign-ins that take them over (G175). */
export interface CookieLock {
    /**
     * A refresh or a plain sign-out request on web: under REFRESH_LOCK; gives way (its signal aborts) when a sign-in of
     * this browser comes, and a plain sign-out also when a sign-out-all comes. Then it rejects with `gaveWay()`; a request
     * that still waited for the lock sends nothing. Elsewhere: `work` at once, with a signal that never aborts (the refresh
     * keeps `underRefreshLock`).
     */
    yielding<T>(kind: 'refresh' | 'signOut', work: (signal: AbortSignal) => Promise<T>, gaveWay: () => Error): Promise<T>
    /**
     * The request of a sign-out-all. A plain sign-out in front of it would end the session that it needs (G186). So on web
     * it first aborts each plain sign-out of this Auth and asks each other Auth of the origin to do the same. Then it runs
     * as `yielding`: only a sign-in makes it give way. It never takes the lock from a holder.
     */
    signOutAll<T>(work: (signal: AbortSignal) => Promise<T>, gaveWay: () => Error): Promise<T>
    /** Aborts each yielding request of this Auth (held or queued). */
    giveWay(): void
    /**
     * A request of a sign-in. On web it aborts each yielding request of this Auth, asks each other Auth of the origin to
     * give way, and runs `work` under REFRESH_LOCK. When the lock is not granted in SIGN_IN_STEAL_MS, it takes the lock
     * from its holder (a frozen tab cannot give way). Elsewhere `work` runs at once.
     */
    signIn<T>(work: () => Promise<T>): Promise<T>
}

/** The longest time that a sign-in on web waits for REFRESH_LOCK before it takes the lock from its holder (G175). */
export const SIGN_IN_STEAL_MS = 2_000

/**
 * The post time of a yield message, and the one kind that it aborts (no `only`: each kind). Null when `data` is not a
 * yield with a time.
 */
function yieldMessage(data: unknown): { at: number; only?: YieldKind } | null {
    if (typeof data !== 'object' || data === null) return null
    const { t, at } = data as { t?: unknown; at?: unknown }
    if (typeof at !== 'number') return null
    if (t === 'yield') return { at }
    return t === 'yield-sign-out' ? { at, only: 'signOut' } : null
}

/**
 * The cookie lock of one `Auth`. On web it opens one BroadcastChannel of {@link YIELD_CHANNEL} for the life of the page
 * (as the `storage` listener: `Auth` has no dispose), when the platform has `BroadcastChannel`. `onWaiting` gets true
 * when a sign-in of this Auth found the lock held, and false when no sign-in of it waits any more.
 */
export function cookieLock(options: { onWaiting: (waiting: boolean) => void }): CookieLock {
    // The controllers of the yielding requests in flight of this Auth, each with its kind and the time at which it
    // started. Each request removes its own at its end.
    //
    // The times are of the wall clock (`Date.now()`), which all tabs read the same at one moment. The clock of
    // `performance` is not one clock across tabs: it can stop while the machine sleeps, so a page made before a sleep
    // reads an earlier time than a page made after it. A step of the wall clock between the start of a request and the
    // post of a yield can misorder the two: the request then does not abort. A request that holds the lock stops at the
    // steal. A request that waits for the lock runs after the sign-in: a sign-out then ends the new session.
    const yielders = new Map<AbortController, { started: number; kind: YieldKind }>()
    // Aborts each yielding request of the kind `only` (no `only`: each kind) that started at or before `at` (no `at`:
    // each one). A yield that comes late does not abort a request that started after its post: that request came after the
    // sign-in or the sign-out-all.
    const giveWayUpTo = (at?: number, only?: YieldKind) => {
        for (const [controller, { started, kind }] of [...yielders]) {
            if (only !== undefined && kind !== only) continue
            if (at === undefined || started <= at) controller.abort()
        }
    }
    const giveWay = () => giveWayUpTo()
    // The sign-ins of this Auth that wait for the lock.
    let waiting = 0
    const changeWaiting = (step: 1 | -1) => {
        const before = waiting > 0
        waiting += step
        if (waiting > 0 !== before) options.onWaiting(waiting > 0)
    }
    const channel = onWeb() && typeof BroadcastChannel === 'function' ? new BroadcastChannel(YIELD_CHANNEL) : null
    if (channel !== null) {
        // A post time after the clock of this tab counts as now: a clock skew between tabs, or a sender of the origin that
        // gives a time in the future, then aborts no request that started after this moment.
        channel.onmessage = (event: MessageEvent) => {
            const message = yieldMessage(event.data)
            if (message !== null) giveWayUpTo(Math.min(message.at, Date.now()), message.only)
        }
        // Node: the channel must not keep the process alive. A browser has no `unref`.
        ;(channel as { unref?: () => void }).unref?.()
    }
    async function underYield<T>(kind: YieldKind, work: (signal: AbortSignal) => Promise<T>, gaveWay: () => Error): Promise<T> {
        const controller = new AbortController()
        if (!onWeb()) return work(controller.signal)
        yielders.set(controller, { started: Date.now(), kind })
        // `work` runs, and has not ended: a failure of the lock request then means that a sign-in took the lock.
        let running = false
        try {
            // The lock request gets no `signal`: Node's lock manager calls `throwIfAborted` on it, which an
            // AbortSignal of React Native's polyfill does not have. A request that gave way while it waited leaves
            // the queue at its grant instead, and sends nothing.
            return await underLock(REFRESH_LOCK, {}, async () => {
                if (controller.signal.aborted) throw gaveWay()
                running = true
                try {
                    return await work(controller.signal)
                } finally {
                    running = false
                }
            })
        } catch (error) {
            // A sign-in took the lock from this request, which never got the yield (a frozen tab): it stops now, so
            // that it sends nothing more outside the lock, and it gave way.
            if (running) {
                controller.abort()
                throw gaveWay()
            }
            // The abort of the request on the network. An error answer of the server (a FerrobaseError) that came
            // before the abort stays as it is.
            if (controller.signal.aborted && !(error instanceof FerrobaseError)) throw gaveWay()
            throw error
        } finally {
            yielders.delete(controller)
        }
    }
    return {
        giveWay,
        yielding: underYield,
        signOutAll(work, gaveWay) {
            if (onWeb()) {
                giveWayUpTo(undefined, 'signOut')
                channel?.postMessage({ t: 'yield-sign-out', at: Date.now() })
            }
            return underYield('signOutAll', work, gaveWay)
        },
        async signIn(work) {
            if (!onWeb()) return work()
            giveWay()
            channel?.postMessage({ t: 'yield', at: Date.now() })
            const locks = locksOf()
            if (locks === undefined) return work()
            return new Promise((resolve, reject) => {
                // Up to three lock requests can run `work`: the first one, granted only when the lock is free; the one in
                // the queue; and, after SIGN_IN_STEAL_MS, the steal. The first one that is granted runs it, one time; the
                // others then end at their grant and send nothing.
                let started = false
                let timer: ReturnType<typeof setTimeout> | undefined
                // The sign-in counts as waiting only when the lock was held at its first request: a free lock shows no
                // wait. A timer cannot tell this: Chromium runs a 0 ms timer before the grant of a free lock.
                let counted = false
                const start = () => {
                    if (started) return false
                    started = true
                    clearTimeout(timer)
                    if (counted) changeWaiting(-1)
                    return true
                }
                let stealing = false
                // The run of `work`, after its start.
                let ongoing: Promise<void> | null = null
                // The lock stays held until `work` ends. The steal can come after the grant of the queued request and
                // before its callback: the steal then takes the lock from the sign-in itself. Each grant after the start
                // waits for the work, so that the request that holds the lock at that time keeps it.
                const run = (): Promise<void> => {
                    if (ongoing !== null) return ongoing
                    if (!start()) return Promise.resolve()
                    // `work` runs in a promise: a synchronous throw of it must reject the sign-in, not the lock callback.
                    ongoing = Promise.resolve().then(work).then(resolve, reject)
                    return ongoing
                }
                const failed = (error: unknown) => {
                    if (start()) reject(error)
                }
                const queue = () => {
                    counted = true
                    changeWaiting(1)
                    // The request in the queue gets no `signal` (see `underYield`): after a steal it stays in the queue,
                    // and ends at its grant. When the steal took the lock from it, the steal runs `work`.
                    locks.request(REFRESH_LOCK, run).catch((error: unknown) => {
                        if (!stealing) failed(error)
                    })
                    // A holder that did not give way in time is frozen, or has no channel: the sign-in takes its lock.
                    // The browser can still keep the cookie of a late answer of the holder (limit A in the README).
                    timer = setTimeout(() => {
                        if (started) return
                        stealing = true
                        locks.request(REFRESH_LOCK, { steal: true }, run).catch(failed)
                    }, SIGN_IN_STEAL_MS)
                }
                // The callback gets null when the lock is held: the sign-in then waits in the queue.
                locks
                    .request(REFRESH_LOCK, { ifAvailable: true }, (lock) => (lock === null ? queue() : run()))
                    .catch(failed)
            })
        },
    }
}

/** A function whose calls share the run in flight: a call while one runs gets its result; a call after it starts a new one. */
export function shared<T>(run: () => Promise<T>): () => Promise<T> {
    let running: Promise<T> | null = null
    return () => {
        if (running === null) {
            const current = run().finally(() => {
                if (running === current) {
                    running = null
                }
            })
            running = current
        }
        return running
    }
}
