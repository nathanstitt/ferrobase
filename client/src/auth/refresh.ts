// One refresh at a time (1c spec section 25): in a process, the callers share the one that runs; on web, a refresh
// runs under the lock `ferrobase-refresh` of `navigator.locks` where the browser has it (fact B15), so that two tabs do
// not rotate the same cookie at once. The grace time of the server covers a browser with no locks. On web, the requests
// of a sign-in and of a sign-out run under the same lock (`cookieLock`), as they change the cookie.

import { FerrobaseError } from '../protocol.ts'

/** The name of the Web Lock of a refresh. */
export const REFRESH_LOCK = 'ferrobase-refresh'

/**
 * The name of the BroadcastChannel on which a sign-in asks each other `Auth` of the origin to give way (G175). The
 * message is `{ t: 'yield' }`. It carries no token and no user id.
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

/** The requests that change the refresh cookie, and the sign-ins that take them over (G175). */
export interface CookieLock {
    /**
     * A refresh or a sign-out request on web: under REFRESH_LOCK; gives way (its signal aborts) when a sign-in of this
     * browser comes. Then it rejects with `gaveWay()`; a request that still waited for the lock sends nothing. Elsewhere:
     * `work` at once, with a signal that never aborts (the refresh keeps `underRefreshLock`).
     */
    yielding<T>(work: (signal: AbortSignal) => Promise<T>, gaveWay: () => Error): Promise<T>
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
 * The time now in ms on the clock that each page of the browser shares (`performance.timeOrigin + performance.now()`),
 * or undefined on a platform with no such clock.
 */
function sharedNow(): number | undefined {
    const clock = (globalThis as { performance?: { timeOrigin?: unknown; now?: unknown } }).performance
    if (clock === undefined || typeof clock.timeOrigin !== 'number' || typeof clock.now !== 'function') return undefined
    return clock.timeOrigin + (clock.now as () => number).call(clock)
}

/**
 * The post time of a yield message: a number, `undefined` for a message with no time (from a platform with no shared
 * clock), or null when `data` is not a yield.
 */
function yieldTime(data: unknown): number | undefined | null {
    if (typeof data !== 'object' || data === null || (data as { t?: unknown }).t !== 'yield') return null
    const at = (data as { at?: unknown }).at
    if (at === undefined || typeof at === 'number') return at
    return null
}

/**
 * The cookie lock of one `Auth`. On web it opens one BroadcastChannel of {@link YIELD_CHANNEL} for the life of the page
 * (as the `storage` listener: `Auth` has no dispose), when the platform has `BroadcastChannel`. `onWaiting` gets true
 * when a sign-in of this Auth did not get the lock in the turn of its request, and false when no sign-in of it waits
 * any more.
 */
export function cookieLock(options: { onWaiting: (waiting: boolean) => void }): CookieLock {
    // The controllers of the yielding requests in flight of this Auth, each with the time at which it started (see
    // `sharedNow`). Each request removes its own at its end.
    const yielders = new Map<AbortController, number | undefined>()
    // Aborts each yielding request that started at or before `at`; with no `at`, each one. A yield that comes late does
    // not abort a request that started after its post: that request came after the sign-in.
    const giveWayUpTo = (at: number | undefined) => {
        for (const [controller, started] of [...yielders]) {
            if (at === undefined || started === undefined || started <= at) controller.abort()
        }
    }
    const giveWay = () => giveWayUpTo(undefined)
    // The sign-ins of this Auth that wait for the lock.
    let waiting = 0
    const changeWaiting = (step: 1 | -1) => {
        const before = waiting > 0
        waiting += step
        if (waiting > 0 !== before) options.onWaiting(waiting > 0)
    }
    const channel = onWeb() && typeof BroadcastChannel === 'function' ? new BroadcastChannel(YIELD_CHANNEL) : null
    if (channel !== null) {
        channel.onmessage = (event: MessageEvent) => {
            const at = yieldTime(event.data)
            if (at !== null) giveWayUpTo(at)
        }
        // Node: the channel must not keep the process alive. A browser has no `unref`.
        ;(channel as { unref?: () => void }).unref?.()
    }
    return {
        giveWay,
        async yielding(work, gaveWay) {
            const controller = new AbortController()
            if (!onWeb()) return work(controller.signal)
            yielders.set(controller, sharedNow())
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
        },
        async signIn(work) {
            if (!onWeb()) return work()
            giveWay()
            const at = sharedNow()
            channel?.postMessage(at === undefined ? { t: 'yield' } : { t: 'yield', at })
            const locks = locksOf()
            if (locks === undefined) return work()
            return new Promise((resolve, reject) => {
                // Two lock requests can run `work`: the one in the queue and, after SIGN_IN_STEAL_MS, the steal. The
                // first one that is granted runs it, one time; the other one then ends at its grant and sends nothing.
                let started = false
                let timer: ReturnType<typeof setTimeout> | undefined
                // The sign-in counts as waiting only when the grant did not come in the turn of the request: a free lock
                // shows no wait.
                let counted = false
                const waits = setTimeout(() => {
                    counted = true
                    changeWaiting(1)
                }, 0)
                const start = () => {
                    if (started) return false
                    started = true
                    clearTimeout(timer)
                    clearTimeout(waits)
                    if (counted) changeWaiting(-1)
                    return true
                }
                // The lock stays held until `work` ends.
                const run = async () => {
                    if (!start()) return
                    try {
                        resolve(await work())
                    } catch (error) {
                        reject(error)
                    }
                }
                const failed = (error: unknown) => {
                    if (start()) reject(error)
                }
                // The request in the queue gets no `signal` (see `yielding`): after a steal it stays in the queue, and
                // ends at its grant.
                locks.request(REFRESH_LOCK, run).catch(failed)
                // A holder that did not give way in time is frozen, or has no channel: the sign-in takes its lock. The
                // browser can still keep the cookie of a late answer of the holder (limit A in the README).
                timer = setTimeout(() => {
                    if (!started) locks.request(REFRESH_LOCK, { steal: true }, run).catch(failed)
                }, SIGN_IN_STEAL_MS)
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
