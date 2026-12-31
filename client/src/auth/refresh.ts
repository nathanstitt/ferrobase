// One refresh at a time (1c spec section 25): in a process, the callers share the one that runs; on web, a refresh
// runs under the lock `ferrobase-refresh` of `navigator.locks` where the browser has it (fact B15), so that two tabs do
// not rotate the same cookie at once. The grace time of the server covers a browser with no locks. On web, the requests
// of a sign-in and of a sign-out run under the same lock (`underCookieLock`), as they change the cookie.

/** The name of the Web Lock of a refresh. */
export const REFRESH_LOCK = 'ferrobase-refresh'

/** Runs `work` under the Web Lock `name` (the refresh lock by default) when `navigator.locks` exists, else at once. */
export async function underRefreshLock<T>(work: () => Promise<T>, name: string = REFRESH_LOCK): Promise<T> {
    const locks = (globalThis as { navigator?: { locks?: LockManager } }).navigator?.locks
    if (locks === undefined) {
        return work()
    }
    // The result goes through a list: the DOM libraries of TypeScript do not agree on the type of `request` for a
    // callback that gives a promise (`Promise<T>` in one, `Promise<Promise<T>>` in another).
    const results: T[] = []
    await locks.request(name, async () => {
        results.push(await work())
    })
    for (const value of results) {
        return value
    }
    throw new Error('the refresh lock ended with no result')
}

/**
 * {@link underRefreshLock} for a request of a sign-in or of a sign-out, on web only (where a `document` exists): there
 * the refresh token is a cookie that the answer of an R3 in flight, of this tab or another, can write over. Elsewhere
 * the token is in the client's own store, so `work` runs at once.
 */
export function underCookieLock<T>(work: () => Promise<T>): Promise<T> {
    return (globalThis as { document?: unknown }).document === undefined ? work() : underRefreshLock(work)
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
